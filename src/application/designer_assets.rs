//! Scoped structure and menu designer edits using staged VFP files.

use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};

use heritage_foxpro::data_session::DataSession;
use heritage_foxpro::{dbf, menus, text::encode_windows_1252};

use super::paths::{MAX_DBF_BYTES, read_input, scoped_path};
use super::publication::{StagedFile, lock_for_write};

const MAX_MENU_FILE: usize = 32 * 1024 * 1024;

pub(crate) fn structure(path: &Path) -> Result<Vec<dbf::ColumnSpec>, Box<dyn Error>> {
    let bytes = read_input(path, MAX_DBF_BYTES)?;
    Ok(dbf::Table::parse(&bytes)?
        .fields
        .iter()
        .map(dbf::ColumnSpec::from)
        .collect())
}

pub(crate) fn save_structure(
    path: &Path,
    relative: &str,
    columns: &[dbf::ColumnSpec],
    data: &DataSession,
) -> Result<Vec<dbf::ColumnSpec>, Box<dyn Error>> {
    if columns
        .iter()
        .any(|column| !matches!(column.kind, b'C' | b'N' | b'L' | b'D' | b'M' | b'I' | b'Y'))
    {
        return Err("Expected field type C, N, L, D, M, I or Y.".into());
    }
    data.rewrite_structure(path, relative, columns)?;
    structure(path)
}

pub(crate) fn open_menu(root: &Path, path: &Path) -> Result<Vec<menus::Item>, Box<dyn Error>> {
    let bytes = read_input(path, MAX_MENU_FILE)?;
    if bytes.is_empty() {
        return Ok(menus::starter_items());
    }
    let memo = existing_sibling(root, path, "mnt")?
        .map(|file| read_input(&file, MAX_MENU_FILE))
        .transpose()?
        .unwrap_or_default();
    let items = menus::parse(&bytes, &memo)?;
    Ok(if items.is_empty() {
        menus::starter_items()
    } else {
        items
    })
}

pub(crate) fn save_menu(
    root: &Path,
    path: &Path,
    items: &[menus::Item],
) -> Result<(PathBuf, String), Box<dyn Error>> {
    let text = menus::generate(items)?;
    let mpr_bytes = encode_windows_1252(&text).ok_or("Menu source requires Windows-1252.")?;
    let directory = path.parent().ok_or("Missing menu directory.")?;
    let _lock = lock_for_write(directory, ".heritage-foxpro-designer.lock")?;
    if scoped_path(path, Some(root))? != path || !path.symlink_metadata()?.is_file() {
        return Err("Menu file moved before saving.".into());
    }
    let prior_table = read_input(path, MAX_MENU_FILE)?;
    let memo = existing_sibling(root, path, "mnt")?;
    let prior_memo = memo
        .as_ref()
        .map(|file| read_input(file, MAX_MENU_FILE))
        .transpose()?;
    let (table, updated_memo) = if prior_table.is_empty() {
        let (table, memo) = menus::starter()?;
        menus::update(&table, &memo, items)?
    } else {
        menus::update(
            &prior_table,
            prior_memo.as_deref().unwrap_or_default(),
            items,
        )?
    };
    if updated_memo.len() > MAX_MENU_FILE {
        return Err("Menu memo size limit exceeded.".into());
    }
    let target = existing_sibling(root, path, "mpr")?.unwrap_or_else(|| path.with_extension("mpr"));
    let mpr_stage = stage(&target, &mpr_bytes)?;
    let table_stage = stage(path, &table)?;
    let table_backup = stage(path, &prior_table)?;
    let memo_path = memo.unwrap_or_else(|| path.with_extension("mnt"));
    let memo_changed = updated_memo != prior_memo.as_deref().unwrap_or_default();
    let memo_stage = memo_changed
        .then(|| stage(&memo_path, &updated_memo))
        .transpose()?;
    let memo_backup = if memo_changed {
        prior_memo
            .as_ref()
            .map(|bytes| stage(&memo_path, bytes))
            .transpose()?
    } else {
        None
    };

    if let Some(staged) = &memo_stage {
        install(staged, &memo_path, prior_memo.is_some())?;
    }
    let mut table_installed = false;
    let result = (|| {
        fs::rename(&table_stage.0, path)?;
        table_installed = true;
        install(&mpr_stage, &target, target.exists())
    })();
    if let Err(error) = result {
        if table_installed {
            fs::rename(&table_backup.0, path)?;
        }
        if memo_stage.is_some() {
            if let Some(backup) = memo_backup {
                fs::rename(&backup.0, &memo_path)?;
            } else {
                fs::remove_file(&memo_path)?;
            }
        }
        return Err(error.into());
    }
    Ok((target, text))
}

fn existing_sibling(
    root: &Path,
    path: &Path,
    extension: &str,
) -> Result<Option<PathBuf>, Box<dyn Error>> {
    let target = path.with_extension(extension);
    let name = target.file_name().ok_or("Missing designer file name.")?;
    let directory = target.parent().ok_or("Missing designer directory.")?;
    let mut found = None;
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        if entry
            .file_name()
            .to_string_lossy()
            .eq_ignore_ascii_case(&name.to_string_lossy())
        {
            if found.is_some() || !entry.file_type()?.is_file() {
                return Err("Expected a single regular designer file.".into());
            }
            found = Some(scoped_path(&entry.path(), Some(root))?);
        }
    }
    Ok(found)
}

fn stage(path: &Path, bytes: &[u8]) -> std::io::Result<StagedFile> {
    let parent = path
        .parent()
        .ok_or_else(|| std::io::Error::other("Missing designer directory."))?;
    let permissions = match path.symlink_metadata() {
        Ok(meta) if meta.is_file() => Some(meta.permissions()),
        Ok(_) => return Err(std::io::Error::other("Expected a regular designer file.")),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
        Err(err) => return Err(err),
    };
    StagedFile::write(parent, bytes, permissions)
}

fn install(staged: &StagedFile, target: &Path, exists: bool) -> std::io::Result<()> {
    if exists {
        fs::rename(&staged.0, target)
    } else {
        fs::hard_link(&staged.0, target)
    }
}
