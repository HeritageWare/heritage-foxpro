//! Load scoped FRX/FRT pairs for the CLI and the IDE.

use std::error::Error;
use std::fs;
use std::path::Path;

use heritage_foxpro::data_session::DataSession;
use heritage_foxpro::{prg, reports};

use super::paths::{has_extension, read_input, scoped_path, sidecar};
use super::program::CommandTables;

const MAX_REPORT_BYTES: usize = 32 * 1024 * 1024;

pub(crate) fn preview(
    root: &Path,
    path: &Path,
    data: DataSession,
) -> Result<prg::ReportPreview, Box<dyn Error>> {
    if !has_extension(path, "frx") {
        return Err("Expected an .frx report.".into());
    }
    let path = scoped_path(path, Some(root))?;
    let table = read_input(&path, MAX_REPORT_BYTES)?;
    let memo = sidecar(root, &path, "frt")
        .map(|path| read_input(&path, MAX_REPORT_BYTES))
        .transpose()?;
    let report = reports::parse(&table, memo.as_deref().unwrap_or_default())?;
    Ok(prg::render_report(&report, data)?)
}

pub(crate) fn cli(path: &Path, data_dir: &Path) -> Result<prg::ReportPreview, Box<dyn Error>> {
    let path = path.canonicalize()?;
    let directory = data_dir.canonicalize()?;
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
    let mut session = prg::CommandSession::default();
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
    preview(
        path.parent().ok_or("Missing report directory.")?,
        &path,
        session.data_session(),
    )
}
