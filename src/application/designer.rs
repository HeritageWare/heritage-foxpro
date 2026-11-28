//! Editor snapshots and publication of original SCX/SCT pairs.

use std::error::Error;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use heritage_foxpro::forms::{self, PropertyEdits};

use super::paths::{read_input, scoped_path, sidecar};

const MAX_FILE: usize = 32 * 1024 * 1024;
const SAVE_LOCK: &str = ".heritage-foxpro-designer.lock";

pub(crate) struct Designer {
    id: u64,
    path: PathBuf,
    memo: PathBuf,
    scx: Vec<u8>,
    sct: Vec<u8>,
    rows: Vec<usize>,
}

impl Designer {
    pub(crate) fn open(root: &Path, path: PathBuf, id: u64) -> Result<Self, Box<dyn Error>> {
        let memo = sidecar(root, &path, "sct").ok_or("Missing form memo file (.sct).")?;
        let scx = read_input(&path, MAX_FILE)?;
        let sct = read_input(&memo, MAX_FILE)?;
        let rows = editable_objects(&scx, &sct)?
            .into_iter()
            .map(|(row, _)| row)
            .collect();
        Ok(Self {
            id,
            path,
            memo,
            scx,
            sct,
            rows,
        })
    }

    pub(crate) fn id(&self) -> u64 {
        self.id
    }

    pub(crate) fn objects(&self) -> Result<Vec<(usize, forms::Object)>, Box<dyn Error>> {
        editable_objects(&self.scx, &self.sct)
    }

    pub(crate) fn contains_row(&self, row: usize) -> bool {
        self.rows.contains(&row)
    }

    pub(crate) fn save(
        &mut self,
        root: &Path,
        changes: &PropertyEdits,
    ) -> Result<(), Box<dyn Error>> {
        let (scx, sct) = forms::update_properties(&self.scx, &self.sct, changes)?;
        if scoped_path(&self.path, Some(root))? != self.path
            || scoped_path(&self.memo, Some(root))? != self.memo
        {
            return Err("A form file was moved. Reopen the form.".into());
        }

        let directory = self.path.parent().ok_or("Missing form folder.")?;
        let _lock = lock_for_save(directory)
            .map_err(|error| format!("Could not lock the form before saving: {error}"))?;
        if read_input(&self.path, MAX_FILE)? != self.scx
            || read_input(&self.memo, MAX_FILE)? != self.sct
        {
            return Err("The form changed on disk. Close the designer and reopen the form.".into());
        }
        if scx != self.scx {
            let staged_table = StagedFile::write(&self.path, &scx)?;
            let staged_memo = StagedFile::write(&self.memo, &sct)?;
            // Existing SCX pointers remain valid if this sequence stops after the SCT rename.
            fs::rename(&staged_memo.0, &self.memo)?;
            // Keep the opened snapshot valid even if SCX publication fails and is retried.
            self.sct = sct;
            #[cfg(unix)]
            fs::File::open(directory)?.sync_all()?;
            fs::rename(&staged_table.0, &self.path)?;
            self.scx = scx;
            #[cfg(unix)]
            fs::File::open(directory)?.sync_all()?;
        }
        Ok(())
    }
}

fn lock_for_save(directory: &Path) -> io::Result<fs::File> {
    // The lock stays at a stable path while the SCX and SCT files are replaced.
    let path = directory.join(SAVE_LOCK);
    match path.symlink_metadata() {
        Ok(metadata) if !metadata.is_file() => {
            return Err(io::Error::other("Expected a regular designer lock file."));
        }
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?;
    lock.try_lock()?;
    Ok(lock)
}

fn editable_objects(scx: &[u8], sct: &[u8]) -> Result<Vec<(usize, forms::Object)>, Box<dyn Error>> {
    let mut objects = forms::indexed_objects(scx, sct, false)?;
    let is_form = |object: &forms::Object| {
        object.parent.is_empty() && object.base_class.eq_ignore_ascii_case("form")
    };
    let index = objects
        .iter()
        .position(|(_, object)| is_form(object))
        .ok_or("Expected a top-level Form record.")?;
    let form = objects.remove(index);
    if objects.iter().any(|(_, object)| is_form(object)) {
        return Err("The designer supports one top-level Form.".into());
    }
    objects.retain(|(_, object)| {
        object.parent.eq_ignore_ascii_case(&form.1.name)
            && super::forms::visual_class(&object.base_class)
    });
    if objects.len() > 512 {
        return Err("Form exceeds the designer control limit.".into());
    }
    objects.insert(0, form);
    Ok(objects)
}

struct StagedFile(PathBuf);

impl StagedFile {
    fn write(destination: &Path, bytes: &[u8]) -> io::Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let parent = destination
            .parent()
            .ok_or_else(|| io::Error::other("Missing form folder."))?;
        let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = parent.join(format!(
            ".heritage-form-{}-{sequence}.tmp",
            std::process::id()
        ));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)?;
        let staged = Self(path);
        file.write_all(bytes)?;
        file.set_permissions(fs::metadata(destination)?.permissions())?;
        file.sync_all()?;
        Ok(staged)
    }
}

impl Drop for StagedFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}
