//! Read-only inspection of fixed-width Visual FoxPro DBF tables.
//!
//! This profile is specification-derived from the Visual FoxPro 9.0 SP2 help
//! topics “Table File Structure”, “Visual FoxPro System Capacities” and “Code
//! Pages Supported by Visual FoxPro”. Row order and raw field bytes are
//! preserved. Index, database, and memo sidecars are never opened.
//! Variable-length fields and Blob storage are outside this profile.

mod edit;
pub(crate) use edit::create_with_nullable;
pub use edit::{ColumnSpec, Editor, FieldSpec, append_memo, create, migrate};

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

pub(crate) fn read_memo(bytes: &[u8], pointer: &[u8]) -> Result<String, &'static str> {
    if pointer == [0; 4] {
        super::memo::Blocks::optional(bytes)?;
    }
    edit::read_memo(bytes, pointer)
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
        if !matches!(marker, 0x30 | 0x31) {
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
        let mut nullable_count = 0usize;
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
                    || nullable_count == 0
                    || width != nullable_count.div_ceil(8)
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
                b'L' => 1,
                b'I' | b'M' | b'G' | b'P' => 4,
                b'Y' | b'B' | b'D' | b'T' => 8,
                _ => return Err(unsupported()),
            };
            if width != expected_width {
                return Err(invalid("incorrect width for the field type"));
            }
            let null_bit = (flags & NULLABLE != 0).then(|| {
                let bit = nullable_count;
                nullable_count += 1;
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
                autoincrement,
            });
        }
        if nullable_count != 0 && bitmap_offset.is_none() {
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
            _ => Value::Bytes(raw),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
