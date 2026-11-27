use std::error::Error;
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{self, BufWriter, Read, Write};
use std::path::Path;
use std::process::ExitCode;

use heritage_foxpro::{dbf, prg};

const HELP: &str = "Usage:
  heritage-foxpro run <file.prg> [--table <file.dbf>]
  heritage-foxpro dbf inspect <file.dbf>
  heritage-foxpro dbf rows <file.dbf> [--deleted on|off]
";
const MAX_DBF_BYTES: usize = 128 * 1024 * 1024;
const MAX_PRG_BYTES: usize = 1024 * 1024;

enum Command {
    Help,
    Run(OsString, Option<OsString>),
    Inspect(OsString),
    Rows(OsString, bool),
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
    }
    Ok(())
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
    write!(output, "recno\tdeleted")?;
    for field in &table.fields {
        write!(output, "\t")?;
        write_escaped(field.name.as_bytes(), output)?;
    }
    writeln!(output)?;
    for (index, record) in table.records().enumerate() {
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
