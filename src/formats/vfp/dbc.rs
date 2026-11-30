//! Visual FoxPro database container object metadata.

use std::collections::HashMap;

use super::artifact::{number, text};
use super::cdx_keys::{
    CDX_COMPACT, CDX_COMPOUND, CDX_PAGE_SIZE, CDX_STRUCTURAL, CdxError, CdxExpressions, CdxHeader,
    CdxLeafEntry, CdxLeafPage, CdxNodeLinks,
};
use super::memo;
use crate::dbf::{self, Table, Value};

const MAX_OBJECTS: usize = 16_384;
const MAX_TEXT: usize = 16 * 1024 * 1024;
const DATABASE_ID: u32 = 1;
const DATABASE_TYPE: &str = "Database";
const OBJECT_NAME_WIDTH: u8 = 128;
const SYSTEM_OBJECTS: [&str; 5] = [
    "Database",
    "TransactionLog",
    "StoredProceduresSource",
    "StoredProceduresObject",
    "StoredProceduresDependencies",
];
const DATABASE_PROPERTIES: [u8; 35] = [
    11, 0, 0, 0, 1, 0, 0x18, 0, 0, 0, 11, // Version 11
    8, 0, 0, 0, 1, 0, 0x07, 0, 8, 0, 0, 0, 1, 0, 0x56, 1, 8, 0, 0, 0, 1, 0, 0x57, 0,
];
const CDX_TAG_SIZE: usize = 2 * CDX_PAGE_SIZE;
const CDX_TREE_SIZE: usize = CDX_TAG_SIZE + CDX_PAGE_SIZE;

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

/// Create an empty Visual FoxPro 9.0 SP2 database container and its DCT and DCX.
/// The layout follows the supplied starter specification.
#[expect(clippy::type_complexity, reason = "Public DBC, DCT, DCX tuple")]
pub fn starter() -> Result<(Vec<u8>, Vec<u8>, Vec<u8>), String> {
    let (mut dbc, dct) = dbf::create(&[
        ("OBJECTID", b'I', 4, 0),
        ("PARENTID", b'I', 4, 0),
        ("OBJECTTYPE", b'C', 10, 0),
        ("OBJECTNAME", b'C', OBJECT_NAME_WIDTH, 0),
        ("PROPERTY", b'M', 4, 0),
        ("CODE", b'M', 4, 0),
        ("RIINFO", b'C', 6, 0),
        ("USER", b'M', 4, 0),
    ])?;
    dbc[28] = 0x07; // Structural index, memo, and database container.
    for (descriptor, flags) in dbc[32..]
        .as_chunks_mut::<32>()
        .0
        .iter_mut()
        .zip([4, 4, 0, 0, 4, 4, 0, 0])
    {
        descriptor[18] = flags;
    }

    let mut dct = dct.expect("DBC schema has memo fields");
    dct[..4].copy_from_slice(&(memo::HEADER_SIZE as u32).to_be_bytes());
    dct[6..8].copy_from_slice(&1_u16.to_be_bytes());
    // FoxPro stores binary PROPERTY bytes in a type-1 memo block. The field's
    // binary flag suppresses code-page translation.
    let property = dbf::append_memo(&mut dct, &DATABASE_PROPERTIES)?;
    let mut editor = dbf::Editor::new(dbc)?;
    for (index, name) in SYSTEM_OBJECTS.iter().enumerate() {
        let row = editor.append_blank()?;
        editor.set(row, "OBJECTID", &(index as u32 + 1).to_le_bytes(), false)?;
        editor.set(row, "PARENTID", &DATABASE_ID.to_le_bytes(), false)?;
        editor.set(row, "OBJECTTYPE", DATABASE_TYPE.as_bytes(), false)?;
        editor.set(row, "OBJECTNAME", name.as_bytes(), false)?;
    }
    editor.set(0, "PROPERTY", &property, false)?;
    let dcx = starter_index().map_err(|error| error.to_string())?;
    Ok((editor.finish(), dct, dcx))
}

fn starter_index() -> Result<Vec<u8>, CdxError> {
    let type_key = format!("{DATABASE_ID:>10}{DATABASE_TYPE:<10}").into_bytes();
    let type_width = type_key.len();
    let name_width = type_width + usize::from(OBJECT_NAME_WIDTH);
    let mut names = Vec::with_capacity(SYSTEM_OBJECTS.len());
    let mut types = Vec::with_capacity(SYSTEM_OBJECTS.len());
    for (index, name) in SYSTEM_OBJECTS.iter().enumerate() {
        let record = index as u32 + 1;
        let mut key = type_key.clone();
        key.extend(name.bytes().map(|byte| byte.to_ascii_lowercase()));
        key.resize(name_width, b' ');
        names.push(CdxLeafEntry { key, record });
        types.push(CdxLeafEntry {
            key: type_key.clone(),
            record,
        });
    }
    names.sort_unstable_by(|left, right| left.key.cmp(&right.key));

    let mut dcx = vec![0; CDX_TREE_SIZE];
    let mut directory = Vec::with_capacity(2);
    let options = CDX_COMPACT | CDX_COMPOUND;
    for (tag, width, entries, key) in [
        (
            b"OBJECTNAME",
            name_width,
            names,
            b"STR(parentid)+objecttype+LOWER(objectname)".as_slice(),
        ),
        (
            b"OBJECTTYPE",
            type_width,
            types,
            b"STR(parentid)+objecttype".as_slice(),
        ),
    ] {
        let offset = dcx.len();
        let expressions = CdxExpressions {
            key,
            filter: b"!DELETED()",
        };
        dcx.extend_from_slice(&cdx_tree(offset, width, options, expressions, entries)?);
        directory.push(CdxLeafEntry {
            key: tag.to_vec(),
            record: offset as u32,
        });
    }
    let catalog = cdx_tree(
        0,
        10,
        options | CDX_STRUCTURAL,
        CdxExpressions::default(),
        directory,
    )?;
    dcx[..CDX_TREE_SIZE].copy_from_slice(&catalog);
    Ok(dcx)
}

fn cdx_tree(
    offset: usize,
    width: usize,
    options: u8,
    expressions: CdxExpressions<'_>,
    entries: Vec<CdxLeafEntry>,
) -> Result<[u8; CDX_TREE_SIZE], CdxError> {
    let mut header = CdxHeader::new((offset + CDX_TAG_SIZE) as u32, width as u16, options);
    header.free_node = 0;
    let page = CdxLeafPage {
        links: CdxNodeLinks {
            root: true,
            ..CdxNodeLinks::default()
        },
        entries,
    };
    let mut tree = [0; CDX_TREE_SIZE];
    tree[..CDX_TAG_SIZE].copy_from_slice(&header.encode_tag(expressions)?);
    tree[CDX_TAG_SIZE..].copy_from_slice(&page.encode(width, b' ')?);
    Ok(tree)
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
            if !source.is_empty() {
                database.stored_procedures.push_str(&source);
                database.stored_procedures.push('\n');
            }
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
    let blocks = memo::Blocks::new(memo)?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dbf::cdx::{CDX_FOR_CLAUSE, CDX_NO_PAGE};

    #[test]
    fn starter_dbc_has_native_schema_and_system_records() {
        let (dbc, dct, _) = starter().unwrap();
        let table = Table::parse(&dbc).unwrap();
        assert_eq!(
            (table.marker, table.table_flags, table.code_page_mark),
            (0x30, 0x07, 3)
        );
        assert_eq!(table.record_count, 5);
        assert_eq!(table.record_width, 165);
        assert_eq!(
            table
                .fields
                .iter()
                .map(|field| {
                    (
                        field.name.as_str(),
                        field.kind,
                        field.width,
                        field.decimals,
                        field.flags(),
                    )
                })
                .collect::<Vec<_>>(),
            [
                ("OBJECTID", b'I', 4, 0, 4),
                ("PARENTID", b'I', 4, 0, 4),
                ("OBJECTTYPE", b'C', 10, 0, 0),
                ("OBJECTNAME", b'C', 128, 0, 0),
                ("PROPERTY", b'M', 4, 0, 4),
                ("CODE", b'M', 4, 0, 4),
                ("RIINFO", b'C', 6, 0, 0),
                ("USER", b'M', 4, 0, 0),
            ]
        );
        let blocks = memo::Blocks::new(&dct).unwrap();
        for (index, row) in table.records().enumerate() {
            assert!(!row.deleted);
            assert_eq!(
                row.value(&table.fields[0]).unwrap(),
                Value::Integer(index as i32 + 1)
            );
            assert_eq!(row.value(&table.fields[1]).unwrap(), Value::Integer(1));
            assert_eq!(
                row.value(&table.fields[2]).unwrap(),
                Value::Bytes(b"Database  ")
            );
            assert_eq!(
                text(&table, &row, &dct, "OBJECTNAME").unwrap(),
                SYSTEM_OBJECTS[index]
            );
            let Value::Bytes(pointer) = row.value(&table.fields[4]).unwrap() else {
                panic!("expected a PROPERTY memo pointer");
            };
            if index == 0 {
                let block = u32::from_le_bytes(pointer.try_into().unwrap());
                let offset = block as usize * blocks.block_size;
                assert_eq!(&dct[offset..offset + 8], &[0, 0, 0, 1, 0, 0, 0, 35]);
                assert_eq!(
                    blocks.payload(block, 35).ok(),
                    Some(DATABASE_PROPERTIES.as_slice())
                );
            } else {
                assert_eq!(pointer, &[0; 4]);
            }
            assert_eq!(row.value(&table.fields[5]).unwrap(), Value::Bytes(&[0; 4]));
            assert_eq!(
                row.value(&table.fields[6]).unwrap(),
                Value::Bytes(b"      ")
            );
            assert_eq!(row.value(&table.fields[7]).unwrap(), Value::Bytes(&[0; 4]));
        }
        let database = parse(&dbc, &dct).unwrap();
        assert_eq!(database.name, "Database");
        assert!(database.tables.is_empty());
        assert!(database.stored_procedures.is_empty());
    }

    #[test]
    fn starter_dcx_catalog_finds_both_tags_with_five_ordered_keys() {
        let (_, _, dcx) = starter().unwrap();
        let (catalog, expressions) = CdxHeader::decode_tag(&dcx[..CDX_TAG_SIZE]).unwrap();
        assert_eq!(catalog.options, CDX_STRUCTURAL | CDX_COMPACT | CDX_COMPOUND);
        assert_eq!(catalog.key_length, 10);
        assert_eq!(expressions, CdxExpressions::default());
        let tags = root_leaf(&dcx, &catalog).entries;
        assert_eq!(tags.len(), 2);
        let (names, types) = (&tags[0], &tags[1]);
        assert_eq!(names.key, b"OBJECTNAME");
        assert_eq!(types.key, b"OBJECTTYPE");
        for (tag, width, expression, expected) in [
            (
                names,
                148,
                b"STR(parentid)+objecttype+LOWER(objectname)".as_slice(),
                [
                    (1, "database"),
                    (5, "storedproceduresdependencies"),
                    (4, "storedproceduresobject"),
                    (3, "storedproceduressource"),
                    (2, "transactionlog"),
                ],
            ),
            (
                types,
                20,
                b"STR(parentid)+objecttype".as_slice(),
                [(1, ""), (2, ""), (3, ""), (4, ""), (5, "")],
            ),
        ] {
            let offset = tag.record as usize;
            let (header, expressions) =
                CdxHeader::decode_tag(&dcx[offset..offset + CDX_TAG_SIZE]).unwrap();
            assert_eq!(header.options, CDX_COMPACT | CDX_COMPOUND | CDX_FOR_CLAUSE);
            assert_eq!(header.key_length, width);
            assert_eq!(expressions.key, expression);
            assert_eq!(expressions.filter, b"!DELETED()");
            let leaf = root_leaf(&dcx, &header);
            assert_eq!(leaf.entries.len(), expected.len());
            for (entry, (record, suffix)) in leaf.entries.iter().zip(expected) {
                let mut key = [b"         1Database  ", suffix.as_bytes()].concat();
                key.resize(usize::from(width), b' ');
                assert_eq!(entry.record, record);
                assert_eq!(entry.key, key);
            }
        }
    }

    fn root_leaf(dcx: &[u8], header: &CdxHeader) -> CdxLeafPage {
        let offset = header.root_node as usize;
        let node = CdxLeafPage::decode(
            &dcx[offset..offset + CDX_PAGE_SIZE],
            usize::from(header.key_length),
            b' ',
        )
        .unwrap();
        assert!(node.links.root);
        assert_eq!(node.links.left, CDX_NO_PAGE);
        assert_eq!(node.links.right, CDX_NO_PAGE);
        node
    }
}
