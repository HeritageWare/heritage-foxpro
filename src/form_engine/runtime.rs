//! Read-only form sessions backed by the shared data session and PRG executor.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::io::Write;
use std::rc::Rc;
use std::sync::Arc;

use heritage_foxpro::data_session::{DataSession, FormBinding, RecordMove};
use heritage_foxpro::dbf::{Field, Record, Table, Value};
use heritage_foxpro::forms::{self, Object};
use heritage_foxpro::prg::{FormErrorEvent, FormHost, FormMethod, FormObject, FormValue};
use heritage_foxpro::text::decode_windows_1252;

use super::controls_catalog::{BaseControlClass, PropertyDefault, apply_anchor};
use super::events::{Method, method};
use crate::application::{
    forms::{LoadedBinding, LoadedForm},
    program::FormExecution,
};
use crate::output::write_escaped;

const MAX_LIST_ITEMS: usize = 512;
const MAX_CONTROLS: usize = 256;
const MAX_GRID_ROWS: usize = 64;
const MAX_GRID_COLUMNS: usize = 32;
const MAX_GRID_CELLS: usize = 4_096;
const MAX_ROW_SCAN: usize = 8_192;
const MAX_CELL_BYTES: usize = 512;
const MAX_CONTROL_TEXT_BYTES: usize = 64 * 1024;
const MAX_METHOD_LOOKUP_BYTES: usize = 16 * 1024 * 1024;
const MAX_TRACE_BYTES: usize = 8 * 1024 * 1024;

#[derive(Debug)]
pub enum Action {
    Select(String, usize),
    Move(Move),
    Click(String),
    Input(String, FormValue),
    Close,
}

#[derive(Debug, Clone, Copy)]
pub enum Move {
    First,
    Previous,
    Next,
    Last,
}

impl Move {
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "first" => Some(Self::First),
            "previous" => Some(Self::Previous),
            "next" => Some(Self::Next),
            "last" => Some(Self::Last),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::First => "first",
            Self::Previous => "previous",
            Self::Next => "next",
            Self::Last => "last",
        }
    }
}

pub type Lists = BTreeMap<String, List>;

pub struct RunResult {
    pub form: Object,
    pub controls: Vec<Object>,
    pub lists: Lists,
    pub closed: bool,
}

#[derive(Clone, Default)]
pub struct List {
    pub items: Vec<String>,
    pub selected: Option<usize>,
    pub(super) pending: Option<usize>,
}

pub type Grids = BTreeMap<String, Grid>;

#[derive(Default)]
pub struct Grid {
    pub headers: Vec<String>,
    pub rows: Vec<Vec<String>>,
}

enum Binding {
    Field { alias: String, field: String },
    Memory { name: String, write: Rc<FormMethod> },
}

const MEMORY_PROPERTY: &str = "_hwcontrolsource";

pub fn run(
    prepared: LoadedForm,
    actions: &[Action],
    trace: Option<&mut dyn Write>,
) -> Result<RunResult, String> {
    let mut session = Session::open(prepared, Rc::new(RefCell::new(FormExecution::default())))?;
    let mut rows = Vec::new();
    if trace.is_some() {
        rows.extend_from_slice(b"action\trecno\tcontrol\tclass\tvalue\titems\n");
        session.snapshot("open", &mut rows)?;
    }
    for action in actions {
        let name = session.apply(action)?;
        if trace.is_some() {
            session.snapshot(&name, &mut rows)?;
        }
    }
    if let Some(writer) = trace {
        writer.write_all(&rows).map_err(|error| error.to_string())?;
    }
    Ok(RunResult {
        form: session.form,
        controls: session.controls,
        lists: session.lists,
        closed: session.closed,
    })
}

type Geometry = (i32, i32, i32, i32);

fn geometry(object: &Object) -> Geometry {
    let defaults =
        BaseControlClass::from_name(&object.base_class).map(|class| class.metadata().defaults);
    (
        integer_property(object, "left").unwrap_or(0),
        integer_property(object, "top").unwrap_or(0),
        integer_property(object, "width")
            .or(defaults.and_then(|defaults| defaults.width))
            .unwrap_or(0),
        integer_property(object, "height")
            .or(defaults.and_then(|defaults| defaults.height))
            .unwrap_or(0),
    )
}

pub struct Session {
    identity: Arc<()>,
    form: Object,
    formset: Option<Object>,
    controls: Vec<Object>,
    names: HashMap<String, usize>,
    data: DataSession,
    bindings: BTreeMap<usize, Binding>,
    memos: HashMap<String, Vec<u8>>,
    memory_reads: Option<Rc<FormMethod>>,
    memory_transfer: bool,
    pending_memory: BTreeMap<usize, FormValue>,
    lists: Lists,
    alias: Option<String>,
    clicks: HashMap<usize, Rc<FormMethod>>,
    closed: bool,
    closing: bool,
    release_requested: bool,
    execution: Rc<RefCell<FormExecution>>,
    output: String,
    method_lookup_left: usize,
}

impl List {
    pub(crate) fn from_items(items: Vec<String>, selected: Option<usize>) -> Self {
        Self {
            items,
            selected,
            pending: None,
        }
    }
}

impl Session {
    pub fn open(
        prepared: LoadedForm,
        execution: Rc<RefCell<FormExecution>>,
    ) -> Result<Self, String> {
        let LoadedForm {
            form,
            formset,
            controls,
            bindings,
            initial_alias,
            initializers,
        } = prepared;
        let (mut session, opened) = Self::new(form, controls, bindings, initial_alias, execution)?;
        session.formset = formset;
        session.prepare_clicks();
        session.execution.borrow_mut().begin_action();
        let result = session.open_lifecycle(&initializers);
        if !matches!(result, Ok(true)) {
            for binding in opened.into_iter().rev() {
                session.data.cancel_form_binding(binding);
            }
            session.closed = true;
            session.alias = None;
        }
        result?;
        session.output = session.execution.borrow().output().into_owned();
        Ok(session)
    }

    fn open_lifecycle(&mut self, required: &[String]) -> Result<bool, String> {
        self.refresh()?;
        if !self.lifecycle(None, "Load")? || self.release_requested {
            return Ok(false);
        }
        for name in required {
            let index = if name.eq_ignore_ascii_case(&self.form.name) {
                None
            } else {
                Some(self.index(name)?)
            };
            if self.compile_event(FormObject(index), "Init")?.is_none() {
                return Err(format!("{name}.Init has no stored handler"));
            }
        }
        for index in self.control_order(true) {
            self.lifecycle(Some(index), "Init")?;
            if self.release_requested {
                return Ok(false);
            }
        }
        if !self.lifecycle(None, "Init")? || self.release_requested {
            return Ok(false);
        }
        for event in ["Show", "Activate", "GotFocus"] {
            self.lifecycle(None, event)?;
            if self.release_requested {
                self.close_lifecycle(false)?;
                break;
            }
        }
        if !self.closed {
            self.refresh()?;
        }
        Ok(true)
    }

    fn lifecycle(&mut self, index: Option<usize>, event: &str) -> Result<bool, String> {
        let object = self.object(FormObject(index));
        let program = self
            .compile_event(FormObject(index), event)
            .map_err(|error| format!("{}.{event}: {error}", object.name))?;
        program.map_or(Ok(true), |program| {
            self.execute_method(index, event, &program)
        })
    }

    fn control_order(&self, bottom_up: bool) -> Vec<usize> {
        let mut children = vec![Vec::new(); self.controls.len() + 1];
        for index in 0..self.controls.len() {
            let parent = self.container_parent(index).map_or(0, |parent| parent + 1);
            children[parent].push(index);
        }
        let mut order = Vec::with_capacity(self.controls.len());
        let mut pending: Vec<_> = children[0]
            .iter()
            .rev()
            .map(|&index| (index, false))
            .collect();
        while let Some((index, visited)) = pending.pop() {
            if visited || !bottom_up {
                order.push(index);
            }
            if !visited {
                if bottom_up {
                    pending.push((index, true));
                }
                pending.extend(
                    children[index + 1]
                        .iter()
                        .rev()
                        .map(|&index| (index, false)),
                );
            }
        }
        order
    }

    fn close_lifecycle(&mut self, interactive: bool) -> Result<(), String> {
        if interactive && !self.lifecycle(None, "QueryUnload")? && !self.release_requested {
            return Ok(());
        }
        self.release_requested = false;
        self.closing = true;
        let result = (|| {
            self.lifecycle(None, "Destroy")?;
            for index in self.control_order(false) {
                self.lifecycle(Some(index), "Destroy")?;
            }
            self.lifecycle(None, "Unload")?;
            Ok(())
        })();
        self.closing = false;
        self.closed = result.is_ok();
        result
    }

    pub fn window_type(&self) -> u8 {
        crate::application::forms::window_type(&self.form)
    }

    pub fn form(&self) -> &Object {
        &self.form
    }

    pub fn controls(&self) -> &[Object] {
        &self.controls
    }

    pub fn lists(&self) -> &Lists {
        &self.lists
    }

    pub fn record(&self) -> Option<(usize, usize)> {
        let (position, count) = self.data.cursor(self.alias.as_deref()?)?;
        Some((position.map_or(0, |position| position + 1), count))
    }

    pub fn closed(&self) -> bool {
        self.closed
    }

    pub fn click_targets(&self) -> Vec<&str> {
        self.controls
            .iter()
            .enumerate()
            .filter(|(index, object)| {
                self.clicks.contains_key(index)
                    || object.base_class.eq_ignore_ascii_case("commandbutton")
                        && self.container_parent(*index).is_some_and(|parent| {
                            self.controls[parent]
                                .base_class
                                .eq_ignore_ascii_case("commandgroup")
                        })
            })
            .map(|(_, object)| object.name.as_str())
            .collect()
    }

    pub fn has_record_buttons(&self) -> bool {
        self.clicks.iter().any(|(&index, program)| {
            self.container_parent(index).is_some() && program.moves_record()
        })
    }

    pub fn output(&self) -> &str {
        &self.output
    }

    pub fn apply(&mut self, action: &Action) -> Result<String, String> {
        if self.closed {
            return Err("the form has been closed".into());
        }
        self.execution.borrow_mut().begin_action();
        self.method_lookup_left = MAX_METHOD_LOOKUP_BYTES;
        if !matches!(action, Action::Close) {
            self.refresh()?;
        }
        let form_properties = self.form.properties.clone();
        let control_properties: Vec<_> = self
            .controls
            .iter()
            .map(|object| object.properties.clone())
            .collect();
        let lists = self.lists.clone();
        let closed = self.closed;
        let result = self.apply_action(action).and_then(|name| {
            if self.release_requested {
                self.close_lifecycle(false)?;
            }
            if !self.closed {
                self.refresh()?;
            }
            Ok(name)
        });
        if result.is_err() {
            self.pending_memory.clear();
            self.form.properties = form_properties;
            for (object, properties) in self.controls.iter_mut().zip(control_properties) {
                object.properties = properties;
            }
            self.lists = lists;
            self.closed = closed;
            self.release_requested = false;
        }
        self.output = self.execution.borrow().output().into_owned();
        result
    }

    fn apply_action(&mut self, action: &Action) -> Result<String, String> {
        match action {
            Action::Close => {
                self.close_lifecycle(true)?;
                Ok("close".to_owned())
            }
            Action::Move(direction) => {
                self.navigate(*direction)?;
                Ok(direction.name().to_owned())
            }
            Action::Select(control, choice) => {
                let index = self.index(control)?;
                self.change(index, *choice)?;
                Ok(format!("select:{control}:{choice}"))
            }
            Action::Click(control) => {
                let index = self.index(control)?;
                if self.controls[index].base_class.eq_ignore_ascii_case("page") {
                    self.activate_page(index)?;
                } else {
                    self.click(index)?;
                }
                Ok(format!("click:{control}"))
            }
            Action::Input(control, value) => {
                let index = self.index(control)?;
                let object = &self.controls[index];
                if self.disabled(index)
                    || self.field_bound(index)
                    || text_property(object, "readonly").eq_ignore_ascii_case(".T.")
                {
                    return Err(format!("control {control} is disabled or read-only"));
                }
                let class = object.base_class.to_ascii_lowercase();
                match (class.as_str(), value) {
                    ("spinner", FormValue::Number(number))
                        if number.is_finite()
                            && *number
                                >= numeric_property(
                                    object,
                                    "keyboardlowvalue",
                                    -2_147_483_647.0,
                                )
                            && *number
                                <= numeric_property(
                                    object,
                                    "keyboardhighvalue",
                                    2_147_483_647.0,
                                ) => {}
                    ("checkbox" | "optionbutton", FormValue::Logical(_)) => {}
                    _ => return Err(format!("invalid input value for {control}")),
                }
                if class != "optionbutton" || !self.choose_group_button(index)? {
                    self.set_property(FormObject(Some(index)), "Value", value.clone())?;
                }
                self.dispatch(
                    index,
                    if class == "optionbutton" {
                        "Click"
                    } else {
                        "InteractiveChange"
                    },
                )?;
                if class == "optionbutton"
                    && let Some(group) = self.container_parent(index)
                    && self.controls[group]
                        .base_class
                        .eq_ignore_ascii_case("optiongroup")
                {
                    self.dispatch(group, "InteractiveChange")?;
                }
                Ok(format!("input:{control}"))
            }
        }
    }

    fn new(
        form: Object,
        controls: Vec<Object>,
        cursors: Vec<LoadedBinding>,
        initial_alias: Option<String>,
        execution: Rc<RefCell<FormExecution>>,
    ) -> Result<(Self, Vec<FormBinding>), String> {
        if controls.len() > MAX_CONTROLS {
            return Err("form session control limit exceeded".into());
        }
        let alias = initial_alias
            .and_then(|initial| {
                cursors
                    .iter()
                    .find(|cursor| cursor.alias.eq_ignore_ascii_case(&initial))
            })
            .or_else(|| cursors.first())
            .map(|cursor| cursor.alias.clone());
        let tables: Vec<_> = cursors
            .iter()
            .map(|cursor| {
                Ok((
                    &cursor.alias,
                    cursor.table().map_err(|error| error.to_string())?,
                ))
            })
            .collect::<Result<_, String>>()?;

        let mut names = HashMap::new();
        let mut bindings = BTreeMap::new();
        let mut memory_reads = String::new();
        for (index, control) in controls.iter().enumerate() {
            if names
                .insert(control.name.to_ascii_lowercase(), index)
                .is_some()
            {
                return Err(format!("duplicate control {}", control.name));
            }
            if matches!(
                control.base_class.to_ascii_lowercase().as_str(),
                "column" | "grid"
            ) {
                continue;
            }
            let source = text_property(control, "controlsource");
            if let Some(binding) =
                binding_source(source, alias.as_deref(), &tables, index, &mut memory_reads)?
            {
                bindings.insert(index, binding);
            }
        }
        let memory_reads = if memory_reads.is_empty() {
            None
        } else {
            Some(Rc::new(
                FormMethod::compile(memory_reads).map_err(|error| error.to_string())?,
            ))
        };
        let data = if loaded_private_session(&form) {
            DataSession::default()
        } else {
            execution.borrow().data_session()
        };
        let mut opened = Vec::new();
        let result = (|| {
            for (cursor, (_, table)) in cursors.iter().zip(tables) {
                opened.push(data.bind_for_form(&cursor.alias, table, cursor.path.clone())?);
            }
            if let Some(alias) = &alias {
                data.select(alias)?;
            }
            Ok::<_, String>(())
        })();
        if let Err(error) = result {
            for binding in opened.into_iter().rev() {
                data.cancel_form_binding(binding);
            }
            return Err(error);
        }
        let memos = cursors
            .into_iter()
            .map(|cursor| (cursor.alias.to_ascii_lowercase(), cursor.memo))
            .collect();
        let mut session = Self {
            identity: Arc::new(()),
            form,
            formset: None,
            controls,
            names,
            data,
            bindings,
            memos,
            memory_reads,
            memory_transfer: false,
            pending_memory: BTreeMap::new(),
            lists: Lists::new(),
            alias,
            clicks: HashMap::new(),
            closed: false,
            closing: false,
            release_requested: false,
            execution,
            output: String::new(),
            method_lookup_left: MAX_METHOD_LOOKUP_BYTES,
        };
        for control in session.controls.iter().filter(|control| is_list(control)) {
            let pending = integer_property(control, "listindex")
                .and_then(|number| usize::try_from(number).ok())
                .filter(|choice| (1..=MAX_LIST_ITEMS).contains(choice));
            session.lists.insert(
                control.name.clone(),
                List {
                    pending,
                    ..List::default()
                },
            );
        }
        Ok((session, opened))
    }

    fn prepare_clicks(&mut self) {
        self.clicks = self
            .controls
            .iter()
            .enumerate()
            .filter_map(|(index, object)| {
                matches!(
                    object.base_class.to_ascii_lowercase().as_str(),
                    "commandbutton" | "header"
                )
                .then(|| {
                    self.compile_event(FormObject(Some(index)), "Click")
                        .ok()
                        .flatten()
                })
                .flatten()
                .map(|program| (index, Rc::new(program)))
            })
            .collect();
    }

    fn index(&self, name: &str) -> Result<usize, String> {
        self.names
            .get(&name.to_ascii_lowercase())
            .copied()
            .ok_or_else(|| format!("unknown form control {name}"))
    }

    pub fn refresh(&mut self) -> Result<(), String> {
        let snapshots: HashMap<_, _> = self
            .bindings
            .values()
            .filter_map(|binding| {
                let Binding::Field { alias, .. } = binding else {
                    return None;
                };
                Some(alias)
            })
            .collect::<std::collections::HashSet<_>>()
            .into_iter()
            .filter_map(|alias| {
                self.data
                    .record_snapshot(alias)
                    .map(|snapshot| (alias, snapshot))
            })
            .collect();
        for (&index, binding) in &self.bindings {
            let Binding::Field { alias, field } = binding else {
                continue;
            };
            let value = snapshots
                .get(alias)
                .and_then(|(table, position)| {
                    let field = field_named(table, field)?;
                    field_value(
                        &table.record(*position)?,
                        field,
                        self.memo(alias),
                        MAX_CONTROL_TEXT_BYTES,
                    )
                })
                .unwrap_or(FormValue::Null);
            let control = &mut self.controls[index];
            control
                .properties
                .insert("value".into(), property_literal(value));
            if control.base_class.eq_ignore_ascii_case("checkbox") {
                control.properties.insert("enabled".into(), ".F.".into());
            } else {
                control.properties.insert("readonly".into(), ".T.".into());
            }
        }
        let execution = Rc::clone(&self.execution);
        if let Ok(mut execution) = execution.try_borrow_mut() {
            self.read_memory(&mut execution)?;
        }
        self.refresh_lists();
        Ok(())
    }

    fn memo(&self, alias: &str) -> &[u8] {
        self.memos
            .get(&alias.to_ascii_lowercase())
            .map_or(&[], Vec::as_slice)
    }

    fn field_bound(&self, index: usize) -> bool {
        matches!(self.bindings.get(&index), Some(Binding::Field { .. }))
    }

    fn read_memory(&mut self, execution: &mut FormExecution) -> Result<(), String> {
        let Some(program) = self.memory_reads.clone() else {
            return Ok(());
        };
        self.memory_transfer = true;
        let result = execution.run_method(
            &program,
            "ControlSource",
            None,
            true,
            FormObject::ROOT,
            self,
        );
        self.memory_transfer = false;
        result.map(drop).map_err(|error| runtime_diagnostic(&error))
    }

    fn flush_memory(&mut self, execution: &mut FormExecution) -> Result<(), String> {
        let pending = std::mem::take(&mut self.pending_memory);
        for (index, value) in pending {
            let Some(Binding::Memory { name, write }) = self.bindings.get(&index) else {
                continue;
            };
            let write = Rc::clone(write);
            for (&peer, binding) in &self.bindings {
                if matches!(binding, Binding::Memory { name: other, .. } if name == other) {
                    self.controls[peer]
                        .properties
                        .insert("value".into(), property_literal(value.clone()));
                }
            }
            self.pending_memory.insert(index, value);
            self.memory_transfer = true;
            let result =
                execution.run_method(&write, "ControlSource", None, true, FormObject::ROOT, self);
            self.memory_transfer = false;
            self.pending_memory.remove(&index);
            result.map_err(|error| runtime_diagnostic(&error))?;
        }
        Ok(())
    }

    fn refresh_lists(&mut self) {
        for index in 0..self.controls.len() {
            let control = &self.controls[index];
            if !is_list(control) {
                continue;
            }
            let items = self.row_items(control);
            let bound = self.bindings.contains_key(&index);
            let control = &mut self.controls[index];
            let list = self.lists.entry(control.name.clone()).or_default();
            if let Some(items) = items
                && items != list.items
            {
                list.items = items;
                list.selected = None;
            }
            let value = text_property(control, "value");
            if bound {
                list.selected = list
                    .items
                    .iter()
                    .position(|item| item.trim_end() == value.trim_end());
            } else if let Some(choice) = list.pending {
                if let Some(item) = list.items.get(choice - 1) {
                    list.selected = Some(choice - 1);
                    list.pending = None;
                    control.properties.insert("value".into(), quote(item));
                }
            } else if list
                .selected
                .is_none_or(|selected| selected >= list.items.len())
            {
                list.selected = list.items.iter().position(|item| item == value);
            }
        }
    }

    fn row_items(&self, control: &Object) -> Option<Vec<String>> {
        let kind = integer_property(control, "rowsourcetype")?;
        let source = text_property(control, "rowsource");
        if kind == 1 {
            return value_list(control);
        }
        if !matches!(kind, 2 | 6) || source.is_empty() {
            return None;
        }
        let first = source.split(',').next()?.trim();
        let (alias, field) = if kind == 2 {
            (table_alias(first), None)
        } else if let Some((alias, field)) = first.split_once('.') {
            (alias, Some(field))
        } else {
            (self.alias.as_deref().unwrap_or(""), Some(first))
        };
        let table = self.data.table(alias)?;
        let field =
            field.map_or_else(|| table.fields.first(), |field| field_named(&table, field))?;
        let deleted = self.data.deleted();
        Some(
            table
                .records()
                .take(MAX_ROW_SCAN)
                .filter(|record| !deleted || !record.deleted)
                .take(MAX_LIST_ITEMS)
                .map(|record| {
                    display_cell(field_value(
                        &record,
                        field,
                        self.memo(alias),
                        MAX_CELL_BYTES,
                    ))
                })
                .collect(),
        )
    }

    pub fn grids(&self) -> Grids {
        let mut cells_left = MAX_GRID_CELLS;
        self.controls
            .iter()
            .filter(|control| {
                control.base_class.eq_ignore_ascii_case("grid") && !is_off(control, "visible")
            })
            .map(|object| {
                let grid = self.grid(object, cells_left);
                cells_left -= grid.rows.len() * grid.headers.len();
                (object.name.clone(), grid)
            })
            .collect()
    }

    fn grid(&self, grid: &Object, cells_left: usize) -> Grid {
        let source = text_property(grid, "recordsource");
        let alias = if source.is_empty() {
            self.alias.as_deref().unwrap_or("")
        } else {
            table_alias(source)
        };
        let table = self.data.table(alias);
        let mut columns = Vec::new();
        let mut headers = Vec::new();
        for column in self
            .controls
            .iter()
            .filter(|column| {
                column.parent.eq_ignore_ascii_case(&grid.name)
                    && column.base_class.eq_ignore_ascii_case("column")
                    && !is_off(column, "visible")
            })
            .take(MAX_GRID_COLUMNS)
        {
            let source = text_property(column, "controlsource");
            let name = source.split_once('.').map_or(source, |(_, field)| field);
            let field = table.as_ref().and_then(|table| {
                field_named(table, name).or_else(|| {
                    name.is_empty()
                        .then(|| table.fields.get(columns.len()))
                        .flatten()
                })
            });
            let caption = self
                .controls
                .iter()
                .find(|header| {
                    header.parent.eq_ignore_ascii_case(&column.name)
                        && header.base_class.eq_ignore_ascii_case("header")
                })
                .map(|header| text_property(header, "caption"))
                .filter(|caption| !caption.is_empty())
                .or_else(|| field.map(|field| field.name.as_str()))
                .unwrap_or(&column.name);
            headers.push(bounded_text(caption));
            columns.push(field);
        }
        if columns.is_empty()
            && let Some(table) = &table
        {
            let count = integer_property(grid, "columncount")
                .filter(|count| *count > 0)
                .map_or(MAX_GRID_COLUMNS, |count| {
                    (count as usize).min(MAX_GRID_COLUMNS)
                });
            for field in table.fields.iter().take(count) {
                headers.push(field.name.clone());
                columns.push(Some(field));
            }
        }
        let deleted = self.data.deleted();
        let rows = table.as_ref().map_or_else(Vec::new, |table| {
            table
                .records()
                .take(MAX_ROW_SCAN)
                .filter(|record| !deleted || !record.deleted)
                .take(MAX_GRID_ROWS.min(cells_left.checked_div(columns.len()).unwrap_or(0)))
                .map(|record| {
                    columns
                        .iter()
                        .map(|field| {
                            display_cell(field.and_then(|field| {
                                field_value(&record, field, self.memo(alias), MAX_CELL_BYTES)
                            }))
                        })
                        .collect()
                })
                .collect()
        });
        Grid { headers, rows }
    }

    fn navigate(&mut self, direction: Move) -> Result<(), String> {
        let alias = self
            .alias
            .as_deref()
            .ok_or("navigation requires a bound table")?;
        let direction = match direction {
            Move::First => RecordMove::First,
            Move::Previous => RecordMove::Previous,
            Move::Next => RecordMove::Next,
            Move::Last => RecordMove::Last,
        };
        self.data
            .move_binding(alias, direction)
            .map_err(|error| error.to_string())
    }

    fn select(&mut self, control: usize, choice: usize) -> Result<(), String> {
        let object = &mut self.controls[control];
        let invalid = || format!("invalid list index {choice} for {}", object.name);
        let index = choice.checked_sub(1).ok_or_else(invalid)?;
        let list = self.lists.get_mut(&object.name).ok_or_else(invalid)?;
        let value = list.items.get(index).ok_or_else(invalid)?.clone();
        list.selected = Some(index);
        list.pending = None;
        object.properties.insert("value".into(), quote(&value));
        if matches!(self.bindings.get(&control), Some(Binding::Memory { .. })) {
            self.pending_memory
                .insert(control, FormValue::Character(value.into()));
        }
        Ok(())
    }

    fn change(&mut self, control: usize, choice: usize) -> Result<(), String> {
        let object = &self.controls[control];
        if self.disabled(control) || self.field_bound(control) {
            return Err(format!(
                "control {} is disabled, hidden, or read-only",
                object.name
            ));
        }
        self.select(control, choice)?;
        self.dispatch(control, "InteractiveChange")
    }

    fn activate_page(&mut self, index: usize) -> Result<(), String> {
        let page = &self.controls[index];
        if !page.base_class.eq_ignore_ascii_case("page") || self.disabled(index) {
            return Err(format!("{} is not an available page", page.name));
        }
        let parent = self
            .container_parent(index)
            .ok_or("page has no PageFrame")?;
        let frame = &self.controls[parent];
        if !frame.base_class.eq_ignore_ascii_case("pageframe") {
            return Err("page has no PageFrame".into());
        }
        let pages: Vec<_> = self.group_members(parent, "page").collect();
        let previous = integer_property(frame, "activepage").unwrap_or(1).max(1) as usize - 1;
        let active = pages
            .iter()
            .position(|&page| page == index)
            .expect("page belongs to its frame");
        if previous != active {
            if let Some(&previous) = pages.get(previous) {
                self.dispatch(previous, "Deactivate")?;
            }
            self.controls[parent]
                .properties
                .insert("activepage".into(), (active + 1).to_string());
            self.dispatch(index, "Activate")?;
        }
        Ok(())
    }

    fn group_members<'a>(
        &'a self,
        parent: usize,
        class: &'a str,
    ) -> impl Iterator<Item = usize> + 'a {
        self.controls
            .iter()
            .enumerate()
            .filter_map(move |(index, control)| {
                (control
                    .parent
                    .eq_ignore_ascii_case(&self.controls[parent].name)
                    && control.base_class.eq_ignore_ascii_case(class))
                .then_some(index)
            })
    }

    fn choose_group_button(&mut self, index: usize) -> Result<bool, String> {
        let class = &self.controls[index].base_class;
        let group_class = if class.eq_ignore_ascii_case("optionbutton") {
            "optiongroup"
        } else {
            "commandgroup"
        };
        let Some(parent) = self.container_parent(index).filter(|&parent| {
            self.controls[parent]
                .base_class
                .eq_ignore_ascii_case(group_class)
        }) else {
            return Ok(false);
        };
        let choice = self
            .group_members(parent, class)
            .position(|child| child == index)
            .expect("button belongs to its group");
        self.set_property(
            FormObject(Some(parent)),
            "Value",
            FormValue::Number((choice + 1) as f64),
        )?;
        Ok(true)
    }

    fn dispatch(&mut self, control: usize, event: &str) -> Result<(), String> {
        let program = self.compile_event(FormObject(Some(control)), event)?;
        if let Some(program) = program {
            self.execute_method(Some(control), event, &program)
                .map(drop)
        } else {
            let execution = Rc::clone(&self.execution);
            self.flush_memory(&mut execution.borrow_mut())
        }
    }

    fn event_paths(&self, receiver: FormObject, event: &str) -> Vec<(FormObject, String)> {
        let mut paths = vec![(receiver, event.to_owned())];
        let mut object = receiver;
        while let Some(parent) = self.parent(object) {
            let name = &self.object(receiver).name;
            let relative = if parent == FormObject::ROOT {
                name.as_str()
            } else {
                let Some(relative) = name.get(self.object(parent).name.len() + 1..) else {
                    break;
                };
                relative
            };
            let path = format!("{relative}.{event}");
            if forms::method_identifier(&path) {
                paths.push((parent, path));
            }
            object = parent;
        }
        paths
    }

    fn stored_event(
        &self,
        receiver: FormObject,
        event: &str,
    ) -> Result<Option<Method<'_>>, String> {
        let paths = self.event_paths(receiver, event);
        for (object, path) in paths {
            if let Some(method) = stored_method(self.object(object), &path)? {
                return Ok(Some(method));
            }
        }
        if let Some(formset) = &self.formset {
            let path = receiver.0.map_or_else(
                || format!("{}.{event}", self.form.name),
                |index| format!("{}.{}.{event}", self.form.name, self.controls[index].name),
            );
            if forms::method_identifier(&path) {
                return stored_method(formset, &path);
            }
        }
        Ok(None)
    }

    fn compile_event(
        &self,
        receiver: FormObject,
        event: &str,
    ) -> Result<Option<FormMethod>, String> {
        self.stored_event(receiver, event)?
            .map(Method::compile)
            .transpose()
    }

    fn execute_method(
        &mut self,
        index: Option<usize>,
        event: &str,
        program: &FormMethod,
    ) -> Result<bool, String> {
        let receiver = FormObject(index);
        let object = self.object(receiver);
        let object_name = object.name.clone();
        let object_handler = self
            .stored_event(receiver, "Error")
            .map_err(|error| format!("{object_name}.Error: {error}"))?
            .is_some();
        let execution = Rc::clone(&self.execution);
        let mut execution = execution.borrow_mut();
        let result = execution.run_method(program, event, None, object_handler, receiver, self);
        let error = match result {
            Ok(proceed) => {
                self.flush_memory(&mut execution)?;
                self.read_memory(&mut execution)?;
                return Ok(proceed);
            }
            Err(error) => error,
        };
        let Some(code) = error.code().filter(|_| object_handler) else {
            return Err(format!(
                "{object_name}.{event}: {}",
                runtime_diagnostic(&error)
            ));
        };
        let handler = self
            .compile_event(receiver, "Error")
            .map_err(|failure| format!("{object_name}.Error: {failure}"))?
            .ok_or("missing Error handler")?;
        let args = FormErrorEvent {
            code,
            method: event,
            line: error.line(),
        };
        execution
            .run_method(&handler, "Error", Some(args), true, receiver, self)
            .map_err(|failure| {
                format!(
                    "{object_name}.Error failed while handling VFP error {code}: {}",
                    runtime_diagnostic(&failure)
                )
            })?;
        self.flush_memory(&mut execution)?;
        self.read_memory(&mut execution)?;
        Ok(true)
    }

    fn snapshot(&self, action: &str, output: &mut Vec<u8>) -> Result<(), String> {
        let recno = self.record().map_or(0, |(position, _)| position);
        if self.closed {
            return writeln!(output, "{action}\t{recno}\t<form>\tform\tclosed\t0")
                .map_err(|error| error.to_string());
        }
        for object in self.controls.iter() {
            let value = object
                .properties
                .get("value")
                .map_or("", |raw| literal(raw));
            let items = self
                .lists
                .get(&object.name)
                .map_or(0, |list| list.items.len());
            if output
                .len()
                .saturating_add(value.len().saturating_mul(4))
                .saturating_add(4096)
                > MAX_TRACE_BYTES
            {
                return Err("form trace byte limit exceeded".into());
            }
            write_escaped(action.as_bytes(), output).map_err(|error| error.to_string())?;
            write!(output, "\t{recno}\t").map_err(|error| error.to_string())?;
            write_escaped(object.name.as_bytes(), output).map_err(|error| error.to_string())?;
            write!(output, "\t").map_err(|error| error.to_string())?;
            write_escaped(object.base_class.as_bytes(), output)
                .map_err(|error| error.to_string())?;
            write!(output, "\t").map_err(|error| error.to_string())?;
            write_escaped(value.as_bytes(), output).map_err(|error| error.to_string())?;
            writeln!(output, "\t{items}").map_err(|error| error.to_string())?;
        }
        Ok(())
    }
}

fn runtime_diagnostic(error: &heritage_foxpro::prg::Error) -> String {
    error.code().map_or_else(
        || error.to_string(),
        |code| format!("VFP error {code} · {error}"),
    )
}

fn method_sources(object: &Object) -> impl Iterator<Item = &str> {
    std::iter::once(object.methods.as_str())
        .chain(object.inherited_methods.iter().map(String::as_str))
}

fn stored_method<'a>(object: &'a Object, event: &str) -> Result<Option<Method<'a>>, String> {
    for source in method_sources(object) {
        if let Some(method) = method(source, event)?
            && (!event
                .rsplit('.')
                .next()
                .unwrap_or(event)
                .eq_ignore_ascii_case("Error")
                || !method.lines.is_empty())
        {
            return Ok(Some(method));
        }
    }
    Ok(None)
}

impl Session {
    fn object(&self, object: FormObject) -> &Object {
        object.0.map_or(&self.form, |index| &self.controls[index])
    }

    fn object_mut(&mut self, object: FormObject) -> &mut Object {
        object
            .0
            .map_or(&mut self.form, |index| &mut self.controls[index])
    }

    fn container_parent(&self, index: usize) -> Option<usize> {
        let parent = &self.controls[index].parent;
        if parent.eq_ignore_ascii_case(&self.form.name) {
            None
        } else {
            self.index(parent).ok()
        }
    }

    fn resize_children(&mut self, parent: FormObject, old: Geometry) {
        let new = geometry(self.object(parent));
        let origin = if parent == FormObject::ROOT {
            (0, 0, 0, 0)
        } else {
            (old.0, old.1, new.0, new.1)
        };
        for index in 0..self.controls.len() {
            let child = FormObject(Some(index));
            if self.parent(child) != Some(parent) {
                continue;
            }
            let object = &self.controls[index];
            let original = geometry(object);
            let rect = (
                original.0.saturating_sub(origin.0),
                original.1.saturating_sub(origin.1),
                original.2,
                original.3,
            );
            let anchor = integer_property(object, "anchor")
                .and_then(|anchor| u8::try_from(anchor).ok())
                .unwrap_or(0);
            let (left, top, mut width, mut height) =
                apply_anchor((old.2, old.3), rect, anchor, (new.2, new.3));
            if object.base_class.eq_ignore_ascii_case("page") {
                width = new.2;
                height = new.3;
            }
            let updated = (
                left.saturating_add(origin.2),
                top.saturating_add(origin.3),
                width,
                height,
            );
            if updated != original {
                let object = &mut self.controls[index];
                for (name, before, after) in [
                    ("left", original.0, updated.0),
                    ("top", original.1, updated.1),
                    ("width", original.2, updated.2),
                    ("height", original.3, updated.3),
                ] {
                    if before != after {
                        object.properties.insert(name.into(), after.to_string());
                    }
                }
                self.resize_children(child, original);
            }
        }
    }

    fn disabled(&self, index: usize) -> bool {
        let mut object = FormObject(Some(index));
        loop {
            if is_disabled(self.object(object)) {
                return true;
            }
            let Some(parent) = self.parent(object) else {
                return false;
            };
            object = parent;
        }
    }

    fn click(&mut self, index: usize) -> Result<(), String> {
        let object = &self.controls[index];
        if self.disabled(index) {
            return Err(format!("control {} is disabled or hidden", object.name));
        }
        let program = self.clicks.get(&index).cloned();
        let grouped = object.base_class.eq_ignore_ascii_case("commandbutton")
            && self.choose_group_button(index)?;
        if let Some(program) = program {
            self.execute_method(Some(index), "Click", &program)
                .map(drop)
        } else if grouped {
            self.dispatch(
                self.container_parent(index).expect("command group exists"),
                "Click",
            )
        } else {
            Err(format!(
                "{} has no supported Click handler",
                self.controls[index].name
            ))
        }
    }
}

fn loaded_private_session(form: &Object) -> bool {
    form.properties
        .get("datasession")
        .is_some_and(|value| value.trim().parse::<f64>() == Ok(2.0))
}

impl FormHost for Session {
    fn data_session(&self) -> Option<DataSession> {
        Some(self.data.clone())
    }

    fn identity(&self) -> &Arc<()> {
        &self.identity
    }

    fn parent(&self, object: FormObject) -> Option<FormObject> {
        let index = object.0?;
        let parent = &self.controls[index].parent;
        if parent.eq_ignore_ascii_case(&self.form.name) {
            Some(FormObject::ROOT)
        } else {
            self.container_parent(index)
                .map(|index| FormObject(Some(index)))
        }
    }

    fn child(&self, object: FormObject, name: &str) -> Option<FormObject> {
        let index = if let Some(parent) = object.0 {
            self.index(&format!("{}.{name}", self.controls[parent].name))
                .ok()
        } else {
            self.index(name).ok()
        }?;
        let child = FormObject(Some(index));
        (self.parent(child) == Some(object)).then_some(child)
    }

    fn property(&self, object: FormObject, name: &str) -> Result<FormValue, String> {
        if self.memory_transfer
            && object == FormObject::ROOT
            && let Some(index) = memory_index(name)
        {
            return self
                .pending_memory
                .get(&index)
                .cloned()
                .ok_or_else(|| "missing memory binding value".into());
        }
        let index = object.0;
        let object = self.object(object);
        let name = name.to_ascii_lowercase();
        let value = match name.as_str() {
            "windowtype" if object.base_class.eq_ignore_ascii_case("form") => {
                FormValue::Number(f64::from(crate::application::forms::window_type(object)))
            }
            "name" => FormValue::Character(object.name.as_str().into()),
            "value"
                if object.base_class.eq_ignore_ascii_case("optionbutton")
                    && let Some(option) = index
                    && let Some(group) = self.container_parent(option)
                    && self.controls[group]
                        .base_class
                        .eq_ignore_ascii_case("optiongroup") =>
            {
                let choice = self
                    .group_members(group, "optionbutton")
                    .position(|index| index == option);
                let active = integer_property(&self.controls[group], "value").unwrap_or(0);
                FormValue::Number(f64::from(u8::from(
                    choice.is_some_and(|choice| choice as i32 + 1 == active),
                )))
            }
            "listindex" => FormValue::Number(
                self.lists
                    .get(&object.name)
                    .and_then(|list| list.selected)
                    .map_or(0, |index| index + 1) as f64,
            ),
            _ => {
                if let Some(raw) = object.properties.get(&name) {
                    property_value(raw)
                } else if let Some(value) = BaseControlClass::from_name(&object.base_class)
                    .and_then(|class| class.metadata().default_property(&name))
                {
                    match value {
                        PropertyDefault::Boolean(value) => FormValue::Logical(value),
                        PropertyDefault::Integer(value) => FormValue::Number(f64::from(value)),
                        PropertyDefault::Number(value) => FormValue::Number(value),
                        PropertyDefault::Text(value) => FormValue::Character(value.into()),
                    }
                } else {
                    match name.as_str() {
                        "enabled" | "visible" => FormValue::Logical(true),
                        "enabledisableoninit" => FormValue::Logical(false),
                        "caption" | "value" | "skiptable" => FormValue::Character("".into()),
                        _ => return Err(format!("unknown form property {}.{name}", object.name)),
                    }
                }
            }
        };
        Ok(value)
    }

    fn set_property(
        &mut self,
        object: FormObject,
        name: &str,
        value: FormValue,
    ) -> Result<(), String> {
        let name = name.to_ascii_lowercase();
        if self.memory_transfer
            && object == FormObject::ROOT
            && let Some(index) = memory_index(&name)
        {
            self.controls[index]
                .properties
                .insert("value".into(), property_literal(value));
            return Ok(());
        }
        match name.as_str() {
            "listindex" => {
                let index = object.0.ok_or("ListIndex requires a list control")?;
                let FormValue::Number(choice) = value else {
                    return Err("ListIndex requires a numeric index".into());
                };
                if choice.fract() != 0.0 || !(0.0..=MAX_LIST_ITEMS as f64).contains(&choice) {
                    return Err("ListIndex is out of range".into());
                }
                let object = &mut self.controls[index];
                let list = self
                    .lists
                    .get_mut(&object.name)
                    .ok_or("ListIndex requires a list control")?;
                let choice = choice as usize;
                if choice > list.items.len() {
                    list.pending = Some(choice);
                    return Ok(());
                }
                if choice > 0 {
                    return self.select(index, choice);
                }
                list.selected = None;
                list.pending = None;
                return self.set_property(
                    FormObject(Some(index)),
                    "Value",
                    FormValue::Character("".into()),
                );
            }
            "enabled" | "visible" if !matches!(value, FormValue::Logical(_)) => {
                return Err(format!("{name} requires a logical value"));
            }
            "value" if object.0.is_some_and(|index| self.field_bound(index)) => {
                return Err("cannot write a read-only ControlSource".into());
            }
            "activepage"
                if self
                    .object(object)
                    .base_class
                    .eq_ignore_ascii_case("pageframe") =>
            {
                let FormValue::Number(number) = value else {
                    return Err("ActivePage requires a numeric index".into());
                };
                if number.fract() != 0.0 || number < 1.0 || number > self.controls.len() as f64 {
                    return Err("ActivePage is out of range".into());
                }
            }
            "caption" | "value" | "enabled" | "visible" => {}
            "rowsource" | "rowsourcetype" if is_list(self.object(object)) => {}
            "left" | "top" | "width" | "height" => {
                if !matches!(value, FormValue::Number(number) if number.fract() == 0.0 && (-16384.0..=16384.0).contains(&number))
                {
                    return Err(format!("{name} requires a bounded integer coordinate"));
                }
            }
            _ => return Err(format!("unsupported writable form property {name}")),
        }
        if name == "value"
            && self
                .object(object)
                .base_class
                .eq_ignore_ascii_case("checkbox")
            && !matches!(
                value,
                FormValue::Logical(_) | FormValue::Null | FormValue::Number(0.0 | 1.0 | 2.0)
            )
        {
            return Err("CheckBox.Value requires a logical, null, or checkbox integer".into());
        }
        if name == "value"
            && let Some(index) = object.0
            && matches!(self.bindings.get(&index), Some(Binding::Memory { .. }))
        {
            self.pending_memory.insert(index, value.clone());
        }
        let requery = matches!(name.as_str(), "rowsource" | "rowsourcetype");
        let original = matches!(name.as_str(), "left" | "top" | "width" | "height")
            .then(|| geometry(self.object(object)));
        self.object_mut(object)
            .properties
            .insert(name, property_literal(value));
        if let Some(original) = original {
            self.resize_children(object, original);
        }
        if requery {
            self.refresh_lists();
        }
        Ok(())
    }

    fn method(&mut self, object: FormObject, name: &str) -> Result<Option<FormMethod>, String> {
        let bytes = self
            .event_paths(object, name)
            .into_iter()
            .flat_map(|(object, _)| method_sources(self.object(object)))
            .map(str::len)
            .sum();
        self.method_lookup_left = self
            .method_lookup_left
            .checked_sub(bytes)
            .ok_or("form method lookup work limit exceeded")?;
        self.compile_event(object, name)
    }

    fn native_method(
        &mut self,
        object: FormObject,
        name: &str,
        args: &[FormValue],
    ) -> Result<bool, String> {
        match (name, args) {
            ("ADDITEM", [FormValue::Character(value)]) => {
                let control = self.object(object);
                if !matches!(
                    control.base_class.to_ascii_lowercase().as_str(),
                    "combobox" | "listbox"
                ) {
                    return Err("AddItem requires a list control".into());
                }
                let list = self.lists.entry(control.name.clone()).or_default();
                if list.items.len() >= MAX_LIST_ITEMS {
                    return Err("form list item limit exceeded".into());
                }
                list.items.push(value.to_string());
                if let Some(choice) = list.pending.filter(|choice| *choice <= list.items.len()) {
                    self.select(object.0.expect("list is a control"), choice)?;
                }
            }
            ("REFRESH", []) => self.refresh()?,
            ("REQUERY", []) if is_list(self.object(object)) => self.refresh_lists(),
            ("RELEASE", []) if object == FormObject::ROOT => self.release_requested = !self.closing,
            ("SETALL", [FormValue::Character(property), FormValue::Logical(enabled)])
                if property.eq_ignore_ascii_case("enabled") =>
            {
                for index in 0..self.controls.len() {
                    let child = FormObject(Some(index));
                    if self.parent(child) == Some(object) {
                        self.set_property(child, "Enabled", FormValue::Logical(*enabled))?;
                    }
                }
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    fn released(&self) -> bool {
        self.closed || self.release_requested
    }
}

fn binding_source(
    source: &str,
    initial_alias: Option<&str>,
    tables: &[(&String, Table<'_>)],
    index: usize,
    reads: &mut String,
) -> Result<Option<Binding>, String> {
    if !forms::method_identifier(source) {
        return Ok(None);
    }
    let (qualifier, field) = source
        .split_once('.')
        .map_or((None, source), |(alias, field)| (Some(alias), field));
    if field.contains('.') {
        return Ok(None);
    }
    if let Some(alias) = qualifier.or(initial_alias)
        && let Some((alias, table)) = tables
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(alias))
        && let Some(field) = field_named(table, field)
        && !qualifier.is_some_and(|qualifier| qualifier.eq_ignore_ascii_case("m"))
    {
        return Ok(Some(Binding::Field {
            alias: (*alias).clone(),
            field: field.name.clone(),
        }));
    }
    if qualifier.is_some_and(|qualifier| !qualifier.eq_ignore_ascii_case("m")) {
        return Ok(None);
    }
    let name = field.to_ascii_lowercase();
    use std::fmt::Write as _;
    writeln!(
        reads,
        "IF INLIST(TYPE('{name}'), 'C', 'N', 'L', 'D', 'T', 'Y', 'X')
THIS.{MEMORY_PROPERTY}{index} = m.{name}
ENDIF"
    )
    .expect("writing to String");
    let write = FormMethod::compile(format!(
        "IF INLIST(TYPE('{name}'), 'C', 'N', 'L', 'D', 'T', 'Y', 'X')
m.{name} = THIS.{MEMORY_PROPERTY}{index}
ENDIF"
    ))
    .map_err(|error| runtime_diagnostic(&error))?;
    Ok(Some(Binding::Memory {
        name,
        write: Rc::new(write),
    }))
}

fn memory_index(name: &str) -> Option<usize> {
    name.to_ascii_lowercase()
        .strip_prefix(MEMORY_PROPERTY)?
        .parse()
        .ok()
}

fn table_alias(source: &str) -> &str {
    let filename = source.rsplit(['\\', '/']).next().unwrap_or(source);
    filename
        .rsplit_once('.')
        .filter(|(_, extension)| extension.eq_ignore_ascii_case("dbf"))
        .map_or(filename, |(name, _)| name)
}

fn field_named<'a>(table: &'a Table<'_>, name: &str) -> Option<&'a Field> {
    table
        .fields
        .iter()
        .find(|field| field.name.eq_ignore_ascii_case(name))
}

fn field_value(
    record: &Record<'_>,
    field: &Field,
    memo: &[u8],
    display_bytes: usize,
) -> Option<FormValue> {
    let text = |bytes| FormValue::Character(decode_windows_1252(bytes).into());
    Some(match record.value(field).ok()? {
        Value::Bytes(bytes) => match field.kind {
            b'C' | b'V' => text(bytes),
            b'D' => FormValue::Character(decode_windows_1252(bytes).trim().into()),
            b'N' | b'F' => FormValue::Number(std::str::from_utf8(bytes).ok()?.trim().parse().ok()?),
            b'M' => FormValue::Character(
                forms::cursor_memo(memo, bytes, display_bytes)
                    .unwrap_or_default()
                    .into(),
            ),
            _ => return None,
        },
        Value::Integer(value) => FormValue::Number(f64::from(value)),
        Value::Currency(value) => FormValue::Number(value as f64 / 10_000.0),
        Value::Logical(Some(value)) => FormValue::Logical(value),
        Value::Logical(None) | Value::Null => FormValue::Null,
    })
}

fn display_cell(value: Option<FormValue>) -> String {
    match value.unwrap_or(FormValue::Null) {
        FormValue::Null => String::new(),
        FormValue::Character(text) => bounded_text(text.trim_end()),
        value => property_literal(value),
    }
}

fn bounded_text(value: &str) -> String {
    value[..value.floor_char_boundary(MAX_CELL_BYTES.min(value.len()))].to_owned()
}

fn text_property<'a>(object: &'a Object, property: &str) -> &'a str {
    object
        .properties
        .get(property)
        .map_or("", |value| literal(value.trim()))
}

fn integer_property(object: &Object, property: &str) -> Option<i32> {
    let value = text_property(object, property).parse::<f64>().ok()?;
    (value.fract() == 0.0 && (f64::from(i32::MIN)..=f64::from(i32::MAX)).contains(&value))
        .then_some(value as i32)
}

fn numeric_property(object: &Object, property: &str, default: f64) -> f64 {
    text_property(object, property)
        .parse()
        .ok()
        .filter(|number: &f64| number.is_finite())
        .unwrap_or(default)
}

pub(crate) fn value_list(control: &Object) -> Option<Vec<String>> {
    if !is_list(control) || integer_property(control, "rowsourcetype") != Some(1) {
        return None;
    }
    let source = text_property(control, "rowsource");
    if source.is_empty() {
        return Some(Vec::new());
    }
    let columns = integer_property(control, "columncount")
        .unwrap_or(1)
        .clamp(1, 32) as usize;
    Some(
        source
            .split(',')
            .step_by(columns)
            .take(MAX_LIST_ITEMS)
            .map(|item| bounded_text(item.trim()))
            .collect(),
    )
}

fn is_list(object: &Object) -> bool {
    ["combobox", "listbox"]
        .iter()
        .any(|class| object.base_class.eq_ignore_ascii_case(class))
}

fn property_value(raw: &str) -> FormValue {
    match raw.to_ascii_uppercase().as_str() {
        ".T." => FormValue::Logical(true),
        ".F." => FormValue::Logical(false),
        ".NULL." => FormValue::Null,
        _ => raw
            .parse::<f64>()
            .ok()
            .filter(|number| number.is_finite())
            .map_or_else(
                || FormValue::Character(literal(raw).into()),
                FormValue::Number,
            ),
    }
}

fn property_literal(value: FormValue) -> String {
    match value {
        FormValue::Character(value) => quote(&value),
        FormValue::Number(value) => value.to_string(),
        FormValue::Logical(true) => ".T.".into(),
        FormValue::Logical(false) => ".F.".into(),
        FormValue::Null => ".NULL.".into(),
    }
}

fn is_disabled(control: &Object) -> bool {
    ["enabled", "visible"]
        .into_iter()
        .any(|key| is_off(control, key))
}

fn is_off(control: &Object, key: &str) -> bool {
    let value = text_property(control, key);
    value.eq_ignore_ascii_case(".F.") || value == "0"
}

fn quote(value: &str) -> String {
    format!("\"{value}\"")
}

fn literal(value: &str) -> &str {
    if let Some(value) = value
        .strip_prefix('"')
        .and_then(|inner| inner.strip_suffix('"'))
    {
        value
    } else if let Some(value) = value
        .strip_prefix('\'')
        .and_then(|inner| inner.strip_suffix('\''))
    {
        value
    } else if let Some(value) = value
        .strip_prefix('[')
        .and_then(|inner| inner.strip_suffix(']'))
    {
        value
    } else {
        value
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn object(name: &str, class: &str, parent: &str, events: &[(&str, &str)]) -> Object {
        Object {
            class: class.into(),
            class_location: String::new(),
            base_class: class.into(),
            name: name.into(),
            parent: parent.into(),
            properties: BTreeMap::new(),
            methods: events
                .iter()
                .map(|(name, body)| format!("PROCEDURE {name}\n{body}\nENDPROC\n"))
                .collect(),
            inherited_methods: Vec::new(),
        }
    }

    fn open(form: Object, controls: Vec<Object>) -> Session {
        Session::open(
            LoadedForm {
                form,
                formset: None,
                controls,
                bindings: Vec::new(),
                initial_alias: None,
                initializers: Vec::new(),
            },
            Rc::new(RefCell::new(FormExecution::default())),
        )
        .unwrap()
    }

    fn properties(mut object: Object, values: &[(&str, &str)]) -> Object {
        object.properties.extend(
            values
                .iter()
                .map(|(key, value)| ((*key).into(), (*value).into())),
        );
        object
    }

    fn customer_cursor(alias: &str, names: &[&str]) -> LoadedBinding {
        let (bytes, memo) = heritage_foxpro::dbf::create(&[
            ("NAME", b'C', 12, 0),
            ("TOTAL", b'N', 8, 2),
            ("COUNT", b'I', 4, 0),
            ("PRICE", b'Y', 8, 0),
            ("READY", b'L', 1, 0),
            ("DAY", b'D', 8, 0),
            ("NOTES", b'M', 4, 0),
        ])
        .unwrap();
        let mut memo = memo.unwrap();
        let pointer = heritage_foxpro::dbf::append_memo(&mut memo, b"caf\xe9 & tea").unwrap();
        let mut editor = heritage_foxpro::dbf::Editor::new(bytes).unwrap();
        for (index, name) in names.iter().enumerate() {
            let row = editor.append_blank().unwrap();
            editor.set(row, "NAME", name.as_bytes(), false).unwrap();
            editor.set(row, "TOTAL", b"12.50", true).unwrap();
            editor
                .set(row, "COUNT", &(index as i32 + 1).to_le_bytes(), false)
                .unwrap();
            editor
                .set(row, "PRICE", &(-125_000_i64).to_le_bytes(), false)
                .unwrap();
            editor.set(row, "READY", b"T", false).unwrap();
            editor.set(row, "DAY", b"20261003", false).unwrap();
            editor.set(row, "NOTES", &pointer, false).unwrap();
        }
        LoadedBinding {
            alias: alias.into(),
            path: None,
            bytes: editor.finish(),
            memo,
        }
    }

    fn bound_session(
        form: Object,
        controls: Vec<Object>,
        bindings: Vec<LoadedBinding>,
        initial_alias: &str,
    ) -> Session {
        Session::open(
            LoadedForm {
                form,
                formset: None,
                controls,
                bindings,
                initial_alias: Some(initial_alias.into()),
                initializers: Vec::new(),
            },
            Rc::new(RefCell::new(FormExecution::default())),
        )
        .unwrap()
    }

    #[test]
    fn opens_each_cursor_in_its_own_area_and_refreshes_all_field_types() {
        let form = object("Demo", "form", "", &[("Init", "? ALIAS()")]);
        let controls = [
            ("Name", "textbox", "customers.name"),
            ("Total", "textbox", "customers.total"),
            ("Count", "spinner", "COUNT"),
            ("Price", "textbox", "orders.price"),
            ("Ready", "checkbox", "orders.ready"),
            ("Day", "textbox", "customers.day"),
            ("Notes", "editbox", "orders.notes"),
        ]
        .into_iter()
        .map(|(name, class, source)| {
            properties(
                object(name, class, "Demo", &[]),
                &[("controlsource", source)],
            )
        })
        .collect();
        let mut session = bound_session(
            form,
            controls,
            vec![
                customer_cursor("customers", &["Ada", "Grace"]),
                customer_cursor("orders", &["One", "Two"]),
            ],
            "ORDERS",
        );
        assert_eq!(session.output(), "\r\nORDERS");
        let areas = session.data.open_work_areas();
        assert_eq!(areas.len(), 2);
        assert_eq!(areas.iter().filter(|area| area.selected).count(), 1);
        let values = |session: &Session| {
            session
                .controls
                .iter()
                .map(|control| control.properties["value"].clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            values(&session),
            [
                quote("Ada         "),
                "12.5".into(),
                "1".into(),
                "-12.5".into(),
                ".T.".into(),
                quote("20261003"),
                quote("café & tea")
            ]
        );
        session.apply(&Action::Move(Move::Next)).unwrap();
        assert_eq!(values(&session)[2], "2");
        assert_eq!(values(&session)[0], quote("Ada         "));
        session
            .data
            .move_binding("customers", RecordMove::Next)
            .unwrap();
        session.refresh().unwrap();
        assert_eq!(values(&session)[0], quote("Grace       "));
        assert!(session.field_bound(0));
    }

    #[test]
    fn failed_form_open_unwinds_all_new_work_areas() {
        let data = DataSession::default();
        data.bind(
            "existing",
            customer_cursor("existing", &["Retained"]).table().unwrap(),
        )
        .unwrap();
        let execution = Rc::new(RefCell::new(FormExecution::with_data_session(data.clone())));
        let result = Session::open(
            LoadedForm {
                form: object("Demo", "form", "", &[("Init", "ERROR 12")]),
                formset: None,
                controls: Vec::new(),
                bindings: vec![
                    customer_cursor("one", &["New"]),
                    customer_cursor("two", &["New"]),
                ],
                initial_alias: Some("one".into()),
                initializers: Vec::new(),
            },
            execution,
        );
        assert!(result.is_err());
        assert!(data.table("one").is_none());
        assert!(data.table("two").is_none());
        assert_eq!(data.open_work_areas().len(), 1);
        assert!(data.open_work_areas()[0].selected);
    }

    #[test]
    fn init_resolves_list_indexes_for_additem_value_and_field_sources() {
        let init = &[("Init", "THIS.ListIndex = 2")];
        let form = object("Demo", "form", "", &[]);
        let controls = vec![
            object(
                "Deferred",
                "combobox",
                "Demo",
                &[(
                    "Init",
                    "THIS.ListIndex = 2\nTHIS.AddItem('First')\nTHIS.AddItem('Second')",
                )],
            ),
            properties(
                object("Values", "listbox", "Demo", init),
                &[("rowsourcetype", "1"), ("rowsource", "'Small,Large'")],
            ),
            properties(
                object("Names", "combobox", "Demo", init),
                &[("rowsourcetype", "6"), ("rowsource", "customers.name")],
            ),
            properties(
                object("Table", "listbox", "Demo", init),
                &[("rowsourcetype", "2"), ("rowsource", "customers")],
            ),
            properties(
                object("Missing", "combobox", "Demo", init),
                &[
                    ("rowsourcetype", "3"),
                    ("rowsource", "select name from missing"),
                ],
            ),
        ];
        let mut session = bound_session(
            form,
            controls,
            vec![customer_cursor("customers", &["Ada", "Grace"])],
            "customers",
        );
        for (name, expected) in [
            ("Deferred", "Second"),
            ("Values", "Large"),
            ("Names", "Grace"),
            ("Table", "Grace"),
        ] {
            assert_eq!(session.lists()[name].selected, Some(1));
            assert_eq!(session.lists()[name].items[1], expected);
        }
        assert!(session.lists()["Missing"].selected.is_none());
        session.apply(&Action::Select("Values".into(), 1)).unwrap();
        assert_eq!(session.lists()["Values"].selected, Some(0));
        assert!(session.apply(&Action::Select("Values".into(), 3)).is_err());
    }

    #[test]
    fn grid_and_pageframe_render_columns_data_and_dotted_page_methods() {
        use crate::adapters::form_output::{Live, html, html_live};

        let form = object(
            "Demo",
            "form",
            "",
            &[
                ("Tabs.Second.Activate", "THISFORM.Caption = 'Second active'"),
                ("Tabs.Second.Ok.Click", "THIS.Caption = 'Confirmed'"),
            ],
        );
        let controls = vec![
            properties(
                object("Grid", "grid", "Demo", &[]),
                &[("recordsource", "customers")],
            ),
            properties(
                object("Grid.Column", "column", "Grid", &[]),
                &[("controlsource", "customers.name")],
            ),
            properties(
                object("Grid.Column.Header", "header", "Grid.Column", &[]),
                &[("caption", "'Customer <name>'")],
            ),
            object("Tabs", "pageframe", "Demo", &[]),
            properties(
                object("Tabs.First", "page", "Tabs", &[]),
                &[("caption", "'Details'")],
            ),
            properties(
                object("Tabs.Second", "page", "Tabs", &[]),
                &[("caption", "'Options'")],
            ),
            object("Tabs.Second.Ok", "commandbutton", "Tabs.Second", &[]),
        ];
        let mut static_html = Vec::new();
        html(
            &form,
            &controls.iter().collect::<Vec<_>>(),
            &mut static_html,
        )
        .unwrap();
        let static_html = String::from_utf8(static_html).unwrap();
        assert!(static_html.contains("Customer &lt;name&gt;</th>"));
        assert!(static_html.contains("class=\"page-tab-toggle\""));
        assert!(static_html.contains("for=\"page-tab-5\">Options</label>"));
        let mut session = bound_session(
            form,
            controls,
            vec![customer_cursor("customers", &["Ada & Grace"])],
            "customers",
        );
        session.apply(&Action::Click("Tabs.Second".into())).unwrap();
        session
            .apply(&Action::Click("Tabs.Second.Ok".into()))
            .unwrap();
        assert_eq!(session.controls()[3].properties["activepage"], "2");
        assert_eq!(
            session.controls()[6].properties["caption"],
            quote("Confirmed")
        );
        let grids = session.grids();
        assert_eq!(grids["Grid"].headers, ["Customer <name>"]);
        assert_eq!(grids["Grid"].rows, [vec!["Ada & Grace"]]);
        let mut bytes = Vec::new();
        html_live(
            session.form(),
            &session.controls().iter().collect::<Vec<_>>(),
            session.lists(),
            Live {
                window_type: 0,
                record: session.record(),
                revision: 1,
                grids: &grids,
                click_targets: session.click_targets(),
                has_record_buttons: false,
                program_output: "",
            },
            &mut bytes,
        )
        .unwrap();
        let html = String::from_utf8(bytes).unwrap();
        assert!(html.contains("<title>Second active</title>"));
        assert!(html.contains("<td>Ada &amp; Grace</td>"));
        assert!(html.contains("aria-selected=\"true\" aria-controls=\"page-panel-5\""));
        assert!(html.contains("data-vfp-name=\"Tabs.Second.Ok\" data-form-click"));
    }

    #[test]
    fn applies_anchor_when_the_form_resizes_and_preserves_memory_binding_peers() {
        let form = properties(
            object(
                "Demo",
                "form",
                "",
                &[("Init", "THIS.Width = 300\nTHISFORM.Size.Value = 8")],
            ),
            &[("width", "200"), ("height", "100")],
        );
        let controls = vec![
            properties(
                object("Size", "spinner", "Demo", &[]),
                &[
                    ("controlsource", "m.size"),
                    ("anchor", "10"),
                    ("left", "10"),
                    ("width", "50"),
                ],
            ),
            properties(
                object("Mirror", "textbox", "Demo", &[]),
                &[
                    ("controlsource", "size"),
                    ("anchor", "8"),
                    ("left", "100"),
                    ("width", "50"),
                ],
            ),
        ];
        let mut session = open(form, controls);
        assert_eq!(session.controls[0].properties["width"], "150");
        assert_eq!(session.controls[1].properties["left"], "200");
        assert_eq!(session.controls[1].properties["value"], "8");
        session
            .apply(&Action::Input("Size".into(), FormValue::Number(12.0)))
            .unwrap();
        assert_eq!(session.controls[1].properties["value"], "12");
    }

    #[test]
    fn option_and_command_groups_update_their_selection() {
        let form = object("Demo", "form", "", &[]);
        let controls = vec![
            object(
                "Options",
                "optiongroup",
                "Demo",
                &[("InteractiveChange", "? THIS.Value")],
            ),
            object("Options.First", "optionbutton", "Options", &[]),
            object(
                "Options.Second",
                "optionbutton",
                "Options",
                &[("Click", "? THIS.Value")],
            ),
            object(
                "Commands",
                "commandgroup",
                "Demo",
                &[("Click", "? THIS.Value")],
            ),
            object("Commands.Go", "commandbutton", "Commands", &[]),
        ];
        let mut session = open(form, controls);
        session
            .apply(&Action::Input(
                "Options.Second".into(),
                FormValue::Logical(true),
            ))
            .unwrap();
        assert_eq!(session.controls[0].properties["value"], "2");
        assert_eq!(session.output(), "\r\n1\r\n2");
        session.apply(&Action::Click("Commands.Go".into())).unwrap();
        assert_eq!(session.controls[3].properties["value"], "1");
        assert_eq!(session.output(), "\r\n1");
    }

    #[test]
    fn lifecycle_initializes_subtrees_bottom_up_and_destroys_them_after_the_form() {
        let mut form = object(
            "Demo",
            "form",
            "",
            &[
                ("Load", "? 'Load'"),
                ("Init", "? 'Init'"),
                ("Show", "? 'Show'"),
                ("Activate", "? 'Activate'"),
                ("GotFocus", "? 'GotFocus'"),
                ("QueryUnload", "? 'QueryUnload'"),
                ("Destroy", "? 'Destroy'"),
                ("Unload", "? 'Unload'"),
            ],
        );
        form.properties.insert("windowtype".into(), "1".into());
        let mut session = open(
            form,
            vec![
                object(
                    "Group",
                    "container",
                    "Demo",
                    &[("Init", "? 'Group.Init'"), ("Destroy", "? 'Group.Destroy'")],
                ),
                object(
                    "Group.Child",
                    "textbox",
                    "Group",
                    &[("Init", "? 'Child.Init'"), ("Destroy", "? 'Child.Destroy'")],
                ),
                object(
                    "Peer",
                    "label",
                    "Demo",
                    &[("Init", "? 'Peer.Init'"), ("Destroy", "? 'Peer.Destroy'")],
                ),
            ],
        );
        assert_eq!(session.window_type(), 1);
        assert_eq!(
            session.output(),
            "\r\nLoad\r\nChild.Init\r\nGroup.Init\r\nPeer.Init\r\nInit\r\nShow\r\nActivate\r\nGotFocus"
        );
        session.apply(&Action::Close).unwrap();
        assert!(session.closed());
        assert_eq!(
            session.output(),
            "\r\nQueryUnload\r\nDestroy\r\nGroup.Destroy\r\nChild.Destroy\r\nPeer.Destroy\r\nUnload"
        );
    }

    #[test]
    fn logical_false_cancels_load_or_form_init_before_show() {
        for (load, init, expected) in [
            ("? 'Load'\nRETURN .F.", "? 'Init'", "\r\nLoad"),
            (
                "? 'Load'",
                "? 'Init'\nRETURN .F.",
                "\r\nLoad\r\nChild.Init\r\nInit",
            ),
        ] {
            let form = object(
                "Demo",
                "form",
                "",
                &[("Load", load), ("Init", init), ("Show", "? 'Show'")],
            );
            let session = open(
                form,
                vec![object(
                    "Child",
                    "textbox",
                    "Demo",
                    &[("Init", "? 'Child.Init'")],
                )],
            );
            assert!(session.closed());
            assert_eq!(session.output(), expected);
        }
    }

    #[test]
    fn a_vetoed_interactive_close_can_be_followed_by_programmatic_release() {
        let form = object(
            "Demo",
            "form",
            "",
            &[
                ("QueryUnload", "? 'Veto'\nRETURN .F."),
                ("Destroy", "? 'Destroy'"),
                ("Unload", "? 'Unload'"),
            ],
        );
        let mut session = open(
            form,
            vec![object(
                "CloseButton",
                "commandbutton",
                "Demo",
                &[("Click", "THISFORM.Release()\n? 'Unreachable'")],
            )],
        );
        assert_eq!(session.window_type(), 0);
        session.apply(&Action::Close).unwrap();
        assert!(!session.closed());
        assert_eq!(session.output(), "\r\nVeto");
        session.apply(&Action::Click("CloseButton".into())).unwrap();
        assert!(session.closed());
        assert_eq!(session.output(), "\r\nDestroy\r\nUnload");
    }
}
