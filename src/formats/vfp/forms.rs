//! Visual FoxPro 9.0 SP2 SCX/SCT and VCX/VCT object metadata.
//!
//! This profile uses the Visual FoxPro DBF layout and FPT-family text blocks,
//! with implementation coverage from synthetic fixtures. It reads Windows,
//! all-platform, and unqualified objects in physical record order and decodes
//! text as Windows-1252. Rows without an object name, including header and
//! footer records, are omitted. Stored method source is available through the
//! text memo profile. OLE and OLE2 payloads are skipped.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::ops::Range;

use crate::dbf::{self, Field, Record, Table, Value};
use crate::text::{decode_windows_1252, encode_windows_1252};

use super::memo::{BlockError, Blocks};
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
    pub include_file: String,
    pub properties: BTreeMap<String, String>,
    pub methods: String,
    pub inherited_methods: Vec<String>,
}

// Keep declarations separate from saved values, which may be inherited from a
// different row. The prefix is outside the VFP property-name grammar.
const INHERITED_PROPERTY_PREFIX: &str = "\0inherited.";
const CUSTOM_PROPERTY_PREFIX: &str = "\0reserved3.";

impl Object {
    /// A class-level value shadowed by instance properties.
    pub fn inherited_property(&self, name: &str) -> Option<&str> {
        self.properties
            .get(&format!("{INHERITED_PROPERTY_PREFIX}{name}"))
            .map(String::as_str)
    }

    /// Merge one class layer, keeping values from the nearest layer.
    pub fn inherit_properties(&mut self, definition: &Self) {
        for (name, value) in &definition.properties {
            self.properties
                .entry(name.clone())
                .or_insert_with(|| value.clone());
            if !name.starts_with('\0') {
                self.properties
                    .entry(format!("{INHERITED_PROPERTY_PREFIX}{name}"))
                    .or_insert_with(|| value.clone());
            }
        }
    }

    /// Names declared in the SCX or VCX Reserved3 memo.
    pub fn custom_properties(&self) -> impl Iterator<Item = &str> {
        self.properties
            .range(CUSTOM_PROPERTY_PREFIX.to_owned()..)
            .map_while(|(key, _)| key.strip_prefix(CUSTOM_PROPERTY_PREFIX))
    }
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
    Ok(indexed_objects(table, memo, false)?
        .into_iter()
        .map(|(_, object)| object)
        .collect())
}

/// Decode stored method source along with the saved properties.
pub fn parse_with_methods(table: &[u8], memo: &[u8]) -> Result<Vec<Object>, Error> {
    Ok(indexed_objects(table, memo, true)?
        .into_iter()
        .map(|(_, object)| object)
        .collect())
}

/// Decode a VCX/VCT library, preferring Windows class definitions and
/// excluding shadowed copies of the same class and their children.
pub fn parse_class_library(
    table: &[u8],
    memo: &[u8],
    include_methods: bool,
) -> Result<Vec<Object>, Error> {
    Ok(read_objects(table, memo, include_methods, true)?
        .into_iter()
        .map(|(_, object)| object)
        .collect())
}

/// Decode named objects along with their zero-based physical SCX or VCX row.
pub fn indexed_objects(
    table: &[u8],
    memo: &[u8],
    include_methods: bool,
) -> Result<Vec<(usize, Object)>, Error> {
    read_objects(table, memo, include_methods, false)
}

fn read_objects(
    table: &[u8],
    memo: &[u8],
    include_methods: bool,
    class_library: bool,
) -> Result<Vec<(usize, Object)>, Error> {
    let table = Table::parse(table)?;
    let platform = field(&table, "PLATFORM", b'C')?;
    let class = field(&table, "CLASS", b'M')?;
    let class_location = field(&table, "CLASSLOC", b'M')?;
    let base_class = field(&table, "BASECLASS", b'M')?;
    let name = field(&table, "OBJNAME", b'M')?;
    let parent = field(&table, "PARENT", b'M')?;
    let properties = field(&table, "PROPERTIES", b'M')?;
    let reserved = optional_field(&table, "RESERVED3", b'M')?;
    let include_file = optional_field(&table, "RESERVED8", b'M')?;
    let class_marker = if class_library {
        optional_field(&table, "RESERVED1", b'M')?
    } else {
        None
    };
    let methods = if include_methods {
        optional_field(&table, "METHODS", b'M')?
    } else {
        None
    };
    let mut memos = Memos::new(memo)?;
    let mut objects = Vec::new();
    let mut class_roots = BTreeMap::new();
    let mut assignments_left = MAX_ASSIGNMENTS;
    let mut header_include = String::new();

    for (row, record) in table.records().enumerate() {
        if record.deleted {
            continue;
        }
        let platform = match record.value(platform)? {
            Value::Bytes(value) => value.trim_ascii(),
            _ => b"",
        };
        if row == 0
            && !class_library
            && platform.eq_ignore_ascii_case(b"COMMENT")
            && let Some(field) = include_file
        {
            header_include = memos.read(&record, field)?.trim().to_owned();
        }
        let windows = platform.eq_ignore_ascii_case(b"WINDOWS");
        if !(windows || platform.is_empty() || platform.eq_ignore_ascii_case(b"ALL")) {
            continue;
        }

        let object_name = memos.read(&record, name)?;
        let object_name = object_name.trim();
        if object_name.is_empty() {
            continue;
        }
        if objects.len() == MAX_OBJECTS {
            return Err(Error::LimitExceeded("object count"));
        }

        let mut saved = property_map(&memos.read(&record, properties)?, &mut assignments_left)?;
        if let Some(reserved) = reserved {
            declared_properties(
                &memos.read(&record, reserved)?,
                &mut saved,
                &mut assignments_left,
            )?;
        }
        let parent = memos.read(&record, parent)?.trim().to_owned();
        if class_library && parent.is_empty() {
            let declared = if let Some(marker) = class_marker {
                memos
                    .read(&record, marker)?
                    .trim()
                    .eq_ignore_ascii_case("Class")
            } else {
                false
            };
            class_roots.insert(row, (windows, declared));
        }
        objects.push((
            row,
            Object {
                class: memos.read(&record, class)?.trim().to_owned(),
                class_location: memos.read(&record, class_location)?.trim().to_owned(),
                base_class: memos.read(&record, base_class)?.trim().to_owned(),
                name: object_name.to_owned(),
                parent,
                include_file: include_file
                    .map(|field| memos.read(&record, field))
                    .transpose()?
                    .map_or_else(String::new, |path| path.trim().to_owned()),
                properties: saved,
                inherited_methods: Vec::new(),
                methods: methods
                    .map(|field| memos.read(&record, field))
                    .transpose()?
                    .unwrap_or_default(),
            },
        ));
    }
    if class_library {
        retain_class_rows(&mut objects, &class_roots);
    } else if !header_include.is_empty() {
        let formsets: BTreeSet<_> = objects
            .iter()
            .map(|(_, object)| object)
            .filter(|object| {
                object.parent.is_empty() && object.base_class.eq_ignore_ascii_case("formset")
            })
            .map(|object| object.name.to_ascii_lowercase())
            .collect();
        for (_, object) in &mut objects {
            if object.include_file.is_empty()
                && ((object.base_class.eq_ignore_ascii_case("form")
                    && (object.parent.is_empty()
                        || formsets.contains(&object.parent.to_ascii_lowercase())))
                    || (object.base_class.eq_ignore_ascii_case("formset")
                        && object.parent.is_empty()))
            {
                memos.charge(header_include.len())?;
                object.include_file.clone_from(&header_include);
            }
        }
    }
    Ok(objects)
}

fn retain_class_rows(
    objects: &mut Vec<(usize, Object)>,
    class_roots: &BTreeMap<usize, (bool, bool)>,
) {
    let mut priorities = BTreeMap::new();
    for (row, object) in objects.iter() {
        if let Some(&priority) = class_roots.get(row) {
            let best = priorities
                .entry(object.name.to_ascii_lowercase())
                .or_insert(priority);
            *best = (*best).max(priority);
        }
    }
    // VCX class members follow their root and refer to it by name. A discarded
    // copy can have children with the same names as the declared class.
    let mut shadowed = None;
    objects.retain(|(row, object)| {
        if let Some(&priority) = class_roots.get(row) {
            let name = object.name.to_ascii_lowercase();
            let keep = priority == priorities[&name];
            shadowed = (!keep).then_some(name);
            keep
        } else {
            !shadowed.as_ref().is_some_and(|root| {
                object
                    .parent
                    .split('.')
                    .next()
                    .is_some_and(|parent| parent.eq_ignore_ascii_case(root))
            })
        }
    });
}

fn optional_field<'a>(
    table: &'a Table<'_>,
    name: &'static str,
    kind: u8,
) -> Result<Option<&'a Field>, Error> {
    table
        .fields
        .iter()
        .any(|field| field.name.eq_ignore_ascii_case(name))
        .then(|| field(table, name, kind))
        .transpose()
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
    blocks: Blocks<'a>,
    text_bytes_left: usize,
}

impl<'a> Memos<'a> {
    fn new(bytes: &'a [u8]) -> Result<Self, Error> {
        Ok(Self {
            blocks: Blocks::new(bytes).map_err(Error::InvalidMemoHeader)?,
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

        let text = self.payload(block)?;
        self.charge(text.len())?;
        Ok(decode_windows_1252(text))
    }

    fn charge(&mut self, size: usize) -> Result<(), Error> {
        self.text_bytes_left = self
            .text_bytes_left
            .checked_sub(size)
            .ok_or(Error::LimitExceeded("total memo text size"))?;
        Ok(())
    }

    fn payload(&self, block: u32) -> Result<&'a [u8], Error> {
        self.blocks
            .text(block, MAX_MEMO_TEXT_BYTES)
            .map_err(|error| match error {
                BlockError::Invalid(reason) => Error::InvalidMemo { block, reason },
                BlockError::TextLimit => Error::LimitExceeded("memo text size"),
            })
    }
}

/// A stored procedure or function and its unmodified body.
pub struct StoredMethod<'a> {
    pub name: &'a str,
    pub body: &'a str,
    pub source: &'a str,
    range: Range<usize>,
}

/// Whether a name is a bounded ASCII method path.
pub fn method_identifier(name: &str) -> bool {
    name.len() <= 128
        && name.split('.').all(|segment| {
            let mut bytes = segment.bytes();
            bytes
                .next()
                .is_some_and(|byte| byte.is_ascii_alphabetic() || byte == b'_')
                && bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        })
}

/// Read a character memo referenced by a form data cursor's DBF record.
pub fn cursor_memo(bytes: &[u8], pointer: &[u8], display_bytes: usize) -> Option<String> {
    let block = u32::from_le_bytes(pointer.try_into().ok()?);
    if block == 0 {
        return Some(String::new());
    }
    let blocks = Blocks::new(bytes).ok()?;
    let text = blocks.text(block, MAX_MEMO_TEXT_BYTES).ok()?;
    Some(decode_windows_1252(&text[..text.len().min(display_bytes)]))
}

/// Read declarations and body spans without changing the surrounding memo text.
pub fn stored_methods(mut source: &str) -> Result<Vec<StoredMethod<'_>>, String> {
    let original = source;
    let mut methods = Vec::new();
    let mut active = None;
    while !source.is_empty() {
        let start = original.len() - source.len();
        let end = source.find(['\r', '\n']).unwrap_or(source.len());
        let line = source[..end].trim_ascii();
        let newline = if source[end..].starts_with("\r\n") {
            2
        } else {
            usize::from(end < source.len())
        };
        source = &source[end + newline..];
        let (verb, arguments) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
        if arguments.trim_ascii_start().starts_with('=') {
            continue;
        }
        let kind = verb.to_ascii_uppercase();
        match kind.as_str() {
            "PROCEDURE" | "FUNCTION" => {
                if active.is_some() {
                    return Err("Expected the end of the previous stored method.".into());
                }
                let name = arguments
                    .trim_ascii_start()
                    .split(|ch: char| ch.is_ascii_whitespace() || ch == '(')
                    .next()
                    .filter(|name| method_identifier(name))
                    .ok_or("Invalid stored method name.")?;
                let terminator = if kind == "PROCEDURE" {
                    "ENDPROC"
                } else {
                    "ENDFUNC"
                };
                active = Some((name, terminator, start, original.len() - source.len()));
            }
            "ENDPROC" | "ENDFUNC" => {
                let (name, terminator, declaration, body_start) = active
                    .take()
                    .ok_or("Stored method terminator has no declaration.")?;
                if kind != terminator {
                    return Err("Mismatched stored method terminator.".into());
                }
                let raw_body = &original[body_start..start];
                let body = raw_body
                    .strip_suffix("\r\n")
                    .or_else(|| raw_body.strip_suffix(['\r', '\n']))
                    .unwrap_or(raw_body);
                let range = declaration..original.len() - source.len();
                methods.push(StoredMethod {
                    name,
                    body,
                    source: &original[range.clone()],
                    range,
                });
            }
            _ => {}
        }
    }
    if active.is_some() {
        return Err("Stored method is missing its terminator.".into());
    }
    Ok(methods)
}

/// Replace, add, or remove a named method in one editable object record.
pub fn update_methods(
    table: &[u8],
    memo: &[u8],
    row: usize,
    method_name: &str,
    new_body: &str,
) -> Result<(Vec<u8>, Vec<u8>), String> {
    if !method_identifier(method_name) {
        return Err("Invalid method name.".into());
    }
    if new_body.len() > MAX_MEMO_TEXT_BYTES {
        return Err("Edited form exceeds the memo size limit.".into());
    }
    let objects = indexed_objects(table, memo, true).map_err(|error| error.to_string())?;
    let index = objects
        .binary_search_by_key(&row, |(index, _)| *index)
        .map_err(|_| "The object record is not editable.")?;
    let mut updated = objects[index].1.methods.clone();
    let methods = stored_methods(&updated)?;
    let mut matching = methods
        .iter()
        .filter(|method| method.name.eq_ignore_ascii_case(method_name));
    let range = matching.next().map(|method| method.range.clone());
    if matching.next().is_some() {
        return Err("Duplicate stored method name.".into());
    }
    let mut block = String::new();
    if !new_body.trim().is_empty() {
        let body = new_body
            .replace("\r\n", "\n")
            .replace('\r', "\n")
            .replace('\n', "\r\n");
        block = format!("PROCEDURE {method_name}\r\n{body}\r\nENDPROC\r\n");
        if stored_methods(&block)?.len() != 1 {
            return Err("Expected a single stored method body.".into());
        }
    }
    if let Some(range) = range {
        updated.replace_range(range, &block);
    } else if !block.is_empty() {
        if !updated.is_empty() && !updated.ends_with(['\r', '\n']) {
            updated.push_str("\r\n");
        }
        updated.push_str(&block);
    }
    let layout = editable_layout(table)?;
    let methods = field(&layout, "METHODS", b'M').map_err(|error| error.to_string())?;
    let memos = Memos::new(memo).map_err(|error| error.to_string())?;
    let record = layout.record(row).ok_or("Unknown form object record.")?;
    let (pointer, raw) = edit_memo(&record, methods, &memos)?;
    let updated = encode_windows_1252(&updated).ok_or("Methods require Windows-1252 text.")?;
    let mut scx = table.to_vec();
    let mut sct = memo.to_vec();
    if updated != raw {
        append_memo(
            table,
            pointer,
            &updated,
            memos.blocks.block_size,
            &mut scx,
            &mut sct,
        )?;
    }
    Ok((scx, sct))
}

/// Editable properties keyed by physical SCX object record.
pub type PropertyEdits = BTreeMap<usize, BTreeMap<String, String>>;

/// Patch stored properties while preserving every original memo block and
/// record. Publish the new SCT before its SCX so old pointers remain readable.
pub fn update_properties(
    table: &[u8],
    memo: &[u8],
    changes: &PropertyEdits,
) -> Result<(Vec<u8>, Vec<u8>), String> {
    let objects = indexed_objects(table, memo, false).map_err(|error| error.to_string())?;
    let layout = editable_layout(table)?;
    let property = field(&layout, "PROPERTIES", b'M').map_err(|error| error.to_string())?;
    let memos = Memos::new(memo).map_err(|error| error.to_string())?;
    let mut scx = table.to_vec();
    let mut sct = memo.to_vec();
    for (row, record) in layout.records().enumerate() {
        let Some(properties) = changes.get(&row) else {
            continue;
        };
        let (_, object) = objects
            .binary_search_by_key(&row, |(index, _)| *index)
            .ok()
            .map(|index| &objects[index])
            .ok_or("The object record is not editable.")?;
        let (pointer, raw) = edit_memo(&record, property, &memos)?;
        let mut updated = decode_windows_1252(raw);
        for (key, value) in properties {
            let value = property_value(key, value, object)?;
            updated = replace_property(&updated, key, &value);
        }
        let updated =
            encode_windows_1252(&updated).ok_or("Properties require Windows-1252 text.")?;
        if updated == raw {
            continue;
        }
        append_memo(
            table,
            pointer,
            &updated,
            memos.blocks.block_size,
            &mut scx,
            &mut sct,
        )?;
    }
    if changes.keys().any(|&row| row >= layout.record_count) {
        return Err("Unknown form object record.".into());
    }
    Ok((scx, sct))
}

/// Create a starter SCX/SCT pair with a single top-level form.
pub fn starter() -> Result<(Vec<u8>, Vec<u8>), String> {
    starter_for(false)
}

const DATA_ENVIRONMENT: &str = "Dataenvironment";
const DATA_ENVIRONMENT_PROPERTIES: &str = "Top = 220\r\nLeft = 1\r\nWidth = 520\r\nHeight = 200\r\nDataSource = .NULL.\r\nName = \"Dataenvironment\"\r\n";

pub fn starter_class() -> Result<(Vec<u8>, Vec<u8>), String> {
    starter_for(true)
}

fn starter_for(class: bool) -> Result<(Vec<u8>, Vec<u8>), String> {
    let mut fields = vec![
        ("PLATFORM", b'C', 8, 0),
        ("UNIQUEID", b'C', 10, 0),
        ("TIMESTAMP", b'N', 10, 0),
    ];
    fields.extend(
        [
            "CLASS",
            "CLASSLOC",
            "BASECLASS",
            "OBJNAME",
            "PARENT",
            "PROPERTIES",
            "PROTECTED",
            "METHODS",
            "OBJCODE",
            "OLE",
            "OLE2",
            "RESERVED1",
            "RESERVED2",
            "RESERVED3",
            "RESERVED4",
            "RESERVED5",
            "RESERVED6",
            "RESERVED7",
            "RESERVED8",
            "USER",
        ]
        .map(|name| (name, b'M', 4, 0)),
    );
    let (mut table, memo) = dbf::create(&fields)?;
    let mut memo = memo.expect("memo fields");
    if !class {
        let objcode = fields
            .iter()
            .position(|field| field.0 == "OBJCODE")
            .unwrap();
        table[32 + objcode * 32 + 18] = 4;
        // Native SCX text memos use byte-sized blocks.
        memo[..4].copy_from_slice(&512_u32.to_be_bytes());
        memo[6..8].copy_from_slice(&1_u16.to_be_bytes());
    }
    let mut editor = dbf::Editor::new(table)?;
    editor.append_blank()?;
    editor.set(0, "PLATFORM", b"COMMENT", false)?;
    editor.set(
        0,
        "UNIQUEID",
        if class { b"Class" } else { b"Screen" },
        false,
    )?;
    if !class {
        write_form_memo(&mut editor, &mut memo, 0, "RESERVED1", "VERSION =   3.00")?;
        let (table, updated, row) = append_object(
            editor.finish(),
            memo,
            "dataenvironment",
            DATA_ENVIRONMENT,
            "",
            DATA_ENVIRONMENT_PROPERTIES,
        )?;
        memo = updated;
        editor = dbf::Editor::new(table)?;
        write_form_memo(&mut editor, &mut memo, row, "RESERVED2", "1")?;
        write_form_memo(&mut editor, &mut memo, row, "RESERVED4", "2")?;
    }
    let name = if class { "Class1" } else { "Form1" };
    let (table, mut memo, row) = append_object(
        editor.finish(),
        memo,
        "form",
        name,
        "",
        if class {
            "Width = 375\r\nHeight = 250\r\nCaption = \"Class1\"\r\n"
        } else {
            "Height = 250\r\nWidth = 375\r\nDoCreate = .T.\r\nCaption = \"Form1\"\r\nName = \"Form1\"\r\n"
        },
    )?;
    let mut editor = dbf::Editor::new(table)?;
    if !class {
        let footer = editor.append_blank()?;
        editor.set(footer, "PLATFORM", b"COMMENT", false)?;
        editor.set(footer, "UNIQUEID", b"RESERVED", false)?;
        write_form_memo(
            &mut editor,
            &mut memo,
            footer,
            "PROPERTIES",
            "Arial, 0, 9, 5, 15, 12, 32, 3, 0\n",
        )?;
    } else {
        write_form_memo(&mut editor, &mut memo, row, "RESERVED1", "Class")?;
        write_form_memo(&mut editor, &mut memo, row, "RESERVED2", "1")?;
    }
    Ok((editor.finish(), memo))
}

/// Append a native form control, retaining existing object record numbers.
pub fn append_object(
    table: Vec<u8>,
    memo: Vec<u8>,
    class: &str,
    name: &str,
    parent: &str,
    properties: &str,
) -> Result<(Vec<u8>, Vec<u8>, usize), String> {
    let layout = editable_layout(&table)?;
    let mut row = layout.record_count;
    if let Some(last) = row.checked_sub(1)
        && comment_record(&layout, last, b"RESERVED")?
    {
        row = last;
    }
    insert_object(table, memo, row, class, name, parent, properties)
        .map(|(table, memo)| (table, memo, row))
}

fn insert_object(
    table: Vec<u8>,
    mut memo: Vec<u8>,
    before: usize,
    class: &str,
    name: &str,
    parent: &str,
    properties: &str,
) -> Result<(Vec<u8>, Vec<u8>), String> {
    let layout = editable_layout(&table)?;
    let count = layout.record_count;
    let width = layout.record_width;
    let start = usize::from(u16::from_le_bytes([table[8], table[9]]));
    let unique_id = if let Some(field) = optional_field(&layout, "UNIQUEID", b'C')
        .map_err(|error| error.to_string())?
        .filter(|field| field.width >= 10)
    {
        let used: BTreeSet<_> = layout
            .records()
            .filter_map(|record| match record.value(field) {
                Ok(Value::Bytes(value)) => Some(value.trim_ascii().to_ascii_uppercase()),
                _ => None,
            })
            .collect();
        (count..)
            .map(|number| format!("_HW{number:07X}"))
            .find(|id| !used.contains(id.as_bytes()))
    } else {
        None
    };
    let mut editor = dbf::Editor::new(table)?;
    let row = editor.append_blank()?;
    editor.set(row, "PLATFORM", b"WINDOWS", false)?;
    if let Some(id) = unique_id {
        editor.set(row, "UNIQUEID", id.as_bytes(), false)?;
    }
    for (field, value) in [
        ("CLASS", class),
        ("BASECLASS", class),
        ("OBJNAME", name),
        ("PARENT", parent),
        ("PROPERTIES", properties),
    ] {
        if !value.is_empty() {
            write_form_memo(&mut editor, &mut memo, row, field, value)?;
        }
    }
    let mut table = editor.finish();
    table[start + before * width..start + (row + 1) * width].rotate_right(width);
    Ok((table, memo))
}

fn write_form_memo(
    editor: &mut dbf::Editor,
    memo: &mut Vec<u8>,
    row: usize,
    field: &str,
    value: &str,
) -> Result<(), String> {
    let bytes = encode_windows_1252(value).ok_or("Form text requires Windows-1252.")?;
    let block = super::memo::append(memo, &bytes, 32 * 1024 * 1024)?;
    editor.set(row, field, &block.to_le_bytes(), false)
}

fn comment_record(layout: &Table<'_>, row: usize, id: &[u8]) -> Result<bool, String> {
    let Some(unique_id) =
        optional_field(layout, "UNIQUEID", b'C').map_err(|error| error.to_string())?
    else {
        return Ok(false);
    };
    let platform = field(layout, "PLATFORM", b'C').map_err(|error| error.to_string())?;
    let Some(record) = layout.record(row) else {
        return Ok(false);
    };
    Ok(!record.deleted
        && matches!(record.value(platform), Ok(Value::Bytes(value)) if value.trim_ascii().eq_ignore_ascii_case(b"COMMENT"))
        && matches!(record.value(unique_id), Ok(Value::Bytes(value)) if value.trim_ascii().eq_ignore_ascii_case(id)))
}

/// Insert a free-table cursor into the SCX DataEnvironment group.
pub fn add_data_environment_cursor(
    table: &[u8],
    memo: &[u8],
    cursor_source: &str,
    alias: &str,
) -> Result<(Vec<u8>, Vec<u8>), String> {
    validate_cursor_alias(alias)?;
    if cursor_source.trim().is_empty() {
        return Err("Enter a cursor source.".into());
    }
    let source = vfp_quote(cursor_source, "Cursor source")?;
    let objects = indexed_objects(table, memo, false).map_err(|error| error.to_string())?;
    if objects
        .iter()
        .any(|(_, object)| is_cursor_alias(object, alias))
    {
        return Err(format!("Duplicate form data cursor alias {alias}."));
    }
    let environment = objects.iter().find(|(_, object)| {
        object.parent.is_empty() && object.base_class.eq_ignore_ascii_case("dataenvironment")
    });
    let (scx, sct, row, parent, insertion, count) = if let Some((row, object)) = environment {
        let last_child = objects
            .iter()
            .filter(|(_, child)| in_data_environment(child, &object.name))
            .map(|(row, _)| *row)
            .max()
            .unwrap_or(*row);
        let count = objects
            .iter()
            .filter(|(_, child)| in_data_environment(child, &object.name))
            .count();
        (
            table.to_vec(),
            memo.to_vec(),
            *row,
            object.name.as_str(),
            last_child + 1,
            count + 2,
        )
    } else {
        let layout = editable_layout(table)?;
        let row = if comment_record(&layout, 0, b"Screen")? {
            1
        } else {
            objects.first().map_or(0, |(row, _)| *row)
        };
        let (scx, sct) = insert_object(
            table.to_vec(),
            memo.to_vec(),
            row,
            "dataenvironment",
            DATA_ENVIRONMENT,
            "",
            DATA_ENVIRONMENT_PROPERTIES,
        )?;
        (scx, sct, row, DATA_ENVIRONMENT, row + 1, 2)
    };
    let names: BTreeSet<_> = objects
        .iter()
        .filter(|(_, object)| object.parent.eq_ignore_ascii_case(parent))
        .map(|(_, object)| object.name.to_ascii_lowercase())
        .collect();
    let number = (1..)
        .find(|number| !names.contains(&format!("cursor{number}")))
        .expect("the object count is bounded");
    let name = format!("Cursor{number}");
    let left = 20 + (number - 1) * 100;
    let properties = format!(
        "Top = 20\r\nLeft = {left}\r\nHeight = 90\r\nWidth = 90\r\nAlias = \"{alias}\"\r\nCursorSource = {source}\r\nName = \"{name}\"\r\n"
    );
    let (scx, sct) = insert_object(scx, sct, insertion, "cursor", &name, parent, &properties)?;
    finish_cursor_edit(scx, sct, Some((row, count)), environment.is_none())
}

/// Remove the named cursor and correct the native DataEnvironment group count.
pub fn remove_data_environment_cursor(
    table: &[u8],
    memo: &[u8],
    alias: &str,
) -> Result<(Vec<u8>, Vec<u8>), String> {
    validate_cursor_alias(alias)?;
    let layout = editable_layout(table)?;
    let objects = indexed_objects(table, memo, false).map_err(|error| error.to_string())?;
    let mut matching = objects
        .iter()
        .filter(|(_, object)| is_cursor_alias(object, alias));
    let (row, cursor) = matching.next().ok_or("Unknown form data cursor alias.")?;
    if matching.next().is_some() {
        return Err(format!("Ambiguous form data cursor alias {alias}."));
    }
    let environment = objects.iter().find(|(_, object)| {
        object.parent.is_empty()
            && object.base_class.eq_ignore_ascii_case("dataenvironment")
            && in_data_environment(cursor, &object.name)
    });
    let group = environment.map(|(environment_row, object)| {
        let count = objects
            .iter()
            .filter(|(_, child)| in_data_environment(child, &object.name))
            .count();
        (environment_row - usize::from(row < environment_row), count)
    });
    let mut scx = table.to_vec();
    let offset = usize::from(u16::from_le_bytes([table[8], table[9]])) + row * layout.record_width;
    scx.drain(offset..offset + layout.record_width);
    scx[4..8].copy_from_slice(&((layout.record_count - 1) as u32).to_le_bytes());
    finish_cursor_edit(scx, memo.to_vec(), group, false)
}

fn validate_cursor_alias(alias: &str) -> Result<(), String> {
    if !method_identifier(alias) || alias.contains('.') {
        return Err("Enter a Visual FoxPro identifier for the cursor alias.".into());
    }
    Ok(())
}

fn is_cursor_alias(object: &Object, alias: &str) -> bool {
    if !object.base_class.eq_ignore_ascii_case("cursor") {
        return false;
    }
    let property = |key| {
        let value = object.properties.get(key).map_or("", |value| value.trim());
        for (open, close) in [('"', '"'), ('\'', '\''), ('[', ']')] {
            if let Some(text) = value
                .strip_prefix(open)
                .and_then(|text| text.strip_suffix(close))
            {
                return text;
            }
        }
        value
    };
    let saved = property("alias");
    if !saved.is_empty() {
        return saved.eq_ignore_ascii_case(alias);
    }
    let source = property("cursorsource")
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or_default();
    if source.is_empty() {
        return object.name.eq_ignore_ascii_case(alias);
    }
    source.eq_ignore_ascii_case(alias)
        || source.rsplit_once('.').is_some_and(|(stem, ext)| {
            ext.eq_ignore_ascii_case("dbf") && stem.eq_ignore_ascii_case(alias)
        })
}

fn in_data_environment(object: &Object, name: &str) -> bool {
    object
        .parent
        .split('.')
        .next()
        .is_some_and(|parent| parent.eq_ignore_ascii_case(name))
}

fn finish_cursor_edit(
    table: Vec<u8>,
    mut memo: Vec<u8>,
    group: Option<(usize, usize)>,
    new_environment: bool,
) -> Result<(Vec<u8>, Vec<u8>), String> {
    let mut editor = dbf::Editor::new(table)?;
    if let Some((row, count)) = group {
        if editor
            .field("RESERVED2")
            .is_ok_and(|field| field.kind == b'M')
        {
            write_form_memo(&mut editor, &mut memo, row, "RESERVED2", &count.to_string())?;
        }
        if new_environment
            && editor
                .field("RESERVED4")
                .is_ok_and(|field| field.kind == b'M')
        {
            write_form_memo(&mut editor, &mut memo, row, "RESERVED4", "2")?;
        }
    }
    let table = editor.finish();
    parse(&table, &memo).map_err(|error| error.to_string())?;
    Ok((table, memo))
}

/// Mark an SCX record deleted while keeping other row numbers stable.
pub fn delete_object(table: Vec<u8>, row: usize) -> Result<Vec<u8>, String> {
    editable_layout(&table)?;
    let mut editor = dbf::Editor::new(table)?;
    editor.mark(row, true)?;
    Ok(editor.finish())
}

fn editable_layout(table: &[u8]) -> Result<Table<'_>, String> {
    let layout = Table::parse(table).map_err(|error| error.to_string())?;
    if (layout.code_page_mark != 0 && layout.code_page() != Some(1252))
        || layout.table_flags & 1 != 0
    {
        return Err(
            "Form editing requires Windows-1252 or an unmarked form without a structural index."
                .into(),
        );
    }
    Ok(layout)
}

fn edit_memo<'a, 'b>(
    record: &Record<'a>,
    field: &Field,
    memos: &Memos<'b>,
) -> Result<(&'a [u8], &'b [u8]), String> {
    let Value::Bytes(pointer) = record.value(field).map_err(|error| error.to_string())? else {
        return Err(format!("The object has a null {} field.", field.name));
    };
    let block = u32::from_le_bytes(pointer.try_into().map_err(|_| "Invalid memo pointer.")?);
    let raw = if block == 0 {
        &[]
    } else {
        memos.payload(block).map_err(|error| error.to_string())?
    };
    Ok((pointer, raw))
}

fn append_memo(
    table: &[u8],
    pointer: &[u8],
    updated: &[u8],
    block_size: usize,
    scx: &mut [u8],
    sct: &mut Vec<u8>,
) -> Result<(), String> {
    const MAX_PAIR_FILE: usize = 32 * 1024 * 1024;
    let offset = sct.len().div_ceil(block_size) * block_size;
    let capacity = (offset + 8 + updated.len()).div_ceil(block_size) * block_size;
    if capacity > MAX_PAIR_FILE || updated.len() > MAX_MEMO_TEXT_BYTES {
        return Err("Edited form exceeds the memo size limit.".into());
    }
    sct.resize(offset, 0);
    sct.extend_from_slice(&1_u32.to_be_bytes());
    sct.extend_from_slice(&(updated.len() as u32).to_be_bytes());
    sct.extend_from_slice(updated);
    sct.resize(capacity, 0);
    sct[..4].copy_from_slice(&((capacity / block_size) as u32).to_be_bytes());
    let slot = pointer.as_ptr().addr() - table.as_ptr().addr();
    scx[slot..slot + 4].copy_from_slice(&((offset / block_size) as u32).to_le_bytes());
    Ok(())
}

fn vfp_quote(value: &str, label: &str) -> Result<String, String> {
    if value.chars().any(char::is_control) || value.len() > 1024 {
        return Err(format!(
            "{label} must be single-line text up to 1024 bytes."
        ));
    }
    for (start, end) in [('"', '"'), ('\'', '\''), ('[', ']')] {
        if !value.contains(end) {
            return Ok(format!("{start}{value}{end}"));
        }
    }
    Err(format!(
        "{label} contains every Visual FoxPro string delimiter."
    ))
}

fn property_value(key: &str, value: &str, object: &Object) -> Result<String, String> {
    let key_lower = key.to_ascii_lowercase();
    let trimmed = value.trim();
    match key_lower.as_str() {
        "left" | "top" | "width" | "height" => {
            let n: i32 = trimmed
                .parse()
                .map_err(|_| "Enter a whole number for geometry.")?;
            let min = if matches!(key_lower.as_str(), "left" | "top") {
                -16384
            } else {
                1
            };
            if !(min..=16384).contains(&n) {
                return Err(format!("{key_lower} must be between {min} and 16384."));
            }
            Ok(n.to_string())
        }
        "tabindex" => {
            let index: u16 = trimmed.parse().map_err(|_| "Enter a valid tab index.")?;
            Ok(index.to_string())
        }
        "anchor" | "alignment" | "fontsize" | "rowsourcetype" | "style" | "borderstyle"
        | "backstyle" | "maxlength" | "scrollbars" | "columncount" | "pagecount" | "interval"
        | "windowtype" | "scalemode" => {
            let n: i32 = trimmed
                .parse()
                .map_err(|_| format!("Enter a whole number for {key_lower}."))?;
            Ok(n.to_string())
        }
        "increment" | "keyboardlowvalue" | "keyboardhighvalue" => {
            let n: f64 = trimmed
                .parse()
                .ok()
                .filter(|v: &f64| v.is_finite())
                .ok_or_else(|| format!("Enter a number for {key_lower}."))?;
            Ok(n.to_string())
        }
        "enabled" | "visible" | "readonly" | "fontbold" | "fontitalic" | "fontunderline"
        | "default" | "cancel" | "autosize" | "autocenter" | "closable" | "maxbutton"
        | "minbutton" | "movable" | "wordwrap" | "tabstop" | "sorted" => {
            match trimmed.to_ascii_uppercase().as_str() {
                ".T." | "T" | "TRUE" | "1" => Ok(".T.".to_owned()),
                ".F." | "F" | "FALSE" | "0" => Ok(".F.".to_owned()),
                _ => Err(format!("Enter .T. or .F. for {key_lower}.")),
            }
        }
        "backcolor" | "forecolor" | "bordercolor" => {
            let parts: Vec<&str> = trimmed.split(',').map(str::trim).collect();
            if parts.len() == 3 && parts.iter().all(|part| part.parse::<u8>().is_ok()) {
                return Ok(parts.join(","));
            }
            if let Ok(rgb) = trimmed.parse::<u32>() {
                return Ok(rgb.to_string());
            }
            Err(format!("Enter R,G,B (0-255) for {key_lower}."))
        }
        "caption"
            if [
                "form",
                "label",
                "commandbutton",
                "checkbox",
                "optionbutton",
                "page",
                "header",
            ]
            .iter()
            .any(|class| object.base_class.eq_ignore_ascii_case(class)) =>
        {
            vfp_quote(value, "Caption")
        }
        "controlsource" | "fontname" | "tooltiptext" | "inputmask" | "format" | "rowsource"
        | "picture" | "recordsource" => vfp_quote(value, key),
        "value" => {
            if matches!(trimmed.to_ascii_uppercase().as_str(), ".T." | ".F.") {
                Ok(trimmed.to_ascii_uppercase())
            } else if trimmed.parse::<f64>().is_ok_and(f64::is_finite) {
                Ok(trimmed.to_owned())
            } else {
                vfp_quote(value, "Value")
            }
        }
        _ => Err(format!("Property {key} is outside the editable profile.")),
    }
}

fn replace_property(text: &str, property: &str, value: &str) -> String {
    let mut lines: Vec<_> = text.split_inclusive(['\r', '\n']).collect();
    let setting = lines.iter().rposition(|line| {
        line.split_once('=')
            .is_some_and(|(key, _)| key.trim().eq_ignore_ascii_case(property))
    });
    if let Some(index) = setting {
        let line = lines[index];
        let (key, old) = line.split_once('=').expect("matched assignment");
        let ending = if line.ends_with('\r') {
            "\r"
        } else if line.ends_with('\n') {
            "\n"
        } else {
            ""
        };
        let old = old.trim_end_matches(['\r', '\n']);
        let leading = &old[..old.len() - old.trim_start().len()];
        let changed = format!("{key}={leading}{value}{ending}");
        lines[index] = &changed;
        lines.concat()
    } else {
        let separator = if text.is_empty() || text.ends_with(['\r', '\n']) {
            ""
        } else {
            "\r\n"
        };
        format!("{text}{separator}{property} = {value}\r\n")
    }
}

/// Preserve the display names of stored class properties.
pub fn class_properties(
    table: &[u8],
    memo: &[u8],
    row: usize,
) -> Result<Vec<(String, String)>, Error> {
    let table = Table::parse(table)?;
    let properties = field(&table, "PROPERTIES", b'M')?;
    let row = table.record(row).ok_or(Error::InvalidField("PROPERTIES"))?;
    let text = Memos::new(memo)?.read(&row, properties)?;
    let mut result = Vec::new();
    for (key, value) in text
        .split(['\r', '\n'])
        .filter_map(|line| line.split_once('='))
    {
        let key = key.trim();
        if !key.is_empty() {
            if result.len() == MAX_ASSIGNMENTS {
                return Err(Error::LimitExceeded("property assignments"));
            }
            result.push((key.to_owned(), value.trim().to_owned()));
        }
    }
    Ok(result)
}

fn declared_properties(
    text: &str,
    properties: &mut BTreeMap<String, String>,
    assignments_left: &mut usize,
) -> Result<(), Error> {
    for line in text.split(['\r', '\n']).map(str::trim) {
        if line.starts_with('*') {
            continue;
        }
        let name = if let Some(array) = line.strip_prefix('^') {
            let Some((name, _)) = array.trim_start().split_once('[') else {
                continue;
            };
            name.trim_end()
        } else {
            line.split_whitespace().next().unwrap_or("")
        };
        if name.contains('.') || !method_identifier(name) {
            continue;
        }
        *assignments_left = assignments_left
            .checked_sub(1)
            .ok_or(Error::LimitExceeded("property assignment count"))?;
        properties.insert(
            format!("{CUSTOM_PROPERTY_PREFIX}{}", name.to_ascii_lowercase()),
            String::new(),
        );
    }
    Ok(())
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
        if key.is_empty() || key.starts_with('\0') {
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

    #[test]
    fn starter_has_native_screen_and_font_records() {
        let (table, memo) = starter().unwrap();
        let layout = Table::parse(&table).unwrap();
        assert_eq!(layout.record_count, 4);
        assert!(comment_record(&layout, 0, b"Screen").unwrap());
        assert!(comment_record(&layout, 3, b"RESERVED").unwrap());
        assert_eq!(field(&layout, "OBJCODE", b'M').unwrap().flags(), 4);
        let mut memos = Memos::new(&memo).unwrap();
        assert_eq!(memos.blocks.block_size, 1);
        assert_eq!(
            memos
                .read(
                    &layout.record(0).unwrap(),
                    field(&layout, "RESERVED1", b'M').unwrap()
                )
                .unwrap(),
            "VERSION =   3.00"
        );
        assert!(
            !memos
                .read(
                    &layout.record(3).unwrap(),
                    field(&layout, "PROPERTIES", b'M').unwrap()
                )
                .unwrap()
                .is_empty()
        );
        let objects = indexed_objects(&table, &memo, false).unwrap();
        assert_eq!(
            objects
                .iter()
                .map(|(row, object)| (*row, object.name.as_str()))
                .collect::<Vec<_>>(),
            [(1, "Dataenvironment"), (2, "Form1")]
        );
    }

    #[test]
    fn cursors_round_trip_in_the_native_data_environment_group() {
        let (table, memo) = starter().unwrap();
        let (table, memo) =
            add_data_environment_cursor(&table, &memo, r"..\data\Clients.dbf", "Clients").unwrap();
        let (table, memo) =
            add_data_environment_cursor(&table, &memo, "orders.dbf", "Orders").unwrap();
        assert!(add_data_environment_cursor(&table, &memo, "other.dbf", "CLIENTS").is_err());
        assert!(
            add_data_environment_cursor(&table, &memo, "invalid\r\nName = x", "Other").is_err()
        );
        assert!(add_data_environment_cursor(&table, &memo, "other.dbf", "bad\talias").is_err());
        let layout = Table::parse(&table).unwrap();
        assert!(comment_record(&layout, 5, b"RESERVED").unwrap());
        let reserved2 = field(&layout, "RESERVED2", b'M').unwrap();
        assert_eq!(
            Memos::new(&memo)
                .unwrap()
                .read(&layout.record(1).unwrap(), reserved2)
                .unwrap(),
            "3"
        );
        let id = field(&layout, "UNIQUEID", b'C').unwrap();
        let ids: BTreeSet<_> = layout
            .records()
            .map(|record| {
                let Value::Bytes(id) = record.value(id).unwrap() else {
                    panic!("missing unique ID")
                };
                assert!(!id.trim_ascii().is_empty());
                id
            })
            .collect();
        assert_eq!(ids.len(), layout.record_count);
        let objects = parse(&table, &memo).unwrap();
        assert_eq!(objects[1].class, "cursor");
        assert_eq!(objects[1].base_class, "cursor");
        assert_eq!(objects[1].name, "Cursor1");
        assert_eq!(objects[1].parent, "Dataenvironment");
        assert_eq!(objects[1].properties["alias"], r#""Clients""#);
        assert_eq!(
            objects[1].properties["cursorsource"],
            r#""..\data\Clients.dbf""#
        );
        assert_eq!(objects[2].name, "Cursor2");
        assert!(objects[1].properties["left"] != objects[2].properties["left"]);
        assert_eq!(objects[3].name, "Form1");

        let (removed, updated) = remove_data_environment_cursor(&table, &memo, "CLIENTS").unwrap();
        assert_eq!(parse(&table, &updated).unwrap(), objects);
        let kept = parse(&removed, &updated).unwrap();
        assert_eq!(kept, [&objects[..1], &objects[2..]].concat());
        let layout = Table::parse(&removed).unwrap();
        assert!(comment_record(&layout, 4, b"RESERVED").unwrap());
        assert_eq!(
            Memos::new(&updated)
                .unwrap()
                .read(
                    &layout.record(1).unwrap(),
                    field(&layout, "RESERVED2", b'M').unwrap()
                )
                .unwrap(),
            "2"
        );
        assert!(remove_data_environment_cursor(&removed, &updated, "Clients").is_err());
        let (added, updated) =
            add_data_environment_cursor(&removed, &updated, "other.dbf", "Other").unwrap();
        let objects = parse(&added, &updated).unwrap();
        assert_eq!(objects[2].name, "Cursor1");
        assert_ne!(objects[1].properties["left"], objects[2].properties["left"]);
    }

    #[test]
    fn creates_a_data_environment_for_legacy_forms() {
        let (table, memo, _) = append_object(table(&[]), memo(), "form", "Legacy", "", "").unwrap();
        let (table, memo) =
            add_data_environment_cursor(&table, &memo, "items.dbf", "Items").unwrap();
        let objects = parse(&table, &memo).unwrap();
        assert_eq!(objects[0].name, "Dataenvironment");
        assert_eq!(objects[0].base_class, "dataenvironment");
        assert_eq!(objects[0].properties["datasource"], ".NULL.");
        assert_eq!(objects[1].parent, "Dataenvironment");
        assert_eq!(objects[2].name, "Legacy");
    }

    #[test]
    fn scx_header_include_is_a_default_for_forms_and_formsets_only() {
        let (table, mut memo) = starter().unwrap();
        let mut editor = dbf::Editor::new(table).unwrap();
        for (field, value) in [
            ("PROPERTIES", b"VERSION = 3.00".as_slice()),
            ("RESERVED8", b" \t..\\include\\sample.h\r\n".as_slice()),
        ] {
            let pointer = dbf::append_memo(&mut memo, value).unwrap();
            editor.set(0, field, &pointer, false).unwrap();
        }
        let table = editor.finish();
        let objects = indexed_objects(&table, &memo, false).unwrap();
        let (form_row, form) = &objects[1];
        assert_eq!(form.include_file, r"..\include\sample.h");
        assert!(
            parse_class_library(&table, &memo, false)
                .unwrap()
                .iter()
                .all(|object| object.include_file.is_empty())
        );

        let table = delete_object(table, *form_row).unwrap();
        let (table, memo, _) = append_object(table, memo, "formset", "Suite", "", "").unwrap();
        let (table, memo, _) = append_object(table, memo, "form", "Primary", "suite", "").unwrap();
        let (table, memo, sibling) =
            append_object(table, memo, "form", "Sibling", "Suite", "").unwrap();
        let (table, mut memo, _) =
            append_object(table, memo, "textbox", "Input", "Suite.Primary", "").unwrap();
        let mut editor = dbf::Editor::new(table).unwrap();
        let pointer = dbf::append_memo(&mut memo, b" own.h ").unwrap();
        editor.set(sibling, "RESERVED8", &pointer, false).unwrap();

        let objects = parse_with_methods(&editor.finish(), &memo).unwrap();
        assert_eq!(
            objects
                .iter()
                .map(|object| (object.name.as_str(), object.include_file.as_str()))
                .collect::<Vec<_>>(),
            [
                ("Dataenvironment", ""),
                ("Suite", r"..\include\sample.h"),
                ("Primary", r"..\include\sample.h"),
                ("Sibling", "own.h"),
                ("Input", "")
            ]
        );
    }

    #[test]
    fn parses_trimmed_reserved8_for_forms_and_class_libraries() {
        for (starter, read) in [(starter(), false), (starter_class(), true)] {
            let (dbf, mut memo) = starter.unwrap();
            let (row, _) = indexed_objects(&dbf, &memo, false)
                .unwrap()
                .into_iter()
                .find(|(_, object)| object.base_class == "form")
                .unwrap();
            let pointer = dbf::append_memo(&mut memo, b"  ..\\include\\shared.h\r\n").unwrap();
            let mut editor = dbf::Editor::new(dbf).unwrap();
            editor.set(row, "RESERVED8", &pointer, false).unwrap();
            let dbf = editor.finish();
            for include_methods in [false, true] {
                let objects = if read {
                    parse_class_library(&dbf, &memo, include_methods).unwrap()
                } else {
                    indexed_objects(&dbf, &memo, include_methods)
                        .unwrap()
                        .into_iter()
                        .map(|(_, object)| object)
                        .collect()
                };
                let form = objects
                    .iter()
                    .find(|object| object.base_class == "form")
                    .unwrap();
                assert_eq!(form.include_file, "..\\include\\shared.h");
            }
        }
    }

    #[test]
    fn parses_reserved3_scalars_and_arrays_with_or_without_methods() {
        let (dbf, mut memo) = starter().unwrap();
        let (row, _) = indexed_objects(&dbf, &memo, false)
            .unwrap()
            .into_iter()
            .find(|(_, object)| object.base_class == "form")
            .unwrap();
        let reserved = dbf::append_memo(
            &mut memo,
            b" cSaveSetPath Saved path\r\n*lHelper Custom method\r^aItems[1,2]\nlSetFfcPath Note\r\nCSAVESETPATH Duplicate\r\ninvalid.name Ignore",
        )
        .unwrap();
        let saved = dbf::append_memo(&mut memo, b"lSetFfcPath = .T.\r\ncOther = 'saved'").unwrap();
        let mut editor = dbf::Editor::new(dbf).unwrap();
        editor.set(row, "RESERVED3", &reserved, false).unwrap();
        editor.set(row, "PROPERTIES", &saved, false).unwrap();
        let dbf = editor.finish();

        for include_methods in [false, true] {
            let objects = indexed_objects(&dbf, &memo, include_methods).unwrap();
            let object = &objects.iter().find(|(index, _)| *index == row).unwrap().1;
            assert_eq!(
                object.custom_properties().collect::<Vec<_>>(),
                ["aitems", "csavesetpath", "lsetffcpath"]
            );
            assert_eq!(object.properties["lsetffcpath"], ".T.");
            assert_eq!(object.properties["cother"], "'saved'");
            assert!(!object.properties.contains_key("lhelper"));
            assert!(!object.properties.contains_key("csavesetpath"));
        }
    }

    #[test]
    fn reads_dotted_stored_method_names_in_physical_order() {
        let names = [
            "Grid1.Column1.Text1.Valid",
            "oleRTF.SelChange",
            "pgf1.Page1.cmdOk.Click",
            "_Private._1",
        ];
        let source: String = names
            .iter()
            .map(|name| format!("PROCEDURE {name}\r\nRETURN .T.\r\nENDPROC\r\n"))
            .collect();
        let methods = stored_methods(&source).unwrap();
        assert_eq!(
            methods.iter().map(|method| method.name).collect::<Vec<_>>(),
            names
        );
        for name in [
            "",
            ".Init",
            "Init.",
            "Grid..Valid",
            "Grid.1Valid",
            "Grid.é",
            "Grid.Valid extra",
            "Grid.Valid!",
            &"a".repeat(129),
        ] {
            assert!(!method_identifier(name), "{name}");
        }
    }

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
                include_file: String::new(),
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
    fn class_library_prefers_windows_over_other_platform_rows_with_the_same_name() {
        let mut memo = memo();
        let class = add_memo(&mut memo, b"container");
        let name = add_memo(&mut memo, b"Stopwatch");
        let child = add_memo(&mut memo, b"Timer");
        let caption = add_memo(&mut memo, b"Caption = 'Windows'");
        let definition = [class, 0, class, name, 0, 0];
        let table = table(&[
            (b"COMMENT", false, definition),
            (b"MAC", false, definition),
            (b"DOS", false, definition),
            (b"UNIX", false, definition),
            (b"ALL", false, definition),
            (b"ALL", false, [class, 0, class, child, name, 0]),
            (b"windows", false, [class, 0, class, name, 0, caption]),
        ]);
        for methods in [false, true] {
            let objects = parse_class_library(&table, &memo, methods).unwrap();
            assert_eq!(objects.len(), 1);
            assert_eq!(objects[0].name, "Stopwatch");
            assert_eq!(objects[0].properties["caption"], "'Windows'");
        }
    }

    #[test]
    fn form_metadata_skips_ole_and_ole2_binary_memo_payloads() {
        let (table, memo) = starter().unwrap();
        let (table, mut memo, row) =
            append_object(table, memo, "olecontrol", "Editor", "Form1", "Top = 10").unwrap();
        let mut editor = dbf::Editor::new(table).unwrap();
        for (field, kind) in [("OLE", 0_u32), ("OLE2", 1)] {
            let pointer = dbf::append_memo(&mut memo, b"\xd0\xcf\x11\xe0\0\xff").unwrap();
            let block_size = usize::from(u16::from_be_bytes([memo[6], memo[7]]));
            let offset = u32::from_le_bytes(pointer) as usize * block_size;
            memo[offset..offset + 4].copy_from_slice(&kind.to_be_bytes());
            editor.set(row, field, &pointer, false).unwrap();
        }
        let method = dbf::append_memo(&mut memo, b"PROCEDURE Init\nRETURN\nENDPROC").unwrap();
        editor.set(row, "METHODS", &method, false).unwrap();
        let objects = parse_with_methods(&editor.finish(), &memo).unwrap();
        let object = objects
            .iter()
            .find(|object| object.name == "Editor")
            .unwrap();
        assert_eq!(object.base_class, "olecontrol");
        assert_eq!(object.properties["top"], "10");
        assert_eq!(object.methods, "PROCEDURE Init\nRETURN\nENDPROC");
    }

    #[test]
    fn property_updates_keep_old_scx_readable_from_the_published_memo() {
        let mut old_memo = memo();
        let name = add_memo(&mut old_memo, b"Window");
        let form = add_memo(&mut old_memo, b"form");
        let properties = add_memo(
            &mut old_memo,
            b"Caption = \"Before\"\r\nTop = 5\r\nOther = ALEN(x)\r\n",
        );
        let old_table = table(&[(b"WINDOWS", false, [form, 0, form, name, 0, properties])]);
        let edits = PropertyEdits::from([(
            0,
            BTreeMap::from([
                ("caption".into(), "Café €".into()),
                ("width".into(), "280".into()),
            ]),
        )]);
        let (new_table, new_memo) = update_properties(&old_table, &old_memo, &edits).unwrap();
        assert_eq!(new_table.len(), old_table.len());
        assert_eq!(&new_memo[4..old_memo.len()], &old_memo[4..]);
        assert_eq!(
            parse(&old_table, &new_memo).unwrap(),
            parse(&old_table, &old_memo).unwrap()
        );
        let objects = parse(&new_table, &new_memo).unwrap();
        assert_eq!(objects[0].properties["caption"], r#""Café €""#);
        assert_eq!(objects[0].properties["width"], "280");
        assert_eq!(objects[0].properties["top"], "5");
        assert_eq!(objects[0].properties["other"], "ALEN(x)");
        assert!(
            update_properties(
                &old_table,
                &old_memo,
                &PropertyEdits::from([(0, BTreeMap::from([("width".into(), "-1".into())])),])
            )
            .is_err()
        );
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
