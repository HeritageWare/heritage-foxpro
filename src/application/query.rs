//! Load a query and its database tables independently of output or transport.

use std::error::Error;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};

use heritage_foxpro::{data_session::DataSession, sql};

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
) -> Result<sql::Relation, Box<dyn Error>> {
    let input = read_input(&source.path, MAX_PRG_BYTES)?;
    let program = super::source_editor::decode_source(&input)?;
    let query = sql::Select::parse(&program)?;
    let mut files = std::collections::HashMap::new();
    let tables = query.tables();
    for entry in fs::read_dir(&source.directory)? {
        let path = entry?.path();
        if let (Some(extension), Some(stem)) = (
            path.extension().and_then(OsStr::to_str),
            path.file_stem().and_then(OsStr::to_str),
        ) && extension.eq_ignore_ascii_case("dbf")
            && let Some(&name) = tables.iter().find(|name| stem.eq_ignore_ascii_case(name))
            && files.insert(name, path.clone()).is_some()
        {
            return Err(format!("multiple DBF files match table {name}").into());
        }
    }

    let mut catalog = sql::Catalog::default();
    for name in tables {
        if source.database.is_none()
            && let Some(table) = data.table(name)
        {
            catalog.insert_table(None, name, table)?;
            continue;
        }
        let path = files
            .get(name)
            .ok_or_else(|| format!("missing DBF for table {name}"))?;
        let input = read_input(&scoped_path(path, root)?, 32 * 1024 * 1024)?;
        catalog.insert_dbf(source.database.as_deref(), name, &input)?;
    }
    Ok(query.execute_in_session(&catalog, data)?)
}
