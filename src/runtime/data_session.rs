//! Shared DBF work areas, result cursors and session-scoped SQL settings.

use std::cmp::Ordering;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use super::prg::{BEGINNING_OF_FILE, END_OF_FILE, Error, RECORD_OUT_OF_RANGE};
use crate::dbf::Table;

pub(super) mod index;
pub(super) mod storage;
mod transactions;
use buffering::Buffer;
use storage::DiskTable;
pub(super) mod buffering;

const MIN_SKIP_SCAN_BUDGET: usize = 8 * 1024 * 1024;
const MAX_OPEN_AREAS: usize = 32;
pub(super) const MAX_TABLE_INPUT_BYTES: usize = 128 * 1024 * 1024;
const MAX_LOADED_RECORDS: usize = 8 * 1024 * 1024;

/// Handles cloned from one session share work areas and data settings.
#[derive(Clone, Debug, Default)]
pub struct DataSession(Arc<Mutex<State>>);

#[derive(Debug)]
pub(super) struct State {
    pub(super) areas: HashMap<u16, WorkArea>,
    pub(super) active: u16,
    next_open_order: u64,
    pub(super) deleted: bool,
    pub(super) engine_behavior: EngineBehavior,
    pub(super) multilocks: bool,
    transactions: transactions::Transactions,
    pub(super) databases: HashMap<String, Arc<OpenDatabase>>,
    pub(super) active_database: Option<String>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            areas: HashMap::new(),
            active: 1,
            next_open_order: 0,
            deleted: false,
            engine_behavior: EngineBehavior::V90,
            multilocks: false,
            transactions: transactions::Transactions::default(),
            databases: HashMap::new(),
            active_database: None,
        }
    }
}

#[derive(Debug)]
pub(super) struct OpenDatabase {
    pub(super) name: String,
    pub(super) path: PathBuf,
    pub(super) metadata: Arc<crate::dbc::Database>,
}

/// Create an empty VFP database container and its DCT memo sidecar.
///
/// The caller chooses the destination directory. Existing files are preserved.
pub fn create_database_file(path: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let directory = path
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
        .canonicalize()?;
    let path = directory.join(path.file_name().ok_or("missing database file name")?);
    create_database(&path)?;
    Ok(())
}

pub(super) fn create_database(path: &Path) -> Result<crate::dbc::Database, String> {
    if !path
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("dbc"))
    {
        return Err("expected a .dbc file".into());
    }
    let (mut bytes, memo) = crate::dbf::create(&[
        ("OBJECTID", b'I', 4, 0),
        ("PARENTID", b'I', 4, 0),
        ("OBJECTTYPE", b'C', 10, 0),
        ("OBJECTNAME", b'M', 4, 0),
        ("PROPERTY", b'M', 4, 0),
        ("CODE", b'M', 4, 0),
        ("RIINFO", b'C', 6, 0),
        ("USER", b'M', 4, 0),
    ])?;
    bytes[28] |= 0x04; // The DBF file is a DBC.
    let metadata = crate::dbc::parse(&bytes, memo.as_deref().unwrap_or_default())?;
    DiskTable::create_with_memo_extension(path.to_owned(), bytes, memo, "dct")?;
    Ok(metadata)
}

/// SQL semantics selected by SET ENGINEBEHAVIOR.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EngineBehavior {
    V70,
    V80,
    V90,
}

/// One open work area as seen by the Command Window.
pub struct WorkAreaInfo {
    pub number: u16,
    pub selected: bool,
    pub alias: String,
    pub table: Arc<Table<'static>>,
}

/// Cursor metadata captured together with the active alias and visibility setting.
pub struct DataSessionSnapshot {
    pub deleted: bool,
    pub selected: Option<String>,
    pub areas: Vec<CursorInfo>,
}

pub struct CursorInfo {
    pub area: u16,
    pub alias: String,
    pub path: Option<String>,
    pub recno: usize,
    pub reccount: usize,
    pub bof: bool,
    pub eof: bool,
    pub deleted: bool,
    pub fields: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowsePage {
    pub alias: String,
    pub path: Option<PathBuf>,
    pub writable: bool,
    pub start: usize,
    pub page_size: usize,
    pub total: usize,
    pub fields: Vec<BrowseField>,
    pub rows: Vec<BrowseRow>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowseField {
    pub name: String,
    pub kind: char,
    pub width: u8,
    pub decimals: u8,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowseRow {
    pub recno: usize,
    pub deleted: bool,
    pub values: Vec<Option<String>>,
}

pub(super) fn file_alias(path: &str) -> String {
    let file = path.rsplit(['/', '\\']).next().unwrap_or_default();
    file.rsplit_once('.')
        .map_or(file, |(stem, _)| stem)
        .to_ascii_uppercase()
}

/// Work area information used to undo an abandoned form binding.
pub struct FormBinding {
    previous_area: u16,
    area: u16,
    opened: Option<Arc<Table<'static>>>,
    attached_memo: Option<Arc<[u8]>>,
}

impl DataSession {
    pub(super) fn lock(&self) -> MutexGuard<'_, State> {
        self.0.lock().expect("data session lock")
    }

    /// True when SET DELETED is ON. New sessions default to OFF.
    pub fn deleted(&self) -> bool {
        self.lock().deleted
    }

    /// Change visibility without moving any record pointer.
    pub fn set_deleted(&self, deleted: bool) {
        self.lock().deleted = deleted;
    }

    pub fn engine_behavior(&self) -> EngineBehavior {
        self.lock().engine_behavior
    }

    pub fn set_engine_behavior(&self, behavior: EngineBehavior) {
        self.lock().engine_behavior = behavior;
    }

    pub(crate) fn sql_settings(&self) -> (bool, EngineBehavior) {
        let state = self.lock();
        (state.deleted, state.engine_behavior)
    }

    /// Identify the active database and share its parsed metadata.
    pub fn database(&self) -> Option<(String, Arc<crate::dbc::Database>)> {
        let data = self.lock();
        let database = data.current_database()?;
        Some((database.name.clone(), Arc::clone(&database.metadata)))
    }

    /// Return an owned path to the current database in this shared session.
    pub fn active_database(&self) -> Option<PathBuf> {
        self.lock().current_database().map(|db| db.path.clone())
    }

    pub fn open_work_areas(&self) -> Vec<WorkAreaInfo> {
        let data = self.lock();
        data.areas
            .iter()
            .filter_map(|(&number, area)| {
                Some(WorkAreaInfo {
                    number,
                    selected: number == data.active,
                    alias: area.alias.clone()?,
                    table: Arc::clone(&area.table),
                })
            })
            .collect()
    }

    pub fn snapshot(&self) -> DataSessionSnapshot {
        let data = self.lock();
        let mut areas: Vec<_> = data
            .areas
            .iter()
            .filter_map(|(&number, area)| {
                Some(CursorInfo {
                    area: number,
                    alias: area.alias.clone()?,
                    path: area.path.clone(),
                    recno: area.position + 1,
                    reccount: area.table.record_count,
                    bof: area.before_first,
                    eof: area.eof(),
                    deleted: area.deleted(),
                    fields: area.table.fields.len(),
                })
            })
            .collect();
        areas.sort_by_key(|area| area.area);
        DataSessionSnapshot {
            deleted: data.deleted,
            selected: data
                .areas
                .get(&data.active)
                .and_then(|area| area.alias.clone()),
            areas,
        }
    }

    /// Open a read-only table in the first free area, retaining the selection.
    pub fn open_free(&self, path: &str, bytes: &[u8]) -> Result<(), String> {
        let table = Table::parse(bytes).map_err(|error| format!("invalid DBF: {error}"))?;
        let mut data = self.lock();
        let number = data.free_number();
        data.insert(number, Some(file_alias(path)), table, Some(path.to_owned()))
            .map(drop)
    }

    /// Ensure a workspace DBF file is open as a writable disk-backed work area and return its alias.
    pub fn ensure_writable_alias(
        &self,
        path: &std::path::Path,
        relative: &str,
    ) -> Result<String, String> {
        let canonical = path.canonicalize().map_err(|err| err.to_string())?;
        let mut data = self.lock();
        if let Some((_, existing)) = data.areas.iter().find(|(_, area)| {
            area.disk
                .as_ref()
                .is_some_and(|disk| disk.path == canonical && disk.writable)
        }) && let Some(alias) = &existing.alias
        {
            return Ok(alias.clone());
        }
        let bytes = storage::read(&canonical)?;
        let table = Table::parse(&bytes)
            .map_err(|error| format!("invalid DBF: {error}"))?
            .into_owned();
        let disk = DiskTable::open(canonical.clone(), bytes, true)?;
        let base = file_alias(relative);
        let mut alias = base.clone();
        let mut suffix = 2usize;
        while data.alias_number(&alias).is_some() {
            alias = format!("{base}_{suffix}");
            suffix += 1;
        }
        let number = data.free_number();
        let mut area = WorkArea::new(Some(alias.clone()), table, data.deleted);
        area.path = Some(relative.to_owned());
        area.disk = Some(disk);
        data.areas.insert(number, area);
        Ok(alias)
    }

    /// Migrate a scoped DBF schema and refresh any open writable images.
    #[doc(hidden)]
    pub fn rewrite_structure(
        &self,
        path: &std::path::Path,
        relative: &str,
        columns: &[crate::dbf::ColumnSpec],
    ) -> Result<(), String> {
        let mut data = self.lock();
        let path = path.canonicalize().map_err(|err| err.to_string())?;
        let old = storage::read(&path)?;
        let table = Table::parse(&old).map_err(|err| err.to_string())?;
        let affected = |area: &WorkArea| {
            area.disk.as_ref().is_some_and(|disk| disk.path == path)
                || area.disk.is_none()
                    && area.path.as_deref() == Some(relative)
                    && area.table.same_records(&table)
        };
        if table.table_flags & 1 != 0
            || data
                .areas
                .values()
                .filter(|area| affected(area))
                .any(|area| area.buffered.is_some() || !area.indexes.is_empty())
            || data.transaction_level() != 0
        {
            return Err("structure editing requires a table without active buffers, indexes, or transactions".into());
        }
        let (bytes, fresh_memo) = crate::dbf::migrate(&old, columns)?;
        let replacement = Arc::new(
            Table::parse(&bytes)
                .map_err(|err| err.to_string())?
                .into_owned(),
        );
        let disk = DiskTable::open(path.clone(), old.clone(), true)?;
        let memo = fresh_memo.map(|memo| disk.memo.clone().unwrap_or_else(|| Arc::from(memo)));
        let committed = disk.publish(bytes, memo, &[], false)?;
        for area in data.areas.values_mut().filter(|area| affected(area)) {
            if let Some(prior) = &area.disk {
                let disk = DiskTable {
                    writable: prior.writable,
                    ..committed.clone()
                };
                area.replace_image(
                    disk,
                    Arc::clone(&replacement),
                    Arc::default(),
                    area.position,
                );
            } else {
                area.table = Arc::clone(&replacement);
            }
        }
        Ok(())
    }

    pub fn close(&self, alias: &str) -> Result<(), String> {
        let mut data = self.lock();
        let number = data
            .alias_number(alias)
            .ok_or_else(|| format!("unknown table alias {alias}"))?;
        if data.areas[&number].buffered.is_some() {
            return Err("work area has pending buffered edits".into());
        }
        data.areas.remove(&number);
        Ok(())
    }

    /// Return a table by its open alias, independently of its record pointer.
    pub fn table(&self, alias: &str) -> Option<Arc<Table<'static>>> {
        let data = self.lock();
        let number = data.alias_number(alias)?;
        Some(Arc::clone(&data.areas[&number].table))
    }

    /// Open a form binding or reuse its existing work area and physical cursor.
    /// An open alias cannot be silently redirected to a different table.
    pub fn bind(&self, alias: &str, table: Table<'_>) -> Result<(), String> {
        self.bind_for_form(alias, table, None).map(drop)
    }

    pub fn bind_for_form(
        &self,
        alias: &str,
        table: Table<'_>,
        path: Option<String>,
    ) -> Result<FormBinding, String> {
        self.bind_for_form_with_memo(alias, table, path, None)
    }

    /// Open a read-only form binding using a memo sidecar loaded by the form host.
    pub fn bind_for_form_with_memo(
        &self,
        alias: &str,
        table: Table<'_>,
        path: Option<String>,
        memo: Option<Arc<[u8]>>,
    ) -> Result<FormBinding, String> {
        if let Some(memo) = memo.as_deref() {
            table.validate_memo(memo)?;
        }
        let mut data = self.lock();
        let previous_area = data.active;
        if let Some(area) = data.alias_number(alias) {
            let current = &data.areas[&area];
            let current_memo = current.memo();
            if !current.table.same_records(&table)
                || !current_memo.is_empty()
                    && memo.as_deref().is_some_and(|memo| memo != current_memo)
            {
                return Err(format!("table alias {alias} is already in use"));
            }
            let attached_memo = memo.filter(|memo| current_memo.is_empty() && !memo.is_empty());
            if let Some(memo) = &attached_memo {
                data.validate_insert(area, Some(alias), &table, memo.len())?;
                data.areas.get_mut(&area).expect("known binding").form_memo =
                    Some(Arc::clone(memo));
            }
            data.active = area;
            return Ok(FormBinding {
                previous_area,
                area,
                opened: None,
                attached_memo,
            });
        }
        let area = if data.areas.contains_key(&previous_area) {
            data.free_number()
        } else {
            previous_area
        };
        let bound =
            data.insert_with_memo(area, Some(alias.to_ascii_uppercase()), table, path, memo)?;
        let opened = Some(Arc::clone(&bound.table));
        data.active = area;
        Ok(FormBinding {
            previous_area,
            area,
            opened,
            attached_memo: None,
        })
    }

    /// Open a form binding backed by an in-memory editable cursor image.
    /// Edits stay in memory and never mutate host files on disk.
    pub fn bind_for_form_cursor(
        &self,
        alias: &str,
        bytes: &[u8],
        table: Table<'_>,
        path: Option<String>,
        memo: Option<Arc<[u8]>>,
    ) -> Result<FormBinding, String> {
        let binding = self.bind_for_form_with_memo(alias, table, path, memo.clone())?;
        if binding.opened.is_some()
            && let Some(area) = self.lock().areas.get_mut(&binding.area)
        {
            area.disk = Some(DiskTable {
                path: std::path::PathBuf::new(),
                bytes: Arc::from(bytes),
                memo,
                memo_path: std::path::PathBuf::new(),
                writable: true,
            });
        }
        Ok(binding)
    }

    pub fn cancel_form_binding(&self, binding: FormBinding) {
        let mut data = self.lock();
        if let Some(opened) = binding.opened
            && data
                .areas
                .get(&binding.area)
                .is_some_and(|area| Arc::ptr_eq(&opened, &area.table))
        {
            data.areas.remove(&binding.area);
        }
        if let Some(attached) = binding.attached_memo
            && let Some(area) = data.areas.get_mut(&binding.area)
            && area
                .form_memo
                .as_ref()
                .is_some_and(|memo| Arc::ptr_eq(memo, &attached))
        {
            area.form_memo = None;
        }
        if data.active == binding.area {
            data.active = binding.previous_area;
        }
    }

    /// Select the named open form cursor for a method's unqualified record commands.
    pub fn select(&self, alias: &str) -> Result<(), String> {
        let mut data = self.lock();
        data.active = data
            .alias_number(alias)
            .ok_or_else(|| format!("unbound navigation alias {alias}"))?;
        Ok(())
    }

    /// Inspect the physical record and table size for a form binding.
    pub fn cursor(&self, alias: &str) -> Option<(Option<usize>, usize)> {
        let data = self.lock();
        let area = &data.areas[&data.alias_number(alias)?];
        Some((
            (!area.eof()).then_some(area.position),
            area.table.record_count,
        ))
    }

    /// Snapshot a bound table and its zero-based physical record pointer.
    pub fn record_snapshot(&self, alias: &str) -> Option<(Arc<Table<'static>>, usize)> {
        let data = self.lock();
        let area = &data.areas[&data.alias_number(alias)?];
        Some((Arc::clone(&area.table), area.position))
    }

    /// Navigate a bound cursor from a form's default record buttons.
    /// Single-step moves retain the current record when they cross a boundary.
    pub fn move_binding(&self, alias: &str, movement: RecordMove) -> Result<(), Error> {
        let mut data = self.lock();
        let number = data
            .alias_number(alias)
            .ok_or_else(|| Error::new(1, format!("unbound navigation alias {alias}")))?;
        let deleted = data.deleted;
        let area = data.areas.get_mut(&number).expect("known binding");
        match movement {
            RecordMove::First => area.go_top(deleted),
            RecordMove::Last => area.go_bottom(deleted),
            RecordMove::Previous if !area.before_first => area.skip(-1, deleted, 1)?,
            RecordMove::Next if !area.eof() => {
                let previous = (area.position, area.before_first);
                area.skip(1, deleted, 1)?;
                if area.eof() {
                    (area.position, area.before_first) = previous;
                }
            }
            RecordMove::Next | RecordMove::Previous => {}
        }
        Ok(())
    }
}

/// Movements available through a form's default record controls.
pub enum RecordMove {
    First,
    Previous,
    Next,
    Last,
}

impl State {
    pub(super) fn current_database(&self) -> Option<&OpenDatabase> {
        self.databases
            .get(self.active_database.as_ref()?)
            .map(Arc::as_ref)
    }

    pub(super) fn alias_number(&self, alias: &str) -> Option<u16> {
        self.areas.iter().find_map(|(&number, area)| {
            area.alias
                .as_deref()
                .is_some_and(|name| name.eq_ignore_ascii_case(alias))
                .then_some(number)
        })
    }

    pub(super) fn table_number(&self, path: &std::path::Path) -> Option<u16> {
        self.areas
            .iter()
            .filter(|(_, area)| area.disk.as_ref().is_some_and(|disk| disk.path == path))
            .map(|(&number, _)| number)
            .min_by_key(|&number| (number != self.active, number))
    }

    pub(super) fn free_number(&self) -> u16 {
        (1..=u16::MAX)
            .find(|number| !self.areas.contains_key(number))
            .expect("bounded work areas always leave a free number")
    }

    pub(super) fn insert(
        &mut self,
        number: u16,
        alias: Option<String>,
        table: Table<'_>,
        path: Option<String>,
    ) -> Result<&WorkArea, String> {
        self.insert_with_memo(number, alias, table, path, None)
    }

    fn insert_with_memo(
        &mut self,
        number: u16,
        alias: Option<String>,
        table: Table<'_>,
        path: Option<String>,
        memo: Option<Arc<[u8]>>,
    ) -> Result<&WorkArea, String> {
        self.validate_insert(
            number,
            alias.as_deref(),
            &table,
            memo.as_ref().map_or(0, |memo| memo.len()),
        )?;
        let mut area = WorkArea::new(alias, table.into_owned(), self.deleted);
        area.path = path;
        area.form_memo = memo.filter(|memo| !memo.is_empty());
        area.open_order = self.next_open_order;
        self.next_open_order = self
            .next_open_order
            .checked_add(1)
            .ok_or("work area order limit exceeded")?;
        self.areas.insert(number, area);
        Ok(&self.areas[&number])
    }

    pub(super) fn validate_insert(
        &self,
        number: u16,
        alias: Option<&str>,
        table: &Table<'_>,
        form_memo_bytes: usize,
    ) -> Result<(), String> {
        if self.areas.len() == MAX_OPEN_AREAS && !self.areas.contains_key(&number) {
            return Err("open work area limit exceeded".into());
        }
        if let Some(alias) = alias {
            let mut letters = alias.bytes();
            if alias.len() > 128
                || !letters
                    .next()
                    .is_some_and(|byte| byte.is_ascii_alphabetic() || byte == b'_')
                || !letters.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
            {
                return Err("expected a valid table alias".into());
            }
            if self.alias_number(alias).is_some_and(|open| open != number) {
                return Err(format!("table alias {alias} is already in use"));
            }
        }
        let (records, bytes) = self
            .areas
            .iter()
            .filter(|&(&open, _)| open != number)
            .map(|(_, area)| {
                (
                    area.table.record_count,
                    area.table.storage_bytes() + area.form_memo_bytes(),
                )
            })
            .fold(
                (
                    table.record_count,
                    table.storage_bytes().saturating_add(form_memo_bytes),
                ),
                |(records, bytes), (area_records, area_bytes)| {
                    (records + area_records, bytes.saturating_add(area_bytes))
                },
            );
        if records > MAX_LOADED_RECORDS {
            return Err("open table record limit exceeded".into());
        }
        if bytes > MAX_TABLE_INPUT_BYTES {
            return Err("open table byte limit exceeded".into());
        }
        Ok(())
    }

    pub(super) fn update_disk(
        &mut self,
        number: u16,
        expected: &DiskTable,
        change: TableUpdate,
    ) -> Result<(), String> {
        let TableUpdate {
            bytes,
            memo,
            position,
            packed,
            indexes,
            changes,
            immediate,
        } = change;
        let table = Table::parse(&bytes)
            .map_err(|error| error.to_string())?
            .into_owned();
        let disk = self
            .areas
            .get(&number)
            .and_then(|area| area.disk.as_ref())
            .ok_or("table was closed during editing")?;
        if !Arc::ptr_eq(&disk.bytes, &expected.bytes) {
            return Err("table changed during editing".into());
        }
        let mut records = 0;
        let mut size = 0;
        for area in self.areas.values() {
            let same = area
                .disk
                .as_ref()
                .is_some_and(|disk| disk.path == expected.path);
            let current = if same { &table } else { &area.table };
            records += current.record_count;
            size += current.storage_bytes() + area.form_memo_bytes();
        }
        if records > MAX_LOADED_RECORDS || size > MAX_TABLE_INPUT_BYTES {
            return Err("open table storage limit exceeded".into());
        }
        let current = DiskTable {
            bytes: bytes.into(),
            memo,
            ..expected.clone()
        };
        let original_indexes = Arc::clone(&self.areas[&number].indexes);
        let area = self.areas.get_mut(&number).expect("checked area");
        if area.buffering > 1 && !immediate {
            let buffer = match &mut area.buffered {
                Some(buffer) => buffer,
                empty @ None => {
                    let mut reservation = self.transactions.reservation(&expected.path);
                    if reservation.is_none() && matches!(area.buffering, 2 | 4) {
                        reservation = Some(Arc::new(expected.reserve()?));
                        if self.transactions.pending_disk(&expected.path).is_none() {
                            expected.check_table()?;
                        }
                    }
                    empty.insert(Buffer {
                        disk: expected.clone(),
                        table: Arc::clone(&area.table),
                        indexes: original_indexes,
                        changes: Arc::default(),
                        reservation,
                    })
                }
            };
            let pending = Arc::make_mut(&mut buffer.changes);
            for (row, fields) in changes {
                pending.entry(row).or_default().extend(fields);
            }
            area.replace_image(current, Arc::new(table), indexes, position);
            return Ok(());
        }
        let published = self.publish_change(expected, original_indexes, current, &indexes, None)?;
        self.refresh_tables(
            number,
            published,
            Arc::new(table),
            indexes,
            position,
            packed,
        );
        Ok(())
    }

    pub(in crate::runtime) fn refresh_tables(
        &mut self,
        number: u16,
        published: DiskTable,
        table: Arc<Table<'static>>,
        indexes: Arc<[index::Index]>,
        position: usize,
        packed: bool,
    ) {
        for (&other, area) in &mut self.areas {
            if area.buffered.is_none()
                && let Some(disk) = &area.disk
                && disk.path == published.path
            {
                let disk = DiskTable {
                    writable: disk.writable,
                    ..published.clone()
                };
                let position = if other == number {
                    position
                } else {
                    area.position
                };
                area.replace_image(disk, Arc::clone(&table), Arc::clone(&indexes), position);
                if packed {
                    area.go_top(self.deleted);
                }
            }
        }
    }
}

pub(super) struct TableUpdate {
    pub(super) bytes: Vec<u8>,
    pub(super) memo: Option<Arc<[u8]>>,
    pub(super) position: usize,
    pub(super) packed: bool,
    pub(super) indexes: Arc<[index::Index]>,
    pub(super) changes: buffering::Changes,
    pub(super) immediate: bool,
}

#[derive(Clone, Debug)]
pub(super) struct WorkArea {
    pub(super) alias: Option<String>,
    pub(super) open_order: u64,
    pub(super) path: Option<String>,
    pub(super) database: Option<std::path::PathBuf>,
    pub(super) table: Arc<Table<'static>>,
    pub(super) disk: Option<DiskTable>,
    form_memo: Option<Arc<[u8]>>,
    pub(super) buffering: u8,
    pub(super) buffered: Option<Buffer>,
    pub(super) found: bool,
    pub(super) indexes: Arc<[index::Index]>,
    pub(super) order: Option<String>,
    undeleted_count: Option<usize>,
    first_undeleted: Option<usize>,
    last_undeleted: Option<usize>,
    pub(super) position: usize,
    pub(super) before_first: bool,
    pub(super) skip_scan_left: usize,
}

impl WorkArea {
    pub(super) fn new(alias: Option<String>, table: Table<'static>, deleted: bool) -> Self {
        let count = table.record_count;
        let mut area = Self {
            alias,
            open_order: 0,
            path: None,
            database: None,
            table: Arc::new(table),
            disk: None,
            form_memo: None,
            buffering: 1,
            buffered: None,
            found: false,
            indexes: Arc::default(),
            order: None,
            undeleted_count: None,
            first_undeleted: None,
            last_undeleted: None,
            position: 0,
            before_first: count == 0,
            skip_scan_left: MIN_SKIP_SCAN_BUDGET.max(count.saturating_mul(2)),
        };
        area.go_top(deleted);
        area
    }

    pub(super) fn memo(&self) -> &[u8] {
        self.disk
            .as_ref()
            .and_then(|disk| disk.memo.as_deref())
            .or(self.form_memo.as_deref())
            .unwrap_or_default()
    }

    fn form_memo_bytes(&self) -> usize {
        self.form_memo.as_ref().map_or(0, |memo| memo.len())
    }

    pub(super) fn replace_image(
        &mut self,
        disk: DiskTable,
        table: Arc<Table<'static>>,
        indexes: Arc<[index::Index]>,
        position: usize,
    ) {
        self.disk = Some(disk);
        self.position = position.min(table.record_count);
        self.before_first = table.record_count == 0;
        self.table = table;
        self.indexes = indexes;
        self.undeleted_count = None;
        self.first_undeleted = None;
        self.last_undeleted = None;
        self.found = false;
    }

    pub(super) fn deleted(&self) -> bool {
        self.table.deleted_at(self.position)
    }

    pub(super) fn active_index(&self) -> Option<&index::Index> {
        let name = self.order.as_deref()?;
        self.indexes.iter().find(|index| index.name == name)
    }

    pub(super) fn go(&mut self, record: usize, line: usize) -> Result<(), Error> {
        self.position = record
            .checked_sub(1)
            .filter(|&position| position < self.table.record_count)
            .ok_or_else(|| Error::vfp(line, RECORD_OUT_OF_RANGE, "record is out of range"))?;
        self.before_first = false;
        Ok(())
    }

    pub(super) fn count(&mut self, hide_deleted: bool) -> usize {
        self.position = self.table.record_count;
        self.before_first = self.table.record_count == 0;
        if !hide_deleted {
            return self.table.record_count;
        }
        *self.undeleted_count.get_or_insert_with(|| {
            (0..self.table.record_count)
                .filter(|&index| !self.table.deleted_at(index))
                .count()
        })
    }

    pub(super) fn eof(&self) -> bool {
        self.position == self.table.record_count
    }

    pub(super) fn go_top(&mut self, hide_deleted: bool) {
        if let Some(index) = self.active_index() {
            self.position = index
                .entries
                .iter()
                .map(|entry| entry.1)
                .find(|&row| !hide_deleted || !self.table.deleted_at(row))
                .unwrap_or(self.table.record_count);
            self.before_first = self.table.record_count == 0;
            return;
        }
        self.position = if hide_deleted {
            *self.first_undeleted.get_or_insert_with(|| {
                (0..self.table.record_count)
                    .find(|&index| !self.table.deleted_at(index))
                    .unwrap_or(self.table.record_count)
            })
        } else {
            0
        };
        self.before_first = self.table.record_count == 0;
    }

    pub(super) fn go_bottom(&mut self, hide_deleted: bool) {
        let count = self.table.record_count;
        if let Some(index) = self.active_index() {
            self.position = index
                .entries
                .iter()
                .rev()
                .map(|entry| entry.1)
                .find(|&row| !hide_deleted || !self.table.deleted_at(row))
                .unwrap_or(count);
            self.before_first = self.eof();
            return;
        }
        self.position = if hide_deleted {
            *self.last_undeleted.get_or_insert_with(|| {
                (0..count)
                    .rev()
                    .find(|&index| !self.table.deleted_at(index))
                    .unwrap_or(count)
            })
        } else {
            count.saturating_sub(1)
        };
        self.before_first = self.eof();
    }

    pub(super) fn skip(
        &mut self,
        offset: i32,
        hide_deleted: bool,
        line: usize,
    ) -> Result<(), Error> {
        let count = self.table.record_count;
        let distance = offset.unsigned_abs() as usize;
        if offset != 0
            && let Some(index) = self.active_index()
        {
            if offset > 0 && self.eof() {
                return Err(Error::vfp(line, END_OF_FILE, "end of file encountered"));
            }
            if offset < 0 && self.before_first {
                return Err(Error::vfp(
                    line,
                    BEGINNING_OF_FILE,
                    "beginning of file encountered",
                ));
            }
            let entries = &index.entries;
            let current = index
                .ranks
                .get(self.position)
                .copied()
                .unwrap_or(entries.len());
            let start = (current + 1).min(entries.len());
            let remaining = if offset > 0 {
                entries.len() - start
            } else {
                current
            };
            let scan_limit = remaining.min(self.skip_scan_left);
            let visible = |(_, entry): &(usize, &(Vec<u8>, usize))| {
                !hide_deleted || !self.table.deleted_at(entry.1)
            };
            let target = if offset > 0 {
                entries[start..]
                    .iter()
                    .take(scan_limit)
                    .enumerate()
                    .filter(visible)
                    .nth(distance - 1)
            } else {
                entries[..current]
                    .iter()
                    .rev()
                    .take(scan_limit)
                    .enumerate()
                    .filter(visible)
                    .nth(distance - 1)
            };
            let position = target.map(|(_, entry)| entry.1);
            self.skip_scan_left -= target.map_or(scan_limit, |(steps, _)| steps + 1);
            if position.is_none() && scan_limit < remaining {
                return Err(Error::new(line, "record navigation work limit exceeded"));
            }
            if let Some(position) = position {
                self.position = position;
                self.before_first = false;
            } else if offset > 0 {
                self.position = count;
                self.before_first = false;
            } else {
                self.go_top(hide_deleted);
                self.before_first = true;
            }
            return Ok(());
        }
        match offset.cmp(&0) {
            Ordering::Equal => {}
            Ordering::Greater if self.eof() => {
                return Err(Error::vfp(line, END_OF_FILE, "end of file encountered"));
            }
            Ordering::Less if self.before_first => {
                return Err(Error::vfp(
                    line,
                    BEGINNING_OF_FILE,
                    "beginning of file encountered",
                ));
            }
            Ordering::Greater => {
                let start = self.position + 1;
                self.position = if hide_deleted {
                    Self::visible_offset(
                        &self.table,
                        start..count,
                        distance,
                        &mut self.skip_scan_left,
                    )
                    .map_err(|message| Error::new(line, message))?
                    .unwrap_or(count)
                } else {
                    self.position.saturating_add(distance).min(count)
                };
                self.before_first = false;
            }
            Ordering::Less => {
                let previous = if hide_deleted {
                    Self::visible_offset(
                        &self.table,
                        (0..self.position).rev(),
                        distance,
                        &mut self.skip_scan_left,
                    )
                    .map_err(|message| Error::new(line, message))?
                } else {
                    self.position.checked_sub(distance)
                };
                if let Some(position) = previous {
                    self.position = position;
                    self.before_first = false;
                } else {
                    self.go_top(hide_deleted);
                    self.before_first = true;
                }
            }
        }
        Ok(())
    }

    fn visible_offset(
        table: &Table<'_>,
        positions: impl ExactSizeIterator<Item = usize>,
        distance: usize,
        budget: &mut usize,
    ) -> Result<Option<usize>, &'static str> {
        let available = positions.len();
        let scan_limit = available.min(*budget);
        let found = positions
            .take(scan_limit)
            .enumerate()
            .filter(|&(_, index)| !table.deleted_at(index))
            .nth(distance - 1);
        *budget -= found.map_or(scan_limit, |(steps, _)| steps + 1);
        if found.is_none() && scan_limit < available {
            return Err("record navigation work limit exceeded");
        }
        Ok(found.map(|(_, index)| index))
    }
}
