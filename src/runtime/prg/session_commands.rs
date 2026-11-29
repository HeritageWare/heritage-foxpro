//! PRG commands and functions for work-area buffering and database containers.

use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use crate::data_session::buffering::Buffer;
use crate::data_session::storage::{self, DiskTable};
use crate::data_session::{OpenDatabase, file_alias};
use crate::dbf::Table;
use crate::formats::vfp::dbc;

use super::data_commands::field_value;
use super::syntax::{Expr, SessionFunction, Transaction, Value};
use super::{Error, Runtime, WorkArea, truth};

impl Runtime<'_, '_, '_> {
    pub(super) fn set_multilocks(&mut self, on: bool, line: usize) -> Result<(), Error> {
        let mut data = self.data.lock();
        if !on && data.areas.values().any(|area| area.buffering >= 4) {
            return Err(Error::new(
                line,
                "table buffering requires SET MULTILOCKS ON",
            ));
        }
        data.multilocks = on;
        Ok(())
    }

    pub(super) fn transaction(&mut self, action: &Transaction, line: usize) -> Result<(), Error> {
        self.require_not_scanning(line)?;
        let mut data = self.data.lock();
        match action {
            Transaction::Begin => data.begin_transaction(),
            Transaction::End => data.end_transaction(),
            Transaction::Rollback => data.rollback(),
        }
        .map_err(|message| Error::new(line, message))
    }

    pub(super) fn open_database(&mut self, name: &str, line: usize) -> Result<(), Error> {
        self.require_not_scanning(line)?;
        let error = |message| Error::new(line, message);
        let path = self
            .data_path(name, "dbc", false, line)?
            .ok_or_else(|| error("OPEN DATABASE requires a scoped data directory".into()))?;
        let key = file_alias(name);
        {
            let mut data = self.data.lock();
            if let Some(database) = data.databases.get(&key) {
                if path != database.path {
                    return Err(error("database name is already in use".into()));
                }
                data.active_database = Some(key);
                return Ok(());
            }
            if data.databases.len() == 8 {
                return Err(error("open database limit exceeded".into()));
            }
        }
        let bytes = storage::read(&path).map_err(error)?;
        let memo = path.with_extension("dct");
        let memo = storage::sibling(&memo)
            .map_err(error)?
            .map(|file| storage::read(&file))
            .transpose()
            .map_err(error)?;
        let metadata = dbc::parse(&bytes, memo.as_deref().unwrap_or_default()).map_err(error)?;
        let mut data = self.data.lock();
        data.databases.insert(
            key.clone(),
            Arc::new(OpenDatabase {
                name: name.into(),
                path,
                metadata: Arc::new(metadata),
            }),
        );
        data.active_database = Some(key);
        Ok(())
    }

    pub(super) fn set_database(&mut self, name: Option<&str>, line: usize) -> Result<(), Error> {
        self.require_not_scanning(line)?;
        let mut data = self.data.lock();
        let selected = name.map(file_alias);
        if selected
            .as_ref()
            .is_some_and(|name| !data.databases.contains_key(name))
        {
            return Err(Error::new(line, "database is not open"));
        }
        data.active_database = selected;
        Ok(())
    }

    pub(super) fn close_databases(&mut self, line: usize) -> Result<(), Error> {
        self.require_not_scanning(line)?;
        let mut data = self.data.lock();
        if data
            .areas
            .values()
            .any(|area| area.database.is_some() && area.buffered.is_some())
        {
            return Err(Error::new(
                line,
                "database tables have pending buffered edits",
            ));
        }
        data.areas.retain(|_, area| area.database.is_none());
        data.databases.clear();
        data.active_database = None;
        Ok(())
    }

    pub(super) fn database_table(
        &self,
        name: &str,
        line: usize,
    ) -> Result<Option<(PathBuf, PathBuf)>, Error> {
        let (container, table) = name
            .split_once('!')
            .map_or((None, name), |(database, table)| {
                (Some(file_alias(database)), table)
            });
        if container.is_none() && Path::new(table).extension().is_some() {
            return Ok(None);
        }
        let data = self.data.lock();
        let selected = container.as_ref().or(data.active_database.as_ref());
        let database = selected.and_then(|name| data.databases.get(name));
        let Some(database) = database else {
            if container.is_some() {
                return Err(Error::new(line, "database is not open"));
            }
            return Ok(None);
        };
        let Some(table) = database
            .metadata
            .tables
            .iter()
            .find(|entry| entry.name.eq_ignore_ascii_case(table))
        else {
            if container.is_some() {
                return Err(Error::new(line, "unknown database table"));
            }
            return Ok(None);
        };
        let fail = |message: String| Error::new(line, message);
        let path = table
            .file
            .clone()
            .unwrap_or_else(|| format!("{}.dbf", table.name))
            .replace('\\', "/");
        let relative = Path::new(&path);
        if path.contains(':')
            || !relative
                .components()
                .all(|part| matches!(part, Component::Normal(_) | Component::CurDir))
        {
            return Err(fail(
                "expected a path relative to the database directory".into(),
            ));
        }
        let root = database
            .path
            .parent()
            .ok_or_else(|| fail("missing database directory".into()))?;
        let path = root.join(relative);
        let directory = path
            .parent()
            .ok_or_else(|| fail("missing database table directory".into()))?;
        if directory
            .canonicalize()
            .map_err(|err| fail(err.to_string()))?
            != directory
        {
            return Err(fail("database table directory changed".into()));
        }
        let file = storage::sibling(&path)
            .map_err(fail)?
            .ok_or_else(|| fail("database table file was not found".into()))?;
        let file = file.canonicalize().map_err(|err| fail(err.to_string()))?;
        if !file.starts_with(root) {
            return Err(fail(
                "database table is outside the database directory".into(),
            ));
        }
        Ok(Some((database.path.clone(), file)))
    }

    pub(super) fn session_function(
        &mut self,
        function: SessionFunction,
        args: &[Expr],
        line: usize,
    ) -> Result<Value, Error> {
        use SessionFunction::*;
        let fail = |message: String| Error::new(line, message);
        let args = args
            .iter()
            .map(|arg| self.eval(arg))
            .collect::<Result<Vec<_>, _>>()?;
        let alias_index = match function {
            Dbc => {
                let data = self.data.lock();
                let path = data
                    .active_database
                    .as_ref()
                    .and_then(|key| data.databases.get(key))
                    .map_or_else(
                        || Arc::from(""),
                        |db| Arc::from(db.path.to_string_lossy().as_ref()),
                    );
                return Ok(Value::Character(path));
            }
            TxnLevel => return Ok(Value::Number(self.data.lock().transaction_level() as f64)),
            CursorGetProp | GetFldState | OldVal | TableRevert => 1,
            CursorSetProp => 2,
            TableUpdate => 2,
        };
        let number = {
            let data = self.data.lock();
            match args.get(alias_index) {
                None => data.active,
                Some(Value::Character(alias)) => data
                    .alias_number(alias.trim())
                    .ok_or_else(|| fail("unknown buffering alias".into()))?,
                Some(Value::Number(area))
                    if area.fract() == 0.0 && (1.0..=f64::from(u16::MAX)).contains(area) =>
                {
                    *area as u16
                }
                _ => return Err(fail("expected a work-area alias or number".into())),
            }
        };
        match function {
            CursorSetProp | CursorGetProp => {
                if matches!(function, CursorSetProp) {
                    self.require_not_scanning(line)?;
                }
                if !matches!(&args[0], Value::Character(property) if property.eq_ignore_ascii_case("Buffering"))
                {
                    return Err(fail("expected the Buffering cursor property".into()));
                }
                let mut data = self.data.lock();
                let multilocks = data.multilocks;
                let area = data
                    .areas
                    .get_mut(&number)
                    .ok_or_else(|| fail("no open work area".into()))?;
                if matches!(function, CursorGetProp) {
                    return Ok(Value::Number(f64::from(area.buffering)));
                }
                let Value::Number(mode) = args[1] else {
                    return Err(fail("expected a buffering mode from 1 to 5".into()));
                };
                if !(1.0..=5.0).contains(&mode) || mode.fract() != 0.0 {
                    return Err(fail("expected a buffering mode from 1 to 5".into()));
                }
                if mode >= 4.0 && !multilocks {
                    return Ok(Value::Logical(false));
                }
                if mode > 1.0 && area.disk.as_ref().is_none_or(|disk| !disk.writable)
                    || area.buffered.is_some() && f64::from(area.buffering) != mode
                {
                    return Ok(Value::Logical(false));
                }
                area.buffering = mode as u8;
                Ok(Value::Logical(true))
            }
            GetFldState | OldVal => {
                let data = self.data.lock();
                let area = data
                    .areas
                    .get(&number)
                    .ok_or_else(|| fail("no open work area".into()))?;
                if matches!(function, GetFldState) {
                    if area.eof() {
                        return Ok(Value::Null);
                    }
                    if area.buffering == 1 {
                        return Err(fail("GETFLDSTATE requires buffering".into()));
                    }
                    if matches!(args[0], Value::Number(-1.0)) {
                        let states = (0..=area.table.fields.len())
                            .map(|field| char::from(b'0' + area.field_state(field)))
                            .collect::<String>();
                        return Ok(Value::Character(states.into()));
                    }
                }
                let index = match &args[0] {
                    Value::Number(index)
                        if index.fract() == 0.0
                            && (0.0..=area.table.fields.len() as f64).contains(index) =>
                    {
                        *index as usize
                    }
                    Value::Character(name) => area
                        .table
                        .fields
                        .iter()
                        .position(|field| field.name.eq_ignore_ascii_case(name))
                        .map(|index| index + 1)
                        .ok_or_else(|| fail("unknown field".into()))?,
                    _ => return Err(fail("unknown field".into())),
                };
                if matches!(function, GetFldState) {
                    return Ok(Value::Number(f64::from(area.field_state(index))));
                }
                if index == 0 {
                    return Err(fail("OLDVAL requires a field name or number".into()));
                }
                if let Some(original) = &area.buffered {
                    let mut image = area.clone();
                    image.table = Arc::clone(&original.table);
                    image.disk = Some(original.disk.clone());
                    field_value(&image, area.position, &image.table.fields[index - 1], line)
                } else {
                    field_value(area, area.position, &area.table.fields[index - 1], line)
                }
            }
            TableUpdate | TableRevert => {
                self.require_not_scanning(line)?;
                let all = match args.first() {
                    None | Some(Value::Number(0.0)) => false,
                    Some(Value::Number(1.0 | 2.0)) if matches!(function, TableUpdate) => true,
                    Some(value) => truth(value, line)?,
                };
                let apply = matches!(function, TableUpdate);
                let force = apply
                    && args
                        .get(1)
                        .map(|value| truth(value, line))
                        .transpose()?
                        .unwrap_or(false);
                let result = self.apply_buffer(number, all, apply, force, line);
                if apply {
                    Ok(Value::Logical(result.is_ok()))
                } else {
                    result.map(|count| Value::Number(count as f64))
                }
            }
            Dbc | TxnLevel => unreachable!(),
        }
    }

    pub(super) fn flush_row(&mut self, number: u16, line: usize) -> Result<(), Error> {
        let row_buffered = self
            .data
            .lock()
            .areas
            .get(&number)
            .is_some_and(|area| matches!(area.buffering, 2 | 3) && area.buffered.is_some());
        if row_buffered {
            self.apply_buffer(number, true, true, false, line)?;
        }
        Ok(())
    }

    fn apply_buffer(
        &mut self,
        number: u16,
        all: bool,
        apply: bool,
        force: bool,
        line: usize,
    ) -> Result<usize, Error> {
        let fail = |message: String| Error::new(line, message);
        let (image, latest) = {
            let data = self.data.lock();
            let area = data
                .areas
                .get(&number)
                .ok_or_else(|| fail("no open work area".into()))?;
            let Some(base) = &area.buffered else {
                return Ok(0);
            };
            let latest = data.pending_disk(&base.disk.path);
            (area.clone(), latest)
        };
        let base = image.buffered.as_ref().expect("buffered work area");
        let latest = if latest.is_some() {
            latest
        } else {
            let raw = storage::read(&base.disk.path).map_err(fail)?;
            Some(DiskTable::open(base.disk.path.clone(), raw, base.disk.writable).map_err(fail)?)
        };
        let Some(plan) = image.buffer_plan(latest, all, apply, force).map_err(fail)? else {
            return Ok(0);
        };
        let expected = image.disk.as_ref().expect("buffered disk");
        let committed = plan.committed.clone().unwrap_or_else(|| plan.disk.clone());
        let committed_image =
            self.buffer_image(number, &image, &committed, plan.saved_position, line)?;
        let remaining = plan
            .remaining
            .as_ref()
            .map(|(disk, position)| self.buffer_image(number, &image, disk, *position, line))
            .transpose()?;
        let mut data = self.data.lock();
        data.verify_buffer(number, expected).map_err(fail)?;
        let published = if plan.committed.is_some() {
            data.publish_change(
                &plan.disk,
                Arc::clone(&plan.indexes),
                committed,
                &committed_image.indexes,
                plan.reservation.clone(),
            )
            .map_err(fail)?
        } else {
            committed
        };
        data.areas.get_mut(&number).expect("checked area").buffered = None;
        data.refresh_tables(
            number,
            published.clone(),
            Arc::clone(&committed_image.table),
            Arc::clone(&committed_image.indexes),
            plan.saved_position,
            false,
        );
        if let Some(remaining) = remaining {
            let area = data.areas.get_mut(&number).expect("checked area");
            area.buffered = Some(Buffer {
                disk: published,
                table: committed_image.table,
                indexes: committed_image.indexes,
                changes: Arc::new(plan.remaining_changes),
                reservation: plan.reservation,
            });
            area.replace_image(
                remaining.disk.expect("buffered table"),
                remaining.table,
                remaining.indexes,
                remaining.position,
            );
        }
        Ok(plan.count)
    }

    fn buffer_image(
        &mut self,
        number: u16,
        area: &WorkArea,
        disk: &DiskTable,
        position: usize,
        line: usize,
    ) -> Result<WorkArea, Error> {
        let mut image = area.clone();
        image.table = Arc::new(
            Table::parse(&disk.bytes)
                .map_err(|err| Error::new(line, err.to_string()))?
                .into_owned(),
        );
        image.disk = Some(disk.clone());
        image.position = position;
        if !image.indexes.is_empty() {
            image.indexes = self
                .rebuild_indexes(number, Arc::new(image.clone()), &image.indexes, line)?
                .into();
        }
        Ok(image)
    }

    fn require_not_scanning(&self, line: usize) -> Result<(), Error> {
        if self.scan.is_some() {
            return Err(Error::new(
                line,
                "a record expression cannot change the data session",
            ));
        }
        Ok(())
    }
}
