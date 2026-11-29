//! SELECT and scoped SQL mutations over Visual FoxPro tables.

mod execution;
mod parser;

pub use crate::prg::sql_mutation::Mutation;

use std::collections::HashMap;
use std::error::Error;
use std::fmt;
use std::sync::Arc;

use crate::data_session::{DataSession, EngineBehavior};

use crate::dbf;

const MAX_CELLS: usize = 2_000_000;
const MAX_TEXT_BYTES: usize = 32 * 1024 * 1024;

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

pub struct Select(parser::Query);

impl Select {
    pub fn parse(source: &str) -> Result<Self, SqlError> {
        parser::parse(source).map(Self).map_err(SqlError)
    }

    /// The optional destination of a SELECT embedded in a PRG.
    pub fn cursor_alias(&self) -> Option<&str> {
        self.0.cursor.as_deref()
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

    pub(crate) fn table_sources(&self) -> Vec<(Option<&str>, &str)> {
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
        collect(&self.0.from, &mut tables);
        tables
    }

    /// Execute with SET DELETED OFF.
    pub fn execute(&self, catalog: &Catalog) -> Result<Relation, SqlError> {
        self.execute_with_settings(catalog, false, EngineBehavior::V90)
    }

    /// Execute using the session's SET DELETED setting at query start.
    pub fn execute_in_session(
        &self,
        catalog: &Catalog,
        data: &DataSession,
    ) -> Result<Relation, SqlError> {
        let (deleted, behavior) = data.sql_settings();
        self.execute_with_settings(catalog, deleted, behavior)
    }

    fn execute_with_settings(
        &self,
        catalog: &Catalog,
        deleted: bool,
        behavior: EngineBehavior,
    ) -> Result<Relation, SqlError> {
        let tables = catalog.materialize(self.tables(), deleted)?;
        execution::execute(&self.0, &tables, behavior).map_err(SqlError)
    }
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
