//! SELECT and scoped SQL mutations over Visual FoxPro tables.
//!
//! Trailing clauses and TOP limits follow the published Visual FoxPro 9 SP2
//! [SELECT clauses], with independently authored test fixtures.
//!
//! [SELECT clauses]: https://www.vfphelp.com/help/_5wn12pep5.htm

mod execution;
mod parser;

pub use crate::prg::sql_mutation::Mutation;

use std::collections::{HashMap, HashSet};
use std::error::Error;
use std::fmt;
use std::sync::Arc;

use crate::data_session::{DataSession, EngineBehavior};

use crate::dbf;
use crate::prg::stdlib::arrays::{ArrayValue, VfpArray};
use crate::prg::stdlib::math_date::{VfpDate, VfpDateTime};
use crate::text::decode_windows_1252;

const MAX_CELLS: usize = 2_000_000;
const MAX_TEXT_BYTES: usize = 32 * 1024 * 1024;

type VariableLookup<'a> = dyn Fn(&str) -> Option<ArrayValue> + 'a;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Column {
    pub name: String,
    pub kind: u8,
    pub width: usize,
    pub scale: u8,
    pub nullable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Value {
    Null,
    /// Character bytes, or YYYYMMDDHHMMSSmmm bytes in a DateTime column.
    Text(Vec<u8>),
    /// A decimal number in units of 1/10,000.
    Number(i128),
    /// A Visual FoxPro Currency value in units of 1/10,000.
    Currency(i64),
    Logical(bool),
    Date([u8; 8]),
}

#[derive(Debug, Clone)]
pub struct Relation {
    pub columns: Vec<Column>,
    pub rows: Vec<Vec<Value>>,
}

impl Relation {
    /// Encode a result as a free DBF. Field names are shortened to fit its descriptors.
    pub fn to_dbf(&self) -> Result<Vec<u8>, SqlError> {
        let mut used = HashSet::new();
        let names = self
            .columns
            .iter()
            .map(|column| {
                let base = column
                    .name
                    .chars()
                    .map(|ch| {
                        if ch.is_ascii_alphanumeric() || ch == '_' {
                            ch
                        } else {
                            '_'
                        }
                    })
                    .collect::<String>();
                let root = if base.is_empty() || base.starts_with(|ch: char| ch.is_ascii_digit()) {
                    format!("_{base}")
                } else {
                    base
                };
                let mut name = root[..root.len().min(10)].to_ascii_uppercase();
                let mut suffix = 1;
                while !used.insert(name.clone()) {
                    let suffix_text = format!("_{suffix}");
                    let width = root.len().min(10 - suffix_text.len());
                    name = format!("{}{suffix_text}", root[..width].to_ascii_uppercase());
                    suffix += 1;
                }
                name
            })
            .collect::<Vec<_>>();
        self.dbf_bytes(&names).map_err(SqlError)
    }

    /// Install an independently materialized result in the session's work areas.
    pub fn bind_cursor(&self, data: &DataSession, alias: &str) -> Result<(), SqlError> {
        let names = (1..=self.columns.len())
            .map(|index| format!("COL{index}"))
            .collect::<Vec<_>>();
        let bytes = self.dbf_bytes(&names).map_err(SqlError)?;
        let mut table = dbf::Table::parse(&bytes).map_err(|error| SqlError(error.to_string()))?;
        for (field, column) in table.fields.iter_mut().zip(&self.columns) {
            field.name.clone_from(&column.name);
        }
        data.bind(alias, table).map_err(SqlError)
    }

    fn dbf_bytes(&self, names: &[String]) -> Result<Vec<u8>, String> {
        let fields = self
            .columns
            .iter()
            .zip(names)
            .map(|(column, name)| {
                let kind = if column.kind == b'V' {
                    b'C'
                } else {
                    column.kind
                };
                let width = u8::try_from(column.width).map_err(|_| {
                    format!(
                        "SQL result field {} exceeds the DBF width limit",
                        column.name
                    )
                })?;
                Ok((name.as_str(), kind, width, column.scale))
            })
            .collect::<Result<Vec<_>, String>>()?;
        let mut nullable = self
            .columns
            .iter()
            .map(|column| column.nullable)
            .collect::<Vec<_>>();
        for row in &self.rows {
            if row.len() != fields.len() {
                return Err("SQL result row width differs from its columns".into());
            }
            for (nullable, value) in nullable.iter_mut().zip(row) {
                *nullable |= matches!(value, Value::Null);
            }
        }
        let (bytes, _) = dbf::create_with_nullable(&fields, &nullable)?;
        let mut editor = dbf::Editor::new(bytes)?;
        for values in &self.rows {
            let row = editor.append_blank()?;
            for (&(name, kind, _, scale), value) in fields.iter().zip(values) {
                match (kind, value) {
                    (_, Value::Null) => editor.set_null(row, name)?,
                    (b'C', Value::Text(bytes)) => editor.set(row, name, bytes, false)?,
                    (b'L', Value::Logical(flag)) => {
                        editor.set(row, name, if *flag { b"T" } else { b"F" }, false)?
                    }
                    (b'D', Value::Date(date)) => editor.set(row, name, date, false)?,
                    (b'T', Value::Text(bytes)) => {
                        editor.set(row, name, &datetime_to_dbf(bytes)?, false)?
                    }
                    (b'Y', Value::Currency(units)) => {
                        editor.set(row, name, &units.to_le_bytes(), false)?
                    }
                    (b'I', Value::Number(units)) => {
                        let integer = i32::try_from(units / 10_000)
                            .map_err(|_| "SQL result Integer overflow")?;
                        editor.set(row, name, &integer.to_le_bytes(), false)?;
                    }
                    (b'N' | b'F', Value::Number(units)) => {
                        editor.set(row, name, format_number(*units, scale).as_bytes(), true)?
                    }
                    _ => {
                        return Err(format!(
                            "SQL result value is incompatible with field {name}"
                        ));
                    }
                }
            }
        }
        Ok(editor.finish())
    }

    /// Capture nonempty results in a VFP array. Empty results leave the target alone.
    pub fn to_array(&self) -> Result<Option<VfpArray>, SqlError> {
        if self.rows.is_empty() {
            return Ok(None);
        }
        let columns = self.columns.len();
        if columns == 0 || self.rows.iter().any(|row| row.len() != columns) {
            return Err(SqlError(
                "SQL result row width differs from its columns".into(),
            ));
        }
        let mut array = VfpArray::new(self.rows.len(), if columns == 1 { 0 } else { columns })
            .map_err(|error| SqlError(error.to_string()))?;
        for (index, value) in self.rows.iter().flatten().enumerate() {
            let value = match value {
                Value::Null => ArrayValue::Null,
                Value::Text(bytes) if self.columns[index % columns].kind == b'T' => {
                    let datetime = bytes
                        .get(..14)
                        .ok_or_else(|| SqlError("invalid SQL DateTime".into()))?;
                    ArrayValue::DateTime(datetime.try_into().expect("DateTime array width"))
                }
                Value::Text(bytes) => ArrayValue::Character(decode_windows_1252(bytes).into()),
                Value::Number(units) => ArrayValue::Number(*units as f64 / 10_000.0),
                Value::Currency(units) => ArrayValue::Currency(*units),
                Value::Logical(flag) => ArrayValue::Logical(*flag),
                Value::Date(date) => ArrayValue::Date(*date),
            };
            array
                .set_1d(index + 1, value)
                .map_err(|error| SqlError(error.to_string()))?;
        }
        Ok(Some(array))
    }
}

#[derive(Debug)]
pub struct SqlError(String);

impl fmt::Display for SqlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl Error for SqlError {}

#[derive(Debug, Default)]
pub struct Catalog {
    tables: HashMap<String, (Option<String>, Arc<dbf::Table<'static>>)>,
    cells: usize,
    input_bytes: usize,
}

impl Catalog {
    pub fn insert_dbf(
        &mut self,
        database: Option<&str>,
        name: &str,
        bytes: &[u8],
    ) -> Result<(), SqlError> {
        if bytes.len() > MAX_TEXT_BYTES {
            return Err(SqlError(format!("{name}: SQL input byte limit exceeded")));
        }
        let table =
            dbf::Table::parse(bytes).map_err(|error| SqlError(format!("{name}: {error}")))?;
        self.insert_table(database, name, Arc::new(table.into_owned()))
    }

    /// Add a parsed table, including an open work area's immutable table image.
    pub fn insert_table(
        &mut self,
        database: Option<&str>,
        name: &str,
        table: Arc<dbf::Table<'static>>,
    ) -> Result<(), SqlError> {
        let fail = |reason: &str| SqlError(format!("{name}: {reason}"));
        let name = name.to_ascii_uppercase();
        if self.tables.contains_key(&name) {
            return Err(fail("duplicate SQL table name"));
        }
        if table.code_page_mark != 0 && table.code_page() != Some(1252) {
            return Err(fail(
                "SQL currently requires Windows-1252 or an unmarked table",
            ));
        }
        let cells = table
            .record_count
            .checked_mul(table.fields.len())
            .and_then(|count| self.cells.checked_add(count))
            .filter(|&count| count <= MAX_CELLS)
            .ok_or_else(|| fail("SQL input cell limit exceeded"))?;
        let input_bytes = self
            .input_bytes
            .checked_add(table.storage_bytes())
            .filter(|&count| count <= MAX_TEXT_BYTES)
            .ok_or_else(|| fail("SQL input byte limit exceeded"))?;
        self.tables
            .insert(name, (database.map(str::to_ascii_uppercase), table));
        self.cells = cells;
        self.input_bytes = input_bytes;
        Ok(())
    }

    fn materialize(&self, names: Vec<&str>, deleted: bool) -> Result<QueryTables, SqlError> {
        let mut relations = HashMap::new();
        for name in names {
            let (database, table) = self
                .tables
                .get(name)
                .ok_or_else(|| SqlError(format!("unknown table {name}")))?;
            let relation = materialize(table, name, deleted)?;
            relations.insert(name.to_owned(), (database.clone(), relation));
        }
        Ok(QueryTables(relations))
    }
}

fn materialize(table: &dbf::Table<'_>, name: &str, deleted: bool) -> Result<Relation, SqlError> {
    let fail = |reason: &str| SqlError(format!("{name}: {reason}"));
    let columns = table
        .fields
        .iter()
        .map(|field| Column {
            name: field.name.to_ascii_uppercase(),
            kind: field.kind,
            width: field.width,
            scale: field.decimals,
            nullable: field.nullable(),
        })
        .collect();
    let mut rows = Vec::new();
    for record in table.records().filter(|record| !deleted || !record.deleted) {
        let mut values = Vec::with_capacity(table.fields.len());
        for field in &table.fields {
            let raw = record
                .value(field)
                .map_err(|error| fail(&error.to_string()))?;
            let value = match raw {
                dbf::Value::Null => Value::Null,
                dbf::Value::Bytes(raw) => match field.kind {
                    b'N' | b'F' => Value::Number(
                        decimal(raw)
                            .map_err(|reason| fail(&format!("{}: {reason}", field.name)))?,
                    ),
                    b'D' => Value::Date(raw.try_into().map_err(|_| fail("invalid Date width"))?),
                    b'T' => Value::Text(datetime_from_dbf(raw).map_err(fail)?),
                    _ => Value::Text(raw.to_vec()),
                },
                dbf::Value::Integer(value) => Value::Number(i128::from(value) * 10_000),
                dbf::Value::Currency(value) => Value::Currency(value),
                dbf::Value::Logical(value) => value.map_or(Value::Null, Value::Logical),
            };
            values.push(value);
        }
        rows.push(values);
    }
    Ok(Relation { columns, rows })
}

pub(super) struct QueryTables(HashMap<String, (Option<String>, Relation)>);

impl QueryTables {
    pub(super) fn lookup(&self, database: Option<&str>, name: &str) -> Result<&Relation, String> {
        let (actual_database, relation) = self
            .0
            .get(name)
            .ok_or_else(|| format!("unknown table {name}"))?;
        if let Some(database) = database
            && actual_database.as_deref() != Some(database)
        {
            return Err(format!("unknown table {database}!{name}"));
        }
        Ok(relation)
    }
}

/// The named destination of a SELECT result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Destination {
    Cursor(String),
    Table {
        file: String,
        database: Option<String>,
        name: Option<String>,
    },
    Array(String),
}

/// The display or file destination requested by a SELECT.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QueryOutput {
    Screen,
    File { file: String, additive: bool },
    Printer { prompt: bool },
}

/// Trailing SELECT clauses for hosts that present or store the result.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct QueryOptions {
    pub destination: Option<Destination>,
    pub output: Option<QueryOutput>,
    pub preference: Option<String>,
    pub no_console: bool,
    pub plain: bool,
    pub no_wait: bool,
    pub no_filter: bool,
    pub read_write: bool,
}

/// The result and routing information of a query run by a standalone host.
pub struct QueryResult {
    pub relation: Relation,
    pub options: QueryOptions,
    /// The name and contents of a populated INTO ARRAY destination.
    pub array: Option<(String, VfpArray)>,
}

impl std::ops::Deref for QueryResult {
    type Target = Relation;

    fn deref(&self) -> &Relation {
        &self.relation
    }
}

pub struct Select(parser::Query);

impl Select {
    pub fn parse(source: &str) -> Result<Self, SqlError> {
        parser::parse(source).map(Self).map_err(SqlError)
    }

    /// The optional destination of a SELECT embedded in a PRG.
    pub fn cursor_alias(&self) -> Option<&str> {
        match &self.options().destination {
            Some(Destination::Cursor(alias)) => Some(alias),
            _ => None,
        }
    }

    /// Host-facing options parsed from the final clauses.
    pub fn options(&self) -> &QueryOptions {
        &self.0.options
    }

    /// Collect the base table names needed to execute this SELECT.
    pub fn tables(&self) -> Vec<&str> {
        let mut tables = Vec::new();
        for (_, name) in self.table_sources() {
            if !tables.contains(&name) {
                tables.push(name);
            }
        }
        tables
    }

    /// Collect database qualifiers and base table names in source order.
    pub fn table_sources(&self) -> Vec<(Option<&str>, &str)> {
        fn collect<'a>(source: &'a parser::Source, tables: &mut Vec<(Option<&'a str>, &'a str)>) {
            match source {
                parser::Source::Table { name, database, .. } => {
                    let entry = (database.as_deref(), name.as_str());
                    if !tables.contains(&entry) {
                        tables.push(entry);
                    }
                }
                parser::Source::Join { left, right, .. } => {
                    collect(left, tables);
                    collect(right, tables);
                }
            }
        }
        let mut tables = Vec::new();
        collect(&self.0.first.from, &mut tables);
        for (_, operand) in &self.0.unions {
            collect(&operand.from, &mut tables);
        }
        tables
    }

    /// Execute with SET DELETED OFF.
    pub fn execute(&self, catalog: &Catalog) -> Result<Relation, SqlError> {
        self.execute_with_settings(catalog, false, EngineBehavior::V90, None)
    }

    /// Execute using the session's SET DELETED setting at query start.
    pub fn execute_in_session(
        &self,
        catalog: &Catalog,
        data: &DataSession,
    ) -> Result<Relation, SqlError> {
        let (deleted, behavior) = data.sql_settings();
        self.execute_with_settings(catalog, deleted, behavior, None)
    }

    pub(crate) fn execute_with_variables(
        &self,
        catalog: &Catalog,
        data: &DataSession,
        variables: &VariableLookup<'_>,
    ) -> Result<Relation, SqlError> {
        let (deleted, behavior) = data.sql_settings();
        self.execute_with_settings(catalog, deleted, behavior, Some(variables))
    }

    /// Execute a query and prepare its output for a host.
    pub fn execute_for_host(
        &self,
        catalog: &Catalog,
        data: &DataSession,
    ) -> Result<QueryResult, SqlError> {
        let relation = self.execute_in_session(catalog, data)?;
        let options = self.options().clone();
        let array = match &options.destination {
            Some(Destination::Array(name)) => {
                relation.to_array()?.map(|array| (name.clone(), array))
            }
            _ => None,
        };
        Ok(QueryResult {
            relation,
            options,
            array,
        })
    }

    fn execute_with_settings(
        &self,
        catalog: &Catalog,
        deleted: bool,
        behavior: EngineBehavior,
        variables: Option<&VariableLookup<'_>>,
    ) -> Result<Relation, SqlError> {
        let tables = catalog.materialize(self.tables(), deleted)?;
        execution::execute(&self.0, &tables, behavior, variables).map_err(SqlError)
    }
}

fn datetime_from_dbf(raw: &[u8]) -> Result<Vec<u8>, &'static str> {
    let bytes: [u8; 8] = raw.try_into().map_err(|_| "invalid DateTime width")?;
    let [day, time] = bytes
        .as_chunks::<4>()
        .0
        .try_into()
        .expect("DateTime field width");
    let date = VfpDate::from_julian_day(i32::from_le_bytes(day));
    let milliseconds = u32::from_le_bytes(time);
    let seconds = milliseconds / 1000;
    let datetime = date
        .and_then(|date| VfpDateTime::new(date, seconds))
        .ok_or("invalid DateTime value")?;
    if datetime.date.is_blank() {
        return Ok(vec![b' '; 17]);
    }
    let mut bytes = datetime
        .date
        .to_prg_bytes()
        .ok_or("invalid DateTime date")?
        .to_vec();
    bytes.extend_from_slice(
        format!(
            "{:02}{:02}{:02}{:03}",
            seconds / 3600,
            seconds / 60 % 60,
            seconds % 60,
            milliseconds % 1000
        )
        .as_bytes(),
    );
    Ok(bytes)
}

pub(crate) fn datetime_to_dbf(bytes: &[u8]) -> Result<[u8; 8], &'static str> {
    let bytes: &[u8; 17] = bytes.try_into().map_err(|_| "invalid SQL DateTime width")?;
    if bytes == &[b' '; 17] {
        return Ok([0; 8]);
    }
    let date = VfpDate::from_prg_bytes(bytes[..8].try_into().expect("DateTime date width"))
        .filter(|date| !date.is_blank())
        .and_then(VfpDate::to_julian_day)
        .ok_or("invalid SQL DateTime date")?;
    let parse = |range: std::ops::Range<usize>| {
        std::str::from_utf8(&bytes[range]).ok()?.parse::<u32>().ok()
    };
    let milliseconds = (|| {
        let (hour, minute, second, ms) = (
            parse(8..10)?,
            parse(10..12)?,
            parse(12..14)?,
            parse(14..17)?,
        );
        (hour < 24 && minute < 60 && second < 60 && ms < 1000)
            .then_some(((hour * 60 + minute) * 60 + second) * 1000 + ms)
    })()
    .ok_or("invalid SQL DateTime time")?;
    let mut raw = [0; 8];
    raw[..4].copy_from_slice(&date.to_le_bytes());
    raw[4..].copy_from_slice(&milliseconds.to_le_bytes());
    Ok(raw)
}

fn decimal(raw: &[u8]) -> Result<i128, &'static str> {
    let raw = std::str::from_utf8(raw)
        .map_err(|_| "non-ASCII decimal field")?
        .trim_matches(' ');
    if raw.is_empty() {
        return Ok(0);
    }
    let (magnitude, negative) = match raw.as_bytes()[0] {
        b'-' => (&raw[1..], true),
        b'+' => (&raw[1..], false),
        _ => (raw, false),
    };
    let (whole, fraction) = magnitude.split_once('.').unwrap_or((magnitude, ""));
    if (whole.is_empty() && fraction.is_empty())
        || fraction.len() > 4
        || !whole
            .bytes()
            .chain(fraction.bytes())
            .all(|byte| byte.is_ascii_digit())
    {
        return Err("unsupported decimal representation");
    }
    let value = whole
        .bytes()
        .chain(fraction.bytes())
        .chain(std::iter::repeat_n(b'0', 4 - fraction.len()))
        .try_fold(0_i128, |value, byte| {
            let digit = i128::from(byte - b'0');
            value
                .checked_mul(10)?
                .checked_add(if negative { -digit } else { digit })
        });
    value.ok_or("decimal field overflow")
}

fn format_number(units: i128, scale: u8) -> String {
    let magnitude = units.unsigned_abs();
    let sign = if units < 0 { "-" } else { "" };
    let whole = magnitude / 10_000;
    if scale == 0 {
        return format!("{sign}{whole}");
    }
    let fraction = format!("{:04}", magnitude % 10_000);
    let digits = usize::from(scale);
    let padding = digits.saturating_sub(4);
    format!(
        "{sign}{whole}.{}{:0>padding$}",
        &fraction[..digits.min(4)],
        ""
    )
}
