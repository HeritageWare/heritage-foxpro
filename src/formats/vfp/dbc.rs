//! Visual FoxPro database container object metadata.

use std::collections::HashMap;

use super::artifact::{number, text};
use crate::dbf::{self, Table, Value};

const MAX_OBJECTS: usize = 16_384;
const MAX_TEXT: usize = 16 * 1024 * 1024;

#[derive(Debug)]
pub struct Database {
    pub name: String,
    pub tables: Vec<DatabaseTable>,
    pub stored_procedures: String,
}

#[derive(Debug)]
pub struct DatabaseTable {
    pub name: String,
    pub file: Option<String>,
    pub record_rule: Option<String>,
    pub field_rules: HashMap<String, String>,
}

pub fn parse(bytes: &[u8], memo: &[u8]) -> Result<Database, String> {
    let table = Table::parse(bytes).map_err(|err| err.to_string())?;
    if table.record_count > MAX_OBJECTS {
        return Err("database object limit exceeded".into());
    }
    for name in ["OBJECTID", "PARENTID", "OBJECTTYPE", "OBJECTNAME"] {
        if !table
            .fields
            .iter()
            .any(|field| field.name.eq_ignore_ascii_case(name))
        {
            return Err(format!("missing database object field {name}"));
        }
    }
    let mut database = Database {
        name: String::new(),
        tables: Vec::new(),
        stored_procedures: String::new(),
    };
    let mut tables = HashMap::new();
    let mut fields = Vec::new();
    let mut text_left = MAX_TEXT;
    for row in table.records().filter(|row| !row.deleted) {
        let kind = text(&table, &row, memo, "OBJECTTYPE")?;
        let name = text(&table, &row, memo, "OBJECTNAME")?;
        let id = number(&table, &row, "OBJECTID")?;
        let parent = number(&table, &row, "PARENTID")?;
        if id.fract() != 0.0
            || parent.fract() != 0.0
            || !(0.0..=f64::from(i32::MAX)).contains(&id)
            || !(0.0..=f64::from(i32::MAX)).contains(&parent)
        {
            return Err("invalid database object ID".into());
        }
        let (id, parent) = (id as i32, parent as i32);
        let named_rule = text(&table, &row, memo, "RULEEXPR")?;
        let properties = if matches!(kind.to_ascii_lowercase().as_str(), "table" | "field") {
            read_properties(&table, &row, memo)?
        } else {
            HashMap::new()
        };
        let rule = if named_rule.is_empty() {
            properties.get(&PROPERTY_RULE_EXPRESSION).cloned()
        } else {
            Some(named_rule)
        };
        text_left = text_left
            .checked_sub(rule.as_ref().map_or(0, String::len))
            .ok_or("database metadata text limit exceeded")?;
        if kind.eq_ignore_ascii_case("database") && database.name.is_empty() {
            database.name = name;
        } else if kind.eq_ignore_ascii_case("table") {
            let explicit = text(&table, &row, memo, "PATH")?;
            let file = if explicit.is_empty() {
                properties.get(&PROPERTY_PATH).cloned()
            } else {
                Some(explicit)
            };
            text_left = text_left
                .checked_sub(file.as_ref().map_or(0, String::len))
                .ok_or("database metadata text limit exceeded")?;
            if tables.insert(id, database.tables.len()).is_some() {
                return Err("duplicate database table ID".into());
            }
            database.tables.push(DatabaseTable {
                name,
                file,
                record_rule: rule,
                field_rules: HashMap::new(),
            });
        } else if kind.eq_ignore_ascii_case("field") {
            if let Some(rule) = rule {
                fields.push((parent, name, rule));
            }
        } else if name.eq_ignore_ascii_case("StoredProceduresSource") {
            let mut source = text(&table, &row, memo, "CODE")?;
            if source.is_empty() {
                source = text(&table, &row, memo, "PROPERTY")?;
            }
            text_left = text_left
                .checked_sub(source.len())
                .ok_or("database source limit exceeded")?;
            database.stored_procedures.push_str(&source);
            database.stored_procedures.push('\n');
        }
    }
    for (parent, name, rule) in fields {
        if let Some(&index) = tables.get(&parent) {
            database.tables[index].field_rules.insert(name, rule);
        }
    }
    Ok(database)
}

// The documented DBC properties use a 32-bit entry size and a 16-bit key size.
const PROPERTY_PATH: u8 = 1;
const PROPERTY_RULE_EXPRESSION: u8 = 9;

fn read_properties(
    table: &Table<'_>,
    row: &dbf::Record<'_>,
    memo: &[u8],
) -> Result<HashMap<u8, String>, String> {
    let mut values = HashMap::new();
    let Some(field) = table
        .fields
        .iter()
        .find(|field| field.name.eq_ignore_ascii_case("PROPERTY"))
    else {
        return Ok(values);
    };
    let Value::Bytes(pointer) = row.value(field).map_err(|err| err.to_string())? else {
        return Ok(values);
    };
    let block = u32::from_le_bytes(
        pointer
            .try_into()
            .map_err(|_| "invalid DBC property pointer")?,
    );
    if block == 0 {
        return Ok(values);
    }
    let blocks = super::memo::Blocks::new(memo)?;
    let mut bytes = blocks
        .payload(block, 1024 * 1024)
        .map_err(|_| "invalid DBC property memo")?;
    while !bytes.is_empty() {
        let [a, b, c, d, e, f, ..] = bytes else {
            return Err("truncated DBC property entry".into());
        };
        let size = u32::from_le_bytes([*a, *b, *c, *d]) as usize;
        let key_size = usize::from(u16::from_le_bytes([*e, *f]));
        let entry = bytes
            .get(6..size)
            .filter(|entry| (1..=entry.len()).contains(&key_size))
            .ok_or("invalid DBC property size")?;
        if key_size == 1 && matches!(entry[0], PROPERTY_PATH | PROPERTY_RULE_EXPRESSION) {
            let value = crate::text::decode_windows_1252(&entry[1..])
                .trim_end_matches('\0')
                .to_owned();
            if !value.is_empty() {
                values.insert(entry[0], value);
            }
        }
        bytes = &bytes[size..];
    }
    Ok(values)
}
