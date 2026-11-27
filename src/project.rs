//! Read-only Visual FoxPro 9.0 SP2 project metadata from PJX/PJT pairs.
//!
//! The DBF and FPT layout and Windows-1252 decoding are exercised with
//! synthetic project records. Paths are returned as stored, with trailing
//! NUL bytes removed.

use crate::dbf::{Field, Record, Table, Value};
use crate::text::decode_windows_1252;

const MEMO_HEADER_SIZE: usize = 512;
const MAX_ENTRIES: usize = 65_536;
const MAX_MEMO_BYTES: usize = 1024 * 1024;
const MAX_TOTAL_MEMO_BYTES: usize = 32 * MAX_MEMO_BYTES;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Project {
    pub original_path: String,
    pub home_dir: String,
    pub entries: Vec<Entry>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub kind: u8,
    pub main: bool,
    pub excluded: bool,
}

/// Read the active header and asset rows from a project table and memo file.
/// Asset rows retain physical order and the original case of their type bytes.
pub fn parse(table: &[u8], memo: &[u8]) -> Result<Project, String> {
    let table = Table::parse(table).map_err(|error| error.to_string())?;
    let name = field(&table, "NAME", b'M', 4)?;
    let home_dir = field(&table, "HOMEDIR", b'M', 4)?;
    let kind = field(&table, "TYPE", b'C', 1)?;
    let main = field(&table, "MAINPROG", b'L', 1)?;
    let excluded = field(&table, "EXCLUDE", b'L', 1)?;
    let mut memos = Memos::new(memo)?;
    let mut header = None;
    let mut entries = Vec::new();

    for record in table.records().filter(|record| !record.deleted) {
        let Value::Bytes(&[entry_kind]) = record.value(kind).map_err(|error| error.to_string())?
        else {
            return Err("missing PJX record type".to_owned());
        };
        if entry_kind == b'H' {
            if header.is_some() {
                return Err("duplicate active PJX header".to_owned());
            }
            header = Some((memos.read(&record, name)?, memos.read(&record, home_dir)?));
            continue;
        }
        if entries.len() == MAX_ENTRIES {
            return Err("PJX exceeds the entry count limit".to_owned());
        }
        entries.push(Entry {
            name: memos.read(&record, name)?,
            kind: entry_kind,
            main: logical(&record, main)?,
            excluded: logical(&record, excluded)?,
        });
    }

    let (original_path, home_dir) = header.ok_or("missing active PJX header")?;
    Ok(Project {
        original_path,
        home_dir,
        entries,
    })
}

fn field<'a>(
    table: &'a Table<'_>,
    name: &str,
    kind: u8,
    width: usize,
) -> Result<&'a Field, String> {
    let mut fields = table
        .fields
        .iter()
        .filter(|field| field.name.eq_ignore_ascii_case(name));
    match (fields.next(), fields.next()) {
        (Some(field), None) if field.kind == kind && field.width == width => Ok(field),
        _ => Err(format!("missing, duplicate, or invalid PJX field {name}")),
    }
}

fn logical(record: &Record<'_>, field: &Field) -> Result<bool, String> {
    let value = record.value(field).map_err(|error| error.to_string())?;
    Ok(value == Value::Logical(Some(true)))
}

struct Memos<'a> {
    bytes: &'a [u8],
    block_size: usize,
    bytes_left: usize,
}

impl<'a> Memos<'a> {
    fn new(bytes: &'a [u8]) -> Result<Self, String> {
        let header = bytes
            .get(..MEMO_HEADER_SIZE)
            .ok_or("truncated PJT file header")?;
        let block_size = usize::from(u16::from_be_bytes([header[6], header[7]]));
        if block_size == 0 {
            return Err("invalid PJT block size".to_owned());
        }
        Ok(Self {
            bytes,
            block_size,
            bytes_left: MAX_TOTAL_MEMO_BYTES,
        })
    }

    fn read(&mut self, record: &Record<'_>, field: &Field) -> Result<String, String> {
        let Value::Bytes(pointer) = record.value(field).map_err(|error| error.to_string())? else {
            return Ok(String::new());
        };
        let block = u32::from_le_bytes(pointer.try_into().map_err(|_| "invalid PJX memo pointer")?);
        if block == 0 {
            return Ok(String::new());
        }

        let invalid = |reason| format!("invalid PJT block {block}: {reason}");
        let offset = usize::try_from(block)
            .ok()
            .and_then(|index| index.checked_mul(self.block_size))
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
            .ok()
            .filter(|&length| length <= MAX_MEMO_BYTES)
            .ok_or_else(|| invalid("memo exceeds the text size limit"))?;
        let text = tail[8..]
            .get(..length)
            .ok_or_else(|| invalid("truncated block text"))?;
        self.bytes_left = self
            .bytes_left
            .checked_sub(length)
            .ok_or("PJT exceeds the total memo text size limit")?;
        let end = text
            .iter()
            .rposition(|&byte| byte != 0)
            .map_or(0, |index| index + 1);
        Ok(decode_windows_1252(&text[..end]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Original synthetic fixtures, assembled from the field and block layouts.
    const BLOCK_SIZE: usize = 64;
    const FIRST_BLOCK: u32 = (MEMO_HEADER_SIZE / BLOCK_SIZE) as u32;
    const OUTSIDE_FILE: u32 = u32::MAX;

    fn table(rows: &[(bool, u32, u32, u8, u8, u8)]) -> Vec<u8> {
        let fields = [
            ("NAME", b'M', 4),
            ("HOMEDIR", b'M', 4),
            ("TYPE", b'C', 1),
            ("MAINPROG", b'L', 1),
            ("EXCLUDE", b'L', 1),
        ];
        let header_size = 32 + 32 * fields.len() + 1 + 263;
        let mut bytes = vec![0; header_size];
        bytes[0] = 0x30;
        bytes[4..8].copy_from_slice(&(rows.len() as u32).to_le_bytes());
        bytes[8..10].copy_from_slice(&(header_size as u16).to_le_bytes());
        bytes[10..12].copy_from_slice(&12u16.to_le_bytes());
        bytes[28] = 0x02;
        bytes[29] = 0x03;
        let mut offset = 1u32;
        for (index, (name, kind, width)) in fields.into_iter().enumerate() {
            let start = 32 + 32 * index;
            bytes[start..start + name.len()].copy_from_slice(name.as_bytes());
            bytes[start + 11] = kind;
            bytes[start + 12..start + 16].copy_from_slice(&offset.to_le_bytes());
            bytes[start + 16] = width;
            offset += u32::from(width);
        }
        bytes[header_size - 264] = 0x0D;
        for &(deleted, name, home, kind, main, excluded) in rows {
            bytes.push(if deleted { b'*' } else { b' ' });
            bytes.extend_from_slice(&name.to_le_bytes());
            bytes.extend_from_slice(&home.to_le_bytes());
            bytes.extend_from_slice(&[kind, main, excluded]);
        }
        bytes
    }

    fn memo(blocks: &[&[u8]]) -> Vec<u8> {
        let mut bytes = vec![0; MEMO_HEADER_SIZE];
        bytes[6..8].copy_from_slice(&(BLOCK_SIZE as u16).to_be_bytes());
        for text in blocks {
            assert!(text.len() <= BLOCK_SIZE - 8);
            let offset = bytes.len();
            bytes.extend_from_slice(&1u32.to_be_bytes());
            bytes.extend_from_slice(&(text.len() as u32).to_be_bytes());
            bytes.extend_from_slice(text);
            bytes.resize(offset + BLOCK_SIZE, 0);
        }
        bytes
    }

    #[test]
    fn preserves_project_paths_flags_and_type_bytes_in_record_order() {
        let pjx = table(&[
            (true, OUTSIDE_FILE, OUTSIDE_FILE, b'H', b'X', b'X'),
            (false, FIRST_BLOCK, FIRST_BLOCK + 1, b'H', b' ', b' '),
            (false, FIRST_BLOCK + 2, OUTSIDE_FILE, b'd', b'Y', b'f'),
            (true, OUTSIDE_FILE, OUTSIDE_FILE, b'D', b'X', b'X'),
            (false, FIRST_BLOCK + 3, 0, b'D', b'?', b't'),
            (false, FIRST_BLOCK + 4, 0, 0x80, b' ', b' '),
        ]);
        let pjt = memo(&[
            b"D:\\Old Path\\caf\xe9.pjx\0\0",
            b"D:\\Old Path\\\0",
            b".\\data\\sales.dbf\0",
            b"..\\sales.dbc",
            b" \x80.bin \0",
        ]);

        let project = parse(&pjx, &pjt).unwrap();
        assert_eq!(project.original_path, "D:\\Old Path\\café.pjx");
        assert_eq!(project.home_dir, "D:\\Old Path\\");
        assert_eq!(
            project.entries,
            [
                Entry {
                    name: ".\\data\\sales.dbf".to_owned(),
                    kind: b'd',
                    main: true,
                    excluded: false,
                },
                Entry {
                    name: "..\\sales.dbc".to_owned(),
                    kind: b'D',
                    main: false,
                    excluded: true,
                },
                Entry {
                    name: " €.bin ".to_owned(),
                    kind: 0x80,
                    main: false,
                    excluded: false,
                },
            ]
        );
    }

    #[test]
    fn requires_one_active_header_and_allows_an_empty_memo_pointer() {
        let pjt = memo(&[]);
        let header = (false, 0, 0, b'H', b' ', b' ');
        let project = parse(&table(&[header]), &pjt).unwrap();
        assert_eq!(project.original_path, "");
        assert_eq!(project.home_dir, "");
        assert!(project.entries.is_empty());
        assert!(parse(&table(&[]), &pjt).is_err());
        assert!(parse(&table(&[header, header]), &pjt).is_err());
    }

    #[test]
    fn rejects_out_of_bounds_unsupported_and_oversized_memo_blocks() {
        let pjx = table(&[(false, FIRST_BLOCK, 0, b'H', b' ', b' ')]);
        let mut pjt = memo(&[b"test.pjx"]);
        assert!(parse(&pjx, &pjt[..MEMO_HEADER_SIZE - 1]).is_err());
        assert!(parse(&pjx, &pjt[..MEMO_HEADER_SIZE + 7]).is_err());
        assert!(parse(&pjx, &pjt[..MEMO_HEADER_SIZE + 9]).is_err());
        for pointer in [FIRST_BLOCK - 1, OUTSIDE_FILE] {
            let pjx = table(&[(false, pointer, 0, b'H', b' ', b' ')]);
            assert!(parse(&pjx, &pjt).is_err());
        }

        let block = &mut pjt[MEMO_HEADER_SIZE..];
        block[..4].copy_from_slice(&0u32.to_be_bytes());
        assert!(
            parse(&pjx, &pjt)
                .unwrap_err()
                .contains("expected a text block")
        );
        let block = &mut pjt[MEMO_HEADER_SIZE..];
        block[..4].copy_from_slice(&1u32.to_be_bytes());
        block[4..8].copy_from_slice(&((MAX_MEMO_BYTES + 1) as u32).to_be_bytes());
        assert!(parse(&pjx, &pjt).unwrap_err().contains("text size limit"));
        pjt[6..8].fill(0);
        assert!(parse(&pjx, &pjt).is_err());
    }
}
