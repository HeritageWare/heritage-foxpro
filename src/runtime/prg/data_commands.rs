//! PRG data commands operating on the current work area and its disk snapshot.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;

use crate::data_session::{
    DataSession, TableUpdate, file_alias,
    storage::{DiskTable, read},
};
use crate::{dbf, sql};

use super::syntax::{Expr, FieldDefinition, Value};
use super::{Error, Runtime, Table, decode_windows_1252, encode_windows_1252, finite, truth};

pub(super) struct ScanRow {
    pub(super) area: u16,
    pub(super) position: usize,
    pub(super) image: Arc<super::WorkArea>,
}

pub(super) enum Edit<'a> {
    Append,
    Replace(&'a [(String, Expr)], Option<&'a Expr>),
    Mark(bool, Option<&'a Expr>),
    Pack,
}

impl Runtime<'_, '_, '_> {
    pub(super) fn data_path(
        &mut self,
        name: &str,
        extension: &str,
        create: bool,
        line: usize,
    ) -> Result<Option<PathBuf>, Error> {
        let result = if let Some(host) = self.host.as_deref_mut() {
            host.data_path(name, extension, &self.program.name, create)
        } else if let Some(files) = &self.files {
            files.data_path(name, extension, create).map(Some)
        } else {
            Ok(None)
        };
        result.map_err(|message| Error::new(line, message))
    }

    pub(super) fn create_table(
        &mut self,
        path: &Expr,
        fields: &[FieldDefinition],
        line: usize,
    ) -> Result<(), Error> {
        let Value::Character(path) = self.eval(path)? else {
            return Err(Error::new(line, "table name must be character data"));
        };
        if self.scan.is_some() {
            return Err(Error::new(
                line,
                "a record expression cannot create a table",
            ));
        }
        let file = self
            .data_path(&path, "dbf", true, line)?
            .ok_or_else(|| Error::new(line, "CREATE TABLE requires a scoped data directory"))?;
        let alias = file_alias(&path);
        let fields = fields
            .iter()
            .map(|field| (field.name.as_str(), field.kind, field.width, field.decimals))
            .collect::<Vec<_>>();
        let (bytes, memo) = dbf::create(&fields).map_err(|message| Error::new(line, message))?;
        let table = Table::parse(&bytes)
            .map_err(|err| Error::new(line, err.to_string()))?
            .into_owned();
        let mut data = self.data.lock();
        let number = data.active;
        data.validate_insert(number, Some(&alias), &table)
            .map_err(|message| Error::new(line, message))?;
        let disk =
            DiskTable::create(file, bytes, memo).map_err(|message| Error::new(line, message))?;
        let display = if PathBuf::from(path.as_ref()).extension().is_some() {
            path.to_string()
        } else {
            format!("{path}.dbf")
        };
        data.insert(number, Some(alias), table, Some(display))
            .map_err(|message| Error::new(line, message))?;
        data.areas
            .get_mut(&number)
            .expect("table was inserted")
            .disk = Some(disk);
        Ok(())
    }

    pub(super) fn edit_table(&mut self, edit: Edit<'_>, line: usize) -> Result<(), Error> {
        let fail = |message: String| Error::new(line, message);
        let (number, snapshot, image, hide_deleted) = {
            let mut data = self.data.lock();
            let number = data.active;
            let hide_deleted = data.deleted;
            let area = Self::work_area(&mut data, line, "table editing")?;
            let snapshot = area
                .disk
                .clone()
                .filter(|disk| disk.writable)
                .ok_or_else(|| {
                    Error::new(
                        line,
                        "editing requires a writable DBF in a scoped data directory",
                    )
                })?;
            (number, snapshot, Arc::new(area.clone()), hide_deleted)
        };
        if self.scan.is_some() {
            return Err(Error::new(
                line,
                "a record expression cannot write to a table",
            ));
        }
        if image.table.table_flags & 1 != 0 && image.indexes.iter().all(|index| !index.compound) {
            return Err(Error::new(
                line,
                "editing requires the structural CDX to be open",
            ));
        }
        let count = image.table.record_count;
        let position = image.position;
        let mut editor = dbf::Editor::new(snapshot.bytes.to_vec()).map_err(fail)?;
        let mut memo = None;
        let mut next = position;
        match edit {
            Edit::Append => next = editor.append_blank().map_err(fail)?,
            Edit::Pack => editor.pack(),
            Edit::Mark(_, _) | Edit::Replace(_, _) => {
                let (condition, recall) = match edit {
                    Edit::Replace(_, condition) => (condition, false),
                    Edit::Mark(deleted, condition) => (condition, !deleted),
                    _ => unreachable!(),
                };
                let rows = if condition.is_some() {
                    0..count
                } else {
                    position..(position + 1).min(count)
                };
                for row in rows {
                    self.step(line)?;
                    if condition.is_some() && hide_deleted && !recall && image.table.deleted_at(row)
                    {
                        continue;
                    }
                    let previous = self.scan.replace(ScanRow {
                        area: number,
                        position: row,
                        image: Arc::clone(&image),
                    });
                    let result = (|| {
                        if let Some(condition) = condition
                            && !truth(&self.eval(condition)?, line)?
                        {
                            return Ok(());
                        }
                        match edit {
                            Edit::Replace(fields, _) => {
                                for (name, expr) in fields {
                                    let value = self.eval(expr)?;
                                    write_value(
                                        &mut editor,
                                        row,
                                        name,
                                        value,
                                        &snapshot,
                                        &mut memo,
                                    )
                                    .map_err(fail)?;
                                }
                            }
                            Edit::Mark(deleted, _) => editor.mark(row, deleted).map_err(fail)?,
                            _ => unreachable!(),
                        }
                        Ok::<_, Error>(())
                    })();
                    self.scan = previous;
                    result?;
                }
            }
        }
        let bytes = editor.finish();
        let memo = memo.map(Arc::from).or_else(|| snapshot.memo.clone());
        let mut indexes = Arc::clone(&image.indexes);
        if !indexes.is_empty() {
            let mut updated = super::WorkArea::new(
                image.alias.clone(),
                Table::parse(&bytes)
                    .map_err(|error| Error::new(line, error.to_string()))?
                    .into_owned(),
                hide_deleted,
            );
            updated.disk = Some(DiskTable {
                memo: memo.clone(),
                ..snapshot.clone()
            });
            indexes = self
                .rebuild_indexes(number, Arc::new(updated), &indexes, line)?
                .into();
        }
        let mut data = self.data.lock();
        if data
            .areas
            .get(&number)
            .is_none_or(|area| !Arc::ptr_eq(&area.indexes, &image.indexes))
        {
            return Err(Error::new(line, "indexes changed during editing"));
        }
        data.update_disk(
            number,
            &snapshot,
            TableUpdate {
                bytes,
                memo,
                position: next,
                packed: matches!(edit, Edit::Pack),
                indexes,
            },
        )
        .map_err(fail)
    }

    pub(super) fn select_cursor(&mut self, source: &str, line: usize) -> Result<(), Error> {
        let sql_error = |error: sql::SqlError| Error::new(line, error.to_string());
        let query = sql::Select::parse(source).map_err(sql_error)?;
        let alias = query
            .cursor_alias()
            .ok_or_else(|| Error::new(line, "expected INTO CURSOR"))?;
        let mut catalog = sql::Catalog::default();
        for name in query.tables() {
            if let Some(table) = self.data.table(name) {
                catalog.insert_table(None, name, table).map_err(sql_error)?;
            } else {
                let bytes = if let Some(path) = self.data_path(name, "dbf", false, line)? {
                    read(&path)
                } else {
                    self.host
                        .as_deref_mut()
                        .ok_or_else(|| Error::new(line, format!("unknown table {name}")))?
                        .read_table_from(name, &self.program.name)
                }
                .map_err(|message| Error::new(line, message))?;
                catalog.insert_dbf(None, name, &bytes).map_err(sql_error)?;
            }
        }
        let relation = query
            .execute_in_session(&catalog, &self.data)
            .map_err(sql_error)?;
        let count = relation.rows.len();
        materialize(&self.data, alias, relation).map_err(|message| Error::new(line, message))?;
        self.store("_TALLY", Value::Number(count as f64));
        Ok(())
    }
}

fn write_value(
    editor: &mut dbf::Editor,
    row: usize,
    name: &str,
    value: Value,
    snapshot: &DiskTable,
    memo: &mut Option<Vec<u8>>,
) -> Result<(), String> {
    let field = editor.field(name)?;
    let encode = |text: &str| {
        let mark = snapshot.bytes[29];
        match (mark, Table::parse_code_page(mark)) {
            (0 | 3, _) => encode_windows_1252(text).ok_or("text requires Windows-1252".to_owned()),
            (_, Some(page)) => crate::text::CodePage::try_from(page)
                .and_then(|page| page.encode(text))
                .map_err(|err| err.to_string()),
            _ => Err("unsupported DBF code page".into()),
        }
    };
    match (field.kind, value) {
        (_, Value::Null) => editor.set_null(row, name),
        (b'C', Value::Character(text)) => {
            let mut bytes = encode(&text)?;
            bytes.truncate(field.width);
            editor.set(row, name, &bytes, false)
        }
        (b'N' | b'F', Value::Number(number)) => {
            let value = format!("{number:.precision$}", precision = field.decimals as usize);
            editor.set(row, name, value.as_bytes(), true)
        }
        (b'L', Value::Logical(value)) => {
            editor.set(row, name, if value { b"T" } else { b"F" }, false)
        }
        (b'D', Value::Date(value)) => editor.set(row, name, &value, false),
        (b'M', Value::Character(text)) if field.flags() & 4 == 0 => {
            let pointer = if text.is_empty() {
                [0; 4]
            } else {
                let prior = snapshot.memo.as_deref().ok_or("missing FPT memo file")?;
                let memo = memo.get_or_insert_with(|| prior.to_vec());
                let bytes = encode(&text)?;
                if bytes.len() > 1024 * 1024 {
                    return Err("memo text limit exceeded".into());
                }
                dbf::append_memo(memo, &bytes)?
            };
            editor.set(row, name, &pointer, false)
        }
        _ => Err(format!("replacement has an incompatible type for {name}")),
    }
}

fn materialize(data: &DataSession, alias: &str, relation: sql::Relation) -> Result<(), String> {
    let names = (0..relation.columns.len())
        .map(|index| format!("COL{}", index + 1))
        .collect::<Vec<_>>();
    let columns = relation
        .columns
        .iter()
        .zip(&names)
        .map(|(column, name)| {
            let (kind, width, scale) = match column.kind {
                b'I' | b'N' | b'F' => (b'N', 42, 4),
                kind => (
                    kind,
                    u8::try_from(column.width).map_err(|_| "cursor field width exceeded")?,
                    0,
                ),
            };
            Ok((name.as_str(), kind, width, scale))
        })
        .collect::<Result<Vec<_>, &str>>()?;
    let nulls = relation
        .columns
        .iter()
        .map(|column| column.nullable)
        .collect::<Vec<_>>();
    let (bytes, _) = dbf::create_with_nullable(&columns, &nulls)?;
    let mut editor = dbf::Editor::new(bytes)?;
    for values in relation.rows {
        let row = editor.append_blank()?;
        for (name, value) in names.iter().zip(values) {
            match value {
                sql::Value::Null => editor.set_null(row, name)?,
                sql::Value::Text(bytes) => editor.set(row, name, &bytes, false)?,
                sql::Value::Logical(flag) => {
                    editor.set(row, name, if flag { b"T" } else { b"F" }, false)?
                }
                sql::Value::Date(date) => editor.set(row, name, &date, false)?,
                sql::Value::Currency(amount) => {
                    editor.set(row, name, &amount.to_le_bytes(), false)?
                }
                sql::Value::Number(amount) => {
                    let magnitude = amount.unsigned_abs();
                    let sign = if amount < 0 { "-" } else { "" };
                    let rendered =
                        format!("{sign}{}.{:04}", magnitude / 10_000, magnitude % 10_000);
                    editor.set(row, name, rendered.as_bytes(), true)?;
                }
            }
        }
    }
    let bytes = editor.finish();
    let mut table = Table::parse(&bytes).map_err(|err| err.to_string())?;
    for (field, column) in table.fields.iter_mut().zip(relation.columns) {
        field.name = column.name;
    }
    let mut state = data.lock();
    let number = state
        .alias_number(alias)
        .unwrap_or_else(|| state.free_number());
    if state
        .areas
        .get(&number)
        .is_some_and(|area| area.path.is_some())
    {
        return Err(format!("cursor alias {alias} is already used by a table"));
    }
    state.insert(number, Some(alias.to_owned()), table, None)?;
    state.active = number;
    Ok(())
}

pub(super) fn field_value(
    area: &super::WorkArea,
    position: usize,
    field: &dbf::Field,
    line: usize,
) -> Result<Value, Error> {
    let Some(record) = area.table.record(position) else {
        return Ok(Value::Null);
    };
    let fail = |message: &str| Error::new(line, message);
    let value = record
        .value(field)
        .map_err(|error| Error::new(line, error.to_string()))?;
    Ok(match value {
        dbf::Value::Null | dbf::Value::Logical(None) => Value::Null,
        dbf::Value::Logical(Some(value)) => Value::Logical(value),
        dbf::Value::Integer(value) => Value::Number(f64::from(value)),
        dbf::Value::Currency(value) => Value::Number(value as f64 / 10_000.0),
        dbf::Value::Bytes(raw) if field.kind == b'C' => {
            let text = match area.table.code_page() {
                Some(1252) => decode_windows_1252(raw),
                None if area.table.code_page_mark == 0 => decode_windows_1252(raw),
                Some(page) => crate::text::CodePage::try_from(page)
                    .and_then(|page| page.decode(raw))
                    .map_err(|err| Error::new(line, err.to_string()))?,
                None => return Err(fail("unsupported DBF code page")),
            };
            Value::Character(text.into())
        }
        dbf::Value::Bytes(raw) if field.kind == b'M' => {
            let memo = area
                .disk
                .as_ref()
                .and_then(|disk| disk.memo.as_deref())
                .unwrap_or_default();
            Value::Character(dbf::read_memo(memo, raw).map_err(fail)?.into())
        }
        dbf::Value::Bytes(raw) if field.kind == b'D' => {
            Value::Date(raw.try_into().map_err(|_| fail("invalid Date width"))?)
        }
        dbf::Value::Bytes(raw) if matches!(field.kind, b'N' | b'F') => {
            let text = std::str::from_utf8(raw)
                .map_err(|err| Error::new(line, err.to_string()))?
                .trim_ascii();
            if text.is_empty() {
                Value::Number(0.0)
            } else {
                let number = text
                    .parse::<f64>()
                    .map_err(|err| Error::new(line, err.to_string()))?;
                finite(number, line)?
            }
        }
        _ => {
            return Err(Error::new(
                line,
                format!("unsupported PRG field type for {}", field.name),
            ));
        }
    })
}

pub(super) fn date_literal(text: &str) -> Option<[u8; 8]> {
    let [year, month, day] = text.split('-').collect::<Vec<_>>().try_into().ok()?;
    if (year.len(), month.len(), day.len()) != (4, 2, 2)
        || ![year, month, day]
            .iter()
            .all(|part| part.bytes().all(|byte| byte.is_ascii_digit()))
    {
        return None;
    }
    let y: u16 = year.parse().ok()?;
    let m: usize = month.parse::<usize>().ok()?.checked_sub(1)?;
    let d: u8 = day.parse().ok()?;
    let leap = y.is_multiple_of(4) && (!y.is_multiple_of(100) || y.is_multiple_of(400));
    let limit = *[
        31,
        if leap { 29 } else { 28 },
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ]
    .get(m)?;
    if y == 0 || !(1..=limit).contains(&d) {
        return None;
    }
    format!("{year}{month}{day}").into_bytes().try_into().ok()
}

pub(super) fn routine_names(runtime: &Runtime<'_, '_, '_>) -> HashSet<String> {
    runtime.program.routines.keys().cloned().collect()
}
