//! Load and execute standalone queries with scoped table and file destinations.

use std::error::Error;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};

use heritage_foxpro::{
    data_session::DataSession,
    prg::stdlib::filesys::{WriteMode, strtofile},
    sql::{self, Destination, QueryOutput},
};

use super::{
    paths::{read_input, scoped_path},
    program::MAX_PRG_BYTES,
};

pub(crate) struct QuerySource {
    pub path: PathBuf,
    pub directory: PathBuf,
    pub database: Option<String>,
}

pub(crate) fn execute(
    source: QuerySource,
    root: Option<&Path>,
    data: &DataSession,
) -> Result<sql::QueryResult, Box<dyn Error>> {
    let input = read_input(&source.path, MAX_PRG_BYTES)?;
    let program = super::source_editor::decode_source(&input)?;
    let query = sql::Select::parse(&program)?;
    let mut catalog = sql::Catalog::default();
    let mut disk_tables = Vec::new();
    let sources = query.table_sources();
    for name in query.tables() {
        if !sources
            .iter()
            .any(|&(database, table)| database.is_some() && table == name)
            && let Some(table) = data.table(name)
        {
            catalog.insert_table(None, name, table)?;
        } else {
            disk_tables.push(name);
        }
    }
    if !disk_tables.is_empty() {
        load_disk_tables(&source, root, &disk_tables, &mut catalog)?;
    }
    let result = query.execute_for_host(&catalog, data)?;
    let options = &result.options;
    let relation = &result.relation;
    match &options.destination {
        Some(Destination::Cursor(alias)) => relation.bind_cursor(data, alias)?,
        Some(Destination::Table {
            file,
            database: None,
            ..
        }) => {
            let bytes = relation.to_dbf()?;
            let file = with_extension(file, "dbf");
            publish(&source.directory, root, &file, &bytes, WriteMode::Overwrite)?;
        }
        Some(Destination::Table {
            database: Some(_), ..
        }) => {
            return Err("SQL INTO TABLE DATABASE requires a writable database container".into());
        }
        Some(Destination::Array(_)) | None => {}
    }
    // Visual FoxPro gives INTO precedence when both clauses are present.
    if options.destination.is_none()
        && let Some(QueryOutput::File { file, additive }) = &options.output
    {
        let mut bytes = Vec::new();
        crate::adapters::sql_output::tsv(relation, &mut bytes)?;
        let start = if options.plain {
            bytes
                .iter()
                .position(|&byte| byte == b'\n')
                .map_or(0, |index| index + 1)
        } else {
            0
        };
        let file = with_extension(file, "txt");
        publish(
            &source.directory,
            root,
            &file,
            &bytes[start..],
            WriteMode::from(*additive),
        )?;
    }
    Ok(result)
}

fn load_disk_tables(
    source: &QuerySource,
    root: Option<&Path>,
    tables: &[&str],
    catalog: &mut sql::Catalog,
) -> Result<(), Box<dyn Error>> {
    let mut files = std::collections::HashMap::new();
    for entry in fs::read_dir(&source.directory)? {
        let path = entry?.path();
        if let (Some(extension), Some(stem)) = (
            path.extension().and_then(OsStr::to_str),
            path.file_stem().and_then(OsStr::to_str),
        ) && extension.eq_ignore_ascii_case("dbf")
            && let Some(&name) = tables.iter().find(|name| stem.eq_ignore_ascii_case(name))
            && files.insert(name, path).is_some()
        {
            return Err(format!("multiple DBF files match table {name}").into());
        }
    }
    for &name in tables {
        let path = files
            .get(name)
            .ok_or_else(|| format!("missing DBF for table {name}"))?;
        let input = read_input(&scoped_path(path, root)?, 32 * 1024 * 1024)?;
        catalog.insert_dbf(source.database.as_deref(), name, &input)?;
    }
    Ok(())
}

fn with_extension(file: &str, extension: &str) -> String {
    let file = file.replace('\\', "/");
    if Path::new(&file).extension().is_some() {
        file
    } else {
        format!("{file}.{extension}")
    }
}

fn publish(
    directory: &Path,
    root: Option<&Path>,
    name: &str,
    bytes: &[u8],
    mode: WriteMode,
) -> Result<(), Box<dyn Error>> {
    let directory = directory.canonicalize()?;
    let root = root.unwrap_or(&directory);
    let relative = directory.strip_prefix(root)?.join(name);
    let name = relative
        .to_str()
        .ok_or("SQL destination requires a text path")?;
    strtofile(root, bytes, name, mode)?;
    Ok(())
}
