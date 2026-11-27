use std::io::{self, Write};

use heritage_foxpro::sql::{Relation, Value};

use crate::write_escaped;

pub fn tsv(relation: &Relation, output: &mut impl Write) -> io::Result<()> {
    for (index, column) in relation.columns.iter().enumerate() {
        if index > 0 {
            write!(output, "\t")?;
        }
        write_escaped(column.name.as_bytes(), output)?;
        write!(
            output,
            ":{}:{}:{}:{}",
            char::from(column.kind),
            column.width,
            column.scale,
            if column.nullable {
                "nullable"
            } else {
                "required"
            }
        )?;
    }
    writeln!(output)?;
    for row in &relation.rows {
        for (index, cell) in row.iter().enumerate() {
            if index > 0 {
                write!(output, "\t")?;
            }
            if matches!(cell, Value::Null) {
                write!(output, "N")?;
                continue;
            }
            write!(output, "V")?;
            match cell {
                Value::Text(bytes) => write_escaped(bytes, output)?,
                Value::Date(bytes) => write_escaped(bytes, output)?,
                value => write!(output, "{}", display(value))?,
            }
        }
        writeln!(output)?;
    }
    Ok(())
}

pub fn html(relation: &Relation, output: &mut impl Write) -> io::Result<()> {
    const PREVIEW_ROWS: usize = 250;
    let rows_shown = relation.rows.len().min(PREVIEW_ROWS);
    write!(output, "{HTML_START}")?;
    write!(
        output,
        "<main><h1>SQL result</h1><p>{} {} · {} {}",
        relation.rows.len(),
        if relation.rows.len() == 1 {
            "row"
        } else {
            "rows"
        },
        relation.columns.len(),
        if relation.columns.len() == 1 {
            "column"
        } else {
            "columns"
        }
    )?;
    if rows_shown < relation.rows.len() {
        write!(output, " · first {rows_shown} shown")?;
    }
    write!(
        output,
        "</p><div class=\"results\" tabindex=\"0\" role=\"region\" aria-label=\"Query result table\"><table><thead><tr>"
    )?;
    for column in &relation.columns {
        write!(output, "<th scope=\"col\">")?;
        escape_html(&column.name, output)?;
        write!(output, "</th>")?;
    }
    write!(output, "</tr></thead><tbody>")?;
    for row in relation.rows.iter().take(rows_shown) {
        write!(output, "<tr>")?;
        for cell in row {
            let class = match cell {
                Value::Number(_) | Value::Currency(_) => " class=\"number\"",
                Value::Null => " class=\"null\"",
                _ => "",
            };
            write!(output, "<td{class}>")?;
            escape_html(&display(cell), output)?;
            write!(output, "</td>")?;
        }
        write!(output, "</tr>")?;
    }
    writeln!(output, "</tbody></table></div></main></body></html>")
}

const HTML_START: &str = r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>HeritageWare SQL result</title>
<style>
:root { color-scheme: light dark; }
body { color: var(--foreground, CanvasText); font: 15px/1.45 var(--font-sans, "Instrument Sans", system-ui, sans-serif); margin: 0; }
main { width: min(100%, 76rem); margin: 1rem auto; }
h1 { font-size: 1.4rem; margin: 0 0 .25rem; font-weight: 650; }
p { margin: 0 0 1rem; opacity: .8; }
.results { overflow: auto; border: 1px solid var(--border, color-mix(in srgb, CanvasText 25%, Canvas)); border-radius: 8px; }
table { border-collapse: collapse; width: 100%; }
th, td { padding: .62rem .85rem; text-align: left; white-space: pre; border-bottom: 1px solid var(--border, color-mix(in srgb, CanvasText 18%, Canvas)); }
th { background: var(--secondary, color-mix(in srgb, CanvasText 10%, Canvas)); font-weight: 650; }
tr:last-child td { border-bottom: 0; }
tbody tr:nth-child(even) { background: var(--card, color-mix(in srgb, CanvasText 4%, Canvas)); }
.number { text-align: right; font-variant-numeric: tabular-nums; }
.null { opacity: .7; font-style: italic; }
</style></head><body>
"#;

fn escape_html(value: &str, output: &mut impl Write) -> io::Result<()> {
    for character in value.chars() {
        match character {
            '&' => output.write_all(b"&amp;")?,
            '<' => output.write_all(b"&lt;")?,
            '>' => output.write_all(b"&gt;")?,
            '"' => output.write_all(b"&quot;")?,
            '\'' => output.write_all(b"&#39;")?,
            other => write!(output, "{other}")?,
        }
    }
    Ok(())
}

fn display(value: &Value) -> String {
    match value {
        Value::Null => "NULL".to_owned(),
        Value::Text(bytes) => decode_windows_1252(bytes),
        Value::Date(bytes) => String::from_utf8_lossy(bytes).into_owned(),
        Value::Currency(value) => fixed(i128::from(*value)),
        Value::Number(value) => fixed(*value)
            .trim_end_matches('0')
            .trim_end_matches('.')
            .to_owned(),
        Value::Logical(value) => if *value { ".T." } else { ".F." }.to_owned(),
    }
}

fn fixed(value: i128) -> String {
    let magnitude = value.unsigned_abs();
    let sign = if value < 0 { "-" } else { "" };
    format!("{sign}{}.{:04}", magnitude / 10_000, magnitude % 10_000)
}

pub fn decode_windows_1252(bytes: &[u8]) -> String {
    const EXTENDED: [char; 32] = [
        '€', '\u{0081}', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', '\u{008d}', 'Ž',
        '\u{008f}', '\u{0090}', '‘', '’', '“', '”', '•', '–', '—', '˜', '™', 'š', '›', 'œ',
        '\u{009d}', 'ž', 'Ÿ',
    ];
    bytes
        .iter()
        .map(|&byte| match byte {
            0x80..=0x9F => EXTENDED[usize::from(byte - 0x80)],
            _ => char::from(byte),
        })
        .collect()
}
