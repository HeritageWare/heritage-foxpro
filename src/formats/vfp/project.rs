//! Visual FoxPro 9.0 SP2 project metadata and PJX/PJT editing.
//!
//! The DBF and FPT layout and Windows-1252 decoding are exercised with
//! synthetic project records. Paths are returned as stored, with trailing
//! NUL bytes removed.

use crate::dbf::{Field, Record, Table, Value};
use crate::text::{decode_windows_1252, encode_windows_1252};

use super::memo::{BlockError, Blocks};

mod edit;

pub use edit::{Edit, edit};

const MAX_ENTRIES: usize = 65_536;
const MAX_MEMO_BYTES: usize = 1024 * 1024;
const MAX_TOTAL_MEMO_BYTES: usize = 32 * MAX_MEMO_BYTES;

const PROJECT_FIELDS: [(&str, u8, u8); 28] = [
    ("NAME", b'M', 4),
    ("TYPE", b'C', 1),
    ("ID", b'N', 10),
    ("TIMESTAMP", b'N', 10),
    ("OUTFILE", b'M', 4),
    ("HOMEDIR", b'M', 4),
    ("EXCLUDE", b'L', 1),
    ("MAINPROG", b'L', 1),
    ("SAVECODE", b'L', 1),
    ("DEBUG", b'L', 1),
    ("ENCRYPT", b'L', 1),
    ("NOLOGO", b'L', 1),
    ("CMNTSTYLE", b'N', 1),
    ("OBJREV", b'N', 5),
    ("DEVINFO", b'M', 4),
    ("SYMBOLS", b'M', 4),
    ("OBJECT", b'M', 4),
    ("CKVAL", b'N', 6),
    ("CPID", b'N', 5),
    ("OSTYPE", b'C', 4),
    ("OSCREATOR", b'C', 4),
    ("COMMENTS", b'M', 4),
    ("RESERVED1", b'M', 4),
    ("RESERVED2", b'M', 4),
    ("SCCDATA", b'M', 4),
    ("LOCAL", b'L', 1),
    ("KEY", b'C', 32),
    ("USER", b'M', 4),
];
const PROJECT_BLOCK_SIZE: usize = 64;

/// Create a free Visual FoxPro 9 project table and memo file with only its
/// active header record. The caller chooses where and how to publish the pair.
///
/// Supply a basename including the `.pjx` extension and a home directory
/// spelling. Paths must fit the project's Windows-1252 encoding. Generated
/// metadata does not associate the project with an output file or a provider.
pub fn empty_project(project_name: &str, home: &str) -> Result<(Vec<u8>, Vec<u8>), String> {
    let (stem, extension) = project_name
        .rsplit_once('.')
        .ok_or("expected a .pjx project name")?;
    if stem.trim().is_empty()
        || !extension.eq_ignore_ascii_case("pjx")
        || project_name.contains(['<', '>', ':', '"', '/', '\\', '|', '?', '*'])
    {
        return Err("expected a .pjx project basename".to_owned());
    }
    if project_name.len().saturating_add(home.len()) > MAX_MEMO_BYTES - 2
        || project_name
            .chars()
            .chain(home.chars())
            .any(char::is_control)
    {
        return Err("invalid PJX project path length or character".to_owned());
    }
    let separator = if home.is_empty() || home.ends_with(['/', '\\']) {
        ""
    } else if home.contains('\\') || home.as_bytes().get(1) == Some(&b':') {
        "\\"
    } else {
        "/"
    };
    let path = encode_windows_1252(&format!("{home}{separator}{project_name}\0"))
        .ok_or("PJX project paths require Windows-1252 text")?;
    let home = encode_windows_1252(&format!("{home}\0"))
        .ok_or("PJX project paths require Windows-1252 text")?;
    let key = encode_windows_1252(stem)
        .ok_or("PJX project paths require Windows-1252 text")?
        .to_ascii_uppercase();

    let mut pjt = vec![0; super::memo::HEADER_SIZE];
    pjt[6..8].copy_from_slice(&(PROJECT_BLOCK_SIZE as u16).to_be_bytes());
    // The empty source-control descriptor contains no provider or path.
    let mut source_control = [0; 1048];
    source_control[0] = 2;
    source_control[4] = 1;

    let header_size = 32 + 32 * PROJECT_FIELDS.len() + 1 + 263;
    let record_width = 1 + PROJECT_FIELDS
        .iter()
        .map(|&(_, _, width)| usize::from(width))
        .sum::<usize>();
    let mut pjx = vec![0; header_size + record_width];
    pjx[0] = 0x30;
    pjx[4..8].copy_from_slice(&1u32.to_le_bytes());
    pjx[8..10].copy_from_slice(&(header_size as u16).to_le_bytes());
    pjx[10..12].copy_from_slice(&(record_width as u16).to_le_bytes());
    pjx[28] = 0x02; // Memo file present.
    pjx[29] = 0x03; // Windows-1252.
    pjx[header_size - 264] = 0x0D;
    pjx[header_size] = b' ';

    let mut offset = 1;
    for (index, (name, kind, width)) in PROJECT_FIELDS.into_iter().enumerate() {
        let descriptor = 32 + 32 * index;
        pjx[descriptor..descriptor + name.len()].copy_from_slice(name.as_bytes());
        pjx[descriptor + 11] = kind;
        pjx[descriptor + 12..descriptor + 16].copy_from_slice(&(offset as u32).to_le_bytes());
        pjx[descriptor + 16] = width;
        let end = offset + usize::from(width);
        let value = &mut pjx[header_size + offset..header_size + end];
        offset = end;

        if kind == b'M' {
            let pointer = match name {
                "NAME" | "RESERVED1" => append_project_memo(&mut pjt, &path, PROJECT_BLOCK_SIZE),
                "HOMEDIR" | "OBJECT" => append_project_memo(&mut pjt, &home, PROJECT_BLOCK_SIZE),
                "OUTFILE" => append_project_memo(&mut pjt, b"\0", PROJECT_BLOCK_SIZE),
                "DEVINFO" => append_project_memo(&mut pjt, &[0; 1795], PROJECT_BLOCK_SIZE),
                "SCCDATA" => append_project_memo(&mut pjt, &source_control, PROJECT_BLOCK_SIZE),
                _ => 0,
            };
            value.copy_from_slice(&pointer.to_le_bytes());
            continue;
        }
        value.fill(b' ');
        match name {
            "TYPE" => value[0] = b'H',
            "DEBUG" | "LOCAL" => value[0] = b'T',
            "SAVECODE" | "ENCRYPT" | "NOLOGO" => value[0] = b'F',
            "CMNTSTYLE" => value[0] = b'0',
            "OBJREV" => value.copy_from_slice(b"  260"),
            "KEY" => {
                let length = key.len().min(value.len());
                value[..length].copy_from_slice(&key[..length]);
            }
            _ => {}
        }
    }
    let next_block = (pjt.len() / PROJECT_BLOCK_SIZE) as u32;
    pjt[..4].copy_from_slice(&next_block.to_be_bytes());
    Ok((pjx, pjt))
}

fn append_project_memo(memo: &mut Vec<u8>, text: &[u8], block_size: usize) -> u32 {
    let block = (memo.len() / block_size) as u32;
    memo.extend_from_slice(&1u32.to_be_bytes());
    memo.extend_from_slice(&(text.len() as u32).to_be_bytes());
    memo.extend_from_slice(text);
    memo.resize(memo.len().next_multiple_of(block_size), 0);
    block
}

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
    blocks: Blocks<'a>,
    bytes_left: usize,
}

impl<'a> Memos<'a> {
    fn new(bytes: &'a [u8]) -> Result<Self, String> {
        let blocks = Blocks::new(bytes).map_err(|_| {
            if bytes.len() < super::memo::HEADER_SIZE {
                "truncated PJT file header"
            } else {
                "invalid PJT block size"
            }
        })?;
        Ok(Self {
            blocks,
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
        let text = self
            .blocks
            .text(block, MAX_MEMO_BYTES)
            .map_err(|error| match error {
                BlockError::Invalid(reason) => invalid(reason),
                BlockError::TextLimit => invalid("memo exceeds the text size limit"),
            })?;
        self.bytes_left = self
            .bytes_left
            .checked_sub(text.len())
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
    use super::super::memo::HEADER_SIZE as MEMO_HEADER_SIZE;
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
    fn creates_a_complete_empty_project_with_aligned_memos() {
        let (pjx, pjt) = empty_project("café.PJX", "C:\\Examples").unwrap();
        assert_eq!(
            parse(&pjx, &pjt).unwrap(),
            Project {
                original_path: "C:\\Examples\\café.PJX".to_owned(),
                home_dir: "C:\\Examples".to_owned(),
                entries: vec![],
            }
        );
        let table = Table::parse(&pjx).unwrap();
        assert_eq!(table.record_width, 130);
        assert_eq!(table.record_count, 1);
        assert_eq!(table.fields.len(), 28);
        assert_eq!(table.code_page(), Some(1252));
        let header = table.records().next().unwrap();
        let memo_pointer = |name| {
            let field = field(&table, name, b'M', 4).unwrap();
            match header.value(field).unwrap() {
                Value::Bytes(bytes) => u32::from_le_bytes(bytes.try_into().unwrap()),
                _ => panic!("expected a memo pointer"),
            }
        };
        assert_ne!(memo_pointer("NAME"), memo_pointer("RESERVED1"));
        assert_ne!(memo_pointer("HOMEDIR"), memo_pointer("OBJECT"));
        let next = u32::from_be_bytes(pjt[..4].try_into().unwrap()) as usize;
        assert_eq!(next * PROJECT_BLOCK_SIZE, pjt.len());
    }

    #[test]
    fn creates_portable_project_paths_and_rejects_unrepresentable_names() {
        let home = "/tmp/a long folder path with spaces and a memo crossing a block boundary/";
        let (pjx, pjt) = empty_project("Example.pjx", home).unwrap();
        let project = parse(&pjx, &pjt).unwrap();
        assert_eq!(project.original_path, format!("{home}Example.pjx"));
        assert_eq!(project.home_dir, home);
        assert!(empty_project("C:\\example.pjx", "").is_err());
        assert!(empty_project("example.dbf", "").is_err());
        assert!(empty_project("🦊.pjx", "").is_err());
        assert!(empty_project("example.pjx", "/tmp/bad\0path").is_err());
    }

    #[test]
    fn edits_project_members_without_overwriting_old_records_or_memos() {
        let (mut pjx, pjt) = empty_project("example.pjx", "C:\\Sources").unwrap();
        let before = pjx.clone();
        pjx.push(0x1A);
        let (table, memo) = edit(
            &pjx,
            &pjt,
            Edit::Add {
                name: "forms/Entry.scx",
                kind: b'K',
            },
        )
        .unwrap();
        assert_eq!(table.last(), Some(&0x1A));
        assert_eq!(&table[..4], &before[..4]);
        assert_eq!(&table[8..before.len()], &before[8..]);
        assert_eq!(&memo[4..pjt.len()], &pjt[4..]);
        assert_eq!(parse(&pjx, &memo).unwrap(), parse(&pjx, &pjt).unwrap());
        let (table, memo) = edit(
            &table,
            &memo,
            Edit::Add {
                name: "../data/orders.dbf",
                kind: b'D',
            },
        )
        .unwrap();
        assert!(
            edit(
                &table,
                &memo,
                Edit::Add {
                    name: ".\\FORMS\\ENTRY.SCX",
                    kind: b'K'
                },
            )
            .is_err()
        );
        assert!(edit(&table, &memo, Edit::SetMain(1)).is_err());
        let (table, updated_memo) = edit(&table, &memo, Edit::SetMain(0)).unwrap();
        assert_eq!(memo, updated_memo);
        assert!(
            edit(
                &table,
                &memo,
                Edit::SetExcluded {
                    index: 0,
                    excluded: true
                }
            )
            .is_err()
        );
        let project = parse(&table, &memo).unwrap();
        assert_eq!(project.entries[0].name, "forms\\Entry.scx");
        assert!(project.entries[0].main && !project.entries[0].excluded);
        assert_eq!(project.entries[1].name, "..\\data\\orders.dbf");
        assert!(project.entries[1].excluded);
        let (without_main, _) = edit(&table, &memo, Edit::ClearMain).unwrap();
        assert!(!parse(&without_main, &memo).unwrap().entries[0].main);
        let (removed, removed_memo) = edit(&table, &memo, Edit::Remove(0)).unwrap();
        assert_eq!(removed_memo, memo);
        assert_eq!(
            parse(&removed, &memo).unwrap().entries,
            project.entries[1..]
        );
        assert_eq!(Table::parse(&removed).unwrap().record_count, 3);
        assert!(edit(&removed, &memo, Edit::Remove(1)).is_err());
    }

    #[test]
    fn validates_project_edits_and_does_not_reuse_deleted_records() {
        let (pjx, mut pjt) = empty_project("example.pjx", "").unwrap();
        for name in [
            "C:\\main.prg",
            "forms//main.prg",
            "/main.prg",
            "bad\0.prg",
            "🦊.prg",
            "main.scx",
        ] {
            assert!(
                edit(&pjx, &pjt, Edit::Add { name, kind: b'P' }).is_err(),
                "{name}"
            );
        }
        let add_main = Edit::Add {
            name: "main.prg",
            kind: b'P',
        };
        let (table, memo) = edit(&pjx, &pjt, add_main).unwrap();
        let (table, memo) = edit(&table, &memo, Edit::Remove(0)).unwrap();
        let (table, memo) = edit(&table, &memo, add_main).unwrap();
        assert_eq!(parse(&table, &memo).unwrap().entries.len(), 1);
        assert_eq!(Table::parse(&table).unwrap().record_count, 3);

        pjt[..4].copy_from_slice(&u32::MAX.to_be_bytes());
        assert!(edit(&pjx, &pjt, add_main).is_err());
        let mut indexed = pjx;
        indexed[28] |= 1;
        assert!(edit(&indexed, &pjt, Edit::ClearMain).is_err());
    }

    #[test]
    fn setting_main_replaces_the_old_main_and_includes_the_target() {
        let (table, memo) = empty_project("example.pjx", "").unwrap();
        let (table, memo) = edit(
            &table,
            &memo,
            Edit::Add {
                name: "first.prg",
                kind: b'P',
            },
        )
        .unwrap();
        let (table, memo) = edit(
            &table,
            &memo,
            Edit::Add {
                name: "second.prg",
                kind: b'P',
            },
        )
        .unwrap();
        let (table, _) = edit(&table, &memo, Edit::SetMain(0)).unwrap();
        let (table, _) = edit(
            &table,
            &memo,
            Edit::SetExcluded {
                index: 1,
                excluded: true,
            },
        )
        .unwrap();
        assert!(parse(&table, &memo).unwrap().entries[1].excluded);
        let (table, _) = edit(&table, &memo, Edit::SetMain(1)).unwrap();
        let entries = parse(&table, &memo).unwrap().entries;
        assert!(!entries[0].main && !entries[0].excluded);
        assert!(entries[1].main && !entries[1].excluded);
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
