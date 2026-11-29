//! Scoped low-level file functions for explicitly authorized PRG sessions.

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use crate::text::{decode_windows_1252, encode_windows_1252};

use super::Error;
use super::syntax::{FileFunction, Value};

const MAX_HANDLES: usize = 64;
const MAX_READ_BYTES: usize = 65_535;
const MAX_WRITE_BYTES: usize = 1024 * 1024;
const MAX_SESSION_BYTES: usize = 32 * 1024 * 1024;
const MAX_FILE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_PATH_BYTES: usize = 4096;

#[derive(Clone, Copy)]
#[repr(i64)]
enum FileError {
    NotFound = 2,
    TooManyHandles = 4,
    Access = 5,
    Handle = 6,
    TransferLimit = 8,
    Seek = 25,
    DiskFull = 29,
    Other = 31,
}

fn file_error(error: io::Error) -> FileError {
    match error.kind() {
        io::ErrorKind::NotFound => FileError::NotFound,
        io::ErrorKind::PermissionDenied => FileError::Access,
        io::ErrorKind::StorageFull => FileError::DiskFull,
        _ => FileError::Other,
    }
}

struct Handle {
    file: File,
    readable: bool,
    writable: bool,
}

pub(super) struct FileIo {
    root: PathBuf,
    handles: HashMap<i64, Handle>,
    next_handle: i64,
    bytes_left: usize,
    last_error: i64,
}

impl FileIo {
    pub(super) fn root(&self) -> &Path {
        &self.root
    }

    pub(super) fn call(
        &mut self,
        function: FileFunction,
        args: &[Value],
        line: usize,
    ) -> Result<Value, Error> {
        let character = |index: usize| match args[index] {
            Value::Character(ref text) => Ok(text.as_ref()),
            _ => Err(Error::new(
                line,
                "file function requires a character argument",
            )),
        };
        let integer = |index: usize| match args[index] {
            Value::Number(number)
                if (f64::from(i32::MIN)..=f64::from(i32::MAX)).contains(&number)
                    && number.fract() == 0.0 =>
            {
                Ok(number as i64)
            }
            _ => Err(Error::new(
                line,
                "file function requires a 32-bit integer argument",
            )),
        };
        let optional = |index: usize| args.get(index).map(|_| integer(index)).transpose();
        let number = |value| Value::Number(value as f64);
        Ok(match function {
            FileFunction::Open => number(self.open(character(0)?, optional(1)?.unwrap_or(0))),
            FileFunction::Create => number(self.create(character(0)?, optional(1)?.unwrap_or(0))),
            FileFunction::Read => {
                Value::Character(decode_windows_1252(&self.read(integer(0)?, integer(1)?)).into())
            }
            FileFunction::Write => {
                let bytes = encode_windows_1252(character(1)?)
                    .ok_or_else(|| Error::new(line, "file text cannot be represented as bytes"))?;
                number(self.write(integer(0)?, &bytes, optional(2)?) as i64)
            }
            FileFunction::Seek => {
                number(self.seek(integer(0)?, integer(1)?, optional(2)?.unwrap_or(0)))
            }
            FileFunction::Close => Value::Logical(self.close(integer(0)?)),
            FileFunction::Error => number(self.error()),
        })
    }

    pub(super) fn new(root: &Path) -> io::Result<Self> {
        let root = root.canonicalize()?;
        if !root.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "expected a directory for low-level file functions",
            ));
        }
        Ok(Self {
            root,
            handles: HashMap::new(),
            next_handle: 3,
            bytes_left: MAX_SESSION_BYTES,
            last_error: 0,
        })
    }

    pub(super) fn open(&mut self, name: &str, mode: i64) -> i64 {
        self.result(-1, |session| {
            let (readable, writable) = match mode {
                0 | 10 => (true, false),
                1 | 11 => (false, true),
                2 | 12 => (true, true),
                _ => return Err(FileError::Other),
            };
            session.acquire(name, readable, writable, false)
        })
    }

    pub(super) fn create(&mut self, name: &str, attribute: i64) -> i64 {
        self.result(-1, |session| {
            if attribute != 0 {
                return Err(FileError::Access);
            }
            session.acquire(name, true, true, true)
        })
    }

    pub(super) fn read(&mut self, handle: i64, count: i64) -> Vec<u8> {
        self.result(Vec::new(), |session| {
            let entry = session.handles.get_mut(&handle).ok_or(FileError::Handle)?;
            if !entry.readable {
                return Err(FileError::Access);
            }
            let count = usize::try_from(count).map_err(|_| FileError::TransferLimit)?;
            if count > MAX_READ_BYTES || count > session.bytes_left {
                return Err(FileError::TransferLimit);
            }
            let mut bytes = Vec::new();
            // Charge actual bytes even when an underlying read reports a partial error.
            let result = (&mut entry.file).take(count as u64).read_to_end(&mut bytes);
            session.bytes_left -= bytes.len();
            result.map_err(file_error)?;
            Ok(bytes)
        })
    }

    pub(super) fn write(&mut self, handle: i64, bytes: &[u8], count: Option<i64>) -> usize {
        self.result(0, |session| {
            let entry = session.handles.get_mut(&handle).ok_or(FileError::Handle)?;
            if !entry.writable {
                return Err(FileError::Access);
            }
            let count = match count {
                Some(count) if count >= 0 => usize::try_from(count)
                    .unwrap_or(usize::MAX)
                    .min(bytes.len()),
                Some(_) => return Err(FileError::TransferLimit),
                None => bytes.len(),
            };
            if count > MAX_WRITE_BYTES || count > session.bytes_left {
                return Err(FileError::TransferLimit);
            }
            let position = entry.file.stream_position().map_err(file_error)?;
            if position.saturating_add(count as u64) > MAX_FILE_BYTES {
                return Err(FileError::TransferLimit);
            }
            let written = loop {
                match entry.file.write(&bytes[..count]) {
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    result => break result.map_err(file_error)?,
                }
            };
            session.bytes_left -= written;
            Ok(written)
        })
    }

    pub(super) fn seek(&mut self, handle: i64, offset: i64, origin: i64) -> i64 {
        self.result(-1, |session| {
            let file = &mut session
                .handles
                .get_mut(&handle)
                .ok_or(FileError::Handle)?
                .file;
            let base = match origin {
                0 => 0,
                1 => file.stream_position().map_err(file_error)?,
                2 => file.metadata().map_err(file_error)?.len(),
                _ => return Err(FileError::Seek),
            };
            let position = base
                .checked_add_signed(offset)
                .filter(|position| *position <= MAX_FILE_BYTES)
                .ok_or(FileError::Seek)?;
            file.seek(SeekFrom::Start(position)).map_err(file_error)?;
            Ok(position as i64)
        })
    }

    pub(super) fn close(&mut self, handle: i64) -> bool {
        self.result(false, |session| {
            let entry = session.handles.get_mut(&handle).ok_or(FileError::Handle)?;
            if entry.writable {
                entry.file.flush().map_err(file_error)?;
            }
            session.handles.remove(&handle);
            Ok(true)
        })
    }

    pub(super) fn error(&self) -> i64 {
        self.last_error
    }

    fn result<T>(
        &mut self,
        failure: T,
        operation: impl FnOnce(&mut Self) -> Result<T, FileError>,
    ) -> T {
        match operation(self) {
            Ok(value) => {
                self.last_error = 0;
                value
            }
            Err(error) => {
                self.last_error = error as i64;
                failure
            }
        }
    }

    fn acquire(
        &mut self,
        name: &str,
        readable: bool,
        writable: bool,
        create: bool,
    ) -> Result<i64, FileError> {
        if self.handles.len() == MAX_HANDLES || self.next_handle == i64::MAX {
            return Err(FileError::TooManyHandles);
        }

        let (path, exists) = self.resolve(name, create)?;
        let file = OpenOptions::new()
            .read(readable)
            .write(writable)
            .create_new(!exists)
            .open(&path)
            .map_err(file_error)?;
        let metadata = file.metadata().map_err(file_error)?;
        if !metadata.is_file()
            || !path
                .canonicalize()
                .map_err(file_error)?
                .starts_with(&self.root)
            || fs::symlink_metadata(&path)
                .map_err(file_error)?
                .is_symlink()
        {
            return Err(FileError::Access);
        }
        if create && exists {
            file.set_len(0).map_err(file_error)?;
        } else if metadata.len() > MAX_FILE_BYTES {
            return Err(FileError::TransferLimit);
        }

        let id = self.next_handle;
        self.next_handle += 1;
        self.handles.insert(
            id,
            Handle {
                file,
                readable,
                writable,
            },
        );
        Ok(id)
    }

    pub(super) fn data_path(
        &self,
        name: &str,
        extension: &str,
        create: bool,
    ) -> Result<PathBuf, String> {
        let file = match Path::new(name).extension() {
            None => format!("{name}.{extension}"),
            Some(ext)
                if ext
                    .to_str()
                    .is_some_and(|value| value.eq_ignore_ascii_case(extension)) =>
            {
                name.to_owned()
            }
            _ => return Err(format!("expected a .{extension} file")),
        };
        self.resolve(&file, create)
            .map(|(path, _)| path)
            .map_err(|_| "invalid or missing data file".into())
    }

    fn resolve(&self, name: &str, create: bool) -> Result<(PathBuf, bool), FileError> {
        if name.is_empty()
            || name.len() > MAX_PATH_BYTES
            || name.starts_with(['/', '\\'])
            || name.contains([':', '\0', '!'])
        {
            return Err(FileError::Access);
        }
        let mut components = name.split(['/', '\\']);
        let leaf = components.next_back().ok_or(FileError::Access)?;
        let parents = components.filter(|name| !name.is_empty() && *name != ".");
        if !valid_component(leaf) || parents.clone().any(|name| !valid_component(name)) {
            return Err(FileError::Access);
        }
        let mut path = self.root.clone();
        for name in parents {
            path.push(name);
            if !fs::symlink_metadata(&path).map_err(file_error)?.is_dir() {
                return Err(FileError::Access);
            }
        }
        path = path.canonicalize().map_err(file_error)?;
        if !path.starts_with(&self.root) {
            return Err(FileError::Access);
        }
        path.push(leaf);
        match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.is_file() => Ok((path, true)),
            Err(error) if error.kind() == io::ErrorKind::NotFound && create => Ok((path, false)),
            Ok(_) => Err(FileError::Access),
            Err(error) => Err(file_error(error)),
        }
    }
}

fn valid_component(name: &str) -> bool {
    if name.is_empty() || name.ends_with(['.', ' ']) {
        return false;
    }
    let stem = name
        .split('.')
        .next()
        .unwrap_or(name)
        .trim_end()
        .to_ascii_uppercase();
    !matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) && !["COM", "LPT"].iter().any(|prefix| {
        stem.strip_prefix(prefix).is_some_and(|suffix| {
            matches!(
                suffix,
                "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Sandbox(PathBuf);

    impl Sandbox {
        fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let path = loop {
                let number = NEXT.fetch_add(1, Ordering::Relaxed);
                let path = std::env::temp_dir()
                    .join(format!("heritage-file-io-{}-{number}", std::process::id()));
                match fs::create_dir(&path) {
                    Ok(()) => break path,
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                    Err(error) => panic!("could not create test directory: {error}"),
                }
            };
            Self(path)
        }
    }

    impl Drop for Sandbox {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn creates_reads_writes_seeks_and_closes_exact_bytes() {
        let sandbox = Sandbox::new();
        fs::create_dir(sandbox.0.join("nested")).unwrap();
        let mut session = FileIo::new(&sandbox.0).unwrap();
        let handle = session.create("nested\\test.txt", 0);
        assert!(handle >= 0);
        assert_eq!(session.write(handle, b"x\x00\xe9\r\n", Some(999)), 5);
        assert_eq!(session.write(handle, b"abc", Some(1)), 1);
        assert_eq!(session.seek(handle, 0, 2), 6);
        assert_eq!(session.seek(handle, -3, 1), 3);
        assert_eq!(session.read(handle, 12), b"\r\na");
        assert!(session.read(handle, 12).is_empty());
        assert_eq!(session.error(), 0);
        assert_eq!(session.seek(handle, -1, 0), -1);
        assert_eq!(session.error(), 25);
        assert!(session.close(handle));
        assert_eq!(session.error(), 0);
        assert!(!session.close(handle));
        assert_eq!(session.error(), 6);
        assert_eq!(
            fs::read(sandbox.0.join("nested/test.txt")).unwrap(),
            b"x\x00\xe9\r\na"
        );
    }

    #[test]
    fn opening_modes_preserve_existing_contents_and_report_failures() {
        let sandbox = Sandbox::new();
        let path = sandbox.0.join("test.txt");
        fs::write(&path, b"preserve").unwrap();
        let mut session = FileIo::new(&sandbox.0).unwrap();

        assert_eq!(session.open("missing.txt", 0), -1);
        assert_eq!(session.error(), 2);
        assert_eq!(session.create("test.txt", 1), -1);
        assert_eq!(session.error(), 5);

        let reader = session.open("test.txt", 10);
        assert_eq!(session.write(reader, b"denied", None), 0);
        assert_eq!(session.error(), 5);
        assert!(session.read(reader, 65536).is_empty());
        assert_eq!(session.error(), 8);
        assert_eq!(session.read(reader, 8), b"preserve");
        assert!(session.close(reader));

        let writer = session.open("test.txt", 11);
        assert!(session.read(writer, 1).is_empty());
        assert_eq!(session.error(), 5);
        assert_eq!(session.write(writer, b"P", None), 1);
        assert!(session.close(writer));
        assert_eq!(fs::read(&path).unwrap(), b"Preserve");

        let replacement = session.create("test.txt", 0);
        assert!(replacement >= 0);
        assert!(session.close(replacement));
        assert!(fs::read(&path).unwrap().is_empty());
    }

    #[test]
    fn confines_paths_and_bounds_handles_before_creating_any_file() {
        let sandbox = Sandbox::new();
        let mut session = FileIo::new(&sandbox.0).unwrap();
        for name in [
            "../blocked",
            "/blocked",
            "C:\\blocked",
            "NUL.txt",
            "nested/.. /blocked",
        ] {
            assert_eq!(session.create(name, 0), -1, "{name}");
            assert_eq!(session.error(), 5);
        }

        fs::write(sandbox.0.join("existing"), b"").unwrap();
        for _ in 0..MAX_HANDLES {
            assert!(session.open("existing", 0) >= 0);
        }
        assert_eq!(session.create("new", 0), -1);
        assert_eq!(session.error(), 4);
        assert!(!sandbox.0.join("new").exists());
    }

    #[cfg(unix)]
    #[test]
    fn refusing_links_leaves_outside_files_untouched() {
        let sandbox = Sandbox::new();
        let outside = Sandbox::new();
        let outside_file = outside.0.join("file");
        fs::write(&outside_file, b"original").unwrap();
        std::os::unix::fs::symlink(&outside_file, sandbox.0.join("link")).unwrap();
        std::os::unix::fs::symlink(&outside.0, sandbox.0.join("directory")).unwrap();
        let mut session = FileIo::new(&sandbox.0).unwrap();
        assert_eq!(session.open("link", 0), -1);
        assert_eq!(session.create("link", 0), -1);
        assert_eq!(session.create("directory/file", 0), -1);
        assert_eq!(session.create("directory/new", 0), -1);
        assert_eq!(fs::read(outside_file).unwrap(), b"original");
        assert!(!outside.0.join("new").exists());
    }
}
