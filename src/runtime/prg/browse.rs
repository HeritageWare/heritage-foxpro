//! Physical work-area paging and edits for the IDE's Browse window.

use std::path::PathBuf;
use std::sync::Arc;

use crate::data_session::{BrowseField, BrowsePage, BrowseRow, DataSession, storage::DiskTable};
use crate::dbf::{self, Editor, Field, Record};

use super::data_commands::{Edit, encode_field_text, field_value, write_value};
use super::stdlib::{commands, math_date::VfpDate, xml_cursor};
use super::syntax::{self, Value};
use super::{CommandSession, WorkArea, report};

#[derive(Clone, Copy)]
pub(super) enum BrowseEdit<'a> {
    Cell(usize, &'a str, &'a str),
    Append,
    ToggleDelete(usize),
}

impl DataSession {
    /// Read a page in physical record order, starting at a zero-based offset.
    /// Deleted records are included and the session's selection is preserved.
    pub fn browse_page(
        &self,
        alias: &str,
        start: usize,
        page_size: usize,
    ) -> Result<BrowsePage, String> {
        let (area, writable) = {
            let data = self.lock();
            let number = data
                .alias_number(alias)
                .ok_or_else(|| format!("unknown table alias {alias}"))?;
            let area = &data.areas[&number];
            (
                area.clone(),
                browse_writable(area, data.transaction_level()),
            )
        };
        let fields = area
            .table
            .fields
            .iter()
            .map(|field| BrowseField {
                name: field.name.clone(),
                kind: char::from(field.kind),
                width: u8::try_from(field.width).expect("DBF descriptor width is one byte"),
                decimals: field.decimals,
            })
            .collect();
        let mut rows = Vec::new();
        let mut bytes_left = super::MAX_TABLE_INPUT_BYTES;
        let records = area.table.records().skip(start).take(page_size);
        for (offset, record) in records.enumerate() {
            let position = start + offset;
            let values = area
                .table
                .fields
                .iter()
                .map(|field| {
                    let value = browse_value(&area, position, &record, field)?;
                    bytes_left = bytes_left
                        .checked_sub(value.as_ref().map_or(0, String::len))
                        .and_then(|left| left.checked_sub(size_of::<Option<String>>()))
                        .ok_or("browse page size limit exceeded")?;
                    Ok::<_, String>(value)
                })
                .collect::<Result<Vec<_>, _>>()?;
            rows.push(BrowseRow {
                recno: position + 1,
                deleted: record.deleted,
                values,
            });
        }
        let path = area
            .disk
            .as_ref()
            .filter(|disk| !disk.path.as_os_str().is_empty())
            .map(|disk| disk.path.clone())
            .or_else(|| area.path.map(PathBuf::from));
        Ok(BrowsePage {
            alias: area.alias.expect("area was resolved by alias"),
            path,
            writable,
            start,
            page_size,
            total: area.table.record_count,
            fields,
            rows,
        })
    }

    /// Ensure a workspace DBF file is open as a writable disk-backed work area
    /// (loading its structural CDX if present) and return its alias.
    pub fn ensure_writable_alias(
        &self,
        path: &std::path::Path,
        relative: &str,
    ) -> Result<String, String> {
        let canonical = path.canonicalize().map_err(|err| err.to_string())?;
        let (number, alias, area_snapshot, needs_cdx) = {
            let mut data = self.lock();
            if let Some((&num, existing)) = data.areas.iter().find(|(_, area)| {
                area.disk
                    .as_ref()
                    .is_some_and(|disk| disk.path == canonical && disk.writable)
            }) && let Some(alias) = &existing.alias
            {
                let needs = existing.table.table_flags & 1 != 0
                    && !existing.indexes.iter().any(|idx| idx.compound);
                if !needs {
                    return Ok(alias.clone());
                }
                (num, alias.clone(), existing.clone(), true)
            } else {
                let bytes = crate::data_session::storage::read(&canonical)?;
                let table = dbf::Table::parse(&bytes)
                    .map_err(|error| format!("invalid DBF: {error}"))?
                    .into_owned();
                let disk = DiskTable::open(canonical.clone(), bytes, true)?;
                let base = std::path::Path::new(relative)
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or("TABLE")
                    .to_ascii_uppercase();
                let mut alias = base.clone();
                let mut suffix = 2usize;
                while data.alias_number(&alias).is_some() {
                    alias = format!("{base}_{suffix}");
                    suffix += 1;
                }
                let number = data.free_number();
                let mut area = WorkArea::new(Some(alias.clone()), table, data.deleted);
                area.path = Some(relative.to_owned());
                area.disk = Some(disk);
                let needs = area.table.table_flags & 1 != 0;
                let snapshot = area.clone();
                data.areas.insert(number, area);
                (number, alias, snapshot, needs)
            }
        };
        if needs_cdx {
            let program = syntax::parse("").map_err(|error| error.to_string())?;
            let indexes = CommandSession::with_data_session(self.clone())
                .with_runtime(
                    "",
                    &program,
                    None,
                    None,
                    &mut std::io::sink(),
                    None,
                    |runtime| runtime.open_indexes(number, Arc::new(area_snapshot), 1),
                )
                .map_err(|error| error.message().to_owned())?;
            let mut data = self.lock();
            if let Some(area) = data.areas.get_mut(&number) {
                area.indexes = indexes;
            }
        }
        Ok(alias)
    }

    /// Update a field in a one-based physical record and publish the change.
    /// Use `.NULL.` to clear a nullable field to NULL.
    pub fn edit_cell(
        &mut self,
        alias: &str,
        recno: usize,
        field_name: &str,
        raw_value: &str,
    ) -> Result<(), String> {
        self.browse_edit(alias, BrowseEdit::Cell(recno, field_name, raw_value))
            .map(drop)
    }

    /// Append a blank record and return its one-based physical record number.
    pub fn append_blank_in(&mut self, alias: &str) -> Result<usize, String> {
        self.browse_edit(alias, BrowseEdit::Append)
    }

    /// Toggle the deletion mark of a one-based physical record and publish it.
    pub fn toggle_delete_in(&mut self, alias: &str, recno: usize) -> Result<bool, String> {
        self.browse_edit(alias, BrowseEdit::ToggleDelete(recno))
            .map(|deleted| deleted != 0)
    }

    fn browse_edit(&self, alias: &str, edit: BrowseEdit<'_>) -> Result<usize, String> {
        let number = self
            .lock()
            .alias_number(alias)
            .ok_or_else(|| format!("unknown table alias {alias}"))?;
        let program = syntax::parse("").map_err(|error| error.to_string())?;
        CommandSession::with_data_session(self.clone())
            .with_runtime(
                "",
                &program,
                None,
                None,
                &mut std::io::sink(),
                None,
                |runtime| runtime.edit_area(number, Edit::Browse(alias, edit), 1),
            )
            .map_err(|error| error.message().to_owned())
    }
}

pub(super) fn browse_writable(area: &WorkArea, transaction_level: usize) -> bool {
    area.disk.as_ref().is_some_and(|disk| {
        disk.writable && (transaction_level == 0 || disk.path.as_os_str().is_empty())
    }) && area.table.marker == 0x30
        && area.buffered.is_none()
        && (area.table.table_flags & 1 == 0 || area.indexes.iter().any(|index| index.compound))
}

fn browse_value(
    area: &WorkArea,
    position: usize,
    record: &Record<'_>,
    field: &Field,
) -> Result<Option<String>, String> {
    let value = record.value(field).map_err(|error| error.to_string())?;
    Ok(match (field.kind, value) {
        (_, dbf::Value::Null | dbf::Value::Logical(None)) => None,
        (_, dbf::Value::Currency(units)) => Some(xml_cursor::currency_text(units)),
        (b'N' | b'F', dbf::Value::Bytes(raw)) => Some(
            std::str::from_utf8(raw)
                .map_err(|error| error.to_string())?
                .trim_ascii()
                .to_owned(),
        ),
        (b'D', dbf::Value::Bytes(raw)) => {
            let date = raw
                .try_into()
                .ok()
                .and_then(VfpDate::from_prg_bytes)
                .ok_or_else(|| format!("invalid date in {}", field.name))?;
            Some(if date.is_blank() {
                String::new()
            } else {
                format!("{:04}-{:02}-{:02}", date.year, date.month, date.day)
            })
        }
        (b'G' | b'P', _) => Some(String::new()),
        _ => {
            let value = field_value(area, position, field, 1)
                .map_err(|error| error.message().to_owned())?;
            match value {
                Value::Character(text) if field.kind == b'C' => {
                    Some(text.trim_end_matches(' ').to_owned())
                }
                _ => Some(report::display_value(&value)),
            }
        }
    })
}

pub(super) fn write_browse_cell(
    editor: &mut Editor,
    row: usize,
    name: &str,
    raw: &str,
    snapshot: &DiskTable,
    memo: &mut Option<Vec<u8>>,
) -> Result<(), String> {
    let field = editor.field(name)?;
    let text = raw.trim();
    let text_field = matches!(field.kind, b'C' | b'M');
    if text.eq_ignore_ascii_case(".NULL.") || !text_field && text.eq_ignore_ascii_case("NULL") {
        return editor.set_null(row, name);
    }
    let invalid = || format!("invalid value for {name}");
    let value = match field.kind {
        b'C' => return editor.set(row, name, &encode_field_text(snapshot, raw)?, false),
        b'M' => Value::Character(Arc::from(raw)),
        b'N' | b'F' if text.is_empty() => return editor.set(row, name, &[], true),
        b'I' | b'N' | b'F' | b'B' => {
            let number = if text.is_empty() {
                0.0
            } else {
                text.parse::<f64>().map_err(|_| invalid())?
            };
            if !number.is_finite() {
                return Err(invalid());
            }
            Value::Number(number)
        }
        b'Y' => Value::Currency(if text.is_empty() {
            0
        } else {
            commands::parse_currency(text)?
        }),
        b'L' => Value::Logical(match text.to_ascii_uppercase().as_str() {
            ".T." | "T" | "TRUE" | "1" => true,
            ".F." | "F" | "FALSE" | "0" | "" => false,
            _ => return Err(invalid()),
        }),
        b'D' => Value::Date(browse_date(text).ok_or_else(invalid)?),
        _ => {
            return Err(format!(
                "field type does not support cell editing for {name}"
            ));
        }
    };
    write_value(editor, row, name, value, snapshot, memo)
}

fn browse_date(text: &str) -> Option<[u8; 8]> {
    let bytes = match text.as_bytes() {
        [] => *b"        ",
        [a, b, c, d, b'-', e, f, b'-', g, h] => [*a, *b, *c, *d, *e, *f, *g, *h],
        bytes => bytes.try_into().ok()?,
    };
    VfpDate::from_prg_bytes(bytes).map(|_| bytes)
}
