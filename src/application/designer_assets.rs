//! Scoped structure and menu designer edits using staged VFP files.

use std::collections::BTreeSet;
use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use heritage_foxpro::data_session::DataSession;
use heritage_foxpro::dbf::cdx::{
    CDX_COMPACT, CDX_COMPOUND, CDX_NO_PAGE, CDX_PAGE_SIZE, CDX_STRUCTURAL, CDX_UNIQUE,
    CdxExpressions, CdxHeader, CdxInteriorEntry, CdxInteriorPage, CdxLeafEntry, CdxLeafPage,
    CdxNodeLinks,
};
use heritage_foxpro::text::{CodePage, decode_windows_1252, encode_windows_1252};
use heritage_foxpro::{dbf, menus, prg::CommandSession};

use super::paths::{MAX_DBF_BYTES, read_input, scoped_path};
use super::program::CommandTables;
use super::publication::{StagedFile, lock_for_write};

const MAX_MENU_FILE: usize = 32 * 1024 * 1024;
const MAX_CDX_BYTES: usize = 32 * 1024 * 1024;
const MAX_INDEX_TAGS: usize = 32;
const CDX_CANDIDATE: u8 = 0x04;
const CDX_BINARY: u8 = 0x10;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum IndexKind {
    Regular,
    Unique,
    Candidate,
    Binary,
}

impl IndexKind {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Regular => "Regular",
            Self::Unique => "Unique",
            Self::Candidate => "Candidate",
            Self::Binary => "Binary",
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct IndexTag {
    pub(crate) name: String,
    pub(crate) kind: IndexKind,
    pub(crate) expression: String,
    pub(crate) filter: String,
    pub(crate) descending: bool,
}

pub(crate) struct TableStructure {
    pub(crate) fields: Vec<dbf::ColumnSpec>,
    pub(crate) record_count: usize,
    pub(crate) code_page: u16,
    pub(crate) has_memo: bool,
    pub(crate) has_cdx: bool,
    pub(crate) indexes: Vec<IndexTag>,
}

pub(crate) fn structure(path: &Path) -> Result<Vec<dbf::ColumnSpec>, Box<dyn Error>> {
    let bytes = read_input(path, MAX_DBF_BYTES)?;
    Ok(dbf::Table::parse(&bytes)?
        .fields
        .iter()
        .map(dbf::ColumnSpec::from)
        .collect())
}

pub(crate) fn open_structure(root: &Path, path: &Path) -> Result<TableStructure, Box<dyn Error>> {
    let bytes = read_input(path, MAX_DBF_BYTES)?;
    let table = dbf::Table::parse(&bytes)?;
    let sidecar = existing_sibling(root, path, "cdx")?;
    let indexes = match &sidecar {
        Some(path) => read_index_tags(&read_input(path, MAX_CDX_BYTES)?, table.code_page())?,
        None => Vec::new(),
    };
    Ok(TableStructure {
        fields: table.fields.iter().map(dbf::ColumnSpec::from).collect(),
        record_count: table.record_count,
        code_page: table.code_page().unwrap_or(u16::from(table.code_page_mark)),
        has_memo: table.table_flags & 2 != 0,
        has_cdx: table.table_flags & 1 != 0 || sidecar.is_some(),
        indexes,
    })
}

pub(crate) fn save_structure(
    root: &Path,
    path: &Path,
    relative: &str,
    columns: &[dbf::ColumnSpec],
    indexes: Option<&[IndexTag]>,
    data: &DataSession,
) -> Result<TableStructure, Box<dyn Error>> {
    if columns.iter().any(|column| {
        !matches!(
            column.kind,
            b'C' | b'N' | b'L' | b'D' | b'M' | b'I' | b'Y' | b'T' | b'B' | b'F' | b'V'
        )
    }) {
        return Err("Expected field type C, N, L, D, M, I, Y, T, B, F or V.".into());
    }
    let bytes = read_input(path, MAX_DBF_BYTES)?;
    let table = dbf::Table::parse(&bytes)?;
    if indexes.is_none() && table.table_flags & 1 == 0 {
        data.rewrite_structure(path, relative, columns)?;
    } else {
        save_indexed_structure(root, path, &bytes, &table, columns, indexes)?;
    }
    open_structure(root, path)
}

fn read_index_tags(bytes: &[u8], code_page: Option<u16>) -> Result<Vec<IndexTag>, Box<dyn Error>> {
    let directory = CdxHeader::decode(cdx_page(bytes, 0, 1)?)?;
    if directory.options & CDX_STRUCTURAL == 0 || directory.key_length != 10 {
        return Err("Expected a structural CDX tag directory.".into());
    }
    let mut names = BTreeSet::new();
    let mut tags = Vec::new();
    for entry in cdx_entries(bytes, &directory, b' ', MAX_INDEX_TAGS)? {
        let name = std::str::from_utf8(&entry.key)?
            .trim_end()
            .to_ascii_uppercase();
        if !valid_tag_name(&name) || !names.insert(name.clone()) {
            return Err("Invalid or duplicate CDX tag name.".into());
        }
        let (header, expressions) = CdxHeader::decode_tag(cdx_page(bytes, entry.record, 2)?)?;
        let kind = if header.options & CDX_BINARY != 0 {
            IndexKind::Binary
        } else if header.options & CDX_CANDIDATE != 0 {
            IndexKind::Candidate
        } else if header.options & CDX_UNIQUE != 0 {
            IndexKind::Unique
        } else {
            IndexKind::Regular
        };
        let decode = |text: &[u8]| {
            code_page
                .and_then(|page| CodePage::try_from(page).ok())
                .and_then(|page| page.decode(text).ok())
                .unwrap_or_else(|| decode_windows_1252(text))
        };
        tags.push(IndexTag {
            name,
            kind,
            expression: decode(expressions.key),
            filter: decode(expressions.filter),
            descending: header.descending(),
        });
    }
    Ok(tags)
}

fn cdx_page(bytes: &[u8], offset: u32, pages: usize) -> Result<&[u8], Box<dyn Error>> {
    let offset = offset as usize;
    offset
        .is_multiple_of(CDX_PAGE_SIZE)
        .then(|| bytes.get(offset..offset.checked_add(pages * CDX_PAGE_SIZE)?))
        .flatten()
        .ok_or_else(|| "Invalid CDX page offset.".into())
}

fn cdx_entries(
    bytes: &[u8],
    header: &CdxHeader,
    trailing: u8,
    limit: usize,
) -> Result<Vec<CdxLeafEntry>, Box<dyn Error>> {
    let width = usize::from(header.key_length);
    let mut node = header.root_node;
    let mut parents = BTreeSet::new();
    loop {
        let page = cdx_page(bytes, node, 1)?;
        if page[0] & 2 != 0 {
            break;
        }
        if !parents.insert(node) || parents.len() > 16 {
            return Err("Invalid CDX tree depth.".into());
        }
        node = CdxInteriorPage::decode(page, width)?
            .entries
            .first()
            .ok_or("Empty CDX interior page.")?
            .child;
    }
    let mut entries = Vec::new();
    let mut leaves = BTreeSet::new();
    while node != CDX_NO_PAGE {
        let leaf = CdxLeafPage::decode(cdx_page(bytes, node, 1)?, width, trailing)?;
        if !leaves.insert(node) || entries.len() + leaf.entries.len() > limit {
            return Err("Invalid CDX leaf chain or entry count.".into());
        }
        entries.extend(leaf.entries);
        node = leaf.links.right;
    }
    Ok(entries)
}

fn valid_tag_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    (1..=10).contains(&bytes.len())
        && (bytes[0].is_ascii_alphabetic() || bytes[0] == b'_')
        && bytes
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
}

fn save_indexed_structure(
    root: &Path,
    path: &Path,
    old: &[u8],
    table: &dbf::Table<'_>,
    columns: &[dbf::ColumnSpec],
    requested: Option<&[IndexTag]>,
) -> Result<(), Box<dyn Error>> {
    let directory = path.parent().ok_or("Missing table directory.")?;
    let _lock = lock_for_write(directory, ".heritage-foxpro-data.lock")?;
    if scoped_path(path, Some(root))? != path
        || !path.symlink_metadata()?.is_file()
        || read_input(path, MAX_DBF_BYTES)? != old
    {
        return Err("Table changed before saving. Reopen the table designer.".into());
    }
    let existing_cdx = existing_sibling(root, path, "cdx")?;
    let cdx_path = existing_cdx
        .clone()
        .unwrap_or_else(|| path.with_extension("cdx"));
    let prior_cdx = existing_cdx
        .as_ref()
        .map(|file| read_input(file, MAX_CDX_BYTES))
        .transpose()?;
    let existing_tags;
    let tags = match requested {
        Some(tags) => tags,
        None => {
            let same_schema = columns.len() == table.fields.len()
                && columns.iter().zip(&table.fields).all(|(column, field)| {
                    column.name.eq_ignore_ascii_case(&field.name)
                        && column.kind == field.kind
                        && usize::from(column.width) == field.width
                        && column.decimals == field.decimals
                        && column.nullable == field.nullable()
                });
            if same_schema {
                return Ok(());
            }
            existing_tags = read_index_tags(
                prior_cdx.as_deref().ok_or("Missing structural CDX file.")?,
                table.code_page(),
            )?;
            &existing_tags
        }
    };
    let (mut bytes, fresh_memo) = dbf::migrate(old, columns)?;
    let prior_memo = existing_sibling(root, path, "fpt")?;
    let memo = prior_memo
        .as_ref()
        .map(|file| read_input(file, MAX_DBF_BYTES))
        .transpose()?;
    table.validate_memo(memo.as_deref().unwrap_or_default())?;
    let new_memo = fresh_memo.as_deref().filter(|_| prior_memo.is_none());
    bytes[28] &= !1;
    let cdx = if tags.is_empty() {
        None
    } else {
        let cdx = build_cdx(&bytes, memo.as_deref().or(new_memo), tags)?;
        bytes[28] |= 1;
        Some(cdx)
    };
    let table_stage = stage(path, &bytes)?;
    let memo_path = path.with_extension("fpt");
    let memo_stage = new_memo.map(|memo| stage(&memo_path, memo)).transpose()?;
    let cdx_backup = prior_cdx
        .as_deref()
        .map(|bytes| stage(&cdx_path, bytes))
        .transpose()?;
    let cdx_stage = cdx
        .as_deref()
        .map(|bytes| stage(&cdx_path, bytes))
        .transpose()?;
    if let Some(memo) = &memo_stage {
        install(memo, &memo_path, false)?;
    }
    let mut cdx_published = false;
    let result = (|| {
        if let Some(cdx) = &cdx_stage {
            install(cdx, &cdx_path, existing_cdx.is_some())?;
            cdx_published = true;
        } else if existing_cdx.is_some() {
            fs::remove_file(&cdx_path)?;
            cdx_published = true;
        }
        install(&table_stage, path, true)
    })();
    if let Err(error) = result {
        let cdx_restore = if cdx_published {
            if let Some(backup) = cdx_backup {
                fs::rename(&backup.0, &cdx_path)
            } else {
                fs::remove_file(&cdx_path)
            }
        } else {
            Ok(())
        };
        let memo_restore = if memo_stage.is_some() {
            fs::remove_file(&memo_path)
        } else {
            Ok(())
        };
        cdx_restore?;
        memo_restore?;
        return Err(error.into());
    }
    Ok(())
}

struct IndexWorkspace(PathBuf);

impl IndexWorkspace {
    fn new() -> std::io::Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().canonicalize()?.join(format!(
            "heritage-foxpro-index-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed),
        ));
        let mut directory = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            directory.mode(0o700);
        }
        directory.create(&path)?;
        Ok(Self(path))
    }
}

impl Drop for IndexWorkspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn build_cdx(
    bytes: &[u8],
    memo: Option<&[u8]>,
    tags: &[IndexTag],
) -> Result<Vec<u8>, Box<dyn Error>> {
    let table = dbf::Table::parse(bytes)?;
    let count = table.record_count;
    let code_page = table.code_page();
    let encode = |expression: &str| {
        if let Some(page) = code_page.and_then(|page| CodePage::try_from(page).ok()) {
            return page.encode(expression).ok();
        }
        encode_windows_1252(expression)
    };
    let mut names = BTreeSet::new();
    if tags.len() > MAX_INDEX_TAGS {
        return Err("Too many structural CDX tags.".into());
    }
    for tag in tags {
        if !valid_tag_name(&tag.name) || !names.insert(tag.name.to_ascii_uppercase()) {
            return Err("Invalid or duplicate CDX tag name.".into());
        }
        if tag.kind == IndexKind::Binary {
            return Err("Writing native VFP binary CDX tags is unsupported.".into());
        }
        for expression in [&tag.expression, &tag.filter] {
            if expression.contains([';', '\r', '\n', '\0']) {
                return Err("Expected a single CDX expression.".into());
            }
        }
        if tag.expression.trim().is_empty() {
            return Err("Missing CDX key expression.".into());
        }
    }
    let workspace = IndexWorkspace::new()?;
    let dbf_path = workspace.0.join("design.dbf");
    let cdx_path = workspace.0.join("design.cdx");
    if let Some(memo) = memo {
        fs::write(dbf_path.with_extension("fpt"), memo)?;
    }
    let mut image = vec![0; 2 * CDX_PAGE_SIZE];
    let mut directory = Vec::with_capacity(tags.len());
    for tag in tags {
        fs::write(&dbf_path, bytes)?;
        let mut session = CommandSession::default();
        let mut host = CommandTables::new(&workspace.0, &workspace.0);
        let mut sink = std::io::sink();
        session.execute_with_host("USE design", &mut host, &mut sink)?;
        session.execute_with_host(
            &format!("INDEX ON {} TAG KEYEXPR", tag.expression),
            &mut host,
            &mut sink,
        )?;
        if !tag.filter.is_empty() {
            session.execute_with_host(
                &format!("INDEX ON {} TAG FOREXPR", tag.filter),
                &mut host,
                &mut sink,
            )?;
        }
        let built = read_input(&cdx_path, MAX_CDX_BYTES)?;
        fs::remove_file(&cdx_path)?;
        let catalog = CdxHeader::decode(cdx_page(&built, 0, 1)?)?;
        let locations = cdx_entries(&built, &catalog, b' ', 2)?;
        let key_location = locations
            .iter()
            .find(|entry| entry.key == b"KEYEXPR   ")
            .ok_or("Missing generated key tag.")?;
        let key_header = CdxHeader::decode(cdx_page(&built, key_location.record, 1)?)?;
        // The runtime writer stores uncompressed keys, so the padding byte
        // does not affect reading its pages.
        let mut keys = cdx_entries(&built, &key_header, 0, count)?;
        if !tag.filter.is_empty() {
            let filter_location = locations
                .iter()
                .find(|entry| entry.key == b"FOREXPR   ")
                .ok_or("Missing generated filter tag.")?;
            let filter_header = CdxHeader::decode(cdx_page(&built, filter_location.record, 1)?)?;
            let entries = cdx_entries(&built, &filter_header, 0, count)?;
            if filter_header.key_length != 1
                || entries
                    .iter()
                    .any(|entry| !matches!(entry.key.as_slice(), [0 | b'F' | b'T']))
            {
                return Err("Expected a logical CDX filter expression.".into());
            }
            let records: BTreeSet<_> = entries
                .into_iter()
                .filter(|entry| entry.key == b"T")
                .map(|entry| entry.record)
                .collect();
            keys.retain(|entry| records.contains(&entry.record));
        }
        if tag.kind == IndexKind::Candidate
            && keys.windows(2).any(|pair| pair[0].key == pair[1].key)
        {
            return Err(format!("Uniqueness of index {} is violated.", tag.name).into());
        }
        if tag.kind == IndexKind::Unique {
            keys.dedup_by(|later, earlier| later.key == earlier.key);
        }
        let offset = allocate_cdx(&mut image, 2)?;
        let width = usize::from(key_header.key_length);
        let root = write_cdx_tree(&mut image, &keys, width)?;
        let flags = match tag.kind {
            IndexKind::Regular => 0,
            IndexKind::Unique => CDX_UNIQUE,
            IndexKind::Candidate => CDX_CANDIDATE,
            IndexKind::Binary => unreachable!(),
        };
        let mut header = CdxHeader::new(
            root,
            key_header.key_length,
            CDX_COMPACT | CDX_COMPOUND | flags,
        );
        header.set_descending(tag.descending);
        let key = encode(&tag.expression)
            .ok_or("CDX expression cannot be encoded in the table code page.")?;
        let filter =
            encode(&tag.filter).ok_or("CDX filter cannot be encoded in the table code page.")?;
        let header = header.encode_tag(CdxExpressions {
            key: &key,
            filter: &filter,
        })?;
        image[offset..offset + header.len()].copy_from_slice(&header);
        let mut name = tag.name.to_ascii_uppercase().into_bytes();
        name.resize(10, b' ');
        directory.push(CdxLeafEntry {
            key: name,
            record: offset as u32,
        });
    }
    directory.sort_unstable_by(|left, right| left.key.cmp(&right.key));
    let root = write_cdx_tree(&mut image, &directory, 10)?;
    let header = CdxHeader::new(root, 10, CDX_STRUCTURAL | CDX_COMPACT | CDX_COMPOUND);
    let header = header.encode_tag(CdxExpressions::default())?;
    image[..header.len()].copy_from_slice(&header);
    Ok(image)
}

fn allocate_cdx(image: &mut Vec<u8>, pages: usize) -> Result<usize, Box<dyn Error>> {
    let offset = image.len();
    let size = offset + pages * CDX_PAGE_SIZE;
    if size > MAX_CDX_BYTES {
        return Err("CDX file size limit exceeded.".into());
    }
    image.resize(size, 0);
    Ok(offset)
}

fn write_cdx_tree(
    image: &mut Vec<u8>,
    entries: &[CdxLeafEntry],
    width: usize,
) -> Result<u32, Box<dyn Error>> {
    // Reserve for uncompressed keys and the maximum descriptor stride.
    let capacity = (CDX_PAGE_SIZE - 24) / (width + 6);
    let leaf_count = entries.len().div_ceil(capacity).max(1);
    let start = allocate_cdx(image, leaf_count)?;
    let mut level = Vec::with_capacity(leaf_count);
    for index in 0..leaf_count {
        let offset = start + index * CDX_PAGE_SIZE;
        let entries = &entries[index * capacity..((index + 1) * capacity).min(entries.len())];
        // Keep suffix bytes explicit, so the page can use either the
        // character or numeric trailing-byte convention when it is read.
        let mut endings = [false; 256];
        for entry in entries {
            endings[usize::from(entry.key[width - 1])] = true;
        }
        let trailing = endings
            .iter()
            .position(|&used| !used)
            .expect("fewer than 256 leaf keys") as u8;
        let page = CdxLeafPage {
            links: cdx_links(start, index, leaf_count),
            entries: entries.to_vec(),
        }
        .encode(width, trailing)?;
        image[offset..offset + CDX_PAGE_SIZE].copy_from_slice(&page);
        if let Some(last) = entries.last() {
            level.push(CdxInteriorEntry {
                key: last.key.clone(),
                record: last.record,
                child: offset as u32,
            });
        }
    }
    if leaf_count == 1 {
        return Ok(start as u32);
    }
    let capacity = (CDX_PAGE_SIZE - 12) / (width + 8);
    while level.len() > 1 {
        let page_count = level.len().div_ceil(capacity);
        let start = allocate_cdx(image, page_count)?;
        let mut next = Vec::with_capacity(page_count);
        for (index, entries) in level.chunks(capacity).enumerate() {
            let offset = start + index * CDX_PAGE_SIZE;
            let page = CdxInteriorPage {
                links: cdx_links(start, index, page_count),
                entries: entries.to_vec(),
            }
            .encode(width)?;
            image[offset..offset + CDX_PAGE_SIZE].copy_from_slice(&page);
            let last = entries.last().expect("nonempty CDX interior page");
            next.push(CdxInteriorEntry {
                key: last.key.clone(),
                record: last.record,
                child: offset as u32,
            });
        }
        level = next;
    }
    Ok(level[0].child)
}

fn cdx_links(start: usize, index: usize, count: usize) -> CdxNodeLinks {
    let offset = |index| (start + index * CDX_PAGE_SIZE) as u32;
    CdxNodeLinks {
        root: count == 1,
        left: index.checked_sub(1).map_or(CDX_NO_PAGE, offset),
        right: if index + 1 < count {
            offset(index + 1)
        } else {
            CDX_NO_PAGE
        },
    }
}

pub(crate) fn open_menu(root: &Path, path: &Path) -> Result<Vec<menus::Item>, Box<dyn Error>> {
    let bytes = read_input(path, MAX_MENU_FILE)?;
    if bytes.is_empty() {
        return Ok(menus::starter_items());
    }
    let memo = existing_sibling(root, path, "mnt")?
        .map(|file| read_input(&file, MAX_MENU_FILE))
        .transpose()?
        .unwrap_or_default();
    let items = menus::parse(&bytes, &memo)?;
    Ok(if items.is_empty() {
        menus::starter_items()
    } else {
        items
    })
}

pub(crate) fn save_menu(
    root: &Path,
    path: &Path,
    items: &[menus::Item],
) -> Result<(PathBuf, String), Box<dyn Error>> {
    let text = menus::generate(items)?;
    let mpr_bytes = encode_windows_1252(&text).ok_or("Menu source requires Windows-1252.")?;
    let directory = path.parent().ok_or("Missing menu directory.")?;
    let _lock = lock_for_write(directory, ".heritage-foxpro-designer.lock")?;
    if scoped_path(path, Some(root))? != path || !path.symlink_metadata()?.is_file() {
        return Err("Menu file moved before saving.".into());
    }
    let prior_table = read_input(path, MAX_MENU_FILE)?;
    let memo = existing_sibling(root, path, "mnt")?;
    let prior_memo = memo
        .as_ref()
        .map(|file| read_input(file, MAX_MENU_FILE))
        .transpose()?;
    let (table, updated_memo) = if prior_table.is_empty() {
        let (table, memo) = menus::starter()?;
        menus::update(&table, &memo, items)?
    } else {
        menus::update(
            &prior_table,
            prior_memo.as_deref().unwrap_or_default(),
            items,
        )?
    };
    if updated_memo.len() > MAX_MENU_FILE {
        return Err("Menu memo size limit exceeded.".into());
    }
    let target = existing_sibling(root, path, "mpr")?.unwrap_or_else(|| path.with_extension("mpr"));
    let mpr_stage = stage(&target, &mpr_bytes)?;
    let table_stage = stage(path, &table)?;
    let table_backup = stage(path, &prior_table)?;
    let memo_path = memo.unwrap_or_else(|| path.with_extension("mnt"));
    let memo_changed = updated_memo != prior_memo.as_deref().unwrap_or_default();
    let memo_stage = memo_changed
        .then(|| stage(&memo_path, &updated_memo))
        .transpose()?;
    let memo_backup = if memo_changed {
        prior_memo
            .as_ref()
            .map(|bytes| stage(&memo_path, bytes))
            .transpose()?
    } else {
        None
    };

    if let Some(staged) = &memo_stage {
        install(staged, &memo_path, prior_memo.is_some())?;
    }
    let mut table_installed = false;
    let result = (|| {
        fs::rename(&table_stage.0, path)?;
        table_installed = true;
        install(&mpr_stage, &target, target.exists())
    })();
    if let Err(error) = result {
        if table_installed {
            fs::rename(&table_backup.0, path)?;
        }
        if memo_stage.is_some() {
            if let Some(backup) = memo_backup {
                fs::rename(&backup.0, &memo_path)?;
            } else {
                fs::remove_file(&memo_path)?;
            }
        }
        return Err(error.into());
    }
    Ok((target, text))
}

fn existing_sibling(
    root: &Path,
    path: &Path,
    extension: &str,
) -> Result<Option<PathBuf>, Box<dyn Error>> {
    let target = path.with_extension(extension);
    let name = target.file_name().ok_or("Missing designer file name.")?;
    let directory = target.parent().ok_or("Missing designer directory.")?;
    let mut found = None;
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        if entry
            .file_name()
            .to_string_lossy()
            .eq_ignore_ascii_case(&name.to_string_lossy())
        {
            if found.is_some() || !entry.file_type()?.is_file() {
                return Err("Expected a single regular designer file.".into());
            }
            found = Some(scoped_path(&entry.path(), Some(root))?);
        }
    }
    Ok(found)
}

fn stage(path: &Path, bytes: &[u8]) -> std::io::Result<StagedFile> {
    let parent = path
        .parent()
        .ok_or_else(|| std::io::Error::other("Missing designer directory."))?;
    let permissions = match path.symlink_metadata() {
        Ok(meta) if meta.is_file() => Some(meta.permissions()),
        Ok(_) => return Err(std::io::Error::other("Expected a regular designer file.")),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
        Err(err) => return Err(err),
    };
    StagedFile::write(parent, bytes, permissions)
}

fn install(staged: &StagedFile, target: &Path, exists: bool) -> std::io::Result<()> {
    if exists {
        fs::rename(&staged.0, target)
    } else {
        fs::hard_link(&staged.0, target)
    }
}

pub(crate) fn open_query(path: &Path) -> Result<String, Box<dyn Error>> {
    Ok(super::source_editor::decode_source(&read_input(
        path,
        super::program::MAX_PRG_BYTES,
    )?)?)
}

pub(crate) fn save_query(root: &Path, path: &Path, source: &str) -> Result<(), Box<dyn Error>> {
    let directory = path.parent().ok_or("Missing query directory.")?;
    let _lock = lock_for_write(directory, ".heritage-foxpro-designer.lock")?;
    if scoped_path(path, Some(root))? != path || !path.symlink_metadata()?.is_file() {
        return Err("Query file moved before saving.".into());
    }
    let old = read_input(path, super::program::MAX_PRG_BYTES)?;
    let bytes = if old.starts_with(b"\xef\xbb\xbf") {
        [b"\xef\xbb\xbf".as_slice(), source.as_bytes()].concat()
    } else {
        encode_windows_1252(source).ok_or("Query source requires Windows-1252.")?
    };
    install(&stage(path, &bytes)?, path, true)?;
    Ok(())
}

pub(crate) fn query_statement(source: &str) -> String {
    let mut statement = String::with_capacity(source.len());
    for line in source.split(['\r', '\n']) {
        let line = line.trim();
        let first = line.split_ascii_whitespace().next().unwrap_or_default();
        if line.starts_with('*') || first.eq_ignore_ascii_case("NOTE") {
            continue;
        }
        let end = query_comment(line);
        let code = line[..end].trim_end();
        if !code.is_empty() {
            if !statement.is_empty() {
                statement.push(' ');
            }
            statement.push_str(code.strip_suffix(';').unwrap_or(code).trim_end());
        }
    }
    statement
}

fn query_comment(line: &str) -> usize {
    let mut bytes = line.bytes().enumerate().peekable();
    let mut quote = None;
    while let Some((index, byte)) = bytes.next() {
        match (quote, byte) {
            (Some(active), byte) if active == byte => {
                if bytes.peek().is_some_and(|(_, next)| *next == active) {
                    bytes.next();
                } else {
                    quote = None;
                }
            }
            (None, b'\'' | b'"') => quote = Some(byte),
            (None, b'[') => quote = Some(b']'),
            (None, b'&' | b'-') if bytes.peek().is_some_and(|(_, next)| *next == byte) => {
                return index;
            }
            _ => {}
        }
    }
    line.len()
}

#[derive(Default)]
pub(crate) struct QueryLayout<'a> {
    pub(crate) tables: Vec<&'a str>,
    pub(crate) fields: Vec<&'a str>,
    pub(crate) filter: &'a str,
    pub(crate) order_by: &'a str,
    pub(crate) distinct: bool,
    pub(crate) into: &'a str,
}

pub(crate) fn query_layout(source: &str) -> QueryLayout<'_> {
    let tokens = query_tokens(source);
    let Some(select) = tokens
        .iter()
        .position(|token| token.0.eq_ignore_ascii_case("SELECT"))
    else {
        return QueryLayout::default();
    };
    let mut after = tokens[select].2;
    let tokens = &tokens[select + 1..];
    let distinct = tokens
        .first()
        .is_some_and(|token| token.0.eq_ignore_ascii_case("DISTINCT"));
    let mut layout = QueryLayout {
        distinct,
        ..QueryLayout::default()
    };
    let mut clause = "SELECT";
    if distinct {
        after = tokens[0].2;
    }
    let mut table_start = after;
    let mut tables = Vec::new();
    let mut in_join_condition = false;
    let mut skip_by = false;
    for (index, &(word, start, end)) in tokens.iter().enumerate().skip(usize::from(distinct)) {
        if skip_by {
            after = end;
            skip_by = false;
            continue;
        }
        let upper = word.to_ascii_uppercase();
        let text = source[after..start].trim();
        let ordered = matches!(upper.as_str(), "ORDER" | "GROUP")
            && tokens
                .get(index + 1)
                .is_some_and(|token| token.0.eq_ignore_ascii_case("BY"));
        let next_clause = matches!(
            upper.as_str(),
            "FROM" | "WHERE" | "INTO" | "HAVING" | "UNION" | ";"
        ) || ordered;
        if clause == "FROM"
            && (next_clause
                || matches!(
                    upper.as_str(),
                    "," | "JOIN" | "ON" | "INNER" | "LEFT" | "RIGHT" | "FULL" | "CROSS"
                ))
        {
            let table = source[table_start..start].trim();
            if !in_join_condition && !table.is_empty() {
                tables.push(table);
            }
            in_join_condition = !matches!(upper.as_str(), "," | "JOIN");
            table_start = end;
        }
        if clause == "SELECT" && upper == "," {
            if !text.is_empty() {
                layout.fields.push(text);
            }
            after = end;
        }
        if next_clause {
            assign_query_clause(&mut layout, clause, text);
            clause = match upper.as_str() {
                "FROM" => "FROM",
                "WHERE" => "WHERE",
                "ORDER" => "ORDER",
                "INTO" => "INTO",
                ";" | "UNION" => {
                    layout.tables = tables;
                    return layout;
                }
                _ => "",
            };
            skip_by = ordered;
            after = end;
            table_start = end;
        }
    }
    assign_query_clause(&mut layout, clause, source[after..].trim());
    if clause == "FROM" && !in_join_condition {
        let table = source[table_start..].trim();
        if !table.is_empty() {
            tables.push(table);
        }
    }
    layout.tables = tables;
    layout
}

fn assign_query_clause<'a>(layout: &mut QueryLayout<'a>, clause: &str, text: &'a str) {
    if text.is_empty() {
        return;
    }
    match clause {
        "SELECT" => layout.fields.push(text),
        "WHERE" => layout.filter = text,
        "ORDER" => layout.order_by = text,
        "INTO" => layout.into = text,
        _ => {}
    }
}

// Clause separators are recognized only outside quoted strings and nested expressions.
fn query_tokens(source: &str) -> Vec<(&str, usize, usize)> {
    let bytes = source.as_bytes();
    let mut tokens = Vec::new();
    let mut index = 0;
    let mut depth = 0usize;
    while let Some(&byte) = bytes.get(index) {
        let start = index;
        index += 1;
        match byte {
            b'\'' | b'"' | b'[' => {
                let closing = if byte == b'[' { b']' } else { byte };
                while let Some(&byte) = bytes.get(index) {
                    index += 1;
                    if byte == closing {
                        if bytes.get(index) == Some(&closing) {
                            index += 1;
                        } else {
                            break;
                        }
                    }
                }
            }
            b'(' => depth += 1,
            b')' => depth = depth.saturating_sub(1),
            b'&' if bytes.get(index) == Some(&b'&') => {
                index += source[index..]
                    .find(['\r', '\n'])
                    .unwrap_or(bytes.len() - index);
            }
            b';' if source[index..]
                .trim_start_matches([' ', '\t'])
                .starts_with(['\r', '\n']) => {}
            b',' | b';' if depth == 0 => tokens.push((&source[start..index], start, index)),
            b if b.is_ascii_alphabetic() || b == b'_' => {
                while bytes
                    .get(index)
                    .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_')
                {
                    index += 1;
                }
                if depth == 0
                    && bytes.get(index) != Some(&b'.')
                    && start
                        .checked_sub(1)
                        .is_none_or(|previous| bytes[previous] != b'.')
                {
                    tokens.push((&source[start..index], start, index));
                }
            }
            _ => {}
        }
    }
    tokens
}

pub(crate) fn open_report(
    root: &Path,
    path: &Path,
) -> Result<heritage_foxpro::reports::Report, Box<dyn Error>> {
    let table = read_input(path, MAX_MENU_FILE)?;
    let memo = existing_sibling(root, path, "frt")?
        .map(|file| read_input(&file, MAX_MENU_FILE))
        .transpose()?
        .unwrap_or_default();
    Ok(heritage_foxpro::reports::parse(&table, &memo)?)
}

pub(crate) fn save_report(
    root: &Path,
    path: &Path,
    items: &[(
        heritage_foxpro::reports::BandKind,
        heritage_foxpro::reports::ReportObject,
    )],
) -> Result<heritage_foxpro::reports::Report, Box<dyn Error>> {
    use heritage_foxpro::reports;

    let directory = path.parent().ok_or("Missing report directory.")?;
    let _lock = lock_for_write(directory, ".heritage-foxpro-designer.lock")?;
    if scoped_path(path, Some(root))? != path || !path.symlink_metadata()?.is_file() {
        return Err("Report file moved before saving.".into());
    }
    let prior_table = read_input(path, MAX_MENU_FILE)?;
    let existing_memo = existing_sibling(root, path, "frt")?;
    let prior_memo = existing_memo
        .as_ref()
        .map(|file| read_input(file, MAX_MENU_FILE))
        .transpose()?;
    let memo_path = existing_memo.unwrap_or_else(|| path.with_extension("frt"));
    let default_memo = dbf::create(&[("EXPR", b'M', 4, 0)])?
        .1
        .ok_or("Missing report memo format.")?;
    let (table, memo) = reports::update(
        &prior_table,
        prior_memo.as_deref().unwrap_or(&default_memo),
        items,
    )?;
    if table.len() > MAX_MENU_FILE || memo.len() > MAX_MENU_FILE {
        return Err("Report exceeds the file size limit.".into());
    }
    let report = reports::parse(&table, &memo)?;
    let table_stage = stage(path, &table)?;
    let memo_stage = stage(&memo_path, &memo)?;
    let backup = prior_memo
        .as_ref()
        .map(|bytes| stage(&memo_path, bytes))
        .transpose()?;
    install(&memo_stage, &memo_path, prior_memo.is_some())?;
    if let Err(error) = install(&table_stage, path, true) {
        if let Some(backup) = &backup {
            install(backup, &memo_path, true)?;
        } else {
            fs::remove_file(&memo_path)?;
        }
        return Err(error.into());
    }
    Ok(report)
}

pub(crate) fn read_object_methods(
    root: &Path,
    path: &Path,
    kind: &str,
) -> Result<Vec<(usize, heritage_foxpro::forms::Object)>, Box<dyn Error>> {
    let table = read_input(path, MAX_MENU_FILE)?;
    let extension = if kind == "scx" { "sct" } else { "vct" };
    let memo = existing_sibling(root, path, extension)?.ok_or("Missing designer memo file.")?;
    let memo = read_input(&memo, MAX_MENU_FILE)?;
    Ok(heritage_foxpro::forms::indexed_objects(
        &table, &memo, true,
    )?)
}

pub(crate) fn charge_asset(root: &Path, primary: &Path, kind: &str, remaining: &mut u64) -> bool {
    let extension = match kind {
        "scx" => Some("sct"),
        "vcx" => Some("vct"),
        "frx" => Some("frt"),
        "mnx" => Some("mnt"),
        "prg" | "qpr" => None,
        _ => return false,
    };
    let Some(mut bytes) = primary
        .metadata()
        .ok()
        .filter(|info| info.is_file())
        .map(|info| info.len())
    else {
        return false;
    };
    if let Some(extension) = extension {
        let Ok(sidecar) = existing_sibling(root, primary, extension) else {
            return false;
        };
        if let Some(sidecar) = sidecar {
            let Ok(info) = sidecar.metadata() else {
                return false;
            };
            bytes = bytes.saturating_add(info.len());
        }
    }
    let Some(left) = remaining.checked_sub(bytes.max(1024)) else {
        return false;
    };
    *remaining = left;
    true
}

type MenuReference = (usize, String, String);

pub(crate) fn menu_references(
    root: &Path,
    path: &Path,
) -> Result<Vec<MenuReference>, Box<dyn Error>> {
    let table = read_input(path, MAX_MENU_FILE)?;
    let memo = existing_sibling(root, path, "mnt")?
        .map(|file| read_input(&file, MAX_MENU_FILE))
        .transpose()?
        .unwrap_or_default();
    Ok(menus::references(&table, &memo)?)
}

pub(crate) fn report_references(
    root: &Path,
    path: &Path,
) -> Result<Vec<(usize, String)>, Box<dyn Error>> {
    let table = read_input(path, MAX_MENU_FILE)?;
    let memo = existing_sibling(root, path, "frt")?
        .map(|file| read_input(&file, MAX_MENU_FILE))
        .transpose()?
        .unwrap_or_default();
    Ok(heritage_foxpro::reports::expressions(&table, &memo)?)
}
