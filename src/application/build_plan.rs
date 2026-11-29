//! Inventory explicit project members before starting a build.
//!
//! Visual FoxPro 9.0 SP2 requires exactly one included program or form as Main.
//! The planner uses the shared workspace path resolver and classifies members in
//! PJX record order. Synthetic tests cover this profile. Dependency discovery,
//! compilation, freshness checks, and artifact generation are separate steps.
//!
//! [Main Files in Applications]: https://www.vfphelp.com/vfp9/_5wn12p3pa.htm
//! [How to: Set the Starting Point]: https://www.vfphelp.com/vfp9/_5wn12p3p0.htm

use std::path::{Path, PathBuf};

use heritage_foxpro::project;

use super::paths::{has_extension, project_relative, resolve};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MemberState {
    Included,
    Excluded,
    Missing,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct BuildMember<'a> {
    pub(crate) index: usize,
    pub(crate) entry: &'a project::Entry,
    pub(crate) state: MemberState,
    /// Resolved case-preserving path relative to the workspace root.
    pub(crate) relative_path: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BuildIssue {
    MissingMember(usize),
    NoMain,
    MultipleMain,
    InvalidMain(usize),
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct BuildPlan<'a> {
    pub(crate) members: Vec<BuildMember<'a>>,
    /// An available, included, unique Main member's zero-based project index.
    pub(crate) main: Option<usize>,
    pub(crate) issues: Vec<BuildIssue>,
}

pub(crate) fn plan<'a>(
    project: &'a project::Project,
    root: &Path,
    directory: &Path,
) -> BuildPlan<'a> {
    let root = root.canonicalize().ok();
    let mut issues = Vec::new();
    let mut main_count = 0;
    let mut main = None;
    let members = project
        .entries
        .iter()
        .enumerate()
        .map(|(index, entry)| {
            let relative_path = root.as_deref().and_then(|root| {
                let name = project_relative(&entry.name, &project.home_dir)?;
                let path = resolve(root, directory, &name)?;
                if !path.is_file() {
                    return None;
                }
                Some(path.strip_prefix(root).ok()?.to_owned())
            });
            let state = if entry.excluded {
                MemberState::Excluded
            } else if relative_path.is_some() {
                MemberState::Included
            } else {
                issues.push(BuildIssue::MissingMember(index));
                MemberState::Missing
            };
            if entry.main {
                main_count += 1;
                let extension = match entry.kind {
                    b'P' => Some("prg"),
                    b'K' => Some("scx"),
                    _ => None,
                };
                let valid_type = extension
                    .zip(relative_path.as_deref())
                    .is_some_and(|(ext, path)| has_extension(path, ext));
                if state == MemberState::Included && valid_type {
                    main = Some(index);
                } else {
                    issues.push(BuildIssue::InvalidMain(index));
                }
            }
            BuildMember {
                index,
                entry,
                state,
                relative_path,
            }
        })
        .collect();
    match main_count {
        0 => issues.push(BuildIssue::NoMain),
        1 => {}
        _ => {
            main = None;
            issues.push(BuildIssue::MultipleMain);
        }
    }
    BuildPlan {
        members,
        main,
        issues,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct TempProject(PathBuf);

    impl TempProject {
        fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let root = std::env::temp_dir().join(format!(
                "heritage-build-plan-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed),
            ));
            fs::create_dir(&root).unwrap();
            Self(root)
        }
    }

    impl Drop for TempProject {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn entry(name: &str, kind: u8, main: bool, excluded: bool) -> project::Entry {
        project::Entry {
            name: name.to_owned(),
            kind,
            main,
            excluded,
        }
    }

    fn fixture(entries: Vec<project::Entry>) -> project::Project {
        project::Project {
            original_path: "D:\\Development\\Sample.pjx".to_owned(),
            home_dir: "D:\\Development".to_owned(),
            entries,
        }
    }

    #[test]
    fn preserves_project_order_and_resolves_stored_paths() {
        let root = TempProject::new();
        let folder = root.0.join("Project");
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("Main.PRG"), b"RETURN\r\n").unwrap();
        fs::write(root.0.join("Sibling.DBF"), b"synthetic path fixture").unwrap();
        let project = fixture(vec![
            entry("optional.dbf", b'D', false, true),
            entry("D:\\development\\main.prg", b'P', true, false),
            entry("..\\sibling.dbf", b'D', false, false),
            entry("Z:\\outside.dbf", b'D', false, false),
            entry("missing.dbf", b'D', false, false),
        ]);

        let result = plan(&project, &root.0, &folder);
        assert_eq!(
            result
                .members
                .iter()
                .map(|item| item.state)
                .collect::<Vec<_>>(),
            [
                MemberState::Excluded,
                MemberState::Included,
                MemberState::Included,
                MemberState::Missing,
                MemberState::Missing,
            ],
        );
        for (index, item) in result.members.iter().enumerate() {
            assert_eq!(item.index, index);
            assert_eq!(item.entry, &project.entries[index]);
        }
        assert_eq!(result.members[0].relative_path, None);
        assert_eq!(
            result.members[1].relative_path,
            Some(Path::new("Project").join("Main.PRG")),
        );
        assert_eq!(
            result.members[2].relative_path,
            Some(PathBuf::from("Sibling.DBF"))
        );
        assert_eq!(result.main, Some(1));
        assert_eq!(
            result.issues,
            [BuildIssue::MissingMember(3), BuildIssue::MissingMember(4)]
        );
    }

    #[test]
    fn diagnoses_missing_duplicate_excluded_and_invalid_main() {
        let root = TempProject::new();
        fs::write(root.0.join("main.prg"), b"RETURN\r\n").unwrap();
        fs::write(root.0.join("form.scx"), b"synthetic path fixture").unwrap();
        for (entries, expected) in [
            (vec![], vec![BuildIssue::NoMain]),
            (
                vec![entry("absent.prg", b'P', true, false)],
                vec![BuildIssue::MissingMember(0), BuildIssue::InvalidMain(0)],
            ),
            (
                vec![entry("main.prg", b'P', true, true)],
                vec![BuildIssue::InvalidMain(0)],
            ),
            (
                vec![entry("main.prg", b'Q', true, false)],
                vec![BuildIssue::InvalidMain(0)],
            ),
            (
                vec![
                    entry("main.prg", b'P', true, false),
                    entry("form.scx", b'K', true, false),
                ],
                vec![BuildIssue::MultipleMain],
            ),
        ] {
            let project = fixture(entries);
            let result = plan(&project, &root.0, &root.0);
            assert_eq!(result.main, None);
            assert_eq!(result.issues, expected);
        }
    }
}
