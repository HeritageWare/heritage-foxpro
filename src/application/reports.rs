//! Load scoped FRX/FRT pairs for the CLI and the IDE.

use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};

use heritage_foxpro::data_session::DataSession;
use heritage_foxpro::{prg, reports};

use super::paths::{has_extension, read_input, resolve, scoped_path, sidecar};
use super::program::CommandTables;

const MAX_REPORT_BYTES: usize = 32 * 1024 * 1024;

pub(crate) fn preview(
    root: &Path,
    path: &Path,
    data: DataSession,
) -> Result<prg::ReportPreview, Box<dyn Error>> {
    let path = scoped_path(path, Some(root))?;
    let report = load(root, &path)?;
    let directory = path.parent().ok_or("Missing report directory.")?;
    let mut session = prg::CommandSession::with_data_session(data);
    Ok(session.preview_report(&report, |source| resolve_table(root, directory, source))?)
}

fn load(root: &Path, path: &Path) -> Result<reports::Report, Box<dyn Error>> {
    if !has_extension(path, "frx") {
        return Err("Expected an .frx report.".into());
    }
    let table = read_input(path, MAX_REPORT_BYTES)?;
    let memo = sidecar(root, path, "frt")
        .map(|path| read_input(&path, MAX_REPORT_BYTES))
        .transpose()?;
    Ok(reports::parse(&table, memo.as_deref().unwrap_or_default())?)
}

fn resolve_table(root: &Path, directory: &Path, source: &str) -> Option<PathBuf> {
    reports::table_candidates(directory.strip_prefix(root).ok()?, source).find_map(|candidate| {
        resolve(root, root, candidate.to_str()?).filter(|path| path.is_file())
    })
}

pub(crate) fn cli(path: &Path, data_dir: &Path) -> Result<prg::ReportPreview, Box<dyn Error>> {
    let path = path.canonicalize()?;
    let directory = data_dir.canonicalize()?;
    if !directory.is_dir() {
        return Err("Expected a data directory.".into());
    }
    let report_directory = path.parent().ok_or("Missing report directory.")?;
    let root = if report_directory.starts_with(&directory) {
        &directory
    } else {
        report_directory
    };
    let report = load(root, &path)?;
    let mut session = prg::CommandSession::default();
    if !report.cursors.is_empty() {
        return Ok(session.preview_report(&report, |source| {
            resolve_table(root, report_directory, source)
                .or_else(|| resolve_table(&directory, &directory, source))
        })?);
    }
    let mut candidates = Vec::new();
    let mut matching = None;
    for entry in fs::read_dir(&directory)? {
        let entry = entry?;
        if entry.file_type()?.is_file() && has_extension(&entry.path(), "dbf") {
            let name = entry.file_name();
            if Path::new(&name)
                .file_stem()
                .zip(path.file_stem())
                .is_some_and(|(a, b)| {
                    a.to_string_lossy()
                        .eq_ignore_ascii_case(&b.to_string_lossy())
                })
                && matching.replace(name.clone()).is_some()
            {
                return Err("Ambiguous report table name.".into());
            }
            if candidates.len() < 2 {
                candidates.push(name);
            }
        }
    }
    if let Some(name) = matching.or_else(|| (candidates.len() == 1).then(|| candidates.remove(0))) {
        let name = name
            .to_str()
            .filter(|name| !name.contains(['"', '\n', '\r']))
            .ok_or("Unsupported report table name.")?;
        let mut host = CommandTables::new(&directory, &directory);
        session.execute_with_host(
            &format!("USE \"{name}\" NOUPDATE"),
            &mut host,
            &mut std::io::sink(),
        )?;
    }
    Ok(session.preview_report(&report, |_| None)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use heritage_foxpro::dbf::{self, Editor};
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
            let directory = std::env::temp_dir().canonicalize().unwrap().join(format!(
                "heritage-report-{}-{timestamp}-{unique}",
                std::process::id()
            ));
            fs::create_dir(&directory).unwrap();
            Self(directory)
        }
    }

    impl Drop for Workspace {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    // Independently authored FRX/FRT and DBF/FPT pairs for the VFP 9.0 SP2 profile.
    fn report(path: &Path, source: &str) {
        let (table, memo) = reports::starter().unwrap();
        let detail = reports::ReportObject {
            expression: "ALLTRIM(customers.company) + ': ' + ALLTRIM(customers.notes)".into(),
            label: false,
            line: false,
            row: 0,
            vertical: 0.0,
            horizontal: 0.0,
            height: 200.0,
            width: 0.0,
        };
        let header = reports::ReportObject {
            expression: "Report".into(),
            label: true,
            ..detail.clone()
        };
        let (table, mut memo) = reports::update(
            &table,
            &memo,
            &[
                (reports::BandKind::PageHeader, header),
                (reports::BandKind::Detail, detail),
            ],
        )
        .unwrap();
        let mut editor = Editor::new(table).unwrap();
        for kind in [b"25", b"26"] {
            let row = editor.append_blank().unwrap();
            editor.set(row, "PLATFORM", b"WINDOWS", false).unwrap();
            editor.set(row, "OBJTYPE", kind, true).unwrap();
            if kind == b"26" {
                let properties = format!("Alias = 'customers'\r\nCursorSource = '{source}'");
                let pointer = dbf::append_memo(&mut memo, properties.as_bytes()).unwrap();
                editor.set(row, "EXPR", &pointer, false).unwrap();
            }
        }
        fs::write(path, editor.finish()).unwrap();
        fs::write(path.with_extension("frt"), memo).unwrap();
    }

    fn table(path: &Path, rows: &[(&str, &str)]) {
        let (data, memo) = dbf::create(&[("COMPANY", b'C', 20, 0), ("NOTES", b'M', 4, 0)]).unwrap();
        let mut editor = Editor::new(data).unwrap();
        let mut memo = memo.unwrap();
        for (name, notes) in rows {
            let row = editor.append_blank().unwrap();
            editor.set(row, "COMPANY", name.as_bytes(), false).unwrap();
            let pointer = dbf::append_memo(&mut memo, notes.as_bytes()).unwrap();
            editor.set(row, "NOTES", &pointer, false).unwrap();
        }
        fs::write(path, editor.finish()).unwrap();
        fs::write(path.with_extension("FPT"), memo).unwrap();
    }

    #[test]
    fn preview_and_report_form_auto_open_embedded_cursor_from_sibling_data() {
        let workspace = Workspace::new();
        let root = &workspace.0;
        fs::create_dir(root.join("reports")).unwrap();
        fs::create_dir(root.join("Data")).unwrap();
        let table_path = root.join("Data/Companies.DBF");
        table(&table_path, &[("North", "1"), ("South", "2")]);
        let path = root.join("reports/list.frx");
        report(&path, "companies.dbf");
        let prior = root.join("prior.dbf");
        table(&prior, &[("Unrelated", "")]);
        let mut session = prg::CommandSession::default();
        let mut host = CommandTables::new(root, root);
        session
            .execute_with_host(
                "USE prior NOUPDATE\n_PAGENO = 90",
                &mut host,
                &mut std::io::sink(),
            )
            .unwrap();
        let data = session.data_session();
        let rendered = preview(root, &path, data.clone()).unwrap();
        assert_eq!(rendered.pages, ["Report\r\nNorth: 1\r\nSouth: 2\r\n"]);
        assert_eq!(data.snapshot().selected.as_deref(), Some("PRIOR"));
        assert!(data.cursor("customers").is_none());
        let mut output = Vec::new();
        session
            .execute_with_host(
                "REPORT FORM reports/list.frx PREVIEW\n? ALIAS(), m._PAGENO",
                &mut host,
                &mut output,
            )
            .unwrap();
        assert_eq!(
            String::from_utf8(output).unwrap(),
            format!("{}\r\nPRIOR 90", rendered.html)
        );
        assert!(data.cursor("customers").is_none());
        assert_eq!(
            cli(&path, &root.join("Data")).unwrap().pages,
            rendered.pages
        );
        session
            .execute_with_host(
                "REPORT FORM reports/list.frx TO FILE output.txt",
                &mut host,
                &mut std::io::sink(),
            )
            .unwrap();
        assert_eq!(
            fs::read_to_string(root.join("output.txt")).unwrap(),
            rendered.pages[0],
        );
        let local = root.join("reports/companies.dbf");
        table(&local, &[("Local", "3")]);
        assert_eq!(
            preview(root, &path, data).unwrap().pages,
            ["Report\r\nLocal: 3\r\n"]
        );
    }

    #[test]
    fn cli_previews_memo_wrapping_with_report_variables_and_print_when() {
        let workspace = Workspace::new();
        let path = workspace.0.join("memo.frx");
        table(
            &path.with_extension("dbf"),
            &[("First", "one two"), ("Empty", ""), ("Last", "three four")],
        );
        let (frx, frt) = dbf::create(&[
            ("OBJTYPE", b'N', 2, 0),
            ("OBJCODE", b'N', 3, 0),
            ("VPOS", b'N', 9, 0),
            ("HPOS", b'N', 9, 0),
            ("HEIGHT", b'N', 9, 0),
            ("WIDTH", b'N', 9, 0),
            ("NAME", b'M', 4, 0),
            ("TAG", b'M', 4, 0),
            ("EXPR", b'M', 4, 0),
            ("SUPEXPR", b'M', 4, 0),
        ])
        .unwrap();
        let mut editor = Editor::new(frx).unwrap();
        let mut memo = frt.unwrap();
        for (kind, code, fields) in [
            ("9", "4", &[][..]),
            (
                "18",
                "0",
                &[("NAME", "nMemoLen"), ("EXPR", "LENC(notes)")][..],
            ),
            (
                "18",
                "0",
                &[("NAME", "nWrapAt"), ("EXPR", "AT_C(' ', notes)")][..],
            ),
            (
                "8",
                "0",
                &[
                    (
                        "EXPR",
                        "LEFTC(notes, nWrapAt - 1) + '|' + RIGHTC(notes, nMemoLen - nWrapAt)",
                    ),
                    ("SUPEXPR", "nMemoLen > 0"),
                ][..],
            ),
        ] {
            let row = editor.append_blank().unwrap();
            editor.set(row, "OBJTYPE", kind.as_bytes(), true).unwrap();
            editor.set(row, "OBJCODE", code.as_bytes(), true).unwrap();
            editor.set(row, "HEIGHT", b"200", true).unwrap();
            for &(field, value) in fields {
                let pointer = dbf::append_memo(&mut memo, value.as_bytes()).unwrap();
                editor.set(row, field, &pointer, false).unwrap();
            }
        }
        fs::write(&path, editor.finish()).unwrap();
        fs::write(path.with_extension("frt"), memo).unwrap();

        assert_eq!(
            cli(&path, &workspace.0).unwrap().pages,
            ["one|two\r\n\r\nthree|four\r\n"]
        );
    }

    #[test]
    fn preview_does_not_load_cursor_from_outside_workspace() {
        let workspace = Workspace::new();
        let root = workspace.0.join("workspace");
        let directory = root.join("reports");
        fs::create_dir_all(&directory).unwrap();
        table(&workspace.0.join("outside.dbf"), &[("Outside", "4")]);
        let path = directory.join("list.frx");
        report(&path, "../../outside.dbf");
        let rendered = preview(&root, &path, DataSession::default()).unwrap();
        assert_eq!(rendered.pages, ["Report\r\n"]);
    }
}
