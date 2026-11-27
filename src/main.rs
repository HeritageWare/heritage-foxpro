use std::error::Error;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::io::{self, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use heritage_foxpro::{dbf, prg, sql};

mod form_cli;
mod form_designer;
mod form_events;
mod form_nav;
mod form_output;
mod form_runtime;
mod form_web;
mod ide;
mod sql_output;

const HELP: &str = "Usage:
  heritage-foxpro ide [--root <directory> [--open <file.pjx>]]
  heritage-foxpro run <file.prg> [--table <file.dbf>]
  heritage-foxpro form render <file.scx> [--library <file.vcx>]... [--format html|tsv]
  heritage-foxpro form run <file.scx> [--library <file.vcx>]... [--table alias=file.dbf] [--init control]... [--select control:index | --click control | --move first|previous|next|last]... [--format html|trace]
  heritage-foxpro form serve <file.scx> [--library <file.vcx>]... [--table alias=file.dbf] [--init control]... [--port number]
  heritage-foxpro dbf inspect <file.dbf>
  heritage-foxpro dbf rows <file.dbf> [--deleted on|off]
  heritage-foxpro sql query <file.qpr> --data-dir <dir> [--database <name>] [--format tsv|html]
";
const MAX_DBF_BYTES: usize = 128 * 1024 * 1024;
const MAX_PRG_BYTES: usize = 1024 * 1024;

enum Command {
    Help,
    Run(OsString, Option<OsString>),
    Inspect(OsString),
    Rows(OsString, bool),
    Query(QueryArgs),
    Form(form_cli::Args),
    Ide(ide::Args),
}

struct QueryArgs {
    source: PathBuf,
    directory: PathBuf,
    database: Option<String>,
    html: bool,
}

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let Some(command) = parse_args(&args) else {
        eprint!("heritage-foxpro: invalid arguments\n{HELP}");
        return ExitCode::from(2);
    };
    let mut output = BufWriter::new(io::stdout().lock());
    match execute(command, &mut output).and_then(|()| Ok(output.flush()?)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            let _ = output.flush();
            eprintln!("heritage-foxpro: {error}");
            ExitCode::FAILURE
        }
    }
}

fn parse_args(args: &[OsString]) -> Option<Command> {
    let keyword = |index: usize| args.get(index).and_then(|arg| arg.to_str());
    match args {
        [_, options @ ..] if keyword(0) == Some("ide") => {
            ide::Args::parse(options).map(Command::Ide)
        }
        [_, _, path, options @ ..] if keyword(0) == Some("form") => {
            form_cli::Args::parse(path, options, keyword(1)?).map(Command::Form)
        }
        [_, _, path, options @ ..] if keyword(0) == Some("sql") && keyword(1) == Some("query") => {
            query_args(path, options).map(Command::Query)
        }
        [] => Some(Command::Help),
        [_] if matches!(keyword(0), Some("--help" | "-h")) => Some(Command::Help),
        [_, path] if keyword(0) == Some("run") => Some(Command::Run(path.clone(), None)),
        [_, path, option, table] if keyword(0) == Some("run") && option == "--table" => {
            Some(Command::Run(path.clone(), Some(table.clone())))
        }
        [_, _, path] if keyword(0) == Some("dbf") => match keyword(1) {
            Some("inspect") => Some(Command::Inspect(path.clone())),
            Some("rows") => Some(Command::Rows(path.clone(), false)),
            _ => None,
        },
        [_, _, path, option, mode]
            if keyword(0) == Some("dbf")
                && keyword(1) == Some("rows")
                && option == OsStr::new("--deleted") =>
        {
            match mode.to_str() {
                Some("on") => Some(Command::Rows(path.clone(), true)),
                Some("off") => Some(Command::Rows(path.clone(), false)),
                _ => None,
            }
        }
        _ => None,
    }
}

fn query_args(path: &OsStr, options: &[OsString]) -> Option<QueryArgs> {
    let mut directory = None;
    let mut database = None;
    let mut html = None;
    let (pairs, remainder) = options.as_chunks::<2>();
    if !remainder.is_empty() {
        return None;
    }
    for [option, value] in pairs {
        match option.to_str()? {
            "--data-dir" if directory.is_none() => directory = Some(PathBuf::from(value)),
            "--database" if database.is_none() => {
                let value = value.to_str()?;
                if value.is_empty()
                    || !value
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'_')
                {
                    return None;
                }
                database = Some(value.to_owned());
            }
            "--format" if html.is_none() => {
                html = Some(match value.to_str()? {
                    "html" => true,
                    "tsv" => false,
                    _ => return None,
                });
            }
            _ => return None,
        }
    }
    Some(QueryArgs {
        source: PathBuf::from(path),
        directory: directory?,
        database,
        html: html.unwrap_or(false),
    })
}

fn execute(command: Command, output: &mut impl Write) -> Result<(), Box<dyn Error>> {
    match command {
        Command::Help => output.write_all(HELP.as_bytes())?,
        Command::Run(path, table) => {
            let source = read_input(Path::new(&path), MAX_PRG_BYTES)?;
            let source = std::str::from_utf8(&source)?;
            if let Some(table) = table {
                let data = read_input(Path::new(&table), MAX_DBF_BYTES)?;
                prg::run_with_table(source, &dbf::Table::parse(&data)?, output)?;
            } else {
                prg::run(source, output)?;
            }
        }
        Command::Inspect(path) => {
            let data = read_input(Path::new(&path), MAX_DBF_BYTES)?;
            let table = dbf::Table::parse(&data)?;
            inspect(&table, output)?;
        }
        Command::Rows(path, hide_deleted) => {
            let data = read_input(Path::new(&path), MAX_DBF_BYTES)?;
            let table = dbf::Table::parse(&data)?;
            rows(&table, hide_deleted, output)?;
        }
        Command::Query(args) => execute_query(args, output, None)?,
        Command::Form(args) => form_cli::execute(args, output)?,
        Command::Ide(args) => ide::serve(args, output)?,
    }
    Ok(())
}

fn execute_query(
    args: QueryArgs,
    output: &mut impl Write,
    root: Option<&Path>,
) -> Result<(), Box<dyn Error>> {
    let input = read_input(&args.source, MAX_PRG_BYTES)?;
    let source = heritage_foxpro::text::decode_windows_1252(&input);
    let query = sql::Select::parse(&source)?;
    let mut files = std::collections::HashMap::new();
    let tables = query.tables();
    for entry in fs::read_dir(&args.directory)? {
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
        let path = files
            .get(name)
            .ok_or_else(|| format!("missing DBF for table {name}"))?;
        let input = read_input(&scoped_path(path, root)?, 32 * 1024 * 1024)?;
        catalog.insert_dbf(args.database.as_deref(), name, &input)?;
    }
    let result = query.execute(&catalog)?;
    if args.html {
        sql_output::html(&result, output)?;
    } else {
        sql_output::tsv(&result, output)?;
    }
    Ok(())
}

/// Resolve project assets before opening them. CLI callers already supply explicit paths.
fn scoped_path(path: &Path, root: Option<&Path>) -> io::Result<PathBuf> {
    let Some(root) = root else {
        return Ok(path.to_owned());
    };
    let path = path.canonicalize()?;
    if path.starts_with(root) {
        Ok(path)
    } else {
        Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "asset is outside the selected folder",
        ))
    }
}

fn read_input(path: &Path, limit: usize) -> io::Result<Vec<u8>> {
    let load = || {
        let metadata = path.metadata()?;
        if !metadata.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "expected a regular file",
            ));
        }
        if metadata.len() > limit as u64 {
            return Err(input_limit_error(limit));
        }
        let mut data = Vec::new();
        File::open(path)?
            .take((limit + 1) as u64)
            .read_to_end(&mut data)?;
        if data.len() > limit {
            return Err(input_limit_error(limit));
        }
        Ok(data)
    };
    load().map_err(|error| io::Error::new(error.kind(), format!("{}: {error}", path.display())))
}

fn input_limit_error(limit: usize) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("input exceeds the {limit}-byte limit"),
    )
}

fn inspect(table: &dbf::Table<'_>, output: &mut impl Write) -> io::Result<()> {
    writeln!(output, "marker\t{:02x}", table.marker)?;
    writeln!(output, "records\t{}", table.record_count)?;
    writeln!(output, "record-width\t{}", table.record_width)?;
    writeln!(output, "table-flags\t{:02x}", table.table_flags)?;
    writeln!(output, "code-page-mark\t{:02x}", table.code_page_mark)?;
    if let Some(page) = table.code_page() {
        writeln!(output, "code-page\t{page}")?;
    }
    for field in &table.fields {
        write!(output, "field\t")?;
        write_escaped(field.name.as_bytes(), output)?;
        writeln!(
            output,
            "\t{}\t{}\t{}\t{}",
            char::from(field.kind),
            field.width,
            field.decimals,
            field.nullable()
        )?;
        if let Some(counter) = field.autoincrement() {
            write!(output, "autoincrement\t")?;
            write_escaped(field.name.as_bytes(), output)?;
            writeln!(output, "\t{}\t{}", counter.next_value, counter.step)?;
        }
    }
    Ok(())
}

fn rows(
    table: &dbf::Table<'_>,
    hide_deleted: bool,
    output: &mut impl Write,
) -> Result<(), Box<dyn Error>> {
    rows_page(table, hide_deleted, 0, table.record_count, output)
}

fn rows_page(
    table: &dbf::Table<'_>,
    hide_deleted: bool,
    start: usize,
    limit: usize,
    output: &mut impl Write,
) -> Result<(), Box<dyn Error>> {
    write!(output, "recno\tdeleted")?;
    for field in &table.fields {
        write!(output, "\t")?;
        write_escaped(field.name.as_bytes(), output)?;
    }
    writeln!(output)?;
    for (index, record) in table.records().enumerate().skip(start).take(limit) {
        if hide_deleted && record.deleted {
            continue;
        }
        write!(output, "{}\t{}", index + 1, record.deleted)?;
        for field in &table.fields {
            write!(output, "\t")?;
            match record.value(field)? {
                dbf::Value::Null => write!(output, "N")?,
                dbf::Value::Bytes(bytes) => {
                    write!(output, "V")?;
                    write_escaped(bytes, output)?;
                }
                dbf::Value::Integer(value) => write!(output, "V{value}")?,
                dbf::Value::Currency(value) => {
                    let magnitude = value.unsigned_abs();
                    let sign = if value < 0 { "-" } else { "" };
                    write!(
                        output,
                        "V{sign}{}.{:04}",
                        magnitude / 10_000,
                        magnitude % 10_000
                    )?;
                }
                dbf::Value::Logical(value) => {
                    let value = match value {
                        Some(true) => "T",
                        Some(false) => "F",
                        None => "?",
                    };
                    write!(output, "V{value}")?;
                }
            }
        }
        writeln!(output)?;
    }
    Ok(())
}

fn write_escaped(bytes: &[u8], output: &mut impl Write) -> io::Result<()> {
    for &byte in bytes {
        match byte {
            b'\\' => output.write_all(b"\\\\")?,
            b' '..=b'~' => output.write_all(&[byte])?,
            _ => write!(output, "\\x{byte:02x}")?,
        }
    }
    Ok(())
}
