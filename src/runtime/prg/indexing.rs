//! Index creation, selection, and key lookup against the current data session.

use std::path::Path;
use std::sync::Arc;

use crate::data_session::TableUpdate;
use crate::data_session::index::{self, Index, KeyKind};
use crate::data_session::storage::{self, DiskTable};

use super::data_commands::{ScanRow, routine_names};
use super::syntax::{self, Expr, ExprKind, Function, IndexTarget, Op, Value};
use super::{Error, Runtime, WorkArea, encode_windows_1252};

impl Runtime<'_, '_, '_> {
    pub(super) fn index_on(
        &mut self,
        expression: &Expr,
        source: &str,
        target: &IndexTarget,
        line: usize,
    ) -> Result<(), Error> {
        let (number, area, disk) = self.index_area(line)?;
        if !disk.writable || area.buffering > 1 || self.data.lock().transaction_level() != 0 {
            return Err(Error::new(
                line,
                "INDEX ON requires an unbuffered writable table outside a transaction",
            ));
        }
        let (name, path, compound) = match target {
            IndexTarget::File(name) => {
                let path = self
                    .data_path(name, "idx", true, line)?
                    .ok_or_else(|| Error::new(line, "INDEX ON requires a scoped data directory"))?;
                (file_order(&path), path, false)
            }
            IndexTarget::Tag(name) => {
                if name.len() > 10 {
                    return Err(Error::new(
                        line,
                        "CDX tag names are limited to ten characters",
                    ));
                }
                let path = disk.path.with_extension("cdx");
                let path = storage::sibling(&path)
                    .map_err(|message| Error::new(line, message))?
                    .unwrap_or(path);
                (name.clone(), path, true)
            }
        };
        let mut new = Index {
            name: name.clone(),
            path,
            compound,
            expression: source.to_owned(),
            kind: KeyKind::Number,
            width: 0,
            entries: Vec::new(),
            ranks: Vec::new(),
        };
        self.evaluate_index(number, Arc::clone(&area), expression, &mut new, line)?;
        let mut indexes = area
            .indexes
            .iter()
            .filter(|index| index.name != name)
            .cloned()
            .collect::<Vec<_>>();
        indexes.push(new);
        if indexes.len() > index::MAX_TAGS {
            return Err(Error::new(line, "too many indexes in this work area"));
        }
        let mut state = self.data.lock();
        let selected = state
            .areas
            .get(&number)
            .ok_or_else(|| Error::new(line, "table was closed"))?;
        if !Arc::ptr_eq(&selected.table, &area.table)
            || !Arc::ptr_eq(&selected.indexes, &area.indexes)
        {
            return Err(Error::new(line, "table changed during indexing"));
        }
        let mut bytes = disk.bytes.to_vec();
        if compound {
            bytes[28] |= 1;
        }
        state
            .update_disk(
                number,
                &disk,
                TableUpdate {
                    bytes,
                    memo: disk.memo.clone(),
                    position: area.position,
                    packed: false,
                    indexes: indexes.into(),
                    changes: Default::default(),
                    immediate: false,
                },
            )
            .map_err(|message| Error::new(line, message))?;
        let selected = state.areas.get_mut(&number).expect("table was updated");
        selected.order = Some(name);
        selected.found = false;
        Ok(())
    }

    pub(super) fn set_order(&mut self, name: Option<&str>, line: usize) -> Result<(), Error> {
        if self.scan.is_some() {
            return Err(Error::new(
                line,
                "record expressions cannot change the index order",
            ));
        }
        let Some(name) = name else {
            let mut data = self.data.lock();
            let area = Self::work_area(&mut data, line, "SET ORDER")?;
            area.order = None;
            area.found = false;
            return Ok(());
        };
        let (number, area, _) = self.index_area(line)?;
        let (indexes, order) = self.resolve_order(
            number,
            Arc::clone(&area),
            Arc::clone(&area.indexes),
            name,
            None,
            line,
        )?;
        let mut data = self.data.lock();
        let selected = data
            .areas
            .get_mut(&number)
            .ok_or_else(|| Error::new(line, "table was closed"))?;
        if !Arc::ptr_eq(&selected.table, &area.table)
            || !Arc::ptr_eq(&selected.indexes, &area.indexes)
        {
            return Err(Error::new(line, "table changed while selecting its order"));
        }
        let path = selected
            .disk
            .as_ref()
            .expect("validated disk table")
            .path
            .clone();
        selected.order = Some(order);
        selected.found = false;
        for area in data.areas.values_mut() {
            if area.disk.as_ref().is_some_and(|disk| disk.path == path) {
                area.indexes = Arc::clone(&indexes);
            }
        }
        Ok(())
    }

    pub(super) fn seek(&mut self, expression: &Expr, line: usize) -> Result<(), Error> {
        if self.scan.is_some() {
            return Err(Error::new(
                line,
                "record expressions cannot move the record pointer",
            ));
        }
        let value = self.eval(expression)?;
        let (kind, key) = key(value).map_err(|message| Error::new(line, message))?;
        let mut state = self.data.lock();
        let hide = state.deleted;
        let area = Self::work_area(&mut state, line, "SEEK")?;
        let active = area
            .active_index()
            .ok_or_else(|| Error::new(line, "SEEK requires an active index"))?;
        if kind != Some(active.kind) {
            return Err(Error::new(line, "SEEK key has an incompatible type"));
        }
        let characters = active.kind == KeyKind::Character;
        let mut key = if characters {
            key.trim_ascii_end().to_vec()
        } else {
            key
        };
        if characters && self.exact && key.len() <= active.width {
            key.resize(active.width, b' ');
        }
        let start = active.entries.partition_point(|entry| entry.0 < key);
        let found = active.entries[start..]
            .iter()
            .take_while(|entry| {
                if characters && !self.exact {
                    entry.0.starts_with(&key)
                } else {
                    entry.0 == key
                }
            })
            .find(|entry| !hide || !area.table.deleted_at(entry.1))
            .map(|entry| entry.1);
        let near = self
            .standard
            .settings
            .near
            .then(|| {
                active.entries[start..]
                    .iter()
                    .find(|entry| !hide || !area.table.deleted_at(entry.1))
                    .map(|entry| entry.1)
            })
            .flatten();
        area.position = found.or(near).unwrap_or(area.table.record_count);
        area.found = found.is_some();
        area.before_first = area.table.record_count == 0;
        Ok(())
    }

    pub(super) fn open_indexes(
        &mut self,
        number: u16,
        area: Arc<WorkArea>,
        line: usize,
    ) -> Result<Arc<[Index]>, Error> {
        let Some(disk) = &area.disk else {
            return Ok(Arc::default());
        };
        if area.table.table_flags & 1 == 0 {
            return Ok(Arc::default());
        }
        let target = disk.path.with_extension("cdx");
        let fail = |message| Error::new(line, message);
        let path = storage::sibling(&target)
            .map_err(fail)?
            .ok_or_else(|| Error::new(line, "missing structural CDX index"))?;
        self.load_cdx(number, area, &path, line).map(Arc::from)
    }

    pub(super) fn resolve_order(
        &mut self,
        number: u16,
        area: Arc<WorkArea>,
        indexes: Arc<[Index]>,
        name: &str,
        file: Option<&str>,
        line: usize,
    ) -> Result<(Arc<[Index]>, String), Error> {
        let uppercase = name.to_ascii_uppercase();
        let tag = path_order(&uppercase);
        let fail = |message| Error::new(line, message);
        let indexes = if let Some(file) = file {
            let path = self
                .data_path(file, "cdx", false, line)?
                .ok_or_else(|| Error::new(line, "CDX file requires a scoped data directory"))?;
            let extra = self.load_cdx(number, Arc::clone(&area), &path, line)?;
            if !extra.iter().any(|index| index.name == tag) {
                return Err(Error::new(
                    line,
                    format!("unknown index order {name} in {file}"),
                ));
            }
            let mut combined = indexes
                .iter()
                .filter(|index| !extra.iter().any(|new| new.name == index.name))
                .cloned()
                .collect::<Vec<_>>();
            combined.extend(extra);
            if combined.len() > index::MAX_TAGS {
                return Err(Error::new(line, "too many indexes in this work area"));
            }
            Arc::from(combined)
        } else if indexes.iter().any(|index| index.name == tag) {
            indexes
        } else if uppercase.ends_with(".IDX") {
            let path = self
                .data_path(name, "idx", false, line)?
                .ok_or_else(|| Error::new(line, "IDX file requires a scoped data directory"))?;
            let bytes = storage::read(&path).map_err(fail)?;
            let expression = index::idx_expression(&bytes).map_err(fail)?;
            let mut indexes = indexes.to_vec();
            if indexes.len() == index::MAX_TAGS {
                return Err(Error::new(line, "too many indexes in this work area"));
            }
            indexes.extend(self.rebuild_indexes(
                number,
                area,
                &[Index {
                    name: tag.clone(),
                    path,
                    expression: expression.to_owned(),
                    compound: false,
                    kind: KeyKind::Number,
                    width: 0,
                    entries: Vec::new(),
                    ranks: Vec::new(),
                }],
                line,
            )?);
            indexes.into()
        } else {
            return Err(Error::new(line, format!("unknown index order {name}")));
        };
        Ok((indexes, tag))
    }

    fn load_cdx(
        &mut self,
        number: u16,
        area: Arc<WorkArea>,
        path: &Path,
        line: usize,
    ) -> Result<Vec<Index>, Error> {
        let fail = |message| Error::new(line, message);
        let bytes = storage::read(path).map_err(fail)?;
        let tags = index::cdx_expressions(&bytes).map_err(fail)?;
        let indexes = tags
            .into_iter()
            .map(|(name, expression)| Index {
                name,
                expression,
                path: path.to_owned(),
                compound: true,
                kind: KeyKind::Number,
                width: 0,
                entries: Vec::new(),
                ranks: Vec::new(),
            })
            .collect::<Vec<_>>();
        self.rebuild_indexes(number, area, &indexes, line)
    }

    pub(super) fn rebuild_indexes(
        &mut self,
        number: u16,
        area: Arc<WorkArea>,
        indexes: &[Index],
        line: usize,
    ) -> Result<Vec<Index>, Error> {
        let routines = routine_names(self);
        let mut built = Vec::with_capacity(indexes.len());
        for index in indexes {
            let expr = syntax::parse_expression(&index.expression, &routines)
                .map_err(|error| Error::new(line, error.message()))?;
            let mut index = Index {
                entries: Vec::new(),
                ranks: Vec::new(),
                ..index.clone()
            };
            self.evaluate_index(number, Arc::clone(&area), &expr, &mut index, line)?;
            built.push(index);
        }
        Ok(built)
    }

    fn evaluate_index(
        &mut self,
        number: u16,
        area: Arc<WorkArea>,
        expression: &Expr,
        index: &mut Index,
        line: usize,
    ) -> Result<(), Error> {
        if area.table.record_count > index::MAX_RECORDS || !pure_key(expression) {
            return Err(Error::new(
                line,
                "index requires a bounded scalar expression over fields",
            ));
        }
        let field_width = estimate_key_width(expression, &area).min(240);
        let (mut kind, mut width) = (None, field_width);
        let mut entries = Vec::with_capacity(area.table.record_count);
        for position in 0..area.table.record_count {
            let previous = self.scan.replace(ScanRow {
                area: number,
                position,
                image: Arc::clone(&area),
            });
            let value = self.eval(expression);
            self.scan = previous;
            let (value_kind, bytes) = key(value?).map_err(|message| Error::new(line, message))?;
            if bytes.len() > 240 || value_kind.is_some() && kind.is_some() && value_kind != kind {
                return Err(Error::new(
                    line,
                    "index keys require a consistent type and at most 240 bytes",
                ));
            }
            kind = kind.or(value_kind);
            width = width.max(bytes.len());
            entries.push((bytes, position));
        }
        let kind = kind.unwrap_or_else(|| estimate_kind(expression, &area));
        width = match kind {
            KeyKind::Character => width.max(1),
            KeyKind::Logical => 1,
            KeyKind::Number | KeyKind::Date => 8,
        };
        for (bytes, _) in &mut entries {
            bytes.resize(width, if kind == KeyKind::Character { b' ' } else { 0 });
        }
        entries.sort_unstable();
        let mut ranks = vec![0; entries.len()];
        for (rank, (_, position)) in entries.iter().enumerate() {
            ranks[*position] = rank;
        }
        index.entries = entries;
        index.ranks = ranks;
        index.kind = kind;
        index.width = width;
        Ok(())
    }

    fn index_area(&self, line: usize) -> Result<(u16, Arc<WorkArea>, DiskTable), Error> {
        if self.scan.is_some() {
            return Err(Error::new(line, "record expressions cannot change indexes"));
        }
        let mut data = self.data.lock();
        let number = data.active;
        let area = Self::work_area(&mut data, line, "index")?;
        let disk = area
            .disk
            .clone()
            .ok_or_else(|| Error::new(line, "index requires a DBF work area"))?;
        Ok((number, Arc::new(area.clone()), disk))
    }
}

fn path_order(name: &str) -> String {
    let name = name.rsplit(['/', '\\']).next().unwrap_or(name);
    name.strip_suffix(".IDX").unwrap_or(name).to_owned()
}

fn file_order(path: &Path) -> String {
    path.file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_uppercase()
}

fn key(value: Value) -> Result<(Option<KeyKind>, Vec<u8>), String> {
    let (kind, bytes) = match value {
        Value::Character(text) => (
            KeyKind::Character,
            encode_windows_1252(&text).ok_or("index key is outside Windows-1252")?,
        ),
        Value::Number(number) => {
            let bits = if number == 0.0 { 0 } else { number.to_bits() };
            let sortable = if bits >> 63 == 1 {
                !bits
            } else {
                bits ^ (1 << 63)
            };
            (KeyKind::Number, sortable.to_be_bytes().to_vec())
        }
        Value::Date(date) => {
            let days = date_number(date);
            (
                KeyKind::Date,
                (days.to_bits() ^ (1 << 63)).to_be_bytes().to_vec(),
            )
        }
        Value::Logical(flag) => (KeyKind::Logical, vec![if flag { b'T' } else { b'F' }]),
        Value::Null => return Ok((None, Vec::new())),
        _ => return Err("index keys require character, numeric, date, or logical values".into()),
    };
    Ok((Some(kind), bytes))
}

fn date_number(date: [u8; 8]) -> f64 {
    let parse = |part| {
        std::str::from_utf8(part)
            .ok()
            .and_then(|text| text.parse::<i32>().ok())
    };
    let (Some(year), Some(month), Some(day)) =
        (parse(&date[..4]), parse(&date[4..6]), parse(&date[6..]))
    else {
        return 0.0;
    };
    let a = (14 - month) / 12;
    let y = year + 4800 - a;
    let m = month + 12 * a - 3;
    f64::from(day + (153 * m + 2) / 5 + 365 * y + y / 4 - y / 100 + y / 400 - 32045)
}

fn pure_key(expr: &Expr) -> bool {
    match &expr.kind {
        ExprKind::Literal(_) | ExprKind::Variable(_) => true,
        ExprKind::Unary(_, expr) | ExprKind::Grouped(expr) => pure_key(expr),
        ExprKind::Binary(_, left, right) => pure_key(left) && pure_key(right),
        ExprKind::Call(
            Function::Len
            | Function::Upper
            | Function::Lower
            | Function::Alltrim
            | Function::Ltrim
            | Function::Rtrim
            | Function::Val
            | Function::Abs
            | Function::Int
            | Function::Iif
            | Function::Nvl
            | Function::Empty
            | Function::Isnull,
            args,
        ) => args.iter().all(pure_key),
        _ => false,
    }
}

fn estimate_kind(expr: &Expr, area: &WorkArea) -> KeyKind {
    match &expr.kind {
        ExprKind::Grouped(expr) => estimate_kind(expr, area),
        ExprKind::Variable(name) => match area
            .table
            .fields
            .iter()
            .find(|field| field.name.eq_ignore_ascii_case(name))
            .map(|field| field.kind)
        {
            Some(b'C' | b'M') => KeyKind::Character,
            Some(b'D') => KeyKind::Date,
            Some(b'L') => KeyKind::Logical,
            _ => KeyKind::Number,
        },
        ExprKind::Literal(Value::Logical(_)) => KeyKind::Logical,
        ExprKind::Literal(Value::Date(_)) => KeyKind::Date,
        ExprKind::Call(Function::Empty | Function::Isnull, _) => KeyKind::Logical,
        _ if estimate_key_width(expr, area) > 0 => KeyKind::Character,
        _ => KeyKind::Number,
    }
}

fn estimate_key_width(expr: &Expr, area: &WorkArea) -> usize {
    match &expr.kind {
        ExprKind::Grouped(expr) => estimate_key_width(expr, area),
        ExprKind::Variable(name) => area
            .table
            .fields
            .iter()
            .find(|field| field.name.eq_ignore_ascii_case(name) && field.kind == b'C')
            .map_or(0, |field| field.width),
        ExprKind::Literal(Value::Character(text)) => text.len(),
        ExprKind::Binary(Op::Add | Op::Subtract, left, right) => {
            estimate_key_width(left, area) + estimate_key_width(right, area)
        }
        ExprKind::Call(
            Function::Upper
            | Function::Lower
            | Function::Alltrim
            | Function::Ltrim
            | Function::Rtrim,
            args,
        ) => args.first().map_or(0, |arg| estimate_key_width(arg, area)),
        _ => 0,
    }
}
