//! Tab-separated DBF metadata and rows for the CLI and Project Manager.

use std::error::Error;
use std::io::{self, Write};

use heritage_foxpro::dbf;

use crate::output::write_escaped;

pub(crate) fn inspect(table: &dbf::Table<'_>, output: &mut impl Write) -> io::Result<()> {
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

pub(crate) fn rows_page(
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
