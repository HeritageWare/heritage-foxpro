//! Publication of PJX/PJT pairs in an explicitly opened workspace.

use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};

use heritage_foxpro::project;

use super::paths::{has_extension, read_input, resolve, scoped_path, sidecar};
use super::publication::{StagedFile, lock_for_write};

const MAX_FILE: usize = 32 * 1024 * 1024;
const PROJECT_LOCK: &str = ".heritage-foxpro-project.lock";

pub(crate) fn create(root: &Path, name: &str) -> Result<PathBuf, Box<dyn Error>> {
    let name = name.trim();
    let stem = name
        .rsplit_once('.')
        .filter(|(_, extension)| extension.eq_ignore_ascii_case("pjx"))
        .map_or(name, |(stem, _)| stem);
    let head = stem
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase();
    let reserved = ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"].contains(&head.as_str())
        || ["COM", "LPT"].iter().any(|prefix| {
            head.strip_prefix(prefix).is_some_and(|suffix| {
                matches!(
                    suffix,
                    "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                )
            })
        });
    if stem.is_empty()
        || stem.len() > 120
        || stem.starts_with('.')
        || stem.ends_with(['.', ' '])
        || stem
            .chars()
            .any(|ch| ch.is_control() || "<>:\"/\\|?*".contains(ch))
        || reserved
    {
        return Err("Enter a valid, portable project filename.".into());
    }
    let table_name = format!("{stem}.pjx");
    let memo_name = format!("{stem}.pjt");
    let table = root.join(&table_name);
    let memo = root.join(&memo_name);
    check_available(root, &table_name, &memo_name)?;

    // A relative home allows the pair to move between hosts.
    let (table_bytes, memo_bytes) = project::empty_project(&table_name, "")?;
    let _lock = lock_for_write(root, PROJECT_LOCK)?;
    check_available(root, &table_name, &memo_name)?;
    let staged_table = StagedFile::write(root, &table_bytes, None)?;
    let staged_memo = StagedFile::write(root, &memo_bytes, None)?;
    // Publication is no-clobber. Expose the PJX only after the memo is readable.
    fs::hard_link(&staged_memo.0, &memo)?;
    let publish_table = || {
        #[cfg(unix)]
        fs::File::open(root)?.sync_all()?;
        fs::hard_link(&staged_table.0, &table)
    };
    if let Err(error) = publish_table() {
        fs::remove_file(&memo)?;
        return Err(error.into());
    }
    Ok(table)
}

/// Publish a bounded project edit. Writers using this application share a
/// stable directory lock. An interrupted append may leave unused memo blocks.
/// The old PJX still reads with those blocks in place. Indexed edits must
/// supply the selected entry from the caller's snapshot.
pub(crate) fn edit(
    root: &Path,
    path: &Path,
    edit: project::Edit<'_>,
    expected: Option<&project::Entry>,
) -> Result<(), Box<dyn Error>> {
    let table = project_table(root, path)?;
    let directory = table.parent().ok_or("Missing project directory.")?;
    let _lock = lock_for_write(directory, PROJECT_LOCK)
        .map_err(|error| format!("Could not lock the project before editing: {error}"))?;

    if project_table(root, path)? != table {
        return Err("The project was moved. Reopen the project.".into());
    }
    let memo = sidecar(root, &table, "pjt").ok_or("Missing project memo file (.pjt).")?;
    let previous_table = read_input(&table, MAX_FILE)?;
    let previous_memo = read_input(&memo, MAX_FILE)?;
    let member = match edit {
        project::Edit::Remove(index)
        | project::Edit::SetMain(index)
        | project::Edit::SetExcluded { index, .. } => Some(index),
        project::Edit::Add { .. } | project::Edit::ClearMain => None,
    };
    if let Some(index) = member {
        let project = project::parse(&previous_table, &previous_memo)?;
        if expected.is_none() || project.entries.get(index) != expected {
            return Err("The selected project entry changed. Reopen the project.".into());
        }
    }
    let (updated_table, updated_memo) = project::edit(&previous_table, &previous_memo, edit)?;
    if let project::Edit::Add { name, .. } = edit
        && !resolve(root, directory, name).is_some_and(|file| file.is_file())
    {
        return Err("The project member must be a regular file in the workspace.".into());
    }
    if updated_table == previous_table && updated_memo == previous_memo {
        return Ok(());
    }

    let table_stage = StagedFile::write(
        directory,
        &updated_table,
        Some(fs::metadata(&table)?.permissions()),
    )?;
    let memo_stage = if updated_memo == previous_memo {
        None
    } else {
        Some(StagedFile::write(
            directory,
            &updated_memo,
            Some(fs::metadata(&memo)?.permissions()),
        )?)
    };
    if project_table(root, path)? != table
        || sidecar(root, &table, "pjt").as_ref() != Some(&memo)
        || read_input(&table, MAX_FILE)? != previous_table
        || read_input(&memo, MAX_FILE)? != previous_memo
    {
        return Err("The project changed on disk. Reopen the project.".into());
    }
    if let Some(staged) = memo_stage {
        fs::rename(&staged.0, &memo)?;
        #[cfg(unix)]
        fs::File::open(directory)?.sync_all()?;
    }
    fs::rename(&table_stage.0, &table)?;
    #[cfg(unix)]
    fs::File::open(directory)?.sync_all()?;
    Ok(())
}

fn project_table(root: &Path, path: &Path) -> Result<PathBuf, Box<dyn Error>> {
    if !has_extension(path, "pjx") || !path.symlink_metadata()?.is_file() {
        return Err("Expected a regular PJX project file.".into());
    }
    Ok(scoped_path(path, Some(root))?)
}

fn check_available(root: &Path, table: &str, memo: &str) -> Result<(), Box<dyn Error>> {
    let table = table.to_lowercase();
    let memo = memo.to_lowercase();
    for item in fs::read_dir(root)? {
        let name = item?.file_name().to_string_lossy().to_lowercase();
        if name == table || name == memo {
            return Err("A project or project memo with this name already exists.".into());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    struct Workspace(PathBuf);

    impl Workspace {
        fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let unique = NEXT.fetch_add(1, Ordering::Relaxed);
            let timestamp = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let root = std::env::temp_dir().canonicalize().unwrap().join(format!(
                "heritage-project-edit-{}-{timestamp}-{unique}",
                std::process::id()
            ));
            fs::create_dir(&root).unwrap();
            Self(root)
        }
    }

    impl Drop for Workspace {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn pair(path: &Path) -> (Vec<u8>, Vec<u8>) {
        (
            fs::read(path).unwrap(),
            fs::read(path.with_extension("pjt")).unwrap(),
        )
    }

    #[test]
    fn publishes_project_edits_without_removing_member_files() {
        let workspace = Workspace::new();
        let root = &workspace.0;
        let path = create(root, "test").unwrap();
        let add = |name| project::Edit::Add { name, kind: b'P' };
        let previous = pair(&path);
        assert!(edit(root, &path, add("entry.prg"), None).is_err());
        assert_eq!(pair(&path), previous);
        fs::write(root.join("entry.prg"), b"RETURN").unwrap();
        edit(root, &path, add("entry.prg"), None).unwrap();

        let (table, memo) = pair(&path);
        assert!(
            project::parse(&previous.0, &memo)
                .unwrap()
                .entries
                .is_empty()
        );
        let project = project::parse(&table, &memo).unwrap();
        let member = &project.entries[0];
        edit(root, &path, project::Edit::SetMain(0), Some(member)).unwrap();
        let updated = pair(&path);
        assert_eq!(updated.1, memo);
        assert!(edit(root, &path, project::Edit::Remove(0), Some(member)).is_err());
        assert_eq!(pair(&path), updated);
        let project = project::parse(&updated.0, &updated.1).unwrap();
        edit(
            root,
            &path,
            project::Edit::Remove(0),
            project.entries.first(),
        )
        .unwrap();
        let (table, memo) = pair(&path);
        assert!(project::parse(&table, &memo).unwrap().entries.is_empty());
        assert_eq!(fs::read(root.join("entry.prg")).unwrap(), b"RETURN");
    }

    #[test]
    fn locks_the_project_directory_and_rejects_outside_paths() {
        let workspace = Workspace::new();
        let outside = Workspace::new();
        let root = &workspace.0;
        let path = create(root, "test").unwrap();
        let before = pair(&path);
        let _lock = lock_for_write(root, PROJECT_LOCK).unwrap();
        assert!(
            edit(root, &path, project::Edit::ClearMain, None)
                .unwrap_err()
                .to_string()
                .contains("Could not lock the project")
        );
        assert_eq!(pair(&path), before);

        let outside_path = create(&outside.0, "other").unwrap();
        assert!(edit(root, &outside_path, project::Edit::ClearMain, None).is_err());
    }
}
