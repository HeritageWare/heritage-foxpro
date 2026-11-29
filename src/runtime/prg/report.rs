//! Report rendering using the PRG evaluator and a stable work-area image.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::data_session::{DataSession, MAX_TABLE_INPUT_BYTES, storage};
use crate::dbf::Table;
use crate::publication::StagedFile;
use crate::reports::{self, BandKind, Report};

use super::data_commands::{ScanRow, routine_names};
use super::syntax::{self, Expr, ExprKind, Function, Op, SessionFunction, Value};
use super::{
    ALIAS_NOT_FOUND, CommandSession, Error, NO_OPEN_TABLE, Runtime, VARIABLE_NOT_FOUND, Variable,
    WorkArea,
};

const LEGACY_PAGE_HEIGHT: usize = 55;
const INCH_PAGE_HEIGHT: usize = 66;
const PAGE_WIDTH: usize = 180;
const MAX_PAGES: usize = 512;
const MAX_OUTPUT: usize = 8 * 1024 * 1024;

// Character-based names can reuse the scalar-aware string library until registered there.
const CHARACTER_FUNCTIONS: [(&str, &str); 8] = [
    ("LEFTC", "LEFT"),
    ("RIGHTC", "RIGHT"),
    ("SUBSTRC", "SUBSTR"),
    ("AT_C", "AT"),
    ("RATC", "RAT"),
    ("STUFFC", "STUFF"),
    ("CHRTRANC", "CHRTRAN"),
    ("LENC", "LEN"),
];

#[derive(Debug)]
pub struct ReportPreview {
    pub pages: Vec<String>,
    pub html: String,
}

/// Render a parsed report in the selected work area.
pub fn render_report(report: &Report, data: DataSession) -> Result<ReportPreview, Error> {
    CommandSession::with_data_session(data).preview_report(report, |_| None)
}

impl CommandSession {
    /// Preview a report with an optional resolver for its embedded data cursors.
    /// The resolver supplies authorized DBF paths. Cursors are temporary and read-only.
    pub fn preview_report(
        &mut self,
        report: &Report,
        mut resolve: impl FnMut(&str) -> Option<PathBuf>,
    ) -> Result<ReportPreview, Error> {
        let program = syntax::parse("")?;
        self.with_runtime(
            "",
            &program,
            None,
            None,
            &mut std::io::sink(),
            None,
            |runtime| runtime.render_with_cursors(report, true, 1, |_, source| resolve(source)),
        )
    }
}

impl Runtime<'_, '_, '_> {
    pub(super) fn report_form(
        &mut self,
        name: &str,
        output: Option<&str>,
        preview: bool,
        line: usize,
    ) -> Result<(), Error> {
        if self.scan.is_some() {
            return Err(Error::new(line, "a record expression cannot run a report"));
        }
        let error = |message| Error::new(line, message);
        let path = self
            .data_path(name, "frx", false, line)?
            .ok_or_else(|| error("REPORT FORM requires a scoped data directory".into()))?;
        let table = storage::read(&path).map_err(error)?;
        let memo = storage::sibling(&path.with_extension("frt"))
            .map_err(error)?
            .map(|file| storage::read(&file))
            .transpose()
            .map_err(error)?;
        let report = reports::parse(&table, memo.as_deref().unwrap_or_default()).map_err(error)?;
        let rendered = self.render_with_cursors(&report, preview, line, |runtime, source| {
            runtime.resolve_report_table(&path, name, source, line)
        })?;
        if preview {
            return self.write(&rendered.html, line);
        }
        let text = rendered.pages.join("\x0c\r\n");
        if let Some(name) = output {
            let target = self
                .data_path(name, "txt", true, line)?
                .ok_or_else(|| error("REPORT TO FILE requires a scoped output directory".into()))?;
            let directory = target
                .parent()
                .ok_or_else(|| error("missing report output directory".into()))?;
            let staged = StagedFile::write(directory, text.as_bytes(), None)
                .map_err(|err| error(err.to_string()))?;
            fs::rename(&staged.0, target).map_err(|err| error(err.to_string()))
        } else {
            self.write(&text, line)
        }
    }

    fn resolve_report_table(
        &mut self,
        report_path: &Path,
        operand: &str,
        source: &str,
        line: usize,
    ) -> Option<PathBuf> {
        let root = if let Some(host) = self.host.as_deref() {
            host.file_workspace()
        } else {
            self.files.as_ref().map(|files| files.root())
        };
        let directory = report_path.parent()?;
        if let Some(root) = root
            && let Ok(root) = root.canonicalize()
            && let Ok(directory) = directory.strip_prefix(&root)
            && let Some(path) = reports::table_candidates(directory, source)
                .find_map(|candidate| scoped_report_table(&root, &root.join(candidate)))
        {
            return Some(path);
        }

        // A project host can authorize paths beyond its current file directory.
        let operand = operand.replace('\\', "/");
        let directory = Path::new(&operand).parent()?;
        reports::table_candidates(directory, source).find_map(|candidate| {
            let candidate = candidate.to_str()?;
            self.data_path(candidate, "dbf", false, line).ok().flatten()
        })
    }

    fn render_with_cursors(
        &mut self,
        report: &Report,
        allow_missing: bool,
        line: usize,
        mut resolve: impl FnMut(&mut Self, &str) -> Option<PathBuf>,
    ) -> Result<ReportPreview, Error> {
        let scoped = DataSession::default();
        if !report.cursors.is_empty() {
            let current = self.data.lock();
            let mut data = scoped.lock();
            data.areas = current.areas.clone();
            data.active = current.active;
            data.deleted = current.deleted;
            data.engine_behavior = current.engine_behavior;
            data.multilocks = current.multilocks;
            data.databases = current.databases.clone();
            data.active_database = current.active_database.clone();
        }
        let mut selected = None;
        let mut bytes_left = MAX_TABLE_INPUT_BYTES;
        for cursor in &report.cursors {
            let path = cursor
                .table_name()
                .and_then(|source| resolve(self, &source));
            let (existing, reuse) = {
                let data = scoped.lock();
                let number = data.alias_number(&cursor.alias);
                let reuse = number.is_some_and(|number| {
                    path.as_ref().is_none_or(|path| {
                        data.areas[&number]
                            .disk
                            .as_ref()
                            .is_some_and(|disk| &disk.path == path)
                    })
                });
                (number, reuse)
            };
            if reuse {
                selected = selected.or(existing);
            } else if let Some(path) = path {
                let fail = |message| Error::new(line, message);
                let disk = storage::DiskTable::open(
                    path.clone(),
                    storage::read(&path).map_err(fail)?,
                    false,
                )
                .map_err(fail)?;
                bytes_left = bytes_left
                    .checked_sub(disk.bytes.len() + disk.memo.as_ref().map_or(0, |memo| memo.len()))
                    .ok_or_else(|| Error::new(line, "report cursor byte limit exceeded"))?;
                let table = Table::parse(&disk.bytes)
                    .map_err(|error| Error::new(line, error.to_string()))?;
                let mut data = scoped.lock();
                let number = existing.unwrap_or_else(|| data.free_number());
                data.insert(
                    number,
                    Some(cursor.alias.to_ascii_uppercase()),
                    table,
                    Some(
                        path.file_name()
                            .unwrap_or_default()
                            .to_string_lossy()
                            .into_owned(),
                    ),
                )
                .map_err(fail)?;
                data.areas.get_mut(&number).expect("open cursor").disk = Some(disk);
                selected.get_or_insert(number);
            }
        }
        let previous_data = selected.map(|number| {
            scoped.lock().active = number;
            std::mem::replace(&mut self.data, scoped)
        });
        let previous_scan = self.scan.take();
        let previous_page = self
            .variables
            .insert("_PAGENO".into(), Variable::new(true, Value::Number(1.0)));
        let mut previous_variables = BTreeMap::from([("_PAGENO".into(), previous_page)]);
        for variable in &report.variables {
            previous_variables
                .entry(variable.name.to_ascii_uppercase())
                .or_insert_with_key(|name| {
                    self.variables
                        .insert(name.clone(), Variable::new(true, Value::Number(0.0)))
                });
        }
        let result = self.render_report(report, allow_missing, line);
        for (name, previous) in previous_variables {
            if let Some(variable) = previous {
                self.variables.insert(name, variable);
            } else {
                self.variables.remove(&name);
            }
        }
        self.scan = previous_scan;
        if let Some(data) = previous_data {
            self.data = data;
        }
        result
    }

    fn render_report(
        &mut self,
        report: &Report,
        allow_missing: bool,
        line: usize,
    ) -> Result<ReportPreview, Error> {
        let (area, image, hide_deleted) = {
            let data = self.data.lock();
            (
                data.active,
                data.areas.get(&data.active).cloned().map(Arc::new),
                data.deleted,
            )
        };
        let (page_height, row_units, column_units) = if report.inch_units {
            (INCH_PAGE_HEIGHT, 10_000.0 / 6.0, 1_000.0)
        } else {
            (LEGACY_PAGE_HEIGHT, 200.0, 100.0)
        };
        let mut routines = routine_names(self);
        routines.extend(CHARACTER_FUNCTIONS.map(|(name, _)| name.to_owned()));
        let prepare = |source: &str| {
            let mut expression = syntax::parse_expression(source, &routines)
                .map_err(|error| Error::new(line, error.message()))?;
            if !self.report_expression_is_safe(&mut expression) {
                return Err(Error::new(line, "report expressions must be read-only"));
            }
            Ok(expression)
        };
        let mut prepared = BTreeMap::<BandKind, Vec<PreparedBand>>::new();
        for band in &report.bands {
            let height = units(band.height, row_units, page_height).max(1);
            let mut objects = Vec::new();
            for object in &band.objects {
                let mut width = units(object.width, column_units, PAGE_WIDTH);
                if report.inch_units && object.width > 0.0 {
                    width = width.max(1);
                }
                let expression = if object.line {
                    PreparedExpression::Label("-".repeat(width))
                } else if object.label {
                    PreparedExpression::Label(label_text(&object.expression).to_owned())
                } else if object.expression.trim().is_empty() {
                    continue;
                } else {
                    PreparedExpression::Value(prepare(object.expression.trim())?)
                };
                let print_when = report
                    .print_when
                    .get(&object.row)
                    .map(|source| prepare(source.trim()))
                    .transpose()?;
                let row = units(object.vertical, row_units, page_height);
                objects.push(PreparedObject {
                    row: if report.inch_units {
                        row.min(height - 1)
                    } else {
                        row
                    },
                    column: units(object.horizontal, column_units, PAGE_WIDTH),
                    width,
                    expression,
                    print_when,
                });
            }
            let group = band.group_expression.trim();
            let group = (!group.is_empty()).then(|| prepare(group)).transpose()?;
            prepared.entry(band.kind).or_default().push(PreparedBand {
                height,
                objects,
                group,
            });
        }
        let mut variables: Vec<_> = report
            .variables
            .iter()
            .filter(|variable| !variable.name.eq_ignore_ascii_case("_PAGENO"))
            .map(|variable| PreparedVariable {
                name: variable.name.to_ascii_uppercase(),
                initial: prepare(variable.initial_expr.trim()).ok(),
                value: prepare(variable.value_expr.trim()).ok(),
                total_type: variable.total_type,
                samples: 0,
            })
            .collect();

        let bands = |kind| prepared.get(&kind).map_or(&[][..], Vec::as_slice);
        let headers: Vec<_> = bands(BandKind::PageHeader)
            .iter()
            .chain(bands(BandKind::ColumnHeader))
            .collect();
        let footers: Vec<_> = bands(BandKind::ColumnFooter)
            .iter()
            .chain(bands(BandKind::PageFooter))
            .collect();
        let detail = bands(BandKind::Detail);
        let group_headers = bands(BandKind::GroupHeader);
        let group_footers = bands(BandKind::GroupFooter);
        let summary = bands(BandKind::Summary);
        let title = bands(BandKind::Title);
        let reserve_body = usize::from(
            [title, detail, group_headers, group_footers, summary]
                .into_iter()
                .any(|bands| !bands.is_empty()),
        );
        let footer_height = band_height(footers.iter().copied())
            .min(page_height - reserve_body - usize::from(!headers.is_empty()));
        let body_limit = page_height - footer_height;
        let header_height = band_height(headers.iter().copied()).min(body_limit - reserve_body);
        let mut layout = Layout {
            pages: Vec::new(),
            lines: Vec::new(),
            bytes: 0,
            headers,
            footers,
            page_height,
            header_height,
            body_limit,
            has_body: false,
            last_row: 0,
            area,
            image: image.as_ref(),
            allow_missing,
            line,
        };
        let mut rows = (0..image.as_ref().map_or(1, |area| area.table.record_count))
            .filter(|&row| {
                !hide_deleted
                    || image
                        .as_ref()
                        .is_none_or(|area| !area.table.deleted_at(row))
            })
            .peekable();
        let first = rows.peek().copied().unwrap_or(0);
        self.scan = layout.scan_row(first);
        for variable in &mut variables {
            variable.initialize(self);
        }
        layout.start_page(self, title, first)?;
        let mut previous = None;
        let mut group_keys = Vec::new();
        let detail_height = band_height(detail);
        for row in rows {
            self.scan = layout.scan_row(row);
            let keys = group_headers
                .iter()
                .map(|band| match &band.group {
                    Some(expression) => self.report_value(expression, allow_missing),
                    None => Ok(None),
                })
                .collect::<Result<Vec<_>, _>>()?;
            let unchanged = group_keys
                .iter()
                .zip(&keys)
                .take_while(|(left, right)| same_group(left, right))
                .count();
            if let Some(last) = previous {
                for band in group_footers.iter().take(group_headers.len() - unchanged) {
                    layout.place(self, band, last)?;
                }
            }
            let opening = &group_headers[unchanged..];
            layout.keep_together(self, band_height(opening) + detail_height, row)?;
            for band in opening {
                layout.place(self, band, row)?;
            }
            self.scan = layout.scan_row(row);
            for variable in &mut variables {
                variable.update(self);
            }
            for band in detail {
                layout.place(self, band, row)?;
            }
            previous = Some(row);
            group_keys = keys;
        }
        if let Some(last) = previous {
            for band in group_footers {
                layout.place(self, band, last)?;
            }
        }
        let last = previous.unwrap_or(first);
        for band in summary {
            layout.place(self, band, last)?;
        }
        layout.finish_page(self)?;
        layout.preview()
    }

    fn report_expression_is_safe(&self, expression: &mut Expr) -> bool {
        match &mut expression.kind {
            ExprKind::Variable(name) if name == "_PAGENO" => {
                expression.kind = ExprKind::MemoryVariable(std::mem::take(name));
                true
            }
            ExprKind::Literal(_) | ExprKind::Variable(_) | ExprKind::MemoryVariable(_) => true,
            ExprKind::Unary(_, value)
            | ExprKind::Grouped(value)
            | ExprKind::Property(value, _)
            | ExprKind::Cast(value, _) => self.report_expression_is_safe(value),
            ExprKind::Binary(_, left, right) => {
                self.report_expression_is_safe(left) && self.report_expression_is_safe(right)
            }
            ExprKind::Builtin(name, args) => {
                (super::standard_functions::read_only(name) || name == "OS")
                    && args
                        .iter_mut()
                        .all(|arg| self.report_expression_is_safe(arg))
            }
            ExprKind::Call(function, args) => {
                matches!(
                    function,
                    Function::Len
                        | Function::Asc
                        | Function::Chr
                        | Function::Cpconvert
                        | Function::Upper
                        | Function::Lower
                        | Function::Alltrim
                        | Function::Ltrim
                        | Function::Rtrim
                        | Function::Val
                        | Function::Isnull
                        | Function::Nvl
                        | Function::Iif
                        | Function::Abs
                        | Function::Int
                        | Function::Empty
                        | Function::Type
                        | Function::EvalLiteral
                        | Function::Alias
                        | Function::Used
                        | Function::SelectedArea
                        | Function::ErrorNumber
                        | Function::Message
                        | Function::LineNumber
                        | Function::ProgramName
                        | Function::Table(_)
                        | Function::Session(
                            SessionFunction::Dbc
                                | SessionFunction::TxnLevel
                                | SessionFunction::OldVal
                                | SessionFunction::GetFldState
                                | SessionFunction::CursorGetProp
                        )
                ) && args
                    .iter_mut()
                    .all(|arg| self.report_expression_is_safe(arg))
            }
            ExprKind::ArrayIndex(_, args) => args
                .iter_mut()
                .all(|arg| self.report_expression_is_safe(arg)),
            ExprKind::RoutineCall(name, args) => {
                let alias = CHARACTER_FUNCTIONS
                    .iter()
                    .find_map(|&(alias, builtin)| (alias == name).then_some(builtin));
                if let Some(builtin) = alias {
                    if !super::standard_functions::arity(builtin)
                        .is_some_and(|(min, max)| (min..=max).contains(&args.len()))
                        || !args
                            .iter_mut()
                            .all(|arg| self.report_expression_is_safe(arg))
                    {
                        return false;
                    }
                    expression.kind = ExprKind::Builtin(builtin.into(), std::mem::take(args));
                } else if self.has_array(name)
                    && args
                        .iter_mut()
                        .all(|arg| self.report_expression_is_safe(arg))
                {
                    expression.kind =
                        ExprKind::ArrayIndex(std::mem::take(name), std::mem::take(args));
                } else {
                    return false;
                }
                true
            }
            _ => false,
        }
    }

    fn report_value(
        &mut self,
        expression: &Expr,
        allow_missing: bool,
    ) -> Result<Option<Value>, Error> {
        match self.eval(expression) {
            Ok(value) => Ok(Some(value)),
            Err(error) if allow_missing && missing_report_value(&error) => Ok(None),
            Err(error) => Err(error),
        }
    }
}

fn scoped_report_table(root: &Path, candidate: &Path) -> Option<PathBuf> {
    let name = candidate.file_name()?;
    let directory = candidate.parent()?.canonicalize().ok()?;
    if !directory.starts_with(root) {
        return None;
    }
    let path = directory.join(name);
    storage::sibling(&path).ok().flatten()
}

fn missing_report_value(error: &Error) -> bool {
    matches!(
        error.code(),
        Some(VARIABLE_NOT_FOUND | ALIAS_NOT_FOUND | NO_OPEN_TABLE)
    ) || matches!(
        error.message(),
        "unknown buffering alias" | "no open work area" | "unknown field"
    ) || error
        .message()
        .ends_with("requires an open table in the current work area")
}

fn same_group(left: &Option<Value>, right: &Option<Value>) -> bool {
    match (left, right) {
        (None, None) | (Some(Value::Null), Some(Value::Null)) => true,
        (Some(Value::Character(left)), Some(Value::Character(right))) => left == right,
        (Some(Value::Number(left)), Some(Value::Number(right))) => left == right,
        (Some(Value::Currency(left)), Some(Value::Currency(right))) => left == right,
        (Some(Value::Logical(left)), Some(Value::Logical(right))) => left == right,
        (Some(Value::Date(left)), Some(Value::Date(right))) => left == right,
        (Some(Value::DateTime(left)), Some(Value::DateTime(right))) => left == right,
        (Some(Value::Binary(left)), Some(Value::Binary(right))) => left == right,
        _ => false,
    }
}

fn label_text(text: &str) -> &str {
    let trimmed = text.trim();
    trimmed
        .strip_prefix('"')
        .and_then(|text| text.strip_suffix('"'))
        .or_else(|| {
            trimmed
                .strip_prefix('\'')
                .and_then(|text| text.strip_suffix('\''))
        })
        .unwrap_or(trimmed)
}

pub(super) fn display_value(value: &Value) -> String {
    match value {
        Value::Character(text) => text.to_string(),
        Value::Number(number) => number.to_string(),
        Value::Date(date) => String::from_utf8_lossy(date).into_owned(),
        Value::DateTime(time) if time.date.is_blank() => String::new(),
        Value::DateTime(time) => format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
            time.date.year,
            time.date.month,
            time.date.day,
            time.seconds / 3600,
            time.seconds / 60 % 60,
            time.seconds % 60
        ),
        Value::Currency(value) => format!("{:.4}", *value as f64 / 10_000.0),
        Value::Binary(value) => value.iter().map(|byte| format!("{byte:02X}")).collect(),
        Value::Array(_) => "(Array)".into(),
        Value::Logical(true) => ".T.".into(),
        Value::Logical(false) => ".F.".into(),
        Value::Null => ".NULL.".into(),
        Value::Exception(_) | Value::Object(_) | Value::FormObject(..) => "(Object)".into(),
    }
}

fn units(value: f64, divisor: f64, limit: usize) -> usize {
    (value / divisor).floor().clamp(0.0, limit as f64) as usize
}

fn band_height<'a>(bands: impl IntoIterator<Item = &'a PreparedBand>) -> usize {
    bands.into_iter().map(|band| band.height).sum()
}

struct PreparedBand {
    height: usize,
    objects: Vec<PreparedObject>,
    group: Option<Expr>,
}

struct PreparedVariable {
    name: String,
    initial: Option<Expr>,
    value: Option<Expr>,
    total_type: u8,
    samples: usize,
}

impl PreparedVariable {
    fn initialize(&mut self, runtime: &mut Runtime<'_, '_, '_>) {
        let initial = self
            .initial
            .take()
            .and_then(|expression| runtime.eval(&expression).ok())
            .filter(|value| !matches!(self.total_type, 1..=3) || report_number(value).is_some());
        // An explicit seed participates in an extremum. Otherwise the first value starts it.
        if matches!(self.total_type, 4 | 5)
            && initial
                .as_ref()
                .is_some_and(|value| !matches!(value, Value::Null))
        {
            self.samples = 1;
        }
        *runtime.variables[&self.name].value.borrow_mut() = initial.unwrap_or(Value::Number(0.0));
    }

    fn update(&mut self, runtime: &mut Runtime<'_, '_, '_>) {
        let Some(expression) = &self.value else {
            return;
        };
        let Ok(value) = runtime.eval(expression) else {
            // Keep the prior value when an expression cannot be evaluated for this row.
            return;
        };
        let current = runtime.variables[&self.name].value.borrow().clone();
        if let Some(next) = self.accumulate(runtime, current, value, expression.line) {
            *runtime.variables[&self.name].value.borrow_mut() = next;
            self.samples += 1;
        }
    }

    fn accumulate(
        &self,
        runtime: &mut Runtime<'_, '_, '_>,
        current: Value,
        value: Value,
        line: usize,
    ) -> Option<Value> {
        if !matches!(self.total_type, 1..=5) {
            return Some(value);
        }
        if matches!(value, Value::Null) {
            return None;
        }
        match self.total_type {
            1 => runtime
                .binary(Op::Add, current, Value::Number(1.0), line)
                .ok(),
            2 => {
                report_number(&value)?;
                runtime.binary(Op::Add, current, value, line).ok()
            }
            3 => {
                let value = report_number(&value)?;
                let count = self.samples as f64;
                let average =
                    report_number(&current)? * (count / (count + 1.0)) + value / (count + 1.0);
                super::finite(average, line).ok()
            }
            4 | 5 if self.samples == 0 => Some(value),
            4 | 5 => {
                let op = if self.total_type == 4 {
                    Op::Less
                } else {
                    Op::Greater
                };
                let comparison = runtime
                    .binary(op, value.clone(), current.clone(), line)
                    .ok()?;
                if matches!(comparison, Value::Logical(true)) {
                    Some(value)
                } else {
                    Some(current)
                }
            }
            _ => unreachable!("validated report total type"),
        }
    }
}

fn report_number(value: &Value) -> Option<f64> {
    match value {
        Value::Number(number) => Some(*number),
        Value::Currency(amount) => Some(*amount as f64 / 10_000.0),
        _ => None,
    }
}

struct PreparedObject {
    row: usize,
    column: usize,
    width: usize,
    expression: PreparedExpression,
    print_when: Option<Expr>,
}

enum PreparedExpression {
    Label(String),
    Value(Expr),
}

struct Layout<'a> {
    pages: Vec<String>,
    lines: Vec<String>,
    bytes: usize,
    headers: Vec<&'a PreparedBand>,
    footers: Vec<&'a PreparedBand>,
    page_height: usize,
    header_height: usize,
    body_limit: usize,
    has_body: bool,
    last_row: usize,
    area: u16,
    image: Option<&'a Arc<WorkArea>>,
    allow_missing: bool,
    line: usize,
}

impl Layout<'_> {
    fn scan_row(&self, position: usize) -> Option<ScanRow> {
        self.image.map(|image| ScanRow {
            area: self.area,
            position,
            image: Arc::clone(image),
        })
    }

    fn start_page(
        &mut self,
        runtime: &mut Runtime<'_, '_, '_>,
        title: &[PreparedBand],
        row: usize,
    ) -> Result<(), Error> {
        let page = self.pages.len() + 1;
        *runtime.variables["_PAGENO"].value.borrow_mut() = Value::Number(page as f64);
        runtime.scan = self.scan_row(row);
        let title_limit = self.body_limit - self.header_height;
        for band in title {
            self.render_band(runtime, band, title_limit)?;
        }
        self.has_body = !self.lines.is_empty();
        let header_end = self.lines.len() + self.header_height;
        for index in 0..self.headers.len() {
            self.render_band(runtime, self.headers[index], header_end)?;
        }
        self.last_row = row;
        Ok(())
    }

    fn keep_together(
        &mut self,
        runtime: &mut Runtime<'_, '_, '_>,
        height: usize,
        row: usize,
    ) -> Result<(), Error> {
        if self.has_body && self.lines.len() + height > self.body_limit {
            self.finish_page(runtime)?;
            self.start_page(runtime, &[], row)?;
        }
        Ok(())
    }

    fn place(
        &mut self,
        runtime: &mut Runtime<'_, '_, '_>,
        band: &PreparedBand,
        row: usize,
    ) -> Result<(), Error> {
        self.keep_together(runtime, band.height, row)?;
        runtime.scan = self.scan_row(row);
        self.render_band(runtime, band, self.body_limit)?;
        self.last_row = row;
        self.has_body = true;
        Ok(())
    }

    fn finish_page(&mut self, runtime: &mut Runtime<'_, '_, '_>) -> Result<(), Error> {
        runtime.scan = self.scan_row(self.last_row);
        let footer_end = self.lines.len() + self.page_height - self.body_limit;
        for index in 0..self.footers.len() {
            self.render_band(runtime, self.footers[index], footer_end)?;
        }
        while self.lines.last().is_some_and(String::is_empty) {
            self.lines.pop();
        }
        let mut page = self.lines.join("\r\n");
        page.push_str("\r\n");
        self.lines.clear();
        self.bytes += page.len();
        if self.pages.len() == MAX_PAGES || self.bytes > MAX_OUTPUT {
            return Err(Error::new(self.line, "report output limit exceeded"));
        }
        self.pages.push(page);
        Ok(())
    }

    fn render_band(
        &mut self,
        runtime: &mut Runtime<'_, '_, '_>,
        band: &PreparedBand,
        limit: usize,
    ) -> Result<(), Error> {
        runtime.step(self.line)?;
        let height = band.height.min(limit.saturating_sub(self.lines.len()));
        let mut lines = vec![Vec::<char>::new(); height];
        for object in &band.objects {
            let Some(row) = lines.get_mut(object.row) else {
                continue;
            };
            if let Some(condition) = &object.print_when {
                let Some(value) = runtime.report_value(condition, self.allow_missing)? else {
                    continue;
                };
                if !super::truth(&value, condition.line)? {
                    continue;
                }
            }
            let value = match &object.expression {
                PreparedExpression::Label(text) => Cow::Borrowed(text.as_str()),
                PreparedExpression::Value(expression) => {
                    let Some(value) = runtime.report_value(expression, self.allow_missing)? else {
                        continue;
                    };
                    Cow::Owned(display_value(&value))
                }
            };
            let width = if object.width == 0 {
                PAGE_WIDTH
            } else {
                object.width
            };
            for (offset, character) in value
                .chars()
                .take(width.min(PAGE_WIDTH.saturating_sub(object.column)))
                .enumerate()
            {
                let column = object.column + offset;
                if row.len() <= column {
                    row.resize(column + 1, ' ');
                }
                row[column] = if character.is_control() {
                    ' '
                } else {
                    character
                };
            }
        }
        self.lines
            .extend(lines.into_iter().map(|row| row.into_iter().collect()));
        Ok(())
    }

    fn preview(self) -> Result<ReportPreview, Error> {
        let mut html = String::from("<div class=\"report-preview\">");
        for page in &self.pages {
            html.push_str("<section class=\"report-page\"><pre>");
            for ch in page.chars() {
                match ch {
                    '&' => html.push_str("&amp;"),
                    '<' => html.push_str("&lt;"),
                    '>' => html.push_str("&gt;"),
                    '"' => html.push_str("&quot;"),
                    _ => html.push(ch),
                }
            }
            html.push_str("</pre></section>");
            if html.len() > MAX_OUTPUT {
                return Err(Error::new(self.line, "report HTML output limit exceeded"));
            }
        }
        html.push_str("</div>");
        Ok(ReportPreview {
            pages: self.pages,
            html,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dbf::{self, Editor};
    use crate::reports::{Band, ReportObject, ReportVariable};

    fn field(expression: &str, horizontal: f64) -> ReportObject {
        ReportObject {
            expression: expression.into(),
            label: false,
            line: false,
            row: 0,
            vertical: 0.0,
            horizontal,
            height: 200.0,
            width: 0.0,
        }
    }

    fn band(kind: BandKind, height: f64, objects: Vec<ReportObject>) -> Band {
        Band {
            kind,
            height,
            objects,
            group_expression: String::new(),
        }
    }

    fn variable(name: &str, initial: &str, value: &str, total_type: u8) -> ReportVariable {
        ReportVariable {
            name: name.into(),
            initial_expr: initial.into(),
            value_expr: value.into(),
            total_type,
        }
    }

    fn records(rows: &[(&str, &str, &str)]) -> DataSession {
        let (table, _) = dbf::create(&[
            ("COMPANY", b'C', 12, 0),
            ("REGION", b'C', 4, 0),
            ("SECTION", b'C', 4, 0),
        ])
        .unwrap();
        let mut editor = Editor::new(table).unwrap();
        for (company, region, section) in rows {
            let row = editor.append_blank().unwrap();
            for (name, value) in [
                ("COMPANY", company),
                ("REGION", region),
                ("SECTION", section),
            ] {
                let encoded = crate::text::encode_windows_1252(value).unwrap();
                editor.set(row, name, &encoded, false).unwrap();
            }
        }
        let bytes = editor.finish();
        let data = DataSession::default();
        data.bind("customers", Table::parse(&bytes).unwrap())
            .unwrap();
        data
    }

    #[test]
    fn inch_scaled_pages_render_pure_functions_and_update_page_number() {
        use BandKind::*;
        let data = records(&[
            ("alpha", "A", "1"),
            ("beta", "A", "1"),
            ("gamma", "A", "1"),
            ("delta", "A", "1"),
            ("omega", "A", "1"),
        ]);
        let report = Report {
            inch_units: true,
            cursors: Vec::new(),
            variables: Vec::new(),
            print_when: BTreeMap::new(),
            bands: vec![
                band(
                    PageHeader,
                    15_000.0,
                    vec![
                        field("'Page ' + TRANSFORM(_PAGENO)", 0.0),
                        field("DTOC(DATE(2024, 2, 29))", 9_000.0),
                        field("IIF(EMPTY(DTOC(DATE())), 'bad', 'today')", 20_000.0),
                    ],
                ),
                band(
                    Detail,
                    20_000.0,
                    vec![
                        field("UPPER(ALLTRIM(customers.company))", 3_000.0),
                        field("PADL(ALLTRIM(STR(RECNO())), 3, '0')", 12_000.0),
                    ],
                ),
                band(
                    PageFooter,
                    10_000.0,
                    vec![field("IIF(m._PAGENO = 1, 'Continued', 'End')", 0.0)],
                ),
            ],
        };
        let rendered = render_report(&report, data).unwrap();
        assert_eq!(rendered.pages.len(), 2);
        let first: Vec<_> = rendered.pages[0].lines().collect();
        assert_eq!(first[0], "Page 1   02/29/24   today");
        assert_eq!(first[9], "   ALPHA    001");
        assert_eq!(first[45], "   DELTA    004");
        assert_eq!(first[57], "Continued");
        let second: Vec<_> = rendered.pages[1].lines().collect();
        assert!(second[0].starts_with("Page 2"));
        assert_eq!(second[9], "   OMEGA    005");
        assert_eq!(second[21], "End");
    }

    #[test]
    fn nested_group_bands_follow_key_changes_and_all_detail_bands_render() {
        use BandKind::*;
        let data = records(&[
            ("alpha", "A", "1"),
            ("beta", "A", "1"),
            ("gamma", "A", "2"),
            ("delta", "B", "2"),
        ]);
        let mut region = band(
            GroupHeader,
            200.0,
            vec![field("'Region ' + ALLTRIM(region)", 0.0)],
        );
        region.group_expression = "region".into();
        let mut section = band(
            GroupHeader,
            200.0,
            vec![field("'Section ' + ALLTRIM(section)", 0.0)],
        );
        section.group_expression = "section".into();
        let report = Report {
            inch_units: false,
            cursors: Vec::new(),
            variables: Vec::new(),
            print_when: BTreeMap::new(),
            bands: vec![
                band(ColumnHeader, 200.0, vec![field("'Names'", 0.0)]),
                region,
                section,
                band(Detail, 200.0, vec![field("ALLTRIM(company)", 0.0)]),
                band(Detail, 200.0, vec![field("SUBSTR(company, 1, 2)", 0.0)]),
                band(
                    GroupFooter,
                    200.0,
                    vec![field("'End section ' + ALLTRIM(company)", 0.0)],
                ),
                band(
                    GroupFooter,
                    200.0,
                    vec![field("'End region ' + ALLTRIM(company)", 0.0)],
                ),
                band(ColumnFooter, 200.0, vec![field("'End names'", 0.0)]),
            ],
        };
        let rendered = render_report(&report, data).unwrap();
        assert_eq!(rendered.pages.len(), 1);
        assert_eq!(
            rendered.pages[0].lines().collect::<Vec<_>>(),
            [
                "Names",
                "Region A",
                "Section 1",
                "alpha",
                "al",
                "beta",
                "be",
                "End section beta",
                "Section 2",
                "gamma",
                "ga",
                "End section gamma",
                "End region gamma",
                "Region B",
                "Section 2",
                "delta",
                "de",
                "End section delta",
                "End region delta",
                "End names",
            ]
        );
    }

    #[test]
    fn oversized_inch_bands_fit_on_a_bounded_page() {
        use BandKind::*;
        let report = Report {
            inch_units: true,
            cursors: Vec::new(),
            variables: Vec::new(),
            print_when: BTreeMap::new(),
            bands: vec![
                band(PageHeader, 100_000.0, vec![field("'Header'", 0.0)]),
                band(Detail, 100_000.0, vec![field("'Detail'", 0.0)]),
                band(PageFooter, 100_000.0, vec![field("'Footer'", 0.0)]),
            ],
        };
        let rendered = render_report(&report, DataSession::default()).unwrap();
        assert_eq!(rendered.pages.len(), 1);
        let lines = rendered.pages[0].lines();
        assert!(lines.clone().count() <= INCH_PAGE_HEIGHT);
        assert_eq!(
            lines.filter(|line| !line.is_empty()).collect::<Vec<_>>(),
            ["Header", "Detail", "Footer"]
        );
    }

    #[test]
    fn report_variables_run_in_order_before_detail_and_feed_print_when() {
        use BandKind::*;
        let data = records(&[("éx:yz", "", ""), ("", "", ""), ("b:c:d", "", "")]);
        let mut separator = field("SUBSTRC(company, m.nWrapCharPos, 1)", 1_500.0);
        separator.row = 1;
        let report = Report {
            inch_units: false,
            cursors: Vec::new(),
            variables: vec![
                variable("nMemoLen", "7", "LENC(ALLTRIM(company))", 0),
                variable(
                    "nWrapCharPos",
                    "m.nMemoLen + 1",
                    "MIN(m.nMemoLen, AT_C(':', company, 1))",
                    0,
                ),
                variable("invalidInitial", "1 / 0", "", 0),
                variable("unavailable", "'?'", "UnknownHelper(company)", 0),
                variable(
                    "fallback",
                    "''",
                    "SUBSTRC(ALLTRIM(company), m.nWrapCharPos, 1)",
                    0,
                ),
            ],
            print_when: BTreeMap::from([(1, "m.nMemoLen > 0".into())]),
            bands: vec![
                band(
                    PageHeader,
                    200.0,
                    vec![field(
                        "STR(nMemoLen, 1) + STR(nWrapCharPos, 1) + STR(m.invalidInitial, 1)",
                        0.0,
                    )],
                ),
                band(
                    Detail,
                    200.0,
                    vec![
                        field(
                            "LEFTC(company, nWrapCharPos - 1) + '|' + \
                         RIGHTC(ALLTRIM(company), nMemoLen - nWrapCharPos) + m.unavailable + m.fallback",
                            0.0,
                        ),
                        separator,
                    ],
                ),
                band(
                    Detail,
                    200.0,
                    vec![field(
                        "CHRTRANC(STUFFC('xo', 1, 1, 'b'), 'o', 'a') + STR(RATC(':', company), 1)",
                        0.0,
                    )],
                ),
            ],
        };
        assert_eq!(
            render_report(&report, data).unwrap().pages,
            ["780\r\néx|yz?:        :\r\nba3\r\n|?:\r\nba0\r\nb|c:d?:        :\r\nba4\r\n"],
        );
    }

    #[test]
    fn totals_accumulate_once_per_record_and_bindings_are_restored() {
        use BandKind::*;
        let data = records(&[("8", "", ""), ("2", "", ""), ("5", "", ""), ("", "", "")]);
        let report = Report {
            inch_units: false,
            cursors: Vec::new(),
            variables: vec![
                variable("n", "", "IIF(EMPTY(company), .NULL., VAL(company))", 0),
                variable("nCount", "2", "m.n", 1),
                variable("nSum", "10", "m.n", 2),
                variable("nAverage", "100", "m.n", 3),
                variable("nLow", "", "m.n", 4),
                variable("nHigh", "7", "m.n", 5),
            ],
            print_when: BTreeMap::new(),
            bands: vec![
                band(Detail, 200.0, vec![field("TRANSFORM(m.nCount)", 0.0)]),
                band(Detail, 200.0, vec![field("TRANSFORM(m.nSum)", 0.0)]),
                band(
                    Summary,
                    200.0,
                    vec![field(
                        "TRANSFORM(m.nAverage) + '/' + TRANSFORM(m.nLow) + '/' + TRANSFORM(m.nHigh)",
                        0.0,
                    )],
                ),
            ],
        };
        let mut session = CommandSession::with_data_session(data);
        session
            .execute("nCount = 40", &mut std::io::sink())
            .unwrap();
        assert_eq!(
            session.preview_report(&report, |_| None).unwrap().pages,
            ["3\r\n18\r\n4\r\n20\r\n5\r\n25\r\n5\r\n25\r\n5/2/8\r\n"],
        );
        let mut failing = report.clone();
        failing.bands[0].objects[0].expression = "1 / 0".into();
        assert_eq!(
            session
                .preview_report(&failing, |_| None)
                .unwrap_err()
                .code(),
            Some(super::super::DIVIDE_BY_ZERO),
        );
        let mut output = Vec::new();
        session
            .execute("? m.nCount, TYPE('nSum')", &mut output)
            .unwrap();
        assert_eq!(output, b"\r\n40 U");
    }

    #[test]
    fn standalone_preview_blanks_missing_data_but_reports_syntax_and_runtime_errors() {
        let render = |expression| {
            render_report(
                &Report {
                    bands: vec![band(BandKind::Detail, 200.0, vec![field(expression, 0.0)])],
                    inch_units: false,
                    cursors: Vec::new(),
                    variables: Vec::new(),
                    print_when: BTreeMap::new(),
                },
                DataSession::default(),
            )
        };
        for expression in ["ALLTRIM(customers.company)", "m.report_title", "RECNO()"] {
            assert_eq!(render(expression).unwrap().pages, ["\r\n"]);
        }
        assert_eq!(
            render("TYPE('missing') + VARTYPE(m.missing)")
                .unwrap()
                .pages,
            ["UU\r\n"]
        );
        assert!(render("ALLTRIM(").is_err());
        assert_eq!(
            render("1/0").unwrap_err().code(),
            Some(super::super::DIVIDE_BY_ZERO)
        );
        for expression in [
            "FILETOSTR('private.txt')",
            "STRTOFILE('text', 'output.txt')",
            "FCREATE('output.txt')",
            "FWRITE(1, 'text')",
            "TABLEUPDATE()",
            "IIF(.T., 'safe branch', EVALUATE('TABLEUPDATE()'))",
            "TEXTMERGE('<<TABLEUPDATE()>>')",
            "LEFTC('x', TABLEUPDATE())",
            "ADIR(m.files)",
            "object.Mutate()",
        ] {
            assert_eq!(
                render(expression).unwrap_err().message(),
                "report expressions must be read-only"
            );
        }
    }
}
