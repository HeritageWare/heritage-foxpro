//! Parse and execute command-line requests.

use std::error::Error;
use std::ffi::{OsStr, OsString};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use heritage_foxpro::{dbf, prg};

use super::{dbf_output, form_cli, ide, sql_output};
use crate::application::{
    bundle,
    paths::{MAX_DBF_BYTES, read_input},
    program::{self, MAX_PRG_BYTES},
    query::{self, QuerySource},
    reports,
};

const HELP: &str = "Usage:
  heritage-foxpro ide [--root <directory> [--open <file.pjx>]] [--port <number>]
  heritage-foxpro run <file.prg> [--table <file.dbf> | --data-dir <directory> | --file-dir <directory>]
  heritage-foxpro form render <file.scx> [--library <file.vcx>]... [--format html|tsv]
  heritage-foxpro form run <file.scx> [--library <file.vcx>]... [--table alias=file.dbf] [--init control]... [--select control:index | --click control | --move first|previous|next|last]... [--format html|trace]
  heritage-foxpro form serve <file.scx> [--library <file.vcx>]... [--table alias=file.dbf] [--init control]... [--port number]
  heritage-foxpro build <project.pjx> --output <bundle-dir> [--target host|macos|linux|windows]  (Heritage Extension)
  heritage-foxpro report <file.frx> --data-dir <directory> [--format text|html]
  heritage-foxpro run-bundle <bundle-dir>
  heritage-foxpro dbf inspect <file.dbf>
  heritage-foxpro dbf rows <file.dbf> [--deleted on|off]
  heritage-foxpro sql query <file.qpr> --data-dir <dir> [--database <name>] [--deleted on|off] [--format tsv|html]
";

enum Command {
    Help,
    Run(OsString, RunScope),
    Build(PathBuf, PathBuf, bundle::Target),
    Report(PathBuf, PathBuf, bool),
    RunBundle(PathBuf),
    Inspect(OsString),
    Rows(OsString, bool),
    Query(QuerySource, bool, bool),
    Form(form_cli::Args),
    Ide(ide::Args),
}

enum RunScope {
    Standalone,
    Table(OsString),
    Data(OsString),
    Files(OsString),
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
            if let Some(reference) = error
                .downcast_ref::<prg::Error>()
                .and_then(prg::Error::code)
                .and_then(prg::error_reference)
            {
                eprintln!(
                    "VFP error {} · {} · {}",
                    reference.code,
                    reference.title,
                    reference.url()
                );
            }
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
            query_args(path, options)
                .map(|(source, html, deleted)| Command::Query(source, html, deleted))
        }
        [] => Some(Command::Help),
        [_] if matches!(keyword(0), Some("--help" | "-h")) => Some(Command::Help),
        [_, project, options @ ..] if keyword(0) == Some("build") => {
            let mut output = None;
            let mut target = None;
            let (pairs, remainder) = options.as_chunks::<2>();
            if !remainder.is_empty() {
                return None;
            }
            for [key, value] in pairs {
                match key.to_str()? {
                    "--output" if output.is_none() => output = Some(PathBuf::from(value)),
                    "--target" if target.is_none() => {
                        target = Some(bundle::Target::parse(value.to_str()?)?)
                    }
                    _ => return None,
                }
            }
            Some(Command::Build(
                PathBuf::from(project),
                output?,
                target.unwrap_or(bundle::Target::Host),
            ))
        }
        [_, path, option, directory, tail @ ..]
            if keyword(0) == Some("report") && option == "--data-dir" =>
        {
            let html = match tail {
                [] => false,
                [option, value] if option == "--format" => match value.to_str()? {
                    "text" => false,
                    "html" => true,
                    _ => return None,
                },
                _ => return None,
            };
            Some(Command::Report(
                PathBuf::from(path),
                PathBuf::from(directory),
                html,
            ))
        }
        [_, directory] if keyword(0) == Some("run-bundle") => {
            Some(Command::RunBundle(PathBuf::from(directory)))
        }
        [_, path] if keyword(0) == Some("run") => {
            Some(Command::Run(path.clone(), RunScope::Standalone))
        }
        [_, path, option, value] if keyword(0) == Some("run") => Some(Command::Run(
            path.clone(),
            match option.to_str()? {
                "--table" => RunScope::Table(value.clone()),
                "--data-dir" => RunScope::Data(value.clone()),
                "--file-dir" => RunScope::Files(value.clone()),
                _ => return None,
            },
        )),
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

fn query_args(path: &OsStr, options: &[OsString]) -> Option<(QuerySource, bool, bool)> {
    let mut directory = None;
    let mut database = None;
    let mut html = None;
    let mut deleted = None;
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
            "--deleted" if deleted.is_none() => {
                deleted = Some(match value.to_str()? {
                    "on" => true,
                    "off" => false,
                    _ => return None,
                });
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
        deleted.unwrap_or(false),
    ))
}

fn execute(command: Command, output: &mut impl Write) -> Result<(), Box<dyn Error>> {
    match command {
        Command::Help => output.write_all(HELP.as_bytes())?,
        Command::Run(path, scope) => run(Path::new(&path), scope, output)?,
        Command::Build(project, directory, target) => bundle::build(&project, &directory, target)?,
        Command::Report(path, directory, html) => {
            let report = reports::cli(&path, &directory)?;
            if html {
                output.write_all(report.html.as_bytes())?;
            } else {
                output.write_all(report.pages.join("\x0c\r\n").as_bytes())?;
            }
        }
        Command::RunBundle(directory) => bundle::run(&directory, output)?,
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
        Command::Query(source, html, deleted) => {
            let data = heritage_foxpro::data_session::DataSession::default();
            data.set_deleted(deleted);
            let result = query::execute(source, None, &data)?;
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

fn run(path: &Path, scope: RunScope, output: &mut impl Write) -> Result<(), Box<dyn Error>> {
    if let RunScope::Data(directory) = scope {
        let root = Path::new(&directory).canonicalize()?;
        if !root.is_dir() {
            return Err("expected a data directory".into());
        }
        program::run(&root, &root, path.canonicalize()?, output)?;
        return Ok(());
    }
    let input = read_input(path, MAX_PRG_BYTES)?;
    let source = std::str::from_utf8(&input)?;
    match scope {
        RunScope::Standalone => prg::run(source, output)?,
        RunScope::Table(table) => {
            let data = read_input(Path::new(&table), MAX_DBF_BYTES)?;
            prg::run_with_table(source, &dbf::Table::parse(&data)?, output)?;
        }
        RunScope::Files(directory) => prg::run_with_files(source, Path::new(&directory), output)?,
        RunScope::Data(_) => unreachable!(),
    }
    Ok(())
}
