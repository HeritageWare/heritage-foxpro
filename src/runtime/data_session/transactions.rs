//! Transaction checkpoints and deferred DBF publication.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::Arc;

use super::{State, WorkArea, index::Index, storage::DiskTable};

const MAX_TRANSACTION_LEVEL: usize = 5;
const MAX_PENDING_BYTES: usize = 256 * 1024 * 1024;

#[derive(Clone, Debug)]
struct Change {
    original: Option<DiskTable>,
    original_indexes: Arc<[Index]>,
    current: DiskTable,
    indexes: Arc<[Index]>,
    reservation: Option<Arc<std::fs::File>>,
}

#[derive(Clone, Debug)]
struct Checkpoint {
    areas: HashMap<u16, WorkArea>,
    active: u16,
    pending: BTreeMap<PathBuf, Change>,
}

#[derive(Debug, Default)]
pub(super) struct Transactions {
    checkpoints: Vec<Checkpoint>,
    pending: BTreeMap<PathBuf, Change>,
}

impl State {
    pub(in crate::runtime) fn transaction_level(&self) -> usize {
        self.transactions.checkpoints.len()
    }

    pub(in crate::runtime) fn begin_transaction(&mut self) -> Result<(), String> {
        if self.transaction_level() == MAX_TRANSACTION_LEVEL {
            return Err("transaction nesting limit exceeded".into());
        }
        self.transactions.checkpoints.push(Checkpoint {
            areas: self.areas.clone(),
            active: self.active,
            pending: self.transactions.pending.clone(),
        });
        Ok(())
    }

    pub(in crate::runtime) fn rollback(&mut self) -> Result<(), String> {
        let checkpoint = self
            .transactions
            .checkpoints
            .pop()
            .ok_or("no active transaction")?;
        self.areas = checkpoint.areas;
        self.active = checkpoint.active;
        self.transactions.pending = checkpoint.pending;
        Ok(())
    }

    pub(in crate::runtime) fn end_transaction(&mut self) -> Result<(), String> {
        match self.transaction_level() {
            0 => return Err("no active transaction".into()),
            1 => self.transactions.commit()?,
            _ => {}
        }
        self.transactions.checkpoints.pop();
        Ok(())
    }

    pub(in crate::runtime) fn publish_change(
        &mut self,
        expected: &DiskTable,
        original_indexes: Arc<[Index]>,
        current: DiskTable,
        indexes: &Arc<[Index]>,
        reservation: Option<Arc<std::fs::File>>,
    ) -> Result<DiskTable, String> {
        if self.transaction_level() == 0 {
            return expected.publish(
                current.bytes.to_vec(),
                current.memo,
                indexes,
                reservation.is_some(),
            );
        }
        let prior = self.transactions.pending.get(&current.path);
        let reservation = match (
            reservation,
            prior.and_then(|change| change.reservation.clone()),
        ) {
            (Some(held), _) | (None, Some(held)) => Some(held),
            (None, None) if prior.is_none() => {
                let held = expected.reserve()?;
                expected.check_table()?;
                Some(Arc::new(held))
            }
            _ => None,
        };
        let original =
            prior.map_or_else(|| Some(expected.clone()), |change| change.original.clone());
        let original_indexes = prior.map_or(original_indexes, |change| {
            Arc::clone(&change.original_indexes)
        });
        self.transactions.stage(Change {
            original,
            original_indexes,
            current: current.clone(),
            indexes: Arc::clone(indexes),
            reservation,
        })?;
        Ok(current)
    }

    pub(in crate::runtime) fn create_disk(
        &mut self,
        path: PathBuf,
        bytes: Vec<u8>,
        memo: Option<Vec<u8>>,
    ) -> Result<DiskTable, String> {
        if self.transaction_level() == 0 {
            return DiskTable::create(path, bytes, memo);
        }
        let disk = DiskTable::draft(path, bytes, memo)?;
        if self.transactions.pending.contains_key(&disk.path) {
            return Err("a pending table already uses this name".into());
        }
        self.transactions.stage(Change {
            original: None,
            original_indexes: Arc::default(),
            current: disk.clone(),
            indexes: Arc::default(),
            reservation: None,
        })?;
        Ok(disk)
    }

    pub(in crate::runtime) fn pending_disk(&self, path: &std::path::Path) -> Option<DiskTable> {
        self.transactions.pending_disk(path)
    }
}

impl Transactions {
    pub(super) fn pending_disk(&self, path: &std::path::Path) -> Option<DiskTable> {
        self.pending.get(path).map(|change| change.current.clone())
    }

    pub(super) fn reservation(&self, path: &std::path::Path) -> Option<Arc<std::fs::File>> {
        self.pending
            .get(path)
            .and_then(|change| change.reservation.clone())
    }

    fn stage(&mut self, new: Change) -> Result<(), String> {
        let bytes =
            |disk: &DiskTable| disk.bytes.len() + disk.memo.as_ref().map_or(0, |memo| memo.len());
        let size =
            |change: &Change| bytes(&change.current) + change.original.as_ref().map_or(0, bytes);
        let total = self
            .pending
            .iter()
            .filter(|(path, _)| **path != new.current.path)
            .map(|(_, change)| size(change))
            .fold(size(&new), usize::saturating_add);
        if total > MAX_PENDING_BYTES {
            return Err("transaction snapshot size limit exceeded".into());
        }
        self.pending.insert(new.current.path.clone(), new);
        Ok(())
    }

    fn commit(&mut self) -> Result<(), String> {
        let mut published = Vec::<(&Change, DiskTable)>::new();
        for change in self.pending.values() {
            let current = &change.current;
            let result = match &change.original {
                Some(original) => original.publish(
                    current.bytes.to_vec(),
                    current.memo.clone(),
                    &change.indexes,
                    change.reservation.is_some(),
                ),
                None => DiskTable::create(
                    current.path.clone(),
                    current.bytes.to_vec(),
                    current.memo.as_ref().map(|memo| memo.to_vec()),
                ),
            };
            match result {
                Ok(disk) => published.push((change, disk)),
                Err(error) => {
                    let mut failures = Vec::new();
                    for (prior, disk) in published.into_iter().rev() {
                        let restored = if let Some(original) = &prior.original {
                            disk.publish(
                                original.bytes.to_vec(),
                                original.memo.clone(),
                                &prior.original_indexes,
                                prior.reservation.is_some(),
                            )
                            .map(drop)
                        } else {
                            disk.remove()
                        };
                        if let Err(failure) = restored {
                            failures.push(failure);
                        }
                    }
                    return if failures.is_empty() {
                        Err(error)
                    } else {
                        Err(format!(
                            "{error}; transaction restore failed: {}",
                            failures.join(", ")
                        ))
                    };
                }
            }
        }
        self.pending.clear();
        Ok(())
    }
}
