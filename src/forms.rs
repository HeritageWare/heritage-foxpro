//! Read-only Visual FoxPro 9.0 SP2 SCX/SCT and VCX/VCT object metadata.
//!
//! This profile uses the Visual FoxPro DBF layout and FPT-family text blocks,
//! with implementation coverage from synthetic fixtures. It reads Windows,
//! all-platform, and unqualified objects in physical record order and decodes
//! text as Windows-1252. Rows without an object name, including header and
//! footer records, are omitted. Other code pages, method and binary memos,
//! class resolution, and expression evaluation are outside this profile.

use std::collections::BTreeMap;
use std::fmt;

use crate::dbf::{self, Field, Record, Table, Value};
use crate::text::decode_windows_1252;

const MEMO_HEADER_SIZE: usize = 512;
const MAX_OBJECTS: usize = 65_536;
const MAX_MEMO_TEXT_BYTES: usize = 1024 * 1024;
const MAX_TOTAL_TEXT_BYTES: usize = 32 * MAX_MEMO_TEXT_BYTES;
const MAX_ASSIGNMENTS: usize = 262_144;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Object {
    pub class: String,
    pub class_location: String,
    pub base_class: String,
    pub name: String,
    pub parent: String,
    pub properties: BTreeMap<String, String>,
    pub methods: String,
    pub inherited_methods: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    Table(dbf::Error),
    InvalidField(&'static str),
    InvalidMemoHeader(&'static str),
    InvalidMemo { block: u32, reason: &'static str },
    LimitExceeded(&'static str),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Table(error) => error.fmt(f),
            Self::InvalidField(name) => {
                write!(f, "missing, duplicate, or invalid form field {name}")
            }
            Self::InvalidMemoHeader(reason) => write!(f, "invalid form memo header: {reason}"),
            Self::InvalidMemo { block, reason } => {
                write!(f, "invalid form memo block {block}: {reason}")
            }
            Self::LimitExceeded(limit) => write!(f, "form exceeds the {limit} limit"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Table(error) => Some(error),
            _ => None,
        }
    }
}

impl From<dbf::Error> for Error {
    fn from(error: dbf::Error) -> Self {
        Self::Table(error)
    }
}

/// Decode object rows from an SCX or VCX table and its matching memo file.
/// Property assignments are line-oriented, with the last value for a key
/// winning. The decoder preserves expression text as well as empty values.
pub fn parse(table: &[u8], memo: &[u8]) -> Result<Vec<Object>, Error> {
    parse_objects(table, memo, false)
}

/// Decode stored method source along with the saved properties.
pub fn parse_with_methods(table: &[u8], memo: &[u8]) -> Result<Vec<Object>, Error> {
    parse_objects(table, memo, true)
}

fn parse_objects(table: &[u8], memo: &[u8], include_methods: bool) -> Result<Vec<Object>, Error> {
    let table = Table::parse(table)?;
    let platform = field(&table, "PLATFORM", b'C')?;
    let class = field(&table, "CLASS", b'M')?;
    let class_location = field(&table, "CLASSLOC", b'M')?;
    let base_class = field(&table, "BASECLASS", b'M')?;
    let name = field(&table, "OBJNAME", b'M')?;
    let parent = field(&table, "PARENT", b'M')?;
    let properties = field(&table, "PROPERTIES", b'M')?;
    let methods = if include_methods
        && table
            .fields
            .iter()
            .any(|field| field.name.eq_ignore_ascii_case("METHODS"))
    {
        Some(field(&table, "METHODS", b'M')?)
    } else {
        None
    };
    let mut memos = Memos::new(memo)?;
    let mut objects = Vec::new();
    let mut assignments_left = MAX_ASSIGNMENTS;

    for record in table.records().filter(|record| !record.deleted) {
        if let Value::Bytes(value) = record.value(platform)? {
            let value = value.trim_ascii();
            if !(value.is_empty()
                || value.eq_ignore_ascii_case(b"WINDOWS")
                || value.eq_ignore_ascii_case(b"ALL"))
            {
                continue;
            }
        }

        let object_name = memos.read(&record, name)?;
        let object_name = object_name.trim();
        if object_name.is_empty() {
            continue;
        }
        if objects.len() == MAX_OBJECTS {
            return Err(Error::LimitExceeded("object count"));
        }

        objects.push(Object {
            class: memos.read(&record, class)?.trim().to_owned(),
            class_location: memos.read(&record, class_location)?.trim().to_owned(),
            base_class: memos.read(&record, base_class)?.trim().to_owned(),
            name: object_name.to_owned(),
            parent: memos.read(&record, parent)?.trim().to_owned(),
            properties: property_map(&memos.read(&record, properties)?, &mut assignments_left)?,
            inherited_methods: Vec::new(),
            methods: methods
                .map(|field| memos.read(&record, field))
                .transpose()?
                .unwrap_or_default(),
        });
    }
    Ok(objects)
}

fn field<'a>(table: &'a Table<'_>, name: &'static str, kind: u8) -> Result<&'a Field, Error> {
    let mut fields = table
        .fields
        .iter()
        .filter(|field| field.name.eq_ignore_ascii_case(name));
    match (fields.next(), fields.next()) {
        (Some(field), None) if field.kind == kind => Ok(field),
        _ => Err(Error::InvalidField(name)),
    }
}

struct Memos<'a> {
    bytes: &'a [u8],
    block_size: usize,
    text_bytes_left: usize,
}

impl<'a> Memos<'a> {
    fn new(bytes: &'a [u8]) -> Result<Self, Error> {
        let header = bytes
            .get(..MEMO_HEADER_SIZE)
            .ok_or(Error::InvalidMemoHeader("truncated file header"))?;
        let block_size = usize::from(u16::from_be_bytes([header[6], header[7]]));
        if block_size == 0 {
            return Err(Error::InvalidMemoHeader("zero block size"));
        }
        Ok(Self {
            bytes,
            block_size,
            text_bytes_left: MAX_TOTAL_TEXT_BYTES,
        })
    }

    fn read(&mut self, record: &Record<'_>, field: &Field) -> Result<String, Error> {
        let Value::Bytes(pointer) = record.value(field)? else {
            return Ok(String::new());
        };
        let block = u32::from_le_bytes(pointer.try_into().map_err(|_| dbf::Error::InvalidField)?);
        if block == 0 {
            return Ok(String::new());
        }

        let invalid = |reason| Error::InvalidMemo { block, reason };
        let offset = usize::try_from(block)
            .ok()
            .and_then(|block| block.checked_mul(self.block_size))
            .filter(|&offset| offset >= MEMO_HEADER_SIZE)
            .ok_or_else(|| invalid("offset outside the memo record area"))?;
        let tail = self
            .bytes
            .get(offset..)
            .ok_or_else(|| invalid("offset outside the file"))?;
        let [kind, length, ..] = tail.as_chunks::<4>().0 else {
            return Err(invalid("truncated block header"));
        };
        if u32::from_be_bytes(*kind) != 1 {
            return Err(invalid("expected a text block"));
        }
        let length = usize::try_from(u32::from_be_bytes(*length))
            .map_err(|_| Error::LimitExceeded("memo text size"))?;
        if length > MAX_MEMO_TEXT_BYTES {
            return Err(Error::LimitExceeded("memo text size"));
        }
        let text = tail[8..]
            .get(..length)
            .ok_or_else(|| invalid("truncated block text"))?;
        self.text_bytes_left = self
            .text_bytes_left
            .checked_sub(length)
            .ok_or(Error::LimitExceeded("total memo text size"))?;
        Ok(decode_windows_1252(text))
    }
}

fn property_map(
    text: &str,
    assignments_left: &mut usize,
) -> Result<BTreeMap<String, String>, Error> {
    let mut properties = BTreeMap::new();
    for line in text.split(['\r', '\n']) {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        if key.is_empty() {
            continue;
        }
        *assignments_left = assignments_left
            .checked_sub(1)
            .ok_or(Error::LimitExceeded("property assignment count"))?;
        properties.insert(key.to_ascii_lowercase(), value.trim().to_owned());
    }
    Ok(properties)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Original synthetic tables and memo blocks. No vendor assets are used.
    const BLOCK_SIZE: usize = 64;
    const RECORD_WIDTH: usize = 1 + 8 + 6 * 4;
    const BAD_POINTER: u32 = u32::MAX;

    fn table(rows: &[(&[u8], bool, [u32; 6])]) -> Vec<u8> {
        let names = [
            "PLATFORM",
            "CLASS",
            "CLASSLOC",
            "BASECLASS",
            "OBJNAME",
            "PARENT",
            "PROPERTIES",
        ];
        let header_size = 32 + 32 * names.len() + 1 + 263;
        let mut bytes = vec![0; header_size];
        bytes[0] = 0x30;
        bytes[4..8].copy_from_slice(&(rows.len() as u32).to_le_bytes());
        bytes[8..10].copy_from_slice(&(header_size as u16).to_le_bytes());
        bytes[10..12].copy_from_slice(&(RECORD_WIDTH as u16).to_le_bytes());
        bytes[28] = 0x02;
        bytes[29] = 0x03;
        let mut offset = 1u32;
        for (index, name) in names.iter().enumerate() {
            let start = 32 + 32 * index;
            let descriptor = &mut bytes[start..start + 32];
            let width = if index == 0 { 8 } else { 4 };
            descriptor[..name.len()].copy_from_slice(name.as_bytes());
            descriptor[11] = if index == 0 { b'C' } else { b'M' };
            descriptor[12..16].copy_from_slice(&offset.to_le_bytes());
            descriptor[16] = width;
            offset += u32::from(width);
        }
        bytes[32 + 32 * names.len()] = 0x0D;

        for (platform, deleted, pointers) in rows {
            let mut row = [b' '; RECORD_WIDTH];
            row[0] = if *deleted { b'*' } else { b' ' };
            row[1..1 + platform.len()].copy_from_slice(platform);
            for (bytes, pointer) in row[9..].as_chunks_mut::<4>().0.iter_mut().zip(pointers) {
                bytes.copy_from_slice(&pointer.to_le_bytes());
            }
            bytes.extend(row);
        }
        bytes
    }

    fn memo() -> Vec<u8> {
        let mut bytes = vec![0; 512];
        bytes[6..8].copy_from_slice(&(BLOCK_SIZE as u16).to_be_bytes());
        bytes
    }

    fn add_memo(bytes: &mut Vec<u8>, text: &[u8]) -> u32 {
        let block = bytes.len().div_ceil(BLOCK_SIZE);
        bytes.resize(block * BLOCK_SIZE, 0);
        bytes.extend(1u32.to_be_bytes());
        bytes.extend((text.len() as u32).to_be_bytes());
        bytes.extend(text);
        block as u32
    }

    #[test]
    fn decodes_object_metadata_and_raw_properties_in_record_order() {
        let mut memo = memo();
        let name = add_memo(&mut memo, b"Caf\xe9");
        let class = add_memo(&mut memo, b"CustomForm");
        let location = add_memo(&mut memo, b"classes\\example.vcx");
        let base = add_memo(&mut memo, b"form");
        let properties = add_memo(
            &mut memo,
            b"Caption = old\r\nCAPTION = \"A=\x80\"\rBox.Width = someFunction()\nEmpty = \t\r\nignored line\r\n = ignored",
        );
        let child = add_memo(&mut memo, b"Child");
        let unqualified = add_memo(&mut memo, b"Unqualified");
        let table = table(&[
            (b"COMMENT", false, [BAD_POINTER; 6]),
            (
                b"windows",
                false,
                [class, location, base, name, 0, properties],
            ),
            (b"MAC", false, [BAD_POINTER; 6]),
            (b"ALL", false, [0, 0, 0, child, name, 0]),
            (b"WINDOWS", true, [BAD_POINTER; 6]),
            (b"", false, [0, 0, 0, unqualified, 0, 0]),
            (b"", false, [BAD_POINTER, 0, 0, 0, 0, BAD_POINTER]),
        ]);

        let objects = parse(&table, &memo).unwrap();
        assert_eq!(
            objects
                .iter()
                .map(|object| object.name.as_str())
                .collect::<Vec<_>>(),
            ["Café", "Child", "Unqualified"]
        );
        assert_eq!(
            objects[0],
            Object {
                class: "CustomForm".into(),
                class_location: "classes\\example.vcx".into(),
                base_class: "form".into(),
                name: "Café".into(),
                parent: String::new(),
                methods: String::new(),
                inherited_methods: Vec::new(),
                properties: BTreeMap::from([
                    ("caption".into(), "\"A=€\"".into()),
                    ("box.width".into(), "someFunction()".into()),
                    ("empty".into(), String::new()),
                ]),
            }
        );
        assert_eq!(objects[1].parent, "Café");
        assert!(objects[1].properties.is_empty());
    }

    #[test]
    fn rejects_invalid_memo_headers_and_offsets() {
        let memo = memo();
        let blank_table = table(&[]);
        assert!(matches!(
            parse(&blank_table, &memo[..511]),
            Err(Error::InvalidMemoHeader(_))
        ));
        assert!(matches!(
            parse(&blank_table, &[0; 512]),
            Err(Error::InvalidMemoHeader(_))
        ));
        for block in [1, 8, BAD_POINTER] {
            let table = table(&[(b"WINDOWS", false, [0, 0, 0, block, 0, 0])]);
            assert!(
                matches!(parse(&table, &memo), Err(Error::InvalidMemo { block: bad, .. }) if bad == block)
            );
        }
    }

    #[test]
    fn rejects_truncated_or_nontext_blocks_and_oversize_lengths() {
        let mut memo = memo();
        let block = add_memo(&mut memo, b"Example");
        let table = table(&[(b"WINDOWS", false, [0, 0, 0, block, 0, 0])]);
        assert!(matches!(
            parse(&table, &memo[..memo.len() - 1]),
            Err(Error::InvalidMemo { .. })
        ));
        memo[512..516].copy_from_slice(&0u32.to_be_bytes());
        assert!(matches!(
            parse(&table, &memo),
            Err(Error::InvalidMemo { .. })
        ));
        memo[512..516].copy_from_slice(&1u32.to_be_bytes());
        memo[516..520].copy_from_slice(&((MAX_MEMO_TEXT_BYTES + 1) as u32).to_be_bytes());
        assert!(matches!(parse(&table, &memo), Err(Error::LimitExceeded(_))));
    }
}
