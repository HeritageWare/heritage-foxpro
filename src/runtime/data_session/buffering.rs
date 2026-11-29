//! Buffered record images with row-selective update and revert.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use super::{State, WorkArea, index::Index, storage::DiskTable};
use crate::dbf::{Editor, Table};

pub(in crate::runtime) type Changes = BTreeMap<usize, BTreeSet<usize>>;

#[derive(Clone, Debug)]
pub(in crate::runtime) struct Buffer {
    pub(in crate::runtime) disk: DiskTable,
    pub(in crate::runtime) table: Arc<Table<'static>>,
    pub(in crate::runtime) indexes: Arc<[Index]>,
    pub(in crate::runtime) changes: Arc<Changes>,
    pub(in crate::runtime) reservation: Option<Arc<std::fs::File>>,
}

pub(in crate::runtime) struct BufferPlan {
    pub(in crate::runtime) disk: DiskTable,
    pub(in crate::runtime) indexes: Arc<[Index]>,
    pub(in crate::runtime) reservation: Option<Arc<std::fs::File>>,
    pub(in crate::runtime) committed: Option<DiskTable>,
    pub(in crate::runtime) saved_position: usize,
    pub(in crate::runtime) remaining: Option<(DiskTable, usize)>,
    pub(in crate::runtime) count: usize,
    pub(in crate::runtime) remaining_changes: Changes,
}

impl WorkArea {
    pub(in crate::runtime) fn field_state(&self, field: usize) -> u8 {
        self.buffered.as_ref().map_or(1, |base| {
            let appended = self.position >= base.table.record_count;
            let changed = base
                .changes
                .get(&self.position)
                .is_some_and(|fields| fields.contains(&field));
            1 + u8::from(changed) + 2 * u8::from(appended)
        })
    }

    pub(in crate::runtime) fn buffer_plan(
        &self,
        latest: Option<DiskTable>,
        all: bool,
        apply: bool,
        force: bool,
    ) -> Result<Option<BufferPlan>, String> {
        let Some(base) = &self.buffered else {
            return Ok(None);
        };
        let Some(buffered) = self.disk.as_ref() else {
            return Err("buffered table was closed".into());
        };
        let current = latest.unwrap_or_else(|| base.disk.clone());
        let current_table = Table::parse(&current.bytes).map_err(|err| err.to_string())?;
        if base.table.fields != current_table.fields
            || current_table.record_count < base.table.record_count
        {
            return Err("table structure changed while rows were buffered".into());
        }
        let rows = base.changes.keys().copied();
        let mut selected = Vec::new();
        let mut pending = Vec::new();
        for row in rows {
            if all || row == self.position {
                selected.push(row);
            } else {
                pending.push(row);
            }
        }
        if (apply && !selected.is_empty() || !pending.is_empty())
            && buffered.memo != base.disk.memo
            && current.memo != base.disk.memo
        {
            return Err("memo file changed while rows were buffered".into());
        }
        let mut saved_position = self.position;
        let mut altered_disk = None;
        let mut target = current.clone();
        if apply && !selected.is_empty() {
            let mut editor = Editor::new(current.bytes.to_vec())?;
            for &row in &selected {
                let mut physical = row;
                if row >= base.table.record_count {
                    physical = editor.append_blank()?;
                } else if !force && current_table.record(row) != base.table.record(row) {
                    return Err("record changed while it was buffered".into());
                }
                editor.copy_row(physical, &self.table.record(row).expect("buffered row"))?;
                if row == self.position {
                    saved_position = physical;
                }
            }
            target.bytes = editor.finish().into();
            if buffered.memo != base.disk.memo {
                target.memo = buffered.memo.clone();
            }
            altered_disk = Some(target.clone());
        }
        let mut remaining = None;
        let mut remaining_changes = Changes::new();
        if !pending.is_empty() {
            let mut editor = Editor::new(target.bytes.to_vec())?;
            let mut position = saved_position;
            for row in pending {
                let physical = if row >= base.table.record_count {
                    editor.append_blank()?
                } else {
                    row
                };
                editor.copy_row(physical, &self.table.record(row).expect("buffered row"))?;
                remaining_changes.insert(physical, base.changes[&row].clone());
                if row == self.position {
                    position = physical;
                }
            }
            target.bytes = editor.finish().into();
            if buffered.memo != base.disk.memo {
                target.memo = buffered.memo.clone();
            }
            remaining = Some((target, position));
        }
        Ok(Some(BufferPlan {
            disk: current,
            indexes: Arc::clone(&base.indexes),
            reservation: base.reservation.clone(),
            committed: altered_disk,
            saved_position,
            remaining,
            count: selected.len(),
            remaining_changes,
        }))
    }
}

impl State {
    pub(in crate::runtime) fn verify_buffer(
        &self,
        number: u16,
        expected: &DiskTable,
    ) -> Result<(), String> {
        if self
            .areas
            .get(&number)
            .and_then(|area| area.disk.as_ref())
            .is_none_or(|disk| !Arc::ptr_eq(&disk.bytes, &expected.bytes))
        {
            return Err("table changed during buffering".into());
        }
        Ok(())
    }
}
