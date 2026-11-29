//! Common text and numeric access for VFP designer tables.

use crate::dbf::{Record, Table, Value};

pub(super) fn text(
    table: &Table<'_>,
    row: &Record<'_>,
    memo: &[u8],
    name: &str,
) -> Result<String, String> {
    let Some(field) = table
        .fields
        .iter()
        .find(|field| field.name.eq_ignore_ascii_case(name))
    else {
        return Ok(String::new());
    };
    match row.value(field).map_err(|err| err.to_string())? {
        Value::Null => Ok(String::new()),
        Value::Bytes(bytes) if field.kind == b'M' => {
            crate::dbf::read_memo(memo, bytes).map_err(str::to_owned)
        }
        Value::Bytes(bytes) if field.kind == b'C' => Ok(crate::text::decode_windows_1252(bytes)
            .trim_end()
            .to_owned()),
        _ => Err(format!("Expected a character or memo field for {name}.")),
    }
}

pub(super) fn number(table: &Table<'_>, row: &Record<'_>, name: &str) -> Result<f64, String> {
    let field = table
        .fields
        .iter()
        .find(|field| field.name.eq_ignore_ascii_case(name))
        .ok_or_else(|| format!("Missing designer field {name}."))?;
    let value = match row.value(field).map_err(|err| err.to_string())? {
        Value::Null => 0.0,
        Value::Integer(value) => f64::from(value),
        Value::Bytes(bytes) if matches!(field.kind, b'N' | b'F') => {
            let text = std::str::from_utf8(bytes)
                .map_err(|err| err.to_string())?
                .trim();
            if text.is_empty() {
                0.0
            } else {
                text.parse::<f64>().map_err(|err| err.to_string())?
            }
        }
        _ => return Err(format!("Expected a numeric designer field for {name}.")),
    };
    if !value.is_finite() {
        return Err(format!("Invalid numeric designer field {name}."));
    }
    Ok(value)
}
