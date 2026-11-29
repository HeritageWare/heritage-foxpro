//! Bounded file access and project path resolution.

use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

pub(crate) const MAX_DBF_BYTES: usize = 128 * 1024 * 1024;

/// Resolve project assets before opening them. CLI callers already supply explicit paths.
pub(crate) fn scoped_path(path: &Path, root: Option<&Path>) -> io::Result<PathBuf> {
    let Some(root) = root else {
        return Ok(path.to_owned());
    };
    let path = path.canonicalize()?;
    if path.starts_with(root) {
        Ok(path)
    } else {
        Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "asset is outside the selected folder",
        ))
    }
}

pub(crate) fn read_input(path: &Path, limit: usize) -> io::Result<Vec<u8>> {
    let load = || {
        let metadata = path.metadata()?;
        if !metadata.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "expected a regular file",
            ));
        }
        if metadata.len() > limit as u64 {
            return Err(input_limit_error(limit));
        }
        let mut data = Vec::new();
        File::open(path)?
            .take((limit + 1) as u64)
            .read_to_end(&mut data)?;
        if data.len() > limit {
            return Err(input_limit_error(limit));
        }
        Ok(data)
    };
    load().map_err(|error| io::Error::new(error.kind(), format!("{}: {error}", path.display())))
}

fn input_limit_error(limit: usize) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("input exceeds the {limit}-byte limit"),
    )
}

pub(crate) fn project_relative(name: &str, home: &str) -> Option<String> {
    let name = name.replace('\\', "/");
    if !name.starts_with('/') && !name.contains(':') {
        return Some(name);
    }
    let home = home.replace('\\', "/");
    let home = home.trim_end_matches('/');
    if home.is_empty() || !name.get(..home.len())?.eq_ignore_ascii_case(home) {
        return None;
    }
    Some(name.get(home.len()..)?.strip_prefix('/')?.to_owned())
}

pub(crate) fn resolve(root: &Path, directory: &Path, stored: &str) -> Option<PathBuf> {
    if stored.is_empty() || stored.starts_with(['\\', '/']) || stored.contains([':', '\0']) {
        return None;
    }
    let mut current = scoped_path(directory, Some(root)).ok()?;
    for part in stored.split(['\\', '/']) {
        match part {
            "" | "." => {}
            ".." => {
                if current == root || !current.pop() {
                    return None;
                }
            }
            name => {
                let mut matches =
                    fs::read_dir(&current)
                        .ok()?
                        .filter_map(Result::ok)
                        .filter(|entry| {
                            entry
                                .file_name()
                                .to_str()
                                .is_some_and(|file| file.eq_ignore_ascii_case(name))
                        });
                let entry = matches.next()?;
                if matches.next().is_some() || entry.file_type().ok()?.is_symlink() {
                    return None;
                }
                current = scoped_path(&entry.path(), Some(root)).ok()?;
            }
        }
    }
    Some(current)
}

pub(crate) fn sidecar(root: &Path, primary: &Path, extension: &str) -> Option<PathBuf> {
    let sibling = primary.with_extension(extension);
    resolve(root, primary.parent()?, sibling.file_name()?.to_str()?).filter(|path| path.is_file())
}

pub(crate) fn has_extension(path: &Path, expected: &str) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case(expected))
}

/// Resolve a new leaf in an existing workspace directory.
pub(crate) fn new_path(root: &Path, directory: &Path, operand: &str) -> Option<PathBuf> {
    if operand.len() > 1024 || operand.contains([':', '\0']) {
        return None;
    }
    let relative = operand.replace('\\', "/");
    if relative
        .split('/')
        .any(|part| part.is_empty() || matches!(part, "." | ".."))
    {
        return None;
    }
    let relative = Path::new(&relative);
    let leaf = relative.file_name()?.to_str()?;
    if leaf.ends_with(['.', ' '])
        || leaf
            .chars()
            .any(|ch| ch.is_control() || "<>\"|?*".contains(ch))
    {
        return None;
    }
    let parent = relative.parent()?;
    let parent = if parent.as_os_str().is_empty() {
        scoped_path(directory, Some(root)).ok()?
    } else {
        resolve(root, directory, parent.to_str()?)?
    };
    parent.is_dir().then(|| parent.join(leaf))
}
