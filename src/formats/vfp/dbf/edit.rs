//! Staged edits of packed free tables, preserving existing descriptors and memo pointers.

use std::collections::HashSet;

use super::{BACKLINK_SIZE, DESCRIPTOR_SIZE, Field, HEADER_SIZE, MAX_DESCRIPTORS, Table};
use crate::formats::vfp::memo;

const MAX_EDIT_BYTES: usize = 128 * 1024 * 1024;

/// A field descriptor for a new free table.
pub type FieldSpec<'a> = (&'a str, u8, u8, u8);

/// Create an empty VFP 0x30 table and its memo sidecar when required.
pub fn create(fields: &[FieldSpec<'_>]) -> Result<(Vec<u8>, Option<Vec<u8>>), String> {
    create_with_nullable(fields, &[])
}

pub(crate) fn create_with_nullable(
    fields: &[FieldSpec<'_>],
    nullable: &[bool],
) -> Result<(Vec<u8>, Option<Vec<u8>>), String> {
    let null_bits = nullable.iter().filter(|&&flag| flag).count();
    let descriptor_count = fields.len() + usize::from(null_bits != 0);
    if fields.is_empty() || descriptor_count > MAX_DESCRIPTORS {
        return Err("invalid number of fields".into());
    }
    let start = HEADER_SIZE + DESCRIPTOR_SIZE * descriptor_count;
    let header = start + 1 + BACKLINK_SIZE;
    let mut bytes = vec![0; header];
    bytes[0] = 0x30;
    bytes[8..10].copy_from_slice(&(header as u16).to_le_bytes());
    bytes[29] = 3;
    bytes[start] = 0x0d;
    let mut names = HashSet::new();
    let mut offset = 1_u32;
    let mut has_memo = false;
    for (index, (&(name, kind, width, decimals), descriptor)) in fields
        .iter()
        .zip(
            bytes[HEADER_SIZE..start]
                .as_chunks_mut::<DESCRIPTOR_SIZE>()
                .0,
        )
        .enumerate()
    {
        if name.is_empty()
            || name.len() > 10
            || name.as_bytes()[0].is_ascii_digit()
            || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            || !names.insert(name.to_ascii_uppercase())
        {
            return Err(format!("invalid or duplicate DBF field name {name}"));
        }
        if matches!(kind, b'N' | b'F') && decimals > 0 && decimals.saturating_add(2) > width {
            return Err(format!("invalid precision for {name}"));
        }
        descriptor[..name.len()].copy_from_slice(name.to_ascii_uppercase().as_bytes());
        descriptor[11] = kind;
        descriptor[12..16].copy_from_slice(&offset.to_le_bytes());
        descriptor[16] = width;
        descriptor[17] = decimals;
        if nullable.get(index) == Some(&true) {
            descriptor[18] = 2;
        }
        offset += u32::from(width);
        has_memo |= matches!(kind, b'M' | b'G' | b'P');
    }
    if null_bits != 0 {
        let bitmap = &mut bytes[start - DESCRIPTOR_SIZE..start];
        bitmap[..10].copy_from_slice(b"_NullFlags");
        bitmap[11] = b'0';
        bitmap[12..16].copy_from_slice(&offset.to_le_bytes());
        let width = null_bits.div_ceil(8) as u8;
        bitmap[16] = width;
        bitmap[18] = 5;
        offset += u32::from(width);
    }
    bytes[10..12].copy_from_slice(
        &u16::try_from(offset)
            .map_err(|_| "record width exceeded")?
            .to_le_bytes(),
    );
    bytes[28] = if has_memo { 2 } else { 0 };
    bytes.push(0x1a);
    Table::parse(&bytes).map_err(|err| err.to_string())?;
    Ok((bytes, has_memo.then(memo::empty)))
}

/// In-memory transaction. All validation and editing precedes publication.
pub struct Editor {
    bytes: Vec<u8>,
    start: usize,
    width: usize,
    count: usize,
    fields: Vec<Field>,
    bitmap_offset: Option<usize>,
}

impl Editor {
    pub fn new(bytes: Vec<u8>) -> Result<Self, String> {
        let table = Table::parse(&bytes).map_err(|err| err.to_string())?;
        let width = table.record_width;
        let count = table.record_count;
        let fields = table.fields.clone();
        let bitmap_offset = table.bitmap_offset;
        if table.marker != 0x30 || table.table_flags & 0x04 != 0 {
            return Err("editing requires a free VFP 0x30 table".into());
        }
        let start = usize::from(u16::from_le_bytes([bytes[8], bytes[9]]));
        Ok(Self {
            bytes,
            start,
            width,
            count,
            fields,
            bitmap_offset,
        })
    }

    pub fn field(&self, name: &str) -> Result<&Field, String> {
        self.fields
            .iter()
            .find(|field| field.name.eq_ignore_ascii_case(name))
            .ok_or_else(|| format!("unknown field {name}"))
    }

    pub fn append_blank(&mut self) -> Result<usize, String> {
        let row = self.count;
        let end = self.start + row * self.width;
        if end + self.width + 1 > MAX_EDIT_BYTES {
            return Err("table size limit exceeded".into());
        }
        self.bytes.truncate(end);
        self.bytes.resize(end + self.width, b' ');
        for field in &self.fields {
            let start = end + field.offset;
            let target = &mut self.bytes[start..start + field.width];
            match field.kind {
                b'L' => target[0] = b'F',
                b'C' | b'D' | b'N' | b'F' => {}
                _ => target.fill(0),
            }
        }
        if let Some(bitmap) = self.bitmap_offset {
            self.bytes[end + bitmap..].fill(0);
        }
        self.count += 1;
        Ok(row)
    }

    pub fn set(&mut self, row: usize, name: &str, value: &[u8], right: bool) -> Result<(), String> {
        let field = self.field(name)?;
        let (offset, width, null_bit) = (field.offset, field.width, field.null_bit);
        if value.len() > width {
            return Err(format!("value exceeds the width of {name}"));
        }
        let start = self.row_start(row)?;
        let bytes = &mut self.bytes[start + offset..start + offset + width];
        bytes.fill(b' ');
        let end = if right { width } else { value.len() };
        bytes[end - value.len()..end].copy_from_slice(value);
        if let (Some(bitmap), Some(bit)) = (self.bitmap_offset, null_bit) {
            self.bytes[start + bitmap + bit / 8] &= !(1 << (bit % 8));
        }
        Ok(())
    }

    pub(crate) fn set_null(&mut self, row: usize, name: &str) -> Result<(), String> {
        let bit = self.field(name)?.null_bit.ok_or("field is not nullable")?;
        let start = self.row_start(row)?;
        let offset = self.bitmap_offset.expect("nullable fields have a bitmap");
        self.bytes[start + offset + bit / 8] |= 1 << (bit % 8);
        Ok(())
    }

    pub fn mark(&mut self, row: usize, deleted: bool) -> Result<(), String> {
        let start = self.row_start(row)?;
        self.bytes[start] = if deleted { b'*' } else { b' ' };
        Ok(())
    }

    pub fn pack(&mut self) {
        let mut kept = 0;
        for row in 0..self.count {
            let start = self.start + row * self.width;
            if self.bytes[start] != b'*' {
                self.bytes
                    .copy_within(start..start + self.width, self.start + kept * self.width);
                kept += 1;
            }
        }
        self.count = kept;
    }

    fn row_start(&self, row: usize) -> Result<usize, String> {
        if row >= self.count {
            return Err("record is out of range".into());
        }
        Ok(self.start + row * self.width)
    }

    pub fn finish(mut self) -> Vec<u8> {
        self.bytes[4..8].copy_from_slice(&(self.count as u32).to_le_bytes());
        self.bytes.truncate(self.start + self.count * self.width);
        self.bytes.push(0x1a);
        self.bytes
    }
}

/// Append a text block, keeping every previously published block readable.
pub fn append_memo(bytes: &mut Vec<u8>, value: &[u8]) -> Result<[u8; 4], String> {
    memo::append(bytes, value, MAX_EDIT_BYTES).map(u32::to_le_bytes)
}

pub(crate) fn read_memo(bytes: &[u8], pointer: &[u8]) -> Result<String, &'static str> {
    let block = u32::from_le_bytes(pointer.try_into().map_err(|_| "invalid memo pointer")?);
    if block == 0 {
        return Ok(String::new());
    }
    let payload =
        memo::Blocks::new(bytes)?
            .text(block, 1024 * 1024)
            .map_err(|error| match error {
                memo::BlockError::Invalid(message) => message,
                memo::BlockError::TextLimit => "memo text limit exceeded",
            })?;
    Ok(crate::text::decode_windows_1252(payload))
}
