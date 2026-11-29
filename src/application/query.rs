//! Load and execute standalone queries with scoped table and file destinations.

use std::collections::{HashMap, HashSet, VecDeque};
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
    paths::{read_input, resolve, scoped_path},
    program::MAX_PRG_BYTES,
};

const MAX_WORKSPACE_ENTRIES: usize = 16_384;
const MAX_WORKSPACE_DEPTH: usize = 8;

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
    let path = scoped_path(&source.path, root)?;
    let input = read_input(&path, MAX_PRG_BYTES)?;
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
        let files = find_disk_tables(&source, &path, root, &disk_tables)?;
        for name in disk_tables {
            let path = files
                .get(name)
                .ok_or_else(|| format!("missing DBF for table {name}"))?;
            let input = read_input(&scoped_path(path, root)?, 32 * 1024 * 1024)?;
            catalog.insert_dbf(source.database.as_deref(), name, &input)?;
        }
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

fn find_disk_tables<'a>(
    source: &QuerySource,
    path: &Path,
    root: Option<&Path>,
    tables: &[&'a str],
) -> Result<HashMap<&'a str, PathBuf>, Box<dyn Error>> {
    let mut pending: HashSet<_> = tables.iter().copied().collect();
    let mut files = HashMap::new();
    let mut search = |directory: &Path| -> Result<bool, Box<dyn Error>> {
        for entry in fs::read_dir(directory)? {
            record_match(&entry?, root, &pending, &mut files)?;
        }
        pending.retain(|name| !files.contains_key(name));
        Ok(pending.is_empty())
    };

    let Some(root) = root else {
        search(&source.directory)?;
        return Ok(files);
    };
    let directory = path.parent().ok_or("Missing query directory.")?;
    for ancestor in directory
        .ancestors()
        .take_while(|path| path.starts_with(root))
    {
        if search(ancestor)? {
            return Ok(files);
        }
        if let Some(data) = resolve(root, ancestor, "data").filter(|path| path.is_dir())
            && search(&data)?
        {
            return Ok(files);
        }
    }
    // Project queries can supply the directory of their database container.
    if let Ok(database_directory) = scoped_path(&source.directory, Some(root))
        && database_directory != directory
        && database_directory.is_dir()
        && search(&database_directory)?
    {
        return Ok(files);
    }
    search_workspace(root, &pending, &mut files)?;
    Ok(files)
}

fn record_match<'a>(
    entry: &fs::DirEntry,
    root: Option<&Path>,
    pending: &HashSet<&'a str>,
    files: &mut HashMap<&'a str, PathBuf>,
) -> Result<(), Box<dyn Error>> {
    let filename = entry.file_name();
    let path = Path::new(&filename);
    if path
        .extension()
        .and_then(OsStr::to_str)
        .is_some_and(|extension| extension.eq_ignore_ascii_case("dbf"))
        && let Some(stem) = path.file_stem().and_then(OsStr::to_str)
        && let Some(&name) = pending.get(stem.to_ascii_uppercase().as_str())
        && let Ok(path) = scoped_path(&entry.path(), root)
        && path.is_file()
        && files.insert(name, path).is_some()
    {
        return Err(format!("multiple DBF files match table {name}").into());
    }
    Ok(())
}

fn search_workspace<'a>(
    root: &Path,
    pending: &HashSet<&'a str>,
    files: &mut HashMap<&'a str, PathBuf>,
) -> Result<(), Box<dyn Error>> {
    let mut directories = VecDeque::from([(root.to_owned(), 0)]);
    let mut entries_left = MAX_WORKSPACE_ENTRIES;
    while let Some((directory, depth)) = directories.pop_front() {
        let Ok(entries) = scoped_path(&directory, Some(root)).and_then(fs::read_dir) else {
            continue;
        };
        for entry in entries {
            entries_left = entries_left
                .checked_sub(1)
                .ok_or("SQL workspace table search exceeds the entry limit")?;
            let Ok(entry) = entry else { continue };
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_file() {
                record_match(&entry, Some(root), pending, files)?;
            } else if kind.is_dir()
                && depth < MAX_WORKSPACE_DEPTH
                && !entry.file_name().to_string_lossy().starts_with('.')
            {
                directories.push_back((entry.path(), depth + 1));
            }
        }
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

#[cfg(test)]
mod tests {
    use super::*;
    use heritage_foxpro::dbf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let path = std::env::temp_dir().join(format!(
                "heritage-foxpro-query-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&path).unwrap();
            Self(path.canonicalize().unwrap())
        }

        fn write(&self, name: &str, bytes: &[u8]) -> PathBuf {
            let path = self.0.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, bytes).unwrap();
            path
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn table(label: u8) -> Vec<u8> {
        let (bytes, _) = dbf::create(&[("LABEL", b'C', 1, 0)]).unwrap();
        let mut editor = dbf::Editor::new(bytes).unwrap();
        let row = editor.append_blank().unwrap();
        editor.set(row, "LABEL", &[label], false).unwrap();
        editor.finish()
    }

    fn run(
        path: &Path,
        root: &Path,
        data: &DataSession,
    ) -> Result<Vec<Vec<sql::Value>>, Box<dyn Error>> {
        execute(
            QuerySource {
                path: path.to_owned(),
                directory: path.parent().unwrap().to_owned(),
                database: None,
            },
            Some(root),
            data,
        )
        .map(|result| result.relation.rows)
    }

    #[test]
    fn nested_query_prefers_open_then_local_then_ancestor_data_tables() {
        let fixture = Fixture::new();
        let query = fixture.write(
            "workspace/Solution/Controls/Lists/region.qpr",
            b"SELECT label FROM employee",
        );
        let root = fixture.0.join("workspace");
        let data = DataSession::default();
        let result = || run(&query, &root, &data).unwrap();
        let rows = |label| vec![vec![sql::Value::Text(vec![label])]];

        fixture.write("workspace/Data/EMPLOYEE.DBF", &table(b'R'));
        assert_eq!(result(), rows(b'R'));
        fixture.write("workspace/Solution/dAtA/Employee.Dbf", &table(b'A'));
        assert_eq!(result(), rows(b'A'));
        fixture.write("workspace/Solution/Controls/employee.dbf", &table(b'P'));
        assert_eq!(result(), rows(b'P'));
        fixture.write(
            "workspace/Solution/Controls/Lists/employee.dbf",
            &table(b'L'),
        );
        assert_eq!(result(), rows(b'L'));

        data.bind("employee", dbf::Table::parse(&table(b'O')).unwrap())
            .unwrap();
        assert_eq!(result(), rows(b'O'));
    }

    #[test]
    fn workspace_fallback_finds_only_in_scope_tables_within_the_depth_limit() {
        let fixture = Fixture::new();
        let query = fixture.write("workspace/nested/region.qpr", b"SELECT label FROM employee");
        let root = fixture.0.join("workspace");
        fixture.write("Data/employee.dbf", &table(b'O'));
        let beyond_limit = "level/".repeat(MAX_WORKSPACE_DEPTH + 1);
        fixture.write(
            &format!("workspace/archive/{beyond_limit}employee.dbf"),
            &table(b'D'),
        );
        #[cfg(unix)]
        {
            let outside = fixture.0.join("Data/employee.dbf");
            std::os::unix::fs::symlink(&outside, root.join("nested/employee.dbf")).unwrap();
            std::os::unix::fs::symlink(outside.parent().unwrap(), root.join("Data")).unwrap();
        }
        assert!(
            run(&query, &root, &DataSession::default())
                .unwrap_err()
                .to_string()
                .contains("missing DBF for table EMPLOYEE")
        );

        fixture.write("workspace/Shared/Tables/eMpLoYeE.DbF", &table(b'W'));
        assert_eq!(
            run(&query, &root, &DataSession::default()).unwrap(),
            vec![vec![sql::Value::Text(vec![b'W'])]]
        );
        fixture.write("workspace/Archive2/employee.dbf", &table(b'A'));
        assert!(
            run(&query, &root, &DataSession::default())
                .unwrap_err()
                .to_string()
                .contains("multiple DBF files match table EMPLOYEE")
        );
    }
}
