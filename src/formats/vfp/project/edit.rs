//! Bounded edits to fixed-width project membership and flags.

use super::{
    Blocks, MAX_ENTRIES, MAX_MEMO_BYTES, PROJECT_FIELDS, Table, append_project_memo,
    encode_windows_1252, field, parse,
};

const MAX_PAIR_FILE: usize = 32 * 1024 * 1024;

/// Edit a member by its zero-based index in [`super::Project::entries`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Edit<'a> {
    /// Append an existing project-relative path. The caller resolves the file.
    Add {
        name: &'a str,
        kind: u8,
    },
    /// Remove the member from the project without deleting the referenced file.
    Remove(usize),
    /// Set an included PRG or SCX as the project's only Main member.
    SetMain(usize),
    ClearMain,
    SetExcluded {
        index: usize,
        excluded: bool,
    },
}

/// Edit project metadata without compacting records or reusing memo blocks.
///
/// Publish the new PJT before the PJX so the old table's memo pointers remain
/// valid. The edit profile is an unindexed free Windows-1252 (or unmarked)
/// project. Appending a member requires the full fixed-width project schema.
/// These operations model stored [Add], [Remove], [SetMain] and [Exclude]
/// state. The caller handles file existence, project hooks and publication.
///
/// [Add]: https://www.vfphelp.com/vfp9/_5wn12pmst.htm
/// [Remove]: https://www.vfphelp.com/vfp9/_5wn12pnhj.htm
/// [SetMain]: https://www.vfphelp.com/vfp9/_5wn12pnmo.htm
/// [Exclude]: https://www.vfphelp.com/vfp9/_5wn12pjxz.htm
pub fn edit(table: &[u8], memo: &[u8], edit: Edit<'_>) -> Result<(Vec<u8>, Vec<u8>), String> {
    if table.len() > MAX_PAIR_FILE || memo.len() > MAX_PAIR_FILE {
        return Err("PJX/PJT exceeds the project edit size limit".into());
    }
    let layout = Table::parse(table).map_err(|error| error.to_string())?;
    if layout.marker != 0x30
        || layout.table_flags != 0x02
        || (layout.code_page_mark != 0 && layout.code_page() != Some(1252))
        || layout.fields.iter().any(|field| field.nullable())
    {
        return Err("project edits require an unindexed free Windows-1252 PJX".into());
    }
    let project = parse(table, memo)?;
    let header = usize::from(u16::from_le_bytes([table[8], table[9]]));
    let data_end = header + layout.record_width * layout.record_count;
    let fields: Vec<_> = layout
        .fields
        .iter()
        .scan(1, |offset, field| {
            let start = *offset;
            *offset += field.width;
            Some((field.name.as_str(), start..*offset))
        })
        .collect();
    let range = |name| {
        fields
            .iter()
            .find_map(|(label, span)| label.eq_ignore_ascii_case(name).then(|| span.clone()))
    };
    let main = range("MAINPROG").ok_or("missing MAINPROG")?.start;
    let exclude = range("EXCLUDE").ok_or("missing EXCLUDE")?.start;
    let kind_offset = range("TYPE").ok_or("missing TYPE")?.start;
    let records = table[header..data_end].chunks_exact(layout.record_width);
    let active: Vec<_> = records
        .clone()
        .enumerate()
        .filter(|(_, row)| row[0] == b' ' && row[kind_offset] != b'H')
        .map(|(index, _)| header + index * layout.record_width)
        .collect();
    debug_assert_eq!(active.len(), project.entries.len());
    let member = |index: usize| {
        active
            .get(index)
            .copied()
            .ok_or_else(|| format!("unknown project entry {index}"))
    };
    let mut pjx = table.to_vec();
    let mut pjt = memo.to_vec();
    match edit {
        Edit::Add { name, kind } => {
            validate_member(name, kind)?;
            if active.len() == MAX_ENTRIES || pjx.len() + layout.record_width > MAX_PAIR_FILE {
                return Err("adding a member exceeds the project edit limit".into());
            }
            if layout.fields.len() != PROJECT_FIELDS.len()
                || PROJECT_FIELDS.iter().any(|&(name, kind, width)| {
                    field(&layout, name, kind, usize::from(width)).is_err()
                })
            {
                return Err("adding a member requires the complete PJX field layout".into());
            }
            let name = name.replace('/', "\\");
            let normalized = path_key(&name);
            let absolute = path_key(&format!("{}\\{name}", project.home_dir));
            if project.entries.iter().any(|entry| {
                let key = path_key(&entry.name);
                key == normalized || key == absolute
            }) {
                return Err("a project entry already uses this path".into());
            }
            let encoded = encode_windows_1252(&format!("{name}\0"))
                .ok_or("PJX member paths require Windows-1252 text")?;
            let pointer = append_member_name(&mut pjt, &encoded)?;

            let id_span = range("ID").ok_or("missing ID")?;
            let ids = records.filter_map(|row| {
                std::str::from_utf8(&row[id_span.clone()])
                    .ok()?
                    .trim()
                    .parse::<u32>()
                    .ok()
            });
            let id = ids
                .max()
                .unwrap_or(0)
                .checked_add(1)
                .ok_or("PJX member ID limit reached")?;
            let mut row = vec![b' '; layout.record_width];
            for (definition, (_, span)) in layout.fields.iter().zip(fields) {
                let value = &mut row[span];
                if definition.kind == b'M' {
                    value.fill(0);
                }
                match definition.name.to_ascii_uppercase().as_str() {
                    "NAME" => value.copy_from_slice(&pointer.to_le_bytes()),
                    "TYPE" => value[0] = kind,
                    "ID" => value.copy_from_slice(format!("{id:>10}").as_bytes()),
                    "MAINPROG" => value[0] = b'F',
                    "EXCLUDE" => {
                        value[0] = if matches!(kind, b'D' | b'd') {
                            b'T'
                        } else {
                            b'F'
                        }
                    }
                    "LOCAL" => value[0] = b'T',
                    "KEY" => {
                        let basename = encoded[..encoded.len() - 1]
                            .rsplit(|byte| *byte == b'\\')
                            .next()
                            .unwrap_or_default();
                        let stem = basename
                            .iter()
                            .rposition(|&byte| byte == b'.')
                            .map_or(basename, |end| &basename[..end]);
                        for (destination, source) in value.iter_mut().zip(stem) {
                            *destination = source.to_ascii_uppercase();
                        }
                    }
                    _ => {}
                }
            }
            pjx.splice(data_end..data_end, row);
            pjx[4..8].copy_from_slice(&((layout.record_count + 1) as u32).to_le_bytes());
        }
        Edit::Remove(index) => pjx[member(index)?] = b'*',
        Edit::SetMain(index) => {
            let offset = member(index)?;
            let entry = &project.entries[index];
            if !matches!(entry.kind, b'P' | b'K') || !valid_kind(&entry.name, entry.kind) {
                return Err("Main requires a PRG or SCX project member".into());
            }
            clear_main(&mut pjx, &active, &project.entries, main, Some(index));
            if !entry.main {
                pjx[offset + main] = b'T';
            }
            if entry.excluded {
                pjx[offset + exclude] = b'F';
            }
        }
        Edit::ClearMain => clear_main(&mut pjx, &active, &project.entries, main, None),
        Edit::SetExcluded { index, excluded } => {
            let offset = member(index)?;
            if excluded && project.entries[index].main {
                return Err("the Main project entry must be included".into());
            }
            if project.entries[index].excluded != excluded {
                pjx[offset + exclude] = if excluded { b'T' } else { b'F' };
            }
        }
    }
    Ok((pjx, pjt))
}

fn clear_main(
    table: &mut [u8],
    offsets: &[usize],
    entries: &[super::Entry],
    main_offset: usize,
    keep: Option<usize>,
) {
    for (index, (&offset, entry)) in offsets.iter().zip(entries).enumerate() {
        if entry.main && keep != Some(index) {
            table[offset + main_offset] = b'F';
        }
    }
}

fn validate_member(name: &str, kind: u8) -> Result<(), String> {
    if name.is_empty()
        || name.len() >= MAX_MEMO_BYTES
        || name.starts_with(['\\', '/'])
        || name.ends_with(['\\', '/'])
        || name.matches(['\\', '/']).count() >= 256
        || name
            .chars()
            .any(|ch| ch.is_control() || "<>:\"|?*".contains(ch))
        || name.split(['\\', '/']).any(|component| {
            component.is_empty()
                || (!matches!(component, "." | "..") && component.ends_with(['.', ' ']))
        })
        || name
            .rsplit(['\\', '/'])
            .next()
            .is_some_and(|name| matches!(name, "." | ".."))
    {
        return Err("expected a project-relative file path".into());
    }
    if !valid_kind(name, kind) {
        return Err("unsupported project member type or mismatched extension".into());
    }
    Ok(())
}

fn valid_kind(path: &str, kind: u8) -> bool {
    let expected = match kind {
        b'P' => "prg",
        b'L' => "fll",
        b'Z' => {
            return path.rsplit_once('.').is_some_and(|(_, extension)| {
                extension.eq_ignore_ascii_case("app") || extension.eq_ignore_ascii_case("exe")
            });
        }
        b'K' => "scx",
        b'Q' => "qpr",
        b'V' => "vcx",
        b'D' => "dbf",
        b'd' => "dbc",
        b'M' => "mnx",
        b'R' => "frx",
        b'B' => "lbx",
        b'T' | b'x' => return true,
        _ => return false,
    };
    path.rsplit_once('.')
        .is_some_and(|(_, actual)| actual.eq_ignore_ascii_case(expected))
}

fn path_key(path: &str) -> String {
    let mut parts = Vec::new();
    for part in path.split(['\\', '/']) {
        match part {
            "." | "" => {}
            ".." if parts.last().is_some_and(|&last| last != "..") => {
                parts.pop();
            }
            part => parts.push(part),
        }
    }
    parts.join("\\").to_lowercase()
}

fn append_member_name(memo: &mut Vec<u8>, name: &[u8]) -> Result<u32, String> {
    let block = Blocks::new(memo)?.block_size;
    let next = u32::from_be_bytes(memo[..4].try_into().expect("validated memo header"));
    let offset = (next as usize)
        .checked_mul(block)
        .ok_or("PJT allocation exceeds the memo size limit")?
        .max(memo.len().next_multiple_of(block));
    if offset > MAX_PAIR_FILE {
        return Err("PJT allocation exceeds the memo size limit".into());
    }
    let end = (offset + 8 + name.len()).next_multiple_of(block);
    if end > MAX_PAIR_FILE {
        return Err("PJT allocation exceeds the memo size limit".into());
    }
    memo.resize(offset, 0);
    let pointer = append_project_memo(memo, name, block);
    memo[..4].copy_from_slice(&((end / block) as u32).to_be_bytes());
    Ok(pointer)
}
