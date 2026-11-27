//! Parse and execute command-line requests.

use std::error::Error;
use std::ffi::{OsStr, OsString};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use heritage_foxpro::{dbf, prg};

use super::{dbf_output, form_cli, ide, sql_output};
use crate::application::{
    paths::{MAX_DBF_BYTES, read_input},
    program::MAX_PRG_BYTES,
    query::{self, QuerySource},
};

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

enum Command {
    Help,
    Run(OsString, Option<OsString>),
    Inspect(OsString),
    Rows(OsString, bool),
    Query(QuerySource, bool),
    Form(form_cli::Args),
    Ide(ide::Args),
}

pub(crate) fn main() -> ExitCode {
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
            query_args(path, options).map(|(source, html)| Command::Query(source, html))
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

fn query_args(path: &OsStr, options: &[OsString]) -> Option<(QuerySource, bool)> {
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
    Some((
        QuerySource {
            path: PathBuf::from(path),
            directory: directory?,
            database,
        },
        html.unwrap_or(false),
    ))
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
            dbf_output::inspect(&table, output)?;
        }
        Command::Rows(path, hide_deleted) => {
            let data = read_input(Path::new(&path), MAX_DBF_BYTES)?;
            let table = dbf::Table::parse(&data)?;
            dbf_output::rows_page(&table, hide_deleted, 0, table.record_count, output)?;
        }
        Command::Query(source, html) => {
            let result = query::execute(source, None)?;
            if html {
                sql_output::html(&result, output)?;
            } else {
                sql_output::tsv(&result, output)?;
            }
        }
        Command::Form(args) => form_cli::execute(args, output)?,
        Command::Ide(args) => ide::serve(args, output)?,
    }
    Ok(())
}
