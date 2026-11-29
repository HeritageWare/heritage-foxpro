//! Shared read-only work areas and session-scoped record visibility.

use std::cmp::Ordering;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

use super::prg::{BEGINNING_OF_FILE, END_OF_FILE, Error, RECORD_OUT_OF_RANGE};
use crate::dbf::Table;

const MIN_SKIP_SCAN_BUDGET: usize = 8 * 1024 * 1024;
const MAX_OPEN_AREAS: usize = 32;
pub(super) const MAX_TABLE_INPUT_BYTES: usize = 128 * 1024 * 1024;
const MAX_LOADED_RECORDS: usize = 8 * 1024 * 1024;

/// Handles cloned from one session share work areas and SET DELETED.
#[derive(Clone, Debug, Default)]
pub struct DataSession(Arc<Mutex<State>>);

#[derive(Debug)]
pub(super) struct State {
    pub(super) areas: HashMap<u16, WorkArea>,
    pub(super) active: u16,
    pub(super) deleted: bool,
}

impl Default for State {
    fn default() -> Self {
        Self {
            areas: HashMap::new(),
            active: 1,
            deleted: false,
        }
    }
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

    pub fn close(&self, alias: &str) -> Result<(), String> {
        let mut data = self.lock();
        let number = data
            .alias_number(alias)
            .ok_or_else(|| format!("unknown table alias {alias}"))?;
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
        let mut data = self.lock();
        let previous_area = data.active;
        if let Some(area) = data.alias_number(alias) {
            if !data.areas[&area].table.same_records(&table) {
                return Err(format!("table alias {alias} is already in use"));
            }
            data.active = area;
            return Ok(FormBinding {
                previous_area,
                area,
                opened: None,
            });
        }
        let area = if data.areas.contains_key(&previous_area) {
            data.free_number()
        } else {
            previous_area
        };
        let bound = data.insert(area, Some(alias.to_ascii_uppercase()), table, path)?;
        let opened = Some(Arc::clone(&bound.table));
        data.active = area;
        Ok(FormBinding {
            previous_area,
            area,
            opened,
        })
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
    pub(super) fn alias_number(&self, alias: &str) -> Option<u16> {
        self.areas.iter().find_map(|(&number, area)| {
            area.alias
                .as_deref()
                .is_some_and(|name| name.eq_ignore_ascii_case(alias))
                .then_some(number)
        })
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
        if self.areas.len() == MAX_OPEN_AREAS && !self.areas.contains_key(&number) {
            return Err("open work area limit exceeded".into());
        }
        if let Some(alias) = &alias {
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
            .map(|(_, area)| (area.table.record_count, area.table.storage_bytes()))
            .fold(
                (table.record_count, table.storage_bytes()),
                |(records, bytes), (area_records, area_bytes)| {
                    (records + area_records, bytes + area_bytes)
                },
            );
        if records > MAX_LOADED_RECORDS {
            return Err("open table record limit exceeded".into());
        }
        if bytes > MAX_TABLE_INPUT_BYTES {
            return Err("open table byte limit exceeded".into());
        }
        let mut area = WorkArea::new(alias, table.into_owned(), self.deleted);
        area.path = path;
        self.areas.insert(number, area);
        Ok(&self.areas[&number])
    }
}

#[derive(Debug)]
pub(super) struct WorkArea {
    pub(super) alias: Option<String>,
    pub(super) path: Option<String>,
    pub(super) table: Arc<Table<'static>>,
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
            path: None,
            table: Arc::new(table),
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

    pub(super) fn deleted(&self) -> bool {
        self.table.deleted_at(self.position)
    }

    pub(super) fn current_record(&self) -> Option<crate::dbf::Record<'_>> {
        self.table.record(self.position)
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
