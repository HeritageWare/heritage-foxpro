//! Bounded disk snapshots and staged publication for PRG table writes.

use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::{
    MAX_TABLE_INPUT_BYTES,
    index::{self, Index},
};
use crate::dbf::Table;
use crate::publication::{StagedFile, lock_for_write};

#[derive(Clone, Debug)]
pub(in crate::runtime) struct DiskTable {
    pub(in crate::runtime) path: PathBuf,
    pub(in crate::runtime) bytes: Arc<[u8]>,
    pub(in crate::runtime) memo: Option<Arc<[u8]>>,
    pub(in crate::runtime) memo_path: PathBuf,
    pub(in crate::runtime) writable: bool,
}

impl DiskTable {
    pub(in crate::runtime) fn open(
        path: PathBuf,
        bytes: Vec<u8>,
        writable: bool,
    ) -> Result<Self, String> {
        let table = Table::parse(&bytes).map_err(|err| err.to_string())?;
        let default_memo = path.with_extension("fpt");
        let memo_path = if table.table_flags & 2 != 0 {
            sibling(&default_memo)?.unwrap_or(default_memo)
        } else {
            default_memo
        };
        let memo = if table.table_flags & 2 != 0 {
            Some(read(&memo_path)?.into())
        } else {
            None
        };
        Ok(Self {
            path,
            memo_path,
            bytes: bytes.into(),
            memo,
            writable,
        })
    }

    pub(in crate::runtime) fn create(
        path: PathBuf,
        bytes: Vec<u8>,
        memo: Option<Vec<u8>>,
    ) -> Result<Self, String> {
        let directory = existing_directory(&path)?;
        let _lock = lock_for_write(directory, ".heritage-foxpro-data.lock")
            .map_err(|error| error.to_string())?;
        let memo_path = path.with_extension("fpt");
        if sibling(&path)?.is_some() || memo.is_some() && sibling(&memo_path)?.is_some() {
            return Err("a file with this table or memo name already exists".into());
        }
        let table_stage = stage(&path, &bytes, false)?;
        let memo_stage = memo
            .as_ref()
            .map(|bytes| stage(&memo_path, bytes, false))
            .transpose()?;
        if let Some(memo_stage) = &memo_stage {
            fs::hard_link(&memo_stage.0, &memo_path).map_err(|error| error.to_string())?;
        }
        if let Err(error) = fs::hard_link(&table_stage.0, &path) {
            if memo_stage.is_some() {
                fs::remove_file(&memo_path).map_err(|error| error.to_string())?;
            }
            return Err(error.to_string());
        }
        Ok(Self {
            path,
            memo_path,
            bytes: bytes.into(),
            memo: memo.map(Arc::from),
            writable: true,
        })
    }

    pub(super) fn publish(
        &self,
        bytes: Vec<u8>,
        memo: Option<Arc<[u8]>>,
        indexes: &[Index],
    ) -> Result<Self, String> {
        let directory = existing_directory(&self.path)?;
        let _lock = lock_for_write(directory, ".heritage-foxpro-data.lock")
            .map_err(|error| error.to_string())?;
        if read(&self.path)? != self.bytes.as_ref() {
            return Err("table changed on disk; reopen it".into());
        }
        // An interrupted write can leave unreferenced memo blocks at the end
        // of the FPT. The published DBF continues to reference the old blocks.
        let current = self
            .memo
            .as_ref()
            .map(|_| read(&self.memo_path))
            .transpose()?;
        let previous = self.memo.as_deref();
        let same_memos = current.as_deref() == previous;
        let append_only_retry = matches!((current.as_deref(), previous), (Some(current), Some(previous))
            if current.len() >= previous.len() && current.get(4..previous.len()) == previous.get(4..));
        if !same_memos && !append_only_retry {
            return Err("memo file changed on disk; reopen the table".into());
        }
        let mut groups = std::collections::BTreeMap::new();
        for index in indexes {
            groups
                .entry(&index.path)
                .or_insert_with(Vec::new)
                .push(index);
        }
        let mut staged_indexes = Vec::new();
        for (path, indexes) in groups {
            existing_directory(path)?;
            let target = sibling(path)?.unwrap_or_else(|| path.to_owned());
            let previous = match target.symlink_metadata() {
                Ok(_) => Some(read(&target)?),
                Err(error) if error.kind() == io::ErrorKind::NotFound => None,
                Err(error) => return Err(error.to_string()),
            };
            let previous = previous
                .as_ref()
                .map(|bytes| stage(&target, bytes, true))
                .transpose()?;
            let replacement = stage(&target, &index::encode(&indexes)?, previous.is_some())?;
            staged_indexes.push((target, replacement, previous));
        }
        let table_stage = stage(&self.path, &bytes, true)?;
        if memo.as_deref() != previous {
            let memo = memo.as_deref().ok_or("missing memo content")?;
            let staged = stage(&self.memo_path, memo, true)?;
            fs::rename(&staged.0, &self.memo_path).map_err(|error| error.to_string())?;
            #[cfg(unix)]
            File::open(directory)
                .and_then(|dir| dir.sync_all())
                .map_err(|error| error.to_string())?;
        }
        let mut published = 0;
        let result = (|| {
            for (target, staged, previous) in &staged_indexes {
                if previous.is_some() {
                    fs::rename(&staged.0, target)?;
                } else {
                    fs::hard_link(&staged.0, target)?;
                }
                published += 1;
            }
            fs::rename(&table_stage.0, &self.path)
        })();
        if let Err(error) = result {
            for (target, _, previous) in staged_indexes.into_iter().take(published).rev() {
                let restore = match previous {
                    Some(previous) => fs::rename(&previous.0, &target),
                    None => fs::remove_file(&target),
                };
                restore.map_err(|restore| format!("{error}; index restore failed: {restore}"))?;
            }
            return Err(error.to_string());
        }
        Ok(Self {
            bytes: bytes.into(),
            memo,
            ..self.clone()
        })
    }
}

pub(in crate::runtime) fn read(path: &Path) -> Result<Vec<u8>, String> {
    if !path
        .symlink_metadata()
        .map_err(|error| error.to_string())?
        .is_file()
    {
        return Err("expected a regular data file".into());
    }
    let mut bytes = Vec::new();
    File::open(path)
        .and_then(|file| {
            file.take((MAX_TABLE_INPUT_BYTES + 1) as u64)
                .read_to_end(&mut bytes)
        })
        .map_err(|error| error.to_string())?;
    if bytes.len() > MAX_TABLE_INPUT_BYTES {
        return Err("data file size limit exceeded".into());
    }
    Ok(bytes)
}

pub(in crate::runtime) fn sibling(path: &Path) -> Result<Option<PathBuf>, String> {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or("invalid file name")?;
    let mut match_path = None;
    for entry in fs::read_dir(path.parent().ok_or("missing data directory")?)
        .map_err(|err| err.to_string())?
    {
        let entry = entry.map_err(|err| err.to_string())?;
        if entry
            .file_name()
            .to_string_lossy()
            .eq_ignore_ascii_case(name)
        {
            if match_path.is_some() || !entry.file_type().map_err(|err| err.to_string())?.is_file()
            {
                return Err("ambiguous path or expected a regular data file".into());
            }
            match_path = Some(entry.path());
        }
    }
    Ok(match_path)
}

fn existing_directory(path: &Path) -> Result<&Path, String> {
    let directory = path.parent().ok_or("missing data directory")?;
    if directory
        .canonicalize()
        .map_err(|error| error.to_string())?
        != directory
    {
        return Err("data directory changed; reopen it".into());
    }
    Ok(directory)
}

fn stage(path: &Path, bytes: &[u8], existing: bool) -> Result<StagedFile, String> {
    let permissions = existing
        .then(|| fs::metadata(path).map(|meta| meta.permissions()))
        .transpose()
        .map_err(|error| error.to_string())?;
    StagedFile::write(
        path.parent().ok_or("missing data directory")?,
        bytes,
        permissions,
    )
    .map_err(|error: io::Error| error.to_string())
}
