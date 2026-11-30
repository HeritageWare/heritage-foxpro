//! Read-only inspection of fixed-width Visual FoxPro DBF tables.
//!
//! This profile is specification-derived from the Visual FoxPro 9.0 SP2 help
//! topics “Table File Structure”, “Visual FoxPro System Capacities” and “Code
//! Pages Supported by Visual FoxPro”. Row order and raw field bytes are
//! preserved. Index, database, and memo sidecars are never opened.
//! Varchar fields use the VFP variable-length bitmap in otherwise packed records.

mod edit;
pub use super::cdx_keys as cdx;
pub(crate) use edit::create_with_nullable;
pub use edit::{ColumnSpec, Editor, FieldSpec, append_memo};

use std::borrow::Cow;
use std::fmt;

use xbase_core::records::RecordArea;

const HEADER_SIZE: usize = 32;
const DESCRIPTOR_SIZE: usize = 32;
const BACKLINK_SIZE: usize = 263;
const MAX_DESCRIPTORS: usize = 255;
const MAX_RECORDS: u32 = 1_000_000_000;
const MAX_FILE_SIZE: u64 = 2 * 1024 * 1024 * 1024;
const NULLABLE: u8 = 0x02;
const MAX_EDIT_BYTES: usize = 128 * 1024 * 1024;

pub(crate) fn read_memo(bytes: &[u8], pointer: &[u8]) -> Result<String, &'static str> {
    if pointer == [0; 4] {
        super::memo::Blocks::optional(bytes)?;
    }
    edit::read_memo(bytes, pointer)
}

/// Create an empty VFP free table and its memo sidecar when required.
pub fn create(fields: &[FieldSpec<'_>]) -> Result<(Vec<u8>, Option<Vec<u8>>), String> {
    validate_extended(fields)?;
    if fields.iter().any(|field| field.1 == b'V') {
        create_varchar(fields, &[])
    } else {
        edit::create(fields)
    }
}

fn validate_extended(fields: &[FieldSpec<'_>]) -> Result<(), String> {
    for &(name, kind, width, decimals) in fields {
        let valid = match kind {
            b'T' => width == 8 && decimals == 0,
            b'B' => width == 8 && decimals <= 18,
            b'F' => (1..=20).contains(&width) && decimals <= 18,
            b'V' => (1..=254).contains(&width) && decimals == 0,
            _ => true,
        };
        if !valid {
            return Err(format!("invalid width or precision for {name}"));
        }
    }
    Ok(())
}

fn create_varchar(
    fields: &[FieldSpec<'_>],
    nullable: &[bool],
) -> Result<(Vec<u8>, Option<Vec<u8>>), String> {
    let mut storage = fields.to_vec();
    let mut bitmap_bits = 0;
    for (index, (_, kind, _, _)) in storage.iter_mut().enumerate() {
        bitmap_bits += usize::from(nullable.get(index) == Some(&true));
        if *kind == b'V' {
            *kind = b'C';
            bitmap_bits += 1;
        }
    }
    let (mut bytes, memo) = edit::create_with_nullable(&storage, &[])?;
    if fields.len() >= MAX_DESCRIPTORS {
        return Err("invalid number of fields".into());
    }
    bytes[0] = 0x32;
    let bitmap_at = HEADER_SIZE + fields.len() * DESCRIPTOR_SIZE;
    let old_width = u16::from_le_bytes([bytes[10], bytes[11]]);
    let old_header = u16::from_le_bytes([bytes[8], bytes[9]]);
    let bitmap_width = bitmap_bits.div_ceil(8) as u16;
    let width = old_width
        .checked_add(bitmap_width)
        .ok_or("record width exceeded")?;
    bytes[8..10].copy_from_slice(&(old_header + DESCRIPTOR_SIZE as u16).to_le_bytes());
    bytes[10..12].copy_from_slice(&width.to_le_bytes());
    for (index, field) in fields.iter().enumerate() {
        let at = HEADER_SIZE + index * DESCRIPTOR_SIZE;
        bytes[at + 11] = field.1;
        if nullable.get(index) == Some(&true) {
            bytes[at + 18] = NULLABLE;
        }
    }
    let mut bitmap = [0; DESCRIPTOR_SIZE];
    bitmap[..10].copy_from_slice(b"_NullFlags");
    bitmap[11] = b'0';
    bitmap[12..16].copy_from_slice(&u32::from(old_width).to_le_bytes());
    bitmap[16] = bitmap_width as u8;
    bitmap[18] = 5;
    bytes.splice(bitmap_at..bitmap_at, bitmap);
    Table::parse(&bytes).map_err(|err| err.to_string())?;
    Ok((bytes, memo))
}

/// Rewrite a packed table and migrate fields matched by case-insensitive name.
pub fn migrate(bytes: &[u8], columns: &[ColumnSpec]) -> Result<(Vec<u8>, Option<Vec<u8>>), String> {
    let specs: Vec<_> = columns
        .iter()
        .map(|field| (field.name.as_str(), field.kind, field.width, field.decimals))
        .collect();
    validate_extended(&specs)?;
    let old = Table::parse(bytes).map_err(|err| err.to_string())?;
    if old.marker == 0x32
        || specs.iter().any(|field| field.1 == b'V')
        || old
            .fields
            .iter()
            .any(|field| fixed_binary(field.kind) && field.flags & 4 != 0)
    {
        return migrate_extended(&old, bytes, columns, &specs);
    }
    let storage: Vec<_> = columns
        .iter()
        .cloned()
        .map(|mut field| {
            if uses_descriptor_precision(&field) {
                field.decimals = 0;
            }
            field
        })
        .collect();
    let (mut replacement, memo) = edit::migrate(bytes, &storage)?;
    for (index, field) in columns
        .iter()
        .enumerate()
        .filter(|(_, field)| uses_descriptor_precision(field))
    {
        replacement[HEADER_SIZE + index * DESCRIPTOR_SIZE + 17] = field.decimals;
    }
    Ok((replacement, memo))
}

fn uses_descriptor_precision(field: &ColumnSpec) -> bool {
    field.kind == b'B' || field.kind == b'Y' && field.decimals == 4
}

fn fixed_binary(kind: u8) -> bool {
    matches!(kind, b'I' | b'Y' | b'B' | b'T')
}

fn migrate_extended(
    old: &Table<'_>,
    bytes: &[u8],
    columns: &[ColumnSpec],
    specs: &[FieldSpec<'_>],
) -> Result<(Vec<u8>, Option<Vec<u8>>), String> {
    if old.marker == 0x31
        || old.fields.iter().any(|field| {
            field.autoincrement.is_some() || field.flags & 4 != 0 && !fixed_binary(field.kind)
        })
    {
        return Err("unsupported DBF schema for structure editing".into());
    }
    for &(name, kind, width, decimals) in specs {
        let valid = match kind {
            b'C' => (1..=254).contains(&width) && decimals == 0,
            b'N' => (1..=20).contains(&width),
            b'L' => width == 1 && decimals == 0,
            b'D' => width == 8 && decimals == 0,
            b'Y' => width == 8 && matches!(decimals, 0 | 4),
            b'M' | b'I' | b'G' | b'P' => width == 4 && decimals == 0,
            b'B' | b'F' | b'T' | b'V' => true,
            _ => false,
        };
        if !valid {
            return Err(format!("invalid width or precision for {name}"));
        }
    }
    let nullable: Vec<_> = columns.iter().map(|field| field.nullable).collect();
    let (mut replacement, memo) = if specs.iter().any(|field| field.1 == b'V') {
        create_varchar(specs, &nullable)?
    } else {
        edit::create_with_nullable(specs, &nullable)?
    };
    let header = usize::from(u16::from_le_bytes([replacement[8], replacement[9]]));
    replacement[1..4].copy_from_slice(&bytes[1..4]);
    replacement[header - BACKLINK_SIZE..header].copy_from_slice(old.backlink());
    replacement[28] |= old.table_flags & 5;
    replacement[29] = old.code_page_mark;
    for (index, column) in columns.iter().enumerate() {
        if let Some(field) = old.fields.iter().find(|field| {
            field.kind == column.kind && field.name.eq_ignore_ascii_case(&column.name)
        }) {
            replacement[HEADER_SIZE + index * DESCRIPTOR_SIZE + 18] |= field.flags & 4;
        }
    }
    // Read the new descriptors before adding the migrated records.
    let layout = Table::parse(&replacement).map_err(|err| err.to_string())?;
    let width = layout.record_width;
    let bitmap = layout.bitmap_offset;
    let fields = layout.fields;
    let size = width
        .checked_mul(old.record_count)
        .and_then(|size| size.checked_add(header + 1))
        .filter(|&size| size <= MAX_EDIT_BYTES)
        .ok_or("table size limit exceeded")?;
    replacement.resize(size, 0);
    replacement[4..8].copy_from_slice(&bytes[4..8]);
    replacement[size - 1] = 0x1a;
    let pairs: Vec<_> = fields
        .iter()
        .map(|target| {
            let source = old
                .fields
                .iter()
                .find(|field| field.name.eq_ignore_ascii_case(&target.name));
            (source, target)
        })
        .collect();
    for (row, record) in replacement[header..size - 1]
        .chunks_exact_mut(width)
        .zip(old.records())
    {
        row[0] = record.bytes[0];
        for &(source, target) in &pairs {
            migrate_field(row, bitmap, &record, source, target)?;
        }
    }
    Ok((replacement, memo))
}

fn migrate_field(
    row: &mut [u8],
    bitmap: Option<usize>,
    record: &Record<'_>,
    source: Option<&Field>,
    target: &Field,
) -> Result<(), String> {
    let span = target.offset..target.offset + target.width;
    match target.kind {
        b'L' => row[target.offset] = b'F',
        b'C' | b'D' | b'N' | b'F' => row[span.clone()].fill(b' '),
        b'V' => set_bit(row, bitmap, target.length_bit)?,
        _ => {}
    }
    let Some(source) = source else { return Ok(()) };
    let value = record.value(source).map_err(|err| err.to_string())?;
    if value == Value::Null {
        return set_bit(row, bitmap, target.null_bit);
    }
    match (source.kind, target.kind, value) {
        (b'C' | b'V', b'C' | b'V', Value::Bytes(raw)) => {
            let raw = if source.kind == b'C' && target.kind == b'V' {
                raw.trim_ascii_end()
            } else {
                raw
            };
            let len = raw.len().min(target.width);
            row[span.start..span.start + len].copy_from_slice(&raw[..len]);
            if let Some(bit) = target.length_bit {
                if len == target.width {
                    let at = bitmap.ok_or("missing Varchar bitmap")?;
                    row[at + bit / 8] &= !(1 << (bit % 8));
                } else {
                    row[span.end - 1] = len as u8;
                }
            }
        }
        (b'N' | b'F', b'N' | b'F', Value::Bytes(raw)) => {
            let raw = std::str::from_utf8(raw)
                .map_err(|err| err.to_string())?
                .trim();
            if !raw.is_empty() {
                let formatted;
                let value = if source.decimals == target.decimals {
                    raw
                } else {
                    let value = raw.parse::<f64>().map_err(|err| err.to_string())?;
                    formatted = format!(
                        "{value:.precision$}",
                        precision = usize::from(target.decimals)
                    );
                    &formatted
                };
                let start = span
                    .end
                    .checked_sub(value.len())
                    .filter(|&start| start >= span.start)
                    .ok_or_else(|| format!("value exceeds the width of {}", target.name))?;
                row[start..span.end].copy_from_slice(value.as_bytes());
            }
        }
        (old, new, _) if old == new => {
            row[span].copy_from_slice(&record.bytes[source.offset..source.offset + source.width]);
        }
        _ => return Err(format!("incompatible type change for {}", target.name)),
    }
    Ok(())
}

fn set_bit(row: &mut [u8], bitmap: Option<usize>, bit: Option<usize>) -> Result<(), String> {
    let (Some(bitmap), Some(bit)) = (bitmap, bit) else {
        return Err("field is not nullable".into());
    };
    row[bitmap + bit / 8] |= 1 << (bit % 8);
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    UnsupportedVersion(u8),
    UnsupportedTableFlags(u8),
    UnsupportedField { index: usize, kind: u8, flags: u8 },
    LimitExceeded(&'static str),
    InvalidHeader(&'static str),
    InvalidFieldDescriptor { index: usize, reason: &'static str },
    InvalidDeletionFlag { index: usize, flag: u8 },
    InvalidField,
    InvalidLogical(u8),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::UnsupportedVersion(marker) => {
                write!(f, "unsupported DBF table marker {marker:#04x}")
            }
            Self::UnsupportedTableFlags(flags) => {
                write!(f, "unsupported DBF table flags {flags:#04x}")
            }
            Self::UnsupportedField { index, kind, flags } => {
                write!(
                    f,
                    "unsupported DBF field {index} (type {kind:#04x}, flags {flags:#04x})"
                )
            }
            Self::LimitExceeded(limit) => write!(f, "DBF exceeds the {limit} limit"),
            Self::InvalidHeader(reason) => write!(f, "invalid DBF layout: {reason}"),
            Self::InvalidFieldDescriptor { index, reason } => {
                write!(f, "invalid DBF field descriptor {index}: {reason}")
            }
            Self::InvalidDeletionFlag { index, flag } => {
                write!(f, "invalid deletion flag {flag:#04x} in DBF record {index}")
            }
            Self::InvalidField => f.write_str("field does not match the record layout"),
            Self::InvalidLogical(byte) => write!(f, "invalid DBF logical byte {byte:#04x}"),
        }
    }
}

impl std::error::Error for Error {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Field {
    pub name: String,
    pub kind: u8,
    pub width: usize,
    pub decimals: u8,
    flags: u8,
    index: usize,
    offset: usize,
    null_bit: Option<usize>,
    length_bit: Option<usize>,
    autoincrement: Option<Autoincrement>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Autoincrement {
    pub next_value: i32,
    pub step: u8,
}

impl Field {
    pub fn nullable(&self) -> bool {
        self.null_bit.is_some()
    }

    pub fn flags(&self) -> u8 {
        self.flags
    }

    pub fn autoincrement(&self) -> Option<Autoincrement> {
        self.autoincrement
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Value<'a> {
    Null,
    /// Exact storage bytes, including padding and opaque memo pointers (M/G/P).
    Bytes(&'a [u8]),
    Integer(i32),
    /// Signed integer in units of 1/10,000.
    Currency(i64),
    /// A logical value or an unset marker. SQL NULL is represented by `Null`.
    Logical(Option<bool>),
}

#[derive(Debug, Clone)]
pub struct Table<'a> {
    pub marker: u8,
    pub code_page_mark: u8,
    pub table_flags: u8,
    pub record_count: usize,
    /// Width of a physical record, including its deletion byte.
    pub record_width: usize,
    /// User fields in descriptor order. The hidden null bitmap is omitted.
    pub fields: Vec<Field>,
    last_update: [u8; 3],
    backlink: Cow<'a, [u8]>,
    rows: Cow<'a, [u8]>,
    bitmap_offset: Option<usize>,
}

impl<'a> Table<'a> {
    /// Parse a packed, fixed-width VFP table with the standard backlink area.
    /// The declared record area may be followed by a single `0x1A` EOF byte.
    /// Field names in this profile are one to ten non-space ASCII characters.
    pub fn parse(bytes: &'a [u8]) -> Result<Self, Error> {
        let header = bytes
            .get(..HEADER_SIZE)
            .ok_or(Error::InvalidHeader("truncated file header"))?;
        let marker = header[0];
        if !matches!(marker, 0x30..=0x32) {
            return Err(Error::UnsupportedVersion(marker));
        }
        let table_flags = header[28];
        if table_flags & !0x07 != 0 {
            return Err(Error::UnsupportedTableFlags(table_flags));
        }
        if bytes.len() as u64 > MAX_FILE_SIZE {
            return Err(Error::LimitExceeded("2 GiB file size"));
        }

        let count = u32::from_le_bytes([header[4], header[5], header[6], header[7]]);
        if count > MAX_RECORDS {
            return Err(Error::LimitExceeded("one billion records"));
        }
        let record_count =
            usize::try_from(count).map_err(|_| Error::LimitExceeded("record count"))?;
        let data_offset = usize::from(u16::from_le_bytes([header[8], header[9]]));
        let record_width = usize::from(u16::from_le_bytes([header[10], header[11]]));
        if record_width == 0 {
            return Err(Error::InvalidHeader("zero record width"));
        }

        let terminator = data_offset
            .checked_sub(BACKLINK_SIZE + 1)
            .filter(|&offset| offset >= HEADER_SIZE && data_offset <= bytes.len())
            .ok_or(Error::InvalidHeader("invalid first record offset"))?;
        if bytes[terminator] != 0x0D {
            return Err(Error::InvalidHeader("missing field descriptor terminator"));
        }
        let (descriptors, remainder) =
            bytes[HEADER_SIZE..terminator].as_chunks::<DESCRIPTOR_SIZE>();
        if !remainder.is_empty() || descriptors.is_empty() {
            return Err(Error::InvalidHeader("invalid field descriptor area"));
        }
        if descriptors.len() > MAX_DESCRIPTORS {
            return Err(Error::LimitExceeded("255 field descriptors"));
        }

        let record_end = record_count
            .checked_mul(record_width)
            .and_then(|size| data_offset.checked_add(size))
            .filter(|&end| end <= bytes.len())
            .ok_or(Error::InvalidHeader("truncated declared record area"))?;
        if !matches!(&bytes[record_end..], [] | [0x1A]) {
            return Err(Error::InvalidHeader(
                "unexpected bytes after declared records",
            ));
        }

        let mut fields = Vec::with_capacity(descriptors.len());
        let mut next_offset = 1;
        let mut bitmap_bits = 0usize;
        let mut has_varchar = false;
        let mut bitmap_offset = None;
        let descriptor_count = descriptors.len();
        for (index, descriptor) in descriptors.iter().enumerate() {
            let invalid = |reason| Error::InvalidFieldDescriptor { index, reason };
            let kind = descriptor[11];
            let width = usize::from(descriptor[16]);
            let decimals = descriptor[17];
            let flags = descriptor[18];
            let offset = u32::from_le_bytes([
                descriptor[12],
                descriptor[13],
                descriptor[14],
                descriptor[15],
            ]);
            if usize::try_from(offset).ok() != Some(next_offset) || width == 0 {
                return Err(invalid("invalid field span"));
            }
            let offset = next_offset;
            next_offset = offset
                .checked_add(width)
                .filter(|&end| end <= record_width)
                .ok_or_else(|| invalid("field extends past record width"))?;

            let name_end = descriptor[..11]
                .iter()
                .position(|&byte| byte == 0)
                .unwrap_or(11);
            let name = &descriptor[..name_end];
            if name.is_empty() || name_end > 10 || !name.iter().all(u8::is_ascii_graphic) {
                return Err(invalid("expected an ASCII field name of 1 to 10 bytes"));
            }

            let unsupported = || Error::UnsupportedField { index, kind, flags };
            if kind == b'0' {
                if !matches!(flags, 0x01 | 0x05) {
                    return Err(unsupported());
                }
                if !name.eq_ignore_ascii_case(b"_NullFlags")
                    || index + 1 != descriptor_count
                    || bitmap_bits == 0
                    || width != bitmap_bits.div_ceil(8)
                {
                    return Err(invalid("invalid hidden null bitmap"));
                }
                bitmap_offset = Some(offset);
                continue;
            }

            // 0x04 is documented for binary C/M and is also used with
            // nullable integer and currency. 0x0C denotes autoincrement.
            let autoincrement = if marker == 0x31 && kind == b'I' && flags == 0x0C {
                Some(Autoincrement {
                    next_value: i32::from_le_bytes([
                        descriptor[19],
                        descriptor[20],
                        descriptor[21],
                        descriptor[22],
                    ]),
                    step: descriptor[23],
                })
            } else if flags & !(NULLABLE | 0x04) != 0 {
                return Err(unsupported());
            } else {
                None
            };
            let expected_width = match kind {
                b'C' | b'N' | b'F' => width,
                b'V' if marker == 0x32 && width <= 254 && decimals == 0 => width,
                b'L' => 1,
                b'I' | b'M' | b'G' | b'P' => 4,
                b'Y' | b'B' | b'D' | b'T' => 8,
                _ => return Err(unsupported()),
            };
            if width != expected_width {
                return Err(invalid("incorrect width for the field type"));
            }
            let length_bit = (kind == b'V').then(|| {
                has_varchar = true;
                let bit = bitmap_bits;
                bitmap_bits += 1;
                bit
            });
            let null_bit = (flags & NULLABLE != 0).then(|| {
                let bit = bitmap_bits;
                bitmap_bits += 1;
                bit
            });
            fields.push(Field {
                name: std::str::from_utf8(name)
                    .map_err(|_| invalid("non-ASCII field name"))?
                    .to_owned(),
                kind,
                width,
                decimals,
                flags,
                index,
                offset,
                null_bit,
                length_bit,
                autoincrement,
            });
        }
        if marker == 0x32 && !has_varchar {
            return Err(Error::UnsupportedVersion(marker));
        }
        if bitmap_bits != 0 && bitmap_offset.is_none() {
            return Err(Error::InvalidHeader("missing hidden null bitmap"));
        }
        if next_offset != record_width {
            return Err(Error::InvalidHeader("field widths do not fill the record"));
        }

        let rows = RecordArea::new(&bytes[data_offset..record_end], record_width, record_count)
            .map_err(|_| Error::InvalidHeader("truncated declared record area"))?;
        for (index, row) in rows.iter().enumerate() {
            if !matches!(row[0], b' ' | b'*') {
                return Err(Error::InvalidDeletionFlag {
                    index,
                    flag: row[0],
                });
            }
        }
        Ok(Self {
            marker,
            code_page_mark: header[29],
            table_flags,
            record_count,
            record_width,
            fields,
            last_update: [header[1], header[2], header[3]],
            backlink: Cow::Borrowed(&bytes[terminator + 1..data_offset]),
            rows: Cow::Borrowed(&bytes[data_offset..record_end]),
            bitmap_offset,
        })
    }

    /// The three last-update date bytes, in on-disk order.
    pub fn last_update(&self) -> [u8; 3] {
        self.last_update
    }

    /// The entire backlink area, including its padding.
    pub fn backlink(&self) -> &[u8] {
        &self.backlink
    }

    /// The numeric encoding identifier for a known mark. Field bytes stay raw.
    pub fn code_page(&self) -> Option<u16> {
        Self::parse_code_page(self.code_page_mark)
    }

    pub(crate) fn parse_code_page(mark: u8) -> Option<u16> {
        Some(match mark {
            0x01 => 437,
            0x02 => 850,
            0x03 | 0x57 => 1252,
            0x04 => 10000,
            0x64 => 852,
            0x65 => 866,
            0x66 => 865,
            0x67 => 861,
            0x68 => 895,
            0x69 => 620,
            0x6A => 737,
            0x6B => 857,
            0x78 => 950,
            0x79 => 949,
            0x7A => 936,
            0x7B => 932,
            0x7C => 874,
            0x7D => 1255,
            0x7E => 1256,
            0x96 => 10007,
            0x97 => 10029,
            0x98 => 10006,
            0xC8 => 1250,
            0xC9 => 1251,
            0xCA => 1254,
            0xCB => 1253,
            _ => return None,
        })
    }

    /// Retain the parsed layout and record bytes after the input buffer is released.
    pub(crate) fn to_owned_table(&self) -> Table<'static> {
        self.clone().into_owned()
    }

    pub(crate) fn into_owned(self) -> Table<'static> {
        Table {
            backlink: Cow::Owned(self.backlink.into_owned()),
            rows: Cow::Owned(self.rows.into_owned()),
            ..self
        }
    }

    pub(crate) fn storage_bytes(&self) -> usize {
        HEADER_SIZE
            + self.backlink.len()
            + self.rows.len()
            + DESCRIPTOR_SIZE * (self.fields.len() + usize::from(self.bitmap_offset.is_some()))
            + 1
    }

    pub(crate) fn same_records(&self, other: &Self) -> bool {
        self.code_page_mark == other.code_page_mark
            && self.record_width == other.record_width
            && self.fields == other.fields
            && self.rows == other.rows
    }

    pub(crate) fn deleted_at(&self, index: usize) -> bool {
        index < self.record_count && self.rows[index * self.record_width] == b'*'
    }

    /// Access a zero-based physical record. Deleted records are included.
    pub fn record(&self, index: usize) -> Option<Record<'_>> {
        (index < self.record_count).then(|| {
            let start = index * self.record_width;
            self.make_record(&self.rows[start..start + self.record_width])
        })
    }

    fn make_record<'b>(&'b self, bytes: &'b [u8]) -> Record<'b> {
        Record {
            deleted: bytes[0] == b'*',
            bytes,
            fields: &self.fields,
            bitmap_offset: self.bitmap_offset,
        }
    }

    /// Iterate all physical records in file order.
    pub fn records(&self) -> impl DoubleEndedIterator<Item = Record<'_>> {
        self.rows
            .chunks_exact(self.record_width)
            .map(|bytes| self.make_record(bytes))
    }

    /// Check a supplied FPT header. An absent or empty FPT is valid when no
    /// physical record references a memo block. Present blocks are checked on read.
    pub fn validate_memo(&self, bytes: &[u8]) -> Result<(), &'static str> {
        if super::memo::Blocks::optional(bytes)?.is_some() {
            return Ok(());
        }
        let fields: Vec<_> = self
            .fields
            .iter()
            .filter(|field| matches!(field.kind, b'M' | b'G' | b'P'))
            .collect();
        if fields.is_empty() {
            return Ok(());
        }
        for row in self.records() {
            for field in &fields {
                let value = row.value(field).map_err(|_| "invalid memo field")?;
                if matches!(value, Value::Bytes(pointer) if pointer != [0; 4]) {
                    return Err("missing memo file for a referenced block");
                }
            }
        }
        Ok(())
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Record<'a> {
    pub deleted: bool,
    bytes: &'a [u8],
    fields: &'a [Field],
    bitmap_offset: Option<usize>,
}

impl<'a> Record<'a> {
    /// Read the value described by a field from this table's layout.
    pub fn value(&self, field: &Field) -> Result<Value<'a>, Error> {
        if self.fields.get(field.index) != Some(field) {
            return Err(Error::InvalidField);
        }
        if let Some(bit) = field.null_bit {
            let bitmap_byte = self
                .bitmap_offset
                .and_then(|offset| self.bytes.get(offset + bit / 8))
                .ok_or(Error::InvalidField)?;
            if bitmap_byte & (1 << (bit % 8)) != 0 {
                return Ok(Value::Null);
            }
        }
        let raw = self
            .bytes
            .get(field.offset..)
            .and_then(|tail| tail.get(..field.width))
            .ok_or(Error::InvalidField)?;
        Ok(match field.kind {
            b'I' => Value::Integer(i32::from_le_bytes(
                raw.try_into().map_err(|_| Error::InvalidField)?,
            )),
            b'Y' => Value::Currency(i64::from_le_bytes(
                raw.try_into().map_err(|_| Error::InvalidField)?,
            )),
            b'L' => {
                let &[byte] = raw else {
                    return Err(Error::InvalidField);
                };
                Value::Logical(match byte {
                    b'T' | b't' | b'Y' | b'y' => Some(true),
                    b'F' | b'f' | b'N' | b'n' => Some(false),
                    b'?' | b' ' => None,
                    _ => return Err(Error::InvalidLogical(byte)),
                })
            }
            b'V' => {
                let bit = field.length_bit.ok_or(Error::InvalidField)?;
                let bitmap = self.bitmap_offset.ok_or(Error::InvalidField)?;
                let len = if self.bytes[bitmap + bit / 8] & (1 << (bit % 8)) == 0 {
                    raw.len()
                } else {
                    let length = usize::from(raw[raw.len() - 1]);
                    if length >= raw.len() {
                        return Err(Error::InvalidField);
                    }
                    length
                };
                Value::Bytes(&raw[..len])
            }
            _ => Value::Bytes(raw),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dbf_varchar_migration_preserves_value_lengths_and_null_bits() {
        let (mut bytes, _) = create_varchar(
            &[("NAME", b'V', 4, 0), ("CODE", b'V', 2, 0)],
            &[true, false],
        )
        .unwrap();
        let header = usize::from(u16::from_le_bytes([bytes[8], bytes[9]]));
        bytes.truncate(header);
        bytes[4..8].copy_from_slice(&2_u32.to_le_bytes());
        // NAME's length bit precedes its NULL bit. CODE uses the next length bit.
        bytes.extend_from_slice(b" AB \x03XY\x01*    Z\x01\x06\x1a");
        let table = Table::parse(&bytes).unwrap();
        assert_eq!(
            table.record(0).unwrap().value(&table.fields[0]),
            Ok(Value::Bytes(b"AB "))
        );
        assert_eq!(
            table.record(0).unwrap().value(&table.fields[1]),
            Ok(Value::Bytes(b"XY"))
        );
        assert_eq!(
            table.record(1).unwrap().value(&table.fields[0]),
            Ok(Value::Null)
        );
        assert_eq!(
            table.record(1).unwrap().value(&table.fields[1]),
            Ok(Value::Bytes(b"Z"))
        );
        let mut columns: Vec<_> = table.fields.iter().map(ColumnSpec::from).rev().collect();
        columns[0].width = 1;
        let (migrated, _) = migrate(&bytes, &columns).unwrap();
        let table = Table::parse(&migrated).unwrap();
        assert_eq!(table.marker, 0x32);
        assert_eq!(
            table.record(0).unwrap().value(&table.fields[0]),
            Ok(Value::Bytes(b"X"))
        );
        assert_eq!(
            table.record(0).unwrap().value(&table.fields[1]),
            Ok(Value::Bytes(b"AB "))
        );
        let deleted = table.record(1).unwrap();
        assert!(deleted.deleted);
        assert_eq!(deleted.value(&table.fields[1]), Ok(Value::Null));
    }

    #[test]
    fn dbf_create_validates_extended_field_width_and_precision() {
        let (bytes, _) = create(&[
            ("T", b'T', 8, 0),
            ("B", b'B', 8, 18),
            ("F", b'F', 1, 0),
            ("V", b'V', 254, 0),
        ])
        .unwrap();
        assert_eq!(Table::parse(&bytes).unwrap().marker, 0x32);
        for (kind, width, decimals) in [
            (b'T', 7, 0),
            (b'T', 8, 1),
            (b'B', 8, 19),
            (b'F', 21, 0),
            (b'F', 4, 3),
            (b'V', 255, 0),
            (b'V', 10, 1),
        ] {
            assert!(create(&[("BAD", kind, width, decimals)]).is_err());
        }
    }

    #[test]
    fn memo_validation_distinguishes_empty_sidecars_from_truncated_headers() {
        let (table, memo) = create(&[("notes", b'M', 4, 0), ("picture", b'G', 4, 0)]).unwrap();
        let mut editor = Editor::new(table).unwrap();
        let row = editor.append_blank().unwrap();
        let bytes = editor.finish();
        let table = Table::parse(&bytes).unwrap();
        assert_eq!(table.validate_memo(&[]), Ok(()));
        assert_eq!(table.validate_memo(&[0; 8]), Err("truncated file header"));

        let mut editor = Editor::new(bytes).unwrap();
        editor.set(row, "picture", &[1, 0, 0, 0], false).unwrap();
        let bytes = editor.finish();
        let table = Table::parse(&bytes).unwrap();
        assert_eq!(
            table.validate_memo(&[]),
            Err("missing memo file for a referenced block")
        );
        assert_eq!(table.validate_memo(&memo.unwrap()), Ok(()));
    }

    // Original synthetic fixtures assembled from the documented offsets.
    fn descriptor(
        name: &[u8],
        kind: u8,
        offset: u32,
        width: u8,
        decimals: u8,
        flags: u8,
    ) -> [u8; 32] {
        let mut bytes = [0; 32];
        bytes[..name.len()].copy_from_slice(name);
        bytes[11] = kind;
        bytes[12..16].copy_from_slice(&offset.to_le_bytes());
        bytes[16..19].copy_from_slice(&[width, decimals, flags]);
        bytes
    }

    fn fixture(descriptors: &[[u8; 32]], width: u16, count: u32, rows: &[u8]) -> Vec<u8> {
        let data_offset = u16::try_from(296 + 32 * descriptors.len()).unwrap();
        let mut bytes = vec![0; usize::from(data_offset)];
        bytes[0..4].copy_from_slice(&[0x30, 124, 12, 31]);
        bytes[4..8].copy_from_slice(&count.to_le_bytes());
        bytes[8..10].copy_from_slice(&data_offset.to_le_bytes());
        bytes[10..12].copy_from_slice(&width.to_le_bytes());
        for (index, descriptor) in descriptors.iter().enumerate() {
            let offset = 32 + index * 32;
            bytes[offset..offset + 32].copy_from_slice(descriptor);
        }
        bytes[32 + descriptors.len() * 32] = 0x0D;
        bytes.extend_from_slice(rows);
        bytes
    }

    #[test]
    fn reads_physical_rows_with_lossless_storage_and_sidecar_metadata() {
        let descriptors = [
            descriptor(b"TEXT", b'C', 1, 3, 0, 0x04),
            descriptor(b"NUM", b'N', 4, 6, 2, 0),
            descriptor(b"DATE", b'D', 10, 8, 0, 0),
            descriptor(b"FLAG", b'L', 18, 1, 0, 0),
            descriptor(b"NOTE", b'M', 19, 4, 0, 0),
            descriptor(b"INT", b'I', 23, 4, 0, 0),
            descriptor(b"MONEY", b'Y', 27, 8, 4, 0),
        ];
        let bytes = b" \xe9   -1.2520241231T\x04\x03\x02\x01\x00\x00\x00\x80\xfe\xff\xff\xff\xff\xff\xff\xff\
                      *                 ?\x00\x00\x00\x00\xff\xff\xff\x7f\xff\xff\xff\xff\xff\xff\xff\x7f\x1a";
        let mut file = fixture(&descriptors, 35, 2, bytes);
        file[28..30].copy_from_slice(&[0x03, 0x57]);
        let backlink_start = 32 + descriptors.len() * 32 + 1;
        let backlink = b"..\\data\\test.dbc\0";
        file[backlink_start..backlink_start + backlink.len()].copy_from_slice(backlink);

        let table = Table::parse(&file).unwrap();
        assert_eq!(table.table_flags, 0x03);
        assert_eq!(table.code_page_mark, 0x57);
        assert_eq!(table.code_page(), Some(1252));
        assert_eq!(table.last_update(), [124, 12, 31]);
        assert_eq!(table.backlink().len(), 263);
        assert_eq!(&table.backlink()[..backlink.len()], backlink);
        assert!(table.backlink()[backlink.len()..].iter().all(|&b| b == 0));
        assert_eq!(table.record_count, 2);
        assert_eq!(table.record_width, 35);
        assert_eq!(table.fields[0].flags(), 0x04);
        assert_eq!(table.fields[1].decimals, 2);

        let mut records = table.records();
        let first = records.next().unwrap();
        assert!(!first.deleted);
        let values = [
            Value::Bytes(b"\xe9  "),
            Value::Bytes(b" -1.25"),
            Value::Bytes(b"20241231"),
            Value::Logical(Some(true)),
            Value::Bytes(b"\x04\x03\x02\x01"),
            Value::Integer(i32::MIN),
            Value::Currency(-2),
        ];
        for (field, expected) in table.fields.iter().zip(values) {
            assert_eq!(first.value(field), Ok(expected));
        }
        let second = records.next().unwrap();
        assert!(second.deleted);
        assert_eq!(second.value(&table.fields[3]), Ok(Value::Logical(None)));
        assert_eq!(second.value(&table.fields[4]), Ok(Value::Bytes(&[0; 4])));
        assert_eq!(second.value(&table.fields[5]), Ok(Value::Integer(i32::MAX)));
        assert_eq!(
            second.value(&table.fields[6]),
            Ok(Value::Currency(i64::MAX))
        );
        assert!(records.next().is_none());
    }

    #[test]
    fn nullable_bits_count_only_nullable_fields_and_cross_byte_boundaries() {
        let descriptors = [
            descriptor(b"A", b'C', 1, 1, 0, 0x02),
            descriptor(b"B", b'C', 2, 1, 0, 0),
            descriptor(b"C", b'C', 3, 1, 0, 0x02),
            descriptor(b"D", b'C', 4, 1, 0, 0x02),
            descriptor(b"E", b'C', 5, 1, 0, 0x02),
            descriptor(b"F", b'C', 6, 1, 0, 0x02),
            descriptor(b"G", b'C', 7, 1, 0, 0x02),
            descriptor(b"H", b'C', 8, 1, 0, 0x02),
            descriptor(b"I", b'L', 9, 1, 0, 0x02),
            descriptor(b"J", b'I', 10, 4, 0, 0x06),
            descriptor(b"_NullFlags", b'0', 14, 2, 0, 0x05),
        ];
        let file = fixture(&descriptors, 16, 1, b"  bcdefghi\xfe\xff\xff\xff\x82\x01");
        let table = Table::parse(&file).unwrap();
        assert_eq!(table.fields.len(), 10);
        let record = table.records().next().unwrap();
        assert!(table.fields[0].nullable());
        assert!(!table.fields[1].nullable());
        assert_eq!(record.value(&table.fields[0]), Ok(Value::Bytes(b" ")));
        assert_eq!(record.value(&table.fields[1]), Ok(Value::Bytes(b"b")));
        assert_eq!(record.value(&table.fields[2]), Ok(Value::Null));
        assert_eq!(record.value(&table.fields[3]), Ok(Value::Bytes(b"d")));
        assert_eq!(record.value(&table.fields[8]), Ok(Value::Null));
        assert_eq!(record.value(&table.fields[9]), Ok(Value::Null));
    }

    #[test]
    fn preserves_fixed_width_float_datetime_and_memo_family_bytes() {
        let descriptors = [
            descriptor(b"FLOAT", b'F', 1, 4, 1, 0),
            descriptor(b"DOUBLE", b'B', 5, 8, 0, 0),
            descriptor(b"STAMP", b'T', 13, 8, 0, 0),
            descriptor(b"GEN", b'G', 21, 4, 0, 0),
            descriptor(b"IMG", b'P', 25, 4, 0, 0),
        ];
        let file = fixture(&descriptors, 29, 1, b"  1.012345678abcdefghABCDWXYZ");
        let table = Table::parse(&file).unwrap();
        let record = table.records().next().unwrap();
        let expected: &[&[u8]] = &[b" 1.0", b"12345678", b"abcdefgh", b"ABCD", b"WXYZ"];
        for (field, raw) in table.fields.iter().zip(expected) {
            assert_eq!(record.value(field), Ok(Value::Bytes(raw)));
        }
    }

    #[test]
    fn empty_tables_preserve_known_and_unknown_marks() {
        let fields = [descriptor(b"X", b'C', 1, 1, 0, 0)];
        for (mark, code_page) in [
            (0, None),
            (0xFE, None),
            (0x03, Some(1252)),
            (0xC8, Some(1250)),
        ] {
            let mut file = fixture(&fields, 2, 0, b"\x1a");
            file[28] = 0x04;
            file[29] = mark;
            let table = Table::parse(&file).unwrap();
            assert_eq!(table.record_count, 0);
            assert_eq!(table.records().count(), 0);
            assert_eq!(table.table_flags, 0x04);
            assert_eq!(table.code_page_mark, mark);
            assert_eq!(table.code_page(), code_page);
        }
    }

    #[test]
    fn reads_autoincrement_values_without_advancing_the_counter() {
        let mut id = descriptor(b"ID", b'I', 1, 4, 0, 0x0C);
        id[19..23].copy_from_slice(&40_i32.to_le_bytes());
        id[23] = 3;
        let mut file = fixture(&[id], 5, 1, b" \x25\x00\x00\x00");
        file[0] = 0x31;
        let table = Table::parse(&file).unwrap();
        assert_eq!(table.marker, 0x31);
        assert_eq!(
            table.fields[0].autoincrement(),
            Some(Autoincrement {
                next_value: 40,
                step: 3,
            })
        );
        let record = table.records().next().unwrap();
        assert_eq!(record.value(&table.fields[0]), Ok(Value::Integer(37)));
    }

    #[test]
    fn rejects_unsupported_profiles_and_enforces_limits() {
        let field = descriptor(b"X", b'C', 1, 1, 0, 0);
        let mut file = fixture(&[field], 2, 0, b"");
        for marker in [0x03, 0x32, 0xF5] {
            file[0] = marker;
            assert!(
                matches!(Table::parse(&file), Err(Error::UnsupportedVersion(found)) if found == marker)
            );
        }
        file[0] = 0x30;
        file[28] = 0x80;
        assert!(matches!(
            Table::parse(&file),
            Err(Error::UnsupportedTableFlags(0x80))
        ));

        for (kind, flags) in [(b'I', 0x0C), (b'V', 0), (b'Q', 0), (b'W', 0)] {
            let file = fixture(&[descriptor(b"X", kind, 1, 4, 0, flags)], 5, 0, b"");
            assert!(matches!(
                Table::parse(&file),
                Err(Error::UnsupportedField { .. })
            ));
        }
        let file = fixture(&[field; 256], 257, 0, b"");
        assert!(matches!(Table::parse(&file), Err(Error::LimitExceeded(_))));
        let file = fixture(&[field], 2, u32::MAX, b"");
        assert!(matches!(Table::parse(&file), Err(Error::LimitExceeded(_))));
    }

    #[test]
    fn rejects_truncated_and_inconsistent_layouts() {
        let field = descriptor(b"X", b'C', 1, 1, 0, 0);
        let file = fixture(&[field], 2, 1, b" a");
        for truncated in 0..file.len() {
            assert!(
                Table::parse(&file[..truncated]).is_err(),
                "length {truncated}"
            );
        }
        for (offset, byte) in [
            (4, 0),   // declared count omits the physical record
            (4, 2),   // declared count exceeds the physical area
            (8, 0),   // first record offset moved inside the header
            (10, 0),  // zero record width
            (44, 0),  // field overlaps the deletion byte
            (48, 2),  // field extends beyond the record width
            (64, 0),  // missing descriptor terminator
            (328, 0), // invalid deletion marker
        ] {
            let mut malformed = file.clone();
            malformed[offset] = byte;
            assert!(Table::parse(&malformed).is_err(), "offset {offset}");
        }
        let file = fixture(&[descriptor(b"I", b'I', 1, 3, 0, 0)], 4, 0, b"");
        assert!(matches!(
            Table::parse(&file),
            Err(Error::InvalidFieldDescriptor { .. })
        ));
        let file = fixture(&[field], 3, 0, b"");
        assert!(matches!(Table::parse(&file), Err(Error::InvalidHeader(_))));
    }

    #[test]
    fn rejects_missing_or_inconsistent_null_bitmap() {
        let nullable = descriptor(b"A", b'C', 1, 1, 0, 0x02);
        let file = fixture(&[nullable], 2, 0, b"");
        assert!(matches!(Table::parse(&file), Err(Error::InvalidHeader(_))));
        let bitmap = descriptor(b"_NullFlags", b'0', 2, 2, 0, 0x01);
        let file = fixture(&[nullable, bitmap], 4, 0, b"");
        assert!(matches!(
            Table::parse(&file),
            Err(Error::InvalidFieldDescriptor { index: 1, .. })
        ));
    }

    #[test]
    fn logical_values_and_mismatched_fields_report_errors_at_access() {
        let fields = [descriptor(b"FLAG", b'L', 1, 1, 0, 0)];
        let file = fixture(&fields, 2, 5, b" t*n Y f\x20X");
        let table = Table::parse(&file).unwrap();
        let mut records = table.records();
        let foreign_file = fixture(&[descriptor(b"X", b'C', 1, 1, 0, 0)], 2, 0, b"");
        let foreign = Table::parse(&foreign_file).unwrap();
        assert_eq!(
            records.next().unwrap().value(&foreign.fields[0]),
            Err(Error::InvalidField)
        );
        let mut records = table.records();
        for expected in [Some(true), Some(false), Some(true), Some(false)] {
            assert_eq!(
                records.next().unwrap().value(&table.fields[0]),
                Ok(Value::Logical(expected))
            );
        }
        assert_eq!(
            records.next().unwrap().value(&table.fields[0]),
            Err(Error::InvalidLogical(b'X'))
        );
    }
}
