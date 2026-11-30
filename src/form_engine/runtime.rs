//! Form sessions backed by the shared data session and PRG executor.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::io::Write;
use std::rc::Rc;
use std::sync::Arc;

use heritage_foxpro::data_session::{DataSession, FormBinding, RecordMove};
use heritage_foxpro::dbf::{Field, Record, Table, Value};
use heritage_foxpro::forms::{self, Object};
use heritage_foxpro::prg::stdlib::math_date::{
    DateFormat, MathDateContext, MathDateValue, VfpDate, eval_math_date_function,
};
use heritage_foxpro::prg::{
    FormErrorEvent, FormHost, FormMethod, FormObject, FormProperty, FormValue,
};
use heritage_foxpro::text::decode_windows_1252;

use super::controls_catalog::{
    BaseControlClass, PropertyDefault, apply_anchor, is_ole_control, is_text_editor,
    runtime_default,
};
use super::events::{Method, method};
use crate::application::{
    forms::{DynamicClasses, LoadedBinding, LoadedForm},
    program::FormExecution,
};
use crate::output::write_escaped;

const MAX_LIST_ITEMS: usize = 512;
const MAX_TREE_NODES: usize = 1_024;
const MAX_CONTROLS: usize = 256;
const MAX_GRID_ROWS: usize = 64;
const MAX_GRID_COLUMNS: usize = 32;
const MAX_GRID_CELLS: usize = 4_096;
const GRID_ROW_OFFSET: &str = "\0rowoffset";
const MAX_ROW_SCAN: usize = 8_192;
const MAX_CELL_BYTES: usize = 512;
const MAX_CONTROL_TEXT_BYTES: usize = 64 * 1024;
const MAX_METHOD_LOOKUP_BYTES: usize = 16 * 1024 * 1024;
const MAX_TRACE_BYTES: usize = 8 * 1024 * 1024;
const FORMSET: FormObject = FormObject(Some(usize::MAX));
const OLE_FONT_HANDLE_BASE: usize = usize::MAX / 2 + 1;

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
    cleared: bool,
}

pub type Trees = BTreeMap<String, Vec<TreeNode>>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TreeNode {
    pub parent_key: String,
    pub key: String,
    pub text: String,
    pub image: String,
}

pub type Grids = BTreeMap<String, Grid>;

#[derive(Default)]
pub struct Grid {
    pub headers: Vec<String>,
    pub rows: Vec<Vec<String>>,
}

#[derive(Clone)]
enum Binding {
    Field { alias: String, field: String },
    Memory { name: String, write: Rc<FormMethod> },
}

#[derive(Clone, Default)]
struct CustomProperties {
    values: HashMap<String, FormValue>,
    defaults: HashMap<String, FormValue>,
}

impl CustomProperties {
    fn from_object(object: &Object) -> Self {
        let defaults: HashMap<_, _> = object
            .custom_properties()
            .map(|name| {
                let value = object
                    .properties
                    .get(name)
                    .map_or(FormValue::Logical(false), |value| property_value(value));
                (name.to_owned(), value)
            })
            .chain(
                object
                    .properties
                    .iter()
                    .filter(|(name, _)| member_name(name) && !standard_member(object, name))
                    .map(|(name, value)| (name.clone(), property_value(value))),
            )
            .collect();
        Self {
            values: defaults.clone(),
            defaults,
        }
    }
}

const MEMORY_PROPERTY: &str = "_hwcontrolsource";

pub fn run(
    prepared: LoadedForm,
    actions: &[Action],
    trace: Option<&mut dyn Write>,
) -> Result<RunResult, String> {
    let execution = prepared
        .classes
        .form_workspace()
        .map_or_else(FormExecution::default, |(root, directory)| {
            FormExecution::with_workspace(DataSession::default(), root, directory)
        });
    let mut session = Session::open(prepared, Rc::new(RefCell::new(execution)))?;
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
    for index in 0..session.controls.len() {
        if session.field_bound(index) {
            mark_bound_display(&mut session.controls[index]);
        }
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
    source_path: Option<String>,
    controls: Vec<Object>,
    // FormObject handles survive renames, reordering, and removal of other controls.
    control_ids: Vec<usize>,
    tree_undo: Option<Vec<Object>>,
    applying_action: bool,
    next_control_id: usize,
    custom: HashMap<Option<usize>, CustomProperties>,
    classes: DynamicClasses,
    focus: Option<FormObject>,
    names: HashMap<String, usize>,
    data: DataSession,
    bindings: BTreeMap<usize, Binding>,
    memos: HashMap<String, Arc<[u8]>>,
    memory_reads: Option<Rc<FormMethod>>,
    memory_transfer: bool,
    pending_memory: BTreeMap<usize, FormValue>,
    lists: Lists,
    trees: Trees,
    ole_fonts: BTreeMap<usize, BTreeMap<String, FormValue>>,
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
            ..Self::default()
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
            source_path,
            controls,
            bindings,
            initial_alias,
            initializers,
            classes,
        } = prepared;
        let (mut session, opened) =
            Self::new(form, formset, controls, bindings, initial_alias, execution)?;
        session.source_path = source_path;
        session.classes = classes;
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
        if self.formset.is_some() && (!self.lifecycle(FORMSET, "Load")? || self.release_requested) {
            return Ok(false);
        }
        if !self.lifecycle(FormObject::ROOT, "Load")? || self.release_requested {
            return Ok(false);
        }
        for name in required {
            let index = if name.eq_ignore_ascii_case(&self.form.name) {
                None
            } else {
                Some(self.index(name)?)
            };
            if self.compile_event(self.receiver(index), "Init")?.is_none() {
                return Err(format!("{name}.Init has no stored handler"));
            }
        }
        for receiver in self.control_order(true) {
            if self.contains(receiver) {
                self.lifecycle(receiver, "Init")?;
            }
            if self.release_requested {
                return Ok(false);
            }
        }
        if !self.lifecycle(FormObject::ROOT, "Init")? || self.release_requested {
            return Ok(false);
        }
        if self.formset.is_some() && (!self.lifecycle(FORMSET, "Init")? || self.release_requested) {
            return Ok(false);
        }
        for event in ["Show", "Activate", "GotFocus"] {
            self.lifecycle(FormObject::ROOT, event)?;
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

    fn lifecycle(&mut self, receiver: FormObject, event: &str) -> Result<bool, String> {
        let object = self.object(receiver);
        let program = self
            .compile_event(receiver, event)
            .map_err(|error| format!("{}.{event}: {error}", object.name))?;
        program.map_or(Ok(true), |program| {
            self.execute_method(receiver, event, &program)
        })
    }

    fn control_order(&self, bottom_up: bool) -> Vec<FormObject> {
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
                order.push(self.receiver(Some(index)));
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
        if interactive
            && !self.lifecycle(FormObject::ROOT, "QueryUnload")?
            && !self.release_requested
        {
            return Ok(());
        }
        self.release_requested = false;
        self.closing = true;
        let result = (|| {
            self.lifecycle(FormObject::ROOT, "Destroy")?;
            for receiver in self.control_order(false) {
                if self.contains(receiver) {
                    self.lifecycle(receiver, "Destroy")?;
                }
            }
            self.lifecycle(FormObject::ROOT, "Unload")?;
            if self.formset.is_some() {
                self.lifecycle(FORMSET, "Destroy")?;
                self.lifecycle(FORMSET, "Unload")?;
            }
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

    #[allow(dead_code)] // Used by the PRG form source path hook.
    pub(crate) fn source_path_str(&self) -> Option<&str> {
        self.source_path.as_deref()
    }

    pub fn controls(&self) -> &[Object] {
        &self.controls
    }

    pub fn lists(&self) -> &Lists {
        &self.lists
    }

    pub fn trees(&self) -> &Trees {
        &self.trees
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
                self.clicks.contains_key(&self.control_ids[*index])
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
        self.clicks.iter().any(|(&id, program)| {
            self.control_index(FormObject(Some(id)))
                .is_some_and(|index| {
                    self.container_parent(index).is_some() && program.moves_record()
                })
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
        let form_name = self.form.name.clone();
        let form_parent = self.form.parent.clone();
        let form_properties = self.form.properties.clone();
        let formset_state = self
            .formset
            .as_ref()
            .map(|set| (set.name.clone(), set.properties.clone()));
        let control_properties: Vec<_> = self
            .controls
            .iter()
            .map(|object| object.properties.clone())
            .collect();
        let control_ids = self.control_ids.clone();
        let custom = self.custom.clone();
        let bindings = self.bindings.clone();
        let memory_reads = self.memory_reads.clone();
        let clicks = self.clicks.clone();
        let focus = self.focus;
        let lists = self.lists.clone();
        let trees = self.trees.clone();
        let ole_fonts = self.ole_fonts.clone();
        let closed = self.closed;
        self.applying_action = true;
        let result = self.apply_action(action).and_then(|name| {
            if self.release_requested {
                self.close_lifecycle(false)?;
            }
            if !self.closed {
                self.refresh()?;
            }
            Ok(name)
        });
        self.applying_action = false;
        let tree_undo = self.tree_undo.take();
        if result.is_err() {
            self.pending_memory.clear();
            self.form.name = form_name;
            self.form.parent = form_parent;
            self.form.properties = form_properties;
            if let Some((name, properties)) = formset_state {
                let set = self.object_mut(FORMSET);
                set.name = name;
                set.properties = properties;
            }
            if let Some(controls) = tree_undo {
                self.controls = controls;
                self.control_ids = control_ids;
                self.rebuild_names();
            }
            for (control, properties) in self.controls.iter_mut().zip(control_properties) {
                control.properties = properties;
            }
            self.custom = custom;
            self.bindings = bindings;
            self.memory_reads = memory_reads;
            self.clicks = clicks;
            self.focus = focus;
            self.lists = lists;
            self.trees = trees;
            self.ole_fonts = ole_fonts;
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
                    || text_property(object, "readonly").eq_ignore_ascii_case(".T.")
                    || integer_property(object, "readonly") == Some(1)
                {
                    return Err(format!("control {control} is disabled or read-only"));
                }
                let class = object.base_class.to_ascii_lowercase();
                match (class.as_str(), value) {
                    ("textbox" | "editbox", FormValue::Character(_)) => {}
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
                let receiver = self.receiver(Some(index));
                if class != "optionbutton"
                    || !self.choose_group_button(index)?
                    || self.field_bound(index)
                {
                    let mut value = value.clone();
                    if !self.field_bound(index)
                        && let FormValue::Logical(checked) = value
                        && matches!(self.property(receiver, "Value")?, FormValue::Number(_))
                    {
                        value = FormValue::Number(f64::from(u8::from(checked)));
                    }
                    self.set_input_value(index, value)?;
                }
                let group = self
                    .container_parent(index)
                    .filter(|&group| {
                        self.controls[group]
                            .base_class
                            .eq_ignore_ascii_case("optiongroup")
                    })
                    .map(|group| self.receiver(Some(group)));
                self.dispatch(index, "InteractiveChange")?;
                if matches!(class.as_str(), "checkbox" | "optionbutton")
                    && let Some(index) = self.control_index(receiver)
                {
                    self.dispatch(index, "Click")?;
                }
                if class == "optionbutton"
                    && let Some(group) = group.and_then(|group| self.control_index(group))
                {
                    self.dispatch(group, "InteractiveChange")?;
                }
                Ok(format!("input:{control}"))
            }
        }
    }

    fn new(
        form: Object,
        formset: Option<Object>,
        mut controls: Vec<Object>,
        cursors: Vec<LoadedBinding>,
        initial_alias: Option<String>,
        execution: Rc<RefCell<FormExecution>>,
    ) -> Result<(Self, Vec<FormBinding>), String> {
        if controls.len() > MAX_CONTROLS {
            return Err("form session control limit exceeded".into());
        }
        initialize_control_dates(&mut controls)?;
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

        let data = if loaded_private_session(&form) {
            DataSession::default()
        } else {
            execution.borrow().data_session()
        };
        let work_areas = data.open_work_areas();
        let control_alias = alias.as_deref().or_else(|| {
            work_areas
                .iter()
                .find(|area| area.selected)
                .map(|area| area.alias.as_str())
        });
        let mut names = HashMap::new();
        let mut bindings = BTreeMap::new();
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
            if let Some(binding) = binding_source(source, control_alias, index, |alias, field| {
                if let Some((alias, table)) = tables
                    .iter()
                    .find(|(name, _)| name.eq_ignore_ascii_case(alias))
                {
                    return field_named(table, field)
                        .map(|field| ((*alias).clone(), field.name.clone()));
                }
                let area = work_areas
                    .iter()
                    .find(|area| area.alias.eq_ignore_ascii_case(alias))?;
                field_named(&area.table, field)
                    .map(|field| (area.alias.clone(), field.name.clone()))
            })? {
                bindings.insert(index, binding);
            }
        }
        let memory_reads = memory_reads(&bindings)?;
        let mut opened = Vec::new();
        let result = (|| {
            for (cursor, (_, table)) in cursors.iter().zip(tables) {
                opened.push(data.bind_for_form_cursor(
                    &cursor.alias,
                    &cursor.bytes,
                    table,
                    cursor.path.clone(),
                    cursor.memo.clone(),
                )?);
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
            .filter_map(|cursor| Some((cursor.alias.to_ascii_lowercase(), cursor.memo?)))
            .collect();
        let control_ids: Vec<_> = (0..controls.len()).collect();
        let next_control_id = controls.len();
        let custom = std::iter::once((None, &form))
            .chain(formset.as_ref().map(|set| (FORMSET.0, set)))
            .chain(
                controls
                    .iter()
                    .enumerate()
                    .map(|(index, control)| (Some(index), control)),
            )
            .filter_map(|(id, object)| {
                let properties = CustomProperties::from_object(object);
                (!properties.values.is_empty()).then_some((id, properties))
            })
            .collect();
        let mut session = Self {
            identity: Arc::new(()),
            form,
            formset,
            source_path: None,
            controls,
            control_ids,
            tree_undo: None,
            applying_action: false,
            next_control_id,
            custom,
            classes: DynamicClasses::default(),
            focus: None,
            names,
            data,
            bindings,
            memos,
            memory_reads,
            memory_transfer: false,
            pending_memory: BTreeMap::new(),
            lists: Lists::new(),
            trees: Trees::new(),
            ole_fonts: BTreeMap::new(),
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
            session
                .lists
                .insert(control.name.clone(), initial_list(control));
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
                    self.compile_event(self.receiver(Some(index)), "Click")
                        .ok()
                        .flatten()
                })
                .flatten()
                .map(|program| (self.control_ids[index], Rc::new(program)))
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
        let mut memo_reads = Vec::new();
        for (&id, binding) in &self.bindings {
            let Binding::Field { alias, field } = binding else {
                continue;
            };
            let value = snapshots
                .get(alias)
                .and_then(|(table, position)| {
                    let field = field_named(table, field)?;
                    let record = table.record(*position)?;
                    if field.kind == b'M'
                        && let Ok(Value::Bytes(pointer)) = record.value(field)
                    {
                        let memo =
                            forms::cursor_memo(self.memo(alias), pointer, MAX_CONTROL_TEXT_BYTES);
                        if memo.is_none()
                            && field.flags() & 4 == 0
                            && member_name(alias)
                            && member_name(&field.name)
                        {
                            memo_reads.push((id, alias, &field.name));
                        }
                        return Some(FormValue::Character(memo.unwrap_or_default().into()));
                    }
                    field_value(&record, field, self.memo(alias), MAX_CONTROL_TEXT_BYTES)
                })
                .unwrap_or(FormValue::Null);
            let index = self
                .control_index(FormObject(Some(id)))
                .expect("bound control exists");
            let control = &mut self.controls[index];
            store_control_value(control, property_literal(value));
            if !matches!(
                BaseControlClass::from_name(&control.base_class),
                Some(
                    BaseControlClass::TextBox
                        | BaseControlClass::EditBox
                        | BaseControlClass::CheckBox
                        | BaseControlClass::OptionButton
                        | BaseControlClass::Spinner
                )
            ) {
                mark_bound_display(control);
            }
        }
        // A cursor can append memo blocks after the form's original FPT was loaded.
        let memo_reads: Vec<_> = memo_reads
            .into_iter()
            .filter_map(|(id, alias, field)| {
                FormMethod::compile(format!(
                    "THIS.{MEMORY_PROPERTY}{id} = LEFT({alias}.{field}, {MAX_CONTROL_TEXT_BYTES})"
                ))
                .ok()
            })
            .collect();
        let execution = Rc::clone(&self.execution);
        if let Ok(mut execution) = execution.try_borrow_mut() {
            self.memory_transfer = true;
            for read in memo_reads {
                let _ = execution.run_method(
                    &read,
                    "ControlSource",
                    None,
                    true,
                    FormObject::ROOT,
                    self,
                );
            }
            self.memory_transfer = false;
            self.read_memory(&mut execution)?;
        }
        self.refresh_lists();
        Ok(())
    }

    fn memo(&self, alias: &str) -> &[u8] {
        self.memos
            .get(&alias.to_ascii_lowercase())
            .map_or(&[], AsRef::as_ref)
    }

    fn field_bound(&self, index: usize) -> bool {
        matches!(
            self.bindings.get(&self.control_ids[index]),
            Some(Binding::Field { .. })
        )
    }

    fn set_input_value(&mut self, index: usize, mut value: FormValue) -> Result<(), String> {
        let id = self.control_ids[index];
        let Some(Binding::Field { alias, field }) = self.bindings.get(&id) else {
            return self.set_property(self.receiver(Some(index)), "Value", value);
        };
        let area = self
            .data
            .open_work_areas()
            .into_iter()
            .find(|area| area.alias.eq_ignore_ascii_case(alias))
            .ok_or("ControlSource table is not open")?;
        if !self
            .data
            .cursor(alias)
            .is_some_and(|(row, _)| row.is_some())
        {
            return Err("ControlSource table has no active record".into());
        }
        let field =
            field_named(&area.table, field).ok_or("ControlSource field is not available")?;
        if !member_name(&field.name) {
            return Err("ControlSource field cannot be edited".into());
        }
        if matches!(field.kind, b'N' | b'F' | b'B' | b'I' | b'Y') {
            value = match value {
                FormValue::Character(text) => FormValue::Number(
                    text.trim()
                        .parse::<f64>()
                        .ok()
                        .filter(|number| number.is_finite())
                        .ok_or("ControlSource field requires a number")?,
                ),
                FormValue::Logical(checked) => FormValue::Number(f64::from(u8::from(checked))),
                value => value,
            };
        }
        let write = FormMethod::compile(format!(
            "LOCAL hwSourceArea, hwSourceValue
hwSourceArea = TRANSFORM(SELECT())
hwSourceValue = THIS.{MEMORY_PROPERTY}{id}
TRY
SELECT {}
REPLACE {} WITH m.hwSourceValue
FINALLY
SELECT &hwSourceArea
ENDTRY",
            area.number, field.name
        ))
        .map_err(|error| runtime_diagnostic(&error))?;
        let execution = Rc::clone(&self.execution);
        self.pending_memory.insert(id, value.clone());
        self.memory_transfer = true;
        let result = execution.borrow_mut().run_method(
            &write,
            "ControlSource",
            None,
            true,
            FormObject::ROOT,
            self,
        );
        self.memory_transfer = false;
        self.pending_memory.remove(&id);
        result.map_err(|error| runtime_diagnostic(&error))?;
        store_control_value(&mut self.controls[index], property_literal(value));
        Ok(())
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
                    let peer = self
                        .control_index(FormObject(Some(peer)))
                        .expect("bound control exists");
                    store_control_value(&mut self.controls[peer], property_literal(value.clone()));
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
            let bound = self.bindings.contains_key(&self.control_ids[index]);
            let control = &mut self.controls[index];
            let list = self.lists.entry(control.name.clone()).or_default();
            if !list.cleared
                && let Some(items) = items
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
                    store_control_value(control, quote(item));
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
                .skip(integer_property(grid, GRID_ROW_OFFSET).unwrap_or(0).max(0) as usize)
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
        store_control_value(object, quote(&value));
        let id = self.control_ids[control];
        if matches!(self.bindings.get(&id), Some(Binding::Memory { .. })) {
            self.pending_memory
                .insert(id, FormValue::Character(value.into()));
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
            let receiver = self.receiver(Some(index));
            let frame = self.receiver(Some(parent));
            if let Some(&previous) = pages.get(previous) {
                self.dispatch(previous, "Deactivate")?;
            }
            let (Some(index), Some(parent)) =
                (self.control_index(receiver), self.control_index(frame))
            else {
                return Ok(());
            };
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
        self.set_input_value(parent, FormValue::Number((choice + 1) as f64))?;
        Ok(true)
    }

    fn dispatch(&mut self, control: usize, event: &str) -> Result<(), String> {
        let receiver = self.receiver(Some(control));
        let program = self.compile_event(receiver, event)?;
        if let Some(program) = program {
            self.execute_method(receiver, event, &program).map(drop)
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
            let path = if parent == FORMSET && object == FormObject::ROOT && receiver != object {
                format!("{}.{name}.{event}", self.form.name)
            } else if parent == FormObject::ROOT || parent == FORMSET {
                format!("{name}.{event}")
            } else if let Some(relative) = name.get(self.object(parent).name.len() + 1..) {
                format!("{relative}.{event}")
            } else {
                break;
            };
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
    ) -> Result<Option<(Method<'_>, FormObject)>, String> {
        for (object, path) in self.event_paths(receiver, event) {
            if let Some(method) = stored_method(self.object(object), &path)? {
                return Ok(Some((method, object)));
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
            .map(|(method, owner)| {
                method.compile(
                    self.method_include_file(receiver, owner),
                    self.formset.is_some(),
                )
            })
            .transpose()
    }

    fn method_include_file(&self, receiver: FormObject, owner: FormObject) -> &str {
        [receiver, owner]
            .into_iter()
            .chain(std::iter::successors(self.parent(receiver), |&object| {
                self.parent(object)
            }))
            .map(|object| self.object(object).include_file.as_str())
            .find(|path| !path.is_empty())
            .unwrap_or_default()
    }

    fn execute_method(
        &mut self,
        receiver: FormObject,
        event: &str,
        program: &FormMethod,
    ) -> Result<bool, String> {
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
        let Some(code) = error
            .code()
            .filter(|_| object_handler && self.contains(receiver))
        else {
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
    fn receiver(&self, index: Option<usize>) -> FormObject {
        FormObject(index.map(|index| self.control_ids[index]))
    }

    fn control_index(&self, object: FormObject) -> Option<usize> {
        let id = object.0?;
        self.control_ids
            .iter()
            .position(|&candidate| candidate == id)
    }

    fn ole_font_owner_index(&self, object: FormObject) -> Option<usize> {
        self.control_index(FormObject(Some(ole_font_owner(object)?)))
            .filter(|&index| is_ole_control(&self.controls[index].base_class))
    }

    fn contains(&self, object: FormObject) -> bool {
        object == FormObject::ROOT
            || object == FORMSET && self.formset.is_some()
            || self.control_index(object).is_some()
            || self.ole_font_owner_index(object).is_some()
    }

    fn require_object(&self, object: FormObject) -> Result<(), String> {
        self.contains(object)
            .then_some(())
            .ok_or_else(|| "form control has been removed".into())
    }

    fn object(&self, object: FormObject) -> &Object {
        match object {
            FormObject::ROOT => &self.form,
            FORMSET => self.formset.as_ref().expect("live FormSet"),
            _ => {
                let index = self
                    .control_index(object)
                    .or_else(|| self.ole_font_owner_index(object))
                    .expect("live control or OLE font owner");
                &self.controls[index]
            }
        }
    }

    fn object_mut(&mut self, object: FormObject) -> &mut Object {
        match object {
            FormObject::ROOT => &mut self.form,
            FORMSET => self.formset.as_mut().expect("live FormSet"),
            _ => {
                let index = self.control_index(object).expect("live control");
                &mut self.controls[index]
            }
        }
    }

    fn record_tree_edit(&mut self) {
        if self.applying_action && self.tree_undo.is_none() {
            self.tree_undo = Some(self.controls.clone());
        }
    }

    fn rebuild_names(&mut self) {
        self.names = self
            .controls
            .iter()
            .enumerate()
            .map(|(index, control)| (control.name.to_ascii_lowercase(), index))
            .collect();
    }

    fn children(&self, parent: FormObject) -> impl Iterator<Item = FormObject> + '_ {
        self.collection(parent, ChildCollection::Controls)
    }

    fn collection(
        &self,
        parent: FormObject,
        collection: ChildCollection,
    ) -> impl Iterator<Item = FormObject> + '_ {
        (parent == FORMSET && self.formset.is_some() && collection.includes(&self.form))
            .then_some(FormObject::ROOT)
            .into_iter()
            .chain(
                self.controls
                    .iter()
                    .enumerate()
                    .filter(move |(index, control)| {
                        self.parent_of_index(*index) == Some(parent) && collection.includes(control)
                    })
                    .map(|(index, _)| self.receiver(Some(index))),
            )
    }

    fn descendants(&self, parent: FormObject) -> Vec<FormObject> {
        let mut descendants = Vec::new();
        let mut pending: Vec<_> = self.children(parent).collect();
        while let Some(child) = pending.pop() {
            descendants.push(child);
            pending.extend(self.children(child));
        }
        descendants
    }

    fn property_fallback(&self, object: &Object, name: &str) -> Result<FormValue, String> {
        if let Some(raw) = object.properties.get(name) {
            return Ok(stored_property_value(name, raw));
        }
        if let Some(value) = runtime_default(&object.base_class, name) {
            return Ok(default_value(value));
        }
        match name {
            "enabledisableoninit" => Ok(FormValue::Logical(false)),
            "skiptable" => Ok(FormValue::Character("".into())),
            _ if is_ole_control(&object.base_class) => Ok(FormValue::Null),
            _ => Err(format!("unknown form property {}.{name}", object.name)),
        }
    }

    fn set_visibility(&mut self, object: FormObject, visible: bool) -> Result<(), String> {
        if object == FORMSET {
            let forms: Vec<_> = self
                .children(object)
                .filter(|&child| self.object(child).base_class.eq_ignore_ascii_case("form"))
                .collect();
            for form in forms {
                self.set_property(form, "visible", FormValue::Logical(visible))?;
            }
        }
        self.set_property(object, "visible", FormValue::Logical(visible))
    }

    fn set_geometry<'a>(
        &mut self,
        receiver: FormObject,
        values: impl IntoIterator<Item = (&'a str, &'a FormValue)>,
    ) -> Result<(), String> {
        let original = geometry(self.object(receiver));
        let parent = self
            .parent(receiver)
            .filter(|&parent| !matches!(parent, FormObject::ROOT | FORMSET));
        let updates = values
            .into_iter()
            .map(|(name, value)| {
                if !standard_member(self.object(receiver), name)
                    && !self.object(receiver).properties.contains_key(name)
                {
                    return Err(format!("unsupported writable form property {name}"));
                }
                let coordinate = form_integer(value)
                    .filter(|value| (-16384..=16384).contains(value))
                    .ok_or_else(|| format!("{name} requires a bounded integer coordinate"))?;
                let offset = parent
                    .filter(|_| matches!(name, "left" | "top"))
                    .and_then(|parent| integer_property(self.object(parent), name))
                    .unwrap_or(0);
                let absolute = coordinate
                    .checked_add(offset)
                    .ok_or("control coordinate overflow")?;
                Ok((name.to_owned(), absolute.to_string()))
            })
            .collect::<Result<Vec<_>, String>>()?;
        self.object_mut(receiver).properties.extend(updates);
        self.resize_children(receiver, original);
        Ok(())
    }

    fn rename(&mut self, object: FormObject, name: &str) -> Result<(), String> {
        if !member_name(name) {
            return Err(format!("invalid control name {name}"));
        }
        let old = self.object(object).name.clone();
        if matches!(object, FormObject::ROOT | FORMSET) {
            if self.names.contains_key(&name.to_ascii_lowercase()) {
                return Err(format!("duplicate control {name}"));
            }
            self.record_tree_edit();
            for control in &mut self.controls {
                if control.parent.eq_ignore_ascii_case(&old) {
                    control.parent = name.into();
                }
            }
            self.object_mut(object).name = name.into();
            if object == FORMSET {
                self.form.parent = name.into();
            }
            return Ok(());
        }
        let new = old
            .rsplit_once('.')
            .map_or_else(|| name.to_owned(), |(parent, _)| format!("{parent}.{name}"));
        let indices: Vec<_> = std::iter::once(object)
            .chain(self.descendants(object))
            .filter_map(|child| self.control_index(child))
            .collect();
        for &index in &indices {
            let path = &self.controls[index].name;
            let target = format!("{new}{}", &path[old.len()..]);
            if self.index(&target).is_ok_and(|other| other != index) {
                return Err(format!("duplicate control {target}"));
            }
        }
        self.record_tree_edit();
        for index in indices {
            let control = &mut self.controls[index];
            let target = format!("{new}{}", &control.name[old.len()..]);
            if let Some(list) = self.lists.remove(&control.name) {
                self.lists.insert(target.clone(), list);
            }
            if let Some(nodes) = self.trees.remove(&control.name) {
                self.trees.insert(target.clone(), nodes);
            }
            if !control.name.eq_ignore_ascii_case(&old) {
                control.parent = format!("{new}{}", &control.parent[old.len()..]);
            }
            control.name = target;
        }
        self.rebuild_names();
        Ok(())
    }

    fn set_list_index(&mut self, object: FormObject, value: FormValue) -> Result<(), String> {
        let index = self
            .control_index(object)
            .ok_or("ListIndex requires a list control")?;
        let FormValue::Number(choice) = value else {
            return Err("ListIndex requires a numeric index".into());
        };
        if choice.fract() != 0.0 || !(0.0..=MAX_LIST_ITEMS as f64).contains(&choice) {
            return Err("ListIndex is out of range".into());
        }
        let list = self
            .lists
            .get_mut(&self.controls[index].name)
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
        self.set_property(object, "Value", FormValue::Character("".into()))
    }

    #[allow(dead_code, reason = "used by the indexed FormHost integration")]
    pub(crate) fn list_indexed_property(
        &self,
        object: FormObject,
        name: &str,
        index: usize,
    ) -> Result<Option<FormValue>, String> {
        self.require_object(object)?;
        let Some(control) = self.control_index(object) else {
            return Ok(None);
        };
        let Some(list) = self.lists.get(&self.controls[control].name) else {
            return Ok(None);
        };
        let row = index.checked_sub(1);
        Ok(if name.eq_ignore_ascii_case("selected") {
            Some(FormValue::Logical(row.is_some() && list.selected == row))
        } else if name.eq_ignore_ascii_case("list") {
            let item = row
                .and_then(|row| list.items.get(row))
                .map_or("", String::as_str);
            Some(FormValue::Character(item.into()))
        } else {
            None
        })
    }

    #[allow(dead_code, reason = "used by the indexed FormHost integration")]
    pub(crate) fn set_list_indexed_property(
        &mut self,
        object: FormObject,
        name: &str,
        index: usize,
        value: FormValue,
    ) -> Result<bool, String> {
        self.require_object(object)?;
        let Some(control) = self.control_index(object).filter(|&control| {
            is_list(&self.controls[control]) && name.eq_ignore_ascii_case("selected")
        }) else {
            return Ok(false);
        };
        let FormValue::Logical(selected) = value else {
            return Err("Selected requires a logical value".into());
        };
        let Some(row) = index.checked_sub(1) else {
            return Ok(true);
        };
        let list = self.list_mut(object).expect("live list");
        if selected {
            if row < list.items.len() {
                self.select(control, index)?;
            } else if list.items.is_empty() && index <= MAX_LIST_ITEMS {
                list.pending = Some(index);
            }
        } else {
            let clear_selection = list.selected == Some(row);
            if clear_selection && !self.field_bound(control) {
                self.set_property(object, "Value", FormValue::Character("".into()))?;
            }
            let list = self.list_mut(object).expect("live list");
            if clear_selection {
                list.selected = None;
            }
            if list.pending == Some(index) {
                list.pending = None;
            }
        }
        Ok(true)
    }

    fn add_item(&mut self, object: FormObject, value: &str) -> Result<(), String> {
        let index = self
            .control_index(object)
            .filter(|&index| is_list(&self.controls[index]))
            .ok_or("AddItem requires a list control")?;
        let list = self
            .lists
            .entry(self.controls[index].name.clone())
            .or_default();
        if list.items.len() >= MAX_LIST_ITEMS {
            return Err("form list item limit exceeded".into());
        }
        list.items.push(value.to_owned());
        if let Some(choice) = list.pending.filter(|choice| *choice <= list.items.len()) {
            self.select(index, choice)?;
        }
        Ok(())
    }

    fn clear_list(&mut self, object: FormObject) -> Result<(), String> {
        self.set_property(object, "Value", FormValue::Character("".into()))?;
        self.object_mut(object).properties.remove("displayvalue");
        *self.list_mut(object).expect("live list") = List {
            cleared: true,
            ..List::default()
        };
        Ok(())
    }

    fn list_mut(&mut self, object: FormObject) -> Option<&mut List> {
        let index = self.control_index(object)?;
        self.lists.get_mut(&self.controls[index].name)
    }

    fn add_tree_node(
        &mut self,
        object: FormObject,
        parent: &FormValue,
        key: &str,
        text: &str,
        image: Option<&FormValue>,
    ) -> Result<(), String> {
        let parent_key = match parent {
            FormValue::Character(parent) => parent.as_ref(),
            _ => "",
        };
        let image = match image {
            Some(FormValue::Character(image)) => image.to_string(),
            Some(FormValue::Number(image)) => image.to_string(),
            _ => String::new(),
        };
        if [parent_key, key, text, &image]
            .iter()
            .any(|value| value.len() > MAX_CELL_BYTES)
        {
            return Err("tree node text limit exceeded".into());
        }
        if self.trees.values().map(Vec::len).sum::<usize>() >= MAX_TREE_NODES {
            return Err("tree node limit exceeded".into());
        }
        let name = &self.controls[self.control_index(object).expect("live OLE control")].name;
        self.trees.entry(name.clone()).or_default().push(TreeNode {
            parent_key: parent_key.into(),
            key: key.into(),
            text: text.into(),
            image,
        });
        Ok(())
    }

    fn set_all(
        &mut self,
        object: FormObject,
        property: &str,
        value: &FormValue,
        class: &str,
    ) -> Result<(), String> {
        if !container_class(&self.object(object).base_class) {
            return Err("SetAll requires a container".into());
        }
        for child in self.descendants(object) {
            let control = self.object(child);
            if class.is_empty()
                || control.base_class.eq_ignore_ascii_case(class)
                || control.class.eq_ignore_ascii_case(class)
            {
                // A descendant may lack this property or reject the supplied value.
                let _ = self.set_property(child, property, value.clone());
            }
        }
        Ok(())
    }

    fn add_property(
        &mut self,
        object: FormObject,
        name: &str,
        value: FormValue,
    ) -> Result<(), String> {
        if !member_name(name) {
            return Err(format!("invalid property name {name}"));
        }
        let name = name.to_ascii_lowercase();
        let target = self.object(object);
        if standard_member(target, &name)
            || target.properties.contains_key(&name)
            || self
                .custom
                .get(&object.0)
                .is_some_and(|custom| custom.values.contains_key(&name))
        {
            return self.set_property(object, &name, value);
        }
        if self.child(object, &name).is_some() {
            return Err(format!("duplicate object member {name}"));
        }
        let custom = self.custom.entry(object.0).or_default();
        custom.defaults.insert(name.clone(), value.clone());
        custom.values.insert(name.clone(), value.clone());
        self.object_mut(object)
            .properties
            .insert(name, property_literal(value));
        Ok(())
    }

    fn reset_property(&mut self, object: FormObject, name: &str) -> Result<(), String> {
        let name = name.to_ascii_lowercase();
        if let Some(value) = self
            .custom
            .get(&object.0)
            .and_then(|custom| custom.defaults.get(&name))
        {
            return self.set_property(object, &name, value.clone());
        }
        let control = self.object(object);
        if let Some(value) = control.inherited_property(&name) {
            return self.set_property(object, &name, stored_property_value(&name, value));
        }
        if let Some(default) = runtime_default(&control.base_class, &name) {
            if matches!(
                name.as_str(),
                "left"
                    | "top"
                    | "width"
                    | "height"
                    | "listindex"
                    | "rowsource"
                    | "rowsourcetype"
                    | "controlsource"
            ) {
                return self.set_property(object, &name, default_value(default));
            }
            self.object_mut(object).properties.remove(&name);
            return Ok(());
        }
        if matches!(
            name.as_str(),
            "class" | "baseclass" | "classlibrary" | "parentclass" | "controlcount"
        ) {
            self.object_mut(object).properties.remove(&name);
            return Ok(());
        }
        Err(format!("unknown form property {}.{name}", control.name))
    }

    fn add_object(
        &mut self,
        parent: FormObject,
        name: &str,
        class: &str,
        library: &str,
    ) -> Result<(), String> {
        if !container_class(&self.object(parent).base_class) {
            return Err("AddObject requires a container".into());
        }
        if !member_name(name) || !member_name(class) {
            return Err("invalid object or class name".into());
        }
        if self.child(parent, name).is_some()
            || self.property(parent, name).is_ok()
            || parent == FormObject::ROOT && name.eq_ignore_ascii_case(&self.form.name)
        {
            return Err(format!("duplicate object member {name}"));
        }
        let nested = !matches!(parent, FormObject::ROOT | FORMSET);
        let parent = self.object(parent).clone();
        let controls = self
            .classes
            .instantiate(&parent, name, class, library, nested)?;
        if self.controls.len() + controls.len() > MAX_CONTROLS {
            return Err("form session control limit exceeded".into());
        }
        let mut names = std::collections::HashSet::new();
        for control in &controls {
            if self.index(&control.name).is_ok() || !names.insert(control.name.to_ascii_lowercase())
            {
                return Err(format!("duplicate control {}", control.name));
            }
        }
        let end = self
            .next_control_id
            .checked_add(controls.len())
            .filter(|&end| end < OLE_FONT_HANDLE_BASE)
            .ok_or("form object handle limit exceeded")?;
        let ids = self.next_control_id..end;
        let mut bindings = self.bindings.clone();
        for (id, control) in ids.clone().zip(&controls) {
            if let Some(binding) =
                self.resolve_binding(control, text_property(control, "controlsource"), id)?
            {
                bindings.insert(id, binding);
            }
        }
        self.memory_reads = memory_reads(&bindings)?;
        self.bindings = bindings;
        for (id, control) in ids.clone().zip(&controls) {
            let custom = CustomProperties::from_object(control);
            if !custom.values.is_empty() {
                self.custom.insert(Some(id), custom);
            }
            if is_list(control) {
                self.lists
                    .insert(control.name.clone(), initial_list(control));
            }
        }
        self.record_tree_edit();
        self.next_control_id = end;
        self.control_ids.extend(ids);
        self.controls.extend(controls);
        self.rebuild_names();
        self.prepare_clicks();
        self.refresh()
    }

    fn remove_object(&mut self, parent: FormObject, name: &str) -> Result<(), String> {
        let child = self
            .children(parent)
            .find(|&child| local_name(self.object(child)).eq_ignore_ascii_case(name))
            .ok_or_else(|| format!("unknown child control {name}"))?;
        if child == FormObject::ROOT {
            return Err("cannot remove the primary form".into());
        }
        let removed: std::collections::HashSet<_> = std::iter::once(child)
            .chain(self.descendants(child))
            .filter_map(|object| object.0)
            .collect();
        let mut bindings = self.bindings.clone();
        bindings.retain(|id, _| !removed.contains(id));
        self.memory_reads = memory_reads(&bindings)?;
        self.bindings = bindings;
        self.pending_memory.retain(|id, _| !removed.contains(id));
        self.ole_fonts.retain(|id, _| !removed.contains(id));
        self.record_tree_edit();
        let mut ids = self.control_ids.iter();
        self.controls.retain(|control| {
            let id = *ids.next().expect("control has a handle");
            if removed.contains(&id) {
                self.custom.remove(&Some(id));
                self.clicks.remove(&id);
                self.lists.remove(&control.name);
                self.trees.remove(&control.name);
                false
            } else {
                true
            }
        });
        self.control_ids.retain(|id| !removed.contains(id));
        self.focus = self.focus.filter(|&focus| self.contains(focus));
        self.rebuild_names();
        Ok(())
    }

    fn resolve_binding(
        &self,
        object: &Object,
        source: &str,
        id: usize,
    ) -> Result<Option<Binding>, String> {
        if object.base_class.eq_ignore_ascii_case("grid")
            || object.base_class.eq_ignore_ascii_case("column")
        {
            return Ok(None);
        }
        let areas = self.data.open_work_areas();
        let alias = areas
            .iter()
            .find(|area| area.selected)
            .map(|area| area.alias.as_str())
            .or(self.alias.as_deref());
        binding_source(source, alias, id, |alias, field| {
            let area = areas
                .iter()
                .find(|area| area.alias.eq_ignore_ascii_case(alias))?;
            let field = field_named(&area.table, field)?;
            Some((area.alias.clone(), field.name.clone()))
        })
    }

    fn replace_binding(&mut self, id: usize, binding: Option<Binding>) -> Result<(), String> {
        let mut bindings = self.bindings.clone();
        if let Some(binding) = binding {
            bindings.insert(id, binding);
        } else {
            bindings.remove(&id);
        }
        self.memory_reads = memory_reads(&bindings)?;
        self.bindings = bindings;
        self.pending_memory.remove(&id);
        Ok(())
    }

    fn z_order(&mut self, object: FormObject, order: i32) {
        let Some(index) = self.control_index(object) else {
            return;
        };
        let Some(parent) = self.parent(object) else {
            return;
        };
        let siblings = self
            .children(parent)
            .filter_map(|child| self.control_index(child));
        let target = if order == 0 {
            siblings.last()
        } else {
            siblings.into_iter().next()
        };
        if let Some(target) = target.filter(|&target| target != index) {
            self.record_tree_edit();
            let moved = self.controls.remove(index);
            let id = self.control_ids.remove(index);
            self.controls.insert(target, moved);
            self.control_ids.insert(target, id);
            self.rebuild_names();
        }
    }

    fn autofit(&mut self, object: FormObject) -> Result<(), String> {
        let is_grid = self.object(object).base_class.eq_ignore_ascii_case("grid");
        let grid = if is_grid {
            object
        } else {
            self.parent(object)
                .filter(|&parent| {
                    self.object(object)
                        .base_class
                        .eq_ignore_ascii_case("column")
                        && self.object(parent).base_class.eq_ignore_ascii_case("grid")
                })
                .ok_or("AutoFit requires a grid or column")?
        };
        let data = self.grid(self.object(grid), MAX_GRID_CELLS);
        let columns: Vec<_> = self
            .children(grid)
            .filter(|&column| {
                let column = self.object(column);
                column.base_class.eq_ignore_ascii_case("column") && !is_off(column, "visible")
            })
            .collect();
        for (index, column) in columns.into_iter().enumerate().take(data.headers.len()) {
            if is_grid || column == object {
                let width = std::iter::once(&data.headers[index])
                    .chain(data.rows.iter().map(|row| &row[index]))
                    .map(|value| value.trim_end().chars().count())
                    .max()
                    .unwrap_or(0);
                self.set_property(column, "width", FormValue::Number((width * 8 + 16) as f64))?;
            }
        }
        Ok(())
    }

    fn activate_cell(
        &mut self,
        object: FormObject,
        row: &FormValue,
        column: &FormValue,
    ) -> Result<(), String> {
        if !self.object(object).base_class.eq_ignore_ascii_case("grid") {
            return Err("ActivateCell requires a grid".into());
        }
        let row = form_integer(row).ok_or("invalid grid row")?;
        let column = form_integer(column).ok_or("invalid grid column")?;
        if row <= 0 || !(1..=MAX_GRID_COLUMNS as i32).contains(&column) {
            return Ok(());
        }
        self.focus = Some(object);
        let grid = self.object_mut(object);
        grid.properties.insert("activerow".into(), row.to_string());
        grid.properties
            .insert("activecolumn".into(), column.to_string());
        Ok(())
    }

    fn scroll(&mut self, object: FormObject, direction: &FormValue) -> Result<(), String> {
        let direction = form_integer(direction).ok_or("DoScroll requires a numeric direction")?;
        let target = self.object(object);
        let grid = target.base_class.eq_ignore_ascii_case("grid");
        if object != FormObject::ROOT && !grid {
            return Err("DoScroll requires a form or grid".into());
        }
        // Grid.DoScroll uses the eight arrow/page directions in the published interface.
        // https://hackfox.github.io/section4/s4g552.html
        let page_rows = if grid {
            let height = geometry(target).3;
            let header = integer_property(target, "headerheight").unwrap_or(20);
            let row = integer_property(target, "rowheight")
                .filter(|&row| row > 0)
                .unwrap_or(20);
            (height.saturating_sub(header) / row).max(1)
        } else {
            geometry(target).3.max(1)
        };
        let page_columns = (geometry(target).2 / 100).max(1);
        let (vertical, delta) = match direction {
            0 => (true, -1),
            1 => (true, 1),
            2 => (true, -page_rows),
            3 => (true, page_rows),
            4 => (false, -1),
            5 => (false, 1),
            6 => (false, -page_columns),
            7 => (false, page_columns),
            _ => return Ok(()),
        };
        let (property, minimum, maximum) = match (grid, vertical) {
            (true, true) => {
                let source = text_property(target, "recordsource");
                let alias = if source.is_empty() {
                    self.alias.as_deref().unwrap_or("")
                } else {
                    table_alias(source)
                };
                let rows = self
                    .data
                    .cursor(alias)
                    .map_or(0, |(_, rows)| rows.min(MAX_ROW_SCAN));
                (GRID_ROW_OFFSET, 0, rows.saturating_sub(1) as i32)
            }
            (true, false) => ("leftcolumn", 1, MAX_GRID_COLUMNS as i32),
            (false, true) => ("viewporttop", 0, MAX_ROW_SCAN as i32),
            (false, false) => ("viewportleft", 0, MAX_ROW_SCAN as i32),
        };
        let current = integer_property(target, property).unwrap_or(minimum);
        let updated = current.saturating_add(delta).clamp(minimum, maximum);
        self.object_mut(object)
            .properties
            .insert(property.into(), updated.to_string());
        Ok(())
    }

    fn parent_of_index(&self, index: usize) -> Option<FormObject> {
        let parent = &self.controls[index].parent;
        if parent.eq_ignore_ascii_case(&self.form.name) {
            Some(FormObject::ROOT)
        } else if self
            .formset
            .as_ref()
            .is_some_and(|set| parent.eq_ignore_ascii_case(&set.name))
        {
            Some(FORMSET)
        } else {
            self.container_parent(index)
                .map(|index| self.receiver(Some(index)))
        }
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
            let child = self.receiver(Some(index));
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
        let mut object = self.receiver(Some(index));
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
        let receiver = self.receiver(Some(index));
        let program = match self.clicks.get(&self.control_ids[index]) {
            Some(program) => Some(Rc::clone(program)),
            None => self.compile_event(receiver, "Click")?.map(Rc::new),
        };
        let grouped = object.base_class.eq_ignore_ascii_case("commandbutton")
            && self.choose_group_button(index)?;
        if let Some(program) = program {
            self.execute_method(receiver, "Click", &program).map(drop)
        } else if grouped {
            self.dispatch(
                self.container_parent(index).expect("command group exists"),
                "Click",
            )
        } else {
            Ok(())
        }
    }
}

fn local_name(object: &Object) -> &str {
    object.name.rsplit('.').next().unwrap_or(&object.name)
}

fn initial_list(control: &Object) -> List {
    let pending = integer_property(control, "listindex")
        .and_then(|number| usize::try_from(number).ok())
        .filter(|choice| (1..=MAX_LIST_ITEMS).contains(choice));
    List {
        pending,
        ..List::default()
    }
}

fn member_name(name: &str) -> bool {
    !name.contains('.') && forms::method_identifier(name)
}

fn container_class(class: &str) -> bool {
    matches!(
        class.to_ascii_lowercase().as_str(),
        "form"
            | "formset"
            | "container"
            | "control"
            | "toolbar"
            | "pageframe"
            | "page"
            | "grid"
            | "column"
            | "optiongroup"
            | "commandgroup"
            | "dataenvironment"
    )
}

#[derive(Clone, Copy)]
enum ChildCollection {
    Pages,
    Columns,
    Controls,
    Buttons,
}

impl ChildCollection {
    fn indexed(name: &str) -> Option<(Self, &str)> {
        let (collection, index) = name.strip_prefix("__index_")?.split_once('_')?;
        let collection = match collection {
            "pages" => Self::Pages,
            "columns" => Self::Columns,
            "controls" => Self::Controls,
            "buttons" => Self::Buttons,
            _ => return None,
        };
        Some((collection, index))
    }

    fn counted(object: &Object, name: &str) -> Option<Self> {
        let class = &object.base_class;
        match name {
            "pagecount" if class.eq_ignore_ascii_case("pageframe") => Some(Self::Pages),
            "columncount" if class.eq_ignore_ascii_case("grid") => Some(Self::Columns),
            "buttoncount"
                if class.eq_ignore_ascii_case("optiongroup")
                    || class.eq_ignore_ascii_case("commandgroup") =>
            {
                Some(Self::Buttons)
            }
            "controlcount" if container_class(class) => Some(Self::Controls),
            _ => None,
        }
    }

    fn includes(self, object: &Object) -> bool {
        let class = &object.base_class;
        match self {
            Self::Pages => class.eq_ignore_ascii_case("page"),
            Self::Columns => class.eq_ignore_ascii_case("column"),
            Self::Controls => true,
            Self::Buttons => {
                class.eq_ignore_ascii_case("optionbutton")
                    || class.eq_ignore_ascii_case("commandbutton")
            }
        }
    }
}

fn standard_member(object: &Object, name: &str) -> bool {
    matches!(
        name,
        "name" | "class" | "baseclass" | "classlibrary" | "parentclass"
    ) || name == "controlcount" && container_class(&object.base_class)
        || runtime_default(&object.base_class, name).is_some()
}

fn default_value(value: PropertyDefault) -> FormValue {
    match value {
        PropertyDefault::Boolean(value) => FormValue::Logical(value),
        PropertyDefault::Integer(value) => FormValue::Number(f64::from(value)),
        PropertyDefault::Number(value) => FormValue::Number(value),
        PropertyDefault::Text(value) => FormValue::Character(value.into()),
    }
}

fn ole_font_owner(object: FormObject) -> Option<usize> {
    let id = object.0?;
    (OLE_FONT_HANDLE_BASE..usize::MAX)
        .contains(&id)
        .then(|| usize::MAX - 1 - id)
}

fn ole_font_default(name: &str) -> Result<FormValue, String> {
    Ok(match name {
        "name" => FormValue::Character("MS Sans Serif".into()),
        "size" => FormValue::Number(9.0),
        "bold" | "italic" | "underline" | "strikethrough" => FormValue::Logical(false),
        _ => return Err(format!("unknown OLE font property {name}")),
    })
}

fn form_integer(value: &FormValue) -> Option<i32> {
    let FormValue::Number(number) = value else {
        return None;
    };
    (number.fract() == 0.0 && (f64::from(i32::MIN)..=f64::from(i32::MAX)).contains(number))
        .then_some(*number as i32)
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

    fn source_path(&self) -> Option<&str> {
        self.source_path_str()
    }

    fn indexed_property(
        &self,
        object: FormObject,
        name: &str,
        index: usize,
    ) -> Result<Option<FormValue>, String> {
        self.list_indexed_property(object, name, index)
    }

    fn set_indexed_property(
        &mut self,
        object: FormObject,
        name: &str,
        index: usize,
        value: FormValue,
    ) -> Result<bool, String> {
        self.set_list_indexed_property(object, name, index, value)
    }

    fn identity(&self) -> &Arc<()> {
        &self.identity
    }

    fn parent(&self, object: FormObject) -> Option<FormObject> {
        if object == FormObject::ROOT {
            self.formset.as_ref().map(|_| FORMSET)
        } else if let Some(index) = self.ole_font_owner_index(object) {
            Some(self.receiver(Some(index)))
        } else {
            self.parent_of_index(self.control_index(object)?)
        }
    }

    fn child(&self, object: FormObject, name: &str) -> Option<FormObject> {
        if ole_font_owner(object).is_some() {
            return None;
        }
        let name = name.to_ascii_lowercase();
        if let Some((collection, index)) = ChildCollection::indexed(&name) {
            let index = index.parse::<usize>().ok()?.checked_sub(1)?;
            return self.collection(object, collection).nth(index);
        }
        if object == FormObject::ROOT && name == "activecontrol" {
            return self.focus.filter(|&focus| focus != object);
        }
        if object == FORMSET && self.form.name.eq_ignore_ascii_case(&name) {
            return Some(FormObject::ROOT);
        }
        let index = if matches!(object, FormObject::ROOT | FORMSET) {
            self.index(&name).ok()
        } else {
            let parent = self.control_index(object)?;
            self.index(&format!("{}.{name}", self.controls[parent].name))
                .ok()
        };
        if let Some(index) = index {
            let child = self.receiver(Some(index));
            if self.parent(child) == Some(object) {
                return Some(child);
            }
        }
        let target = self.object(object);
        if is_ole_control(&target.base_class) {
            match name.as_str() {
                "font" => {
                    let owner = object.0?;
                    return Some(FormObject(Some(usize::MAX - 1 - owner)));
                }
                "listimages" | "nodes" | "object" => return Some(object),
                _ => {}
            }
        }
        let (collection, index) = if let Some(index) = name.strip_prefix("page") {
            (ChildCollection::Pages, index)
        } else {
            (ChildCollection::Columns, name.strip_prefix("column")?)
        };
        let index = index.parse::<usize>().ok()?.checked_sub(1)?;
        self.collection(object, collection).nth(index)
    }

    fn property(&self, receiver: FormObject, name: &str) -> Result<FormValue, String> {
        self.require_object(receiver)?;
        if self.memory_transfer
            && receiver == FormObject::ROOT
            && let Some(id) = memory_index(name)
        {
            return self
                .pending_memory
                .get(&id)
                .cloned()
                .ok_or_else(|| "missing memory binding value".into());
        }
        let name = name.to_ascii_lowercase();
        if let Some(owner) = ole_font_owner(receiver) {
            return self
                .ole_fonts
                .get(&owner)
                .and_then(|font| font.get(&name))
                .cloned()
                .map_or_else(|| ole_font_default(&name), Ok);
        }
        let object = self.object(receiver);
        if name == "hwnd"
            && let Some(value) = runtime_default(&object.base_class, &name)
        {
            return Ok(default_value(value));
        }
        if let Some(collection) = ChildCollection::counted(object, &name) {
            return Ok(FormValue::Number(
                self.collection(receiver, collection).count() as f64,
            ));
        }
        if let Some(value) = self
            .custom
            .get(&receiver.0)
            .and_then(|custom| custom.values.get(&name))
        {
            return Ok(value.clone());
        }
        let index = self.control_index(receiver);
        let raw = object.properties.get(&name);
        Ok(match name.as_str() {
            "name" => FormValue::Character(local_name(object).into()),
            "activecontrol" if receiver == FormObject::ROOT => FormValue::Null,
            "class" if raw.is_none() => FormValue::Character(object.class.as_str().into()),
            "baseclass" if raw.is_none() => FormValue::Character(object.base_class.as_str().into()),
            "classlibrary" if raw.is_none() => {
                FormValue::Character(object.class_location.as_str().into())
            }
            "parentclass" if raw.is_none() => {
                FormValue::Character(object.base_class.as_str().into())
            }
            "text" | "displayvalue" if is_text_editor(&object.base_class) => editor_text(object),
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
            "left" | "top" if standard_member(object, &name) => {
                let offset = self
                    .parent(receiver)
                    .filter(|&parent| !matches!(parent, FormObject::ROOT | FORMSET))
                    .and_then(|parent| integer_property(self.object(parent), &name))
                    .unwrap_or(0);
                FormValue::Number(f64::from(
                    integer_property(object, &name)
                        .unwrap_or(0)
                        .saturating_sub(offset),
                ))
            }
            "listindex" if is_list(object) => FormValue::Number(
                self.lists
                    .get(&object.name)
                    .and_then(|list| list.selected)
                    .map_or(0, |index| index + 1) as f64,
            ),
            "listcount" if is_list(object) => FormValue::Number(
                self.lists
                    .get(&object.name)
                    .map_or(0, |list| list.items.len()) as f64,
            ),
            "displayvalue" if raw.is_none() && is_list(object) => {
                FormValue::Character(text_property(object, "value").into())
            }
            _ => return self.property_fallback(object, &name),
        })
    }

    fn typed_property(&self, object: FormObject, name: &str) -> Result<FormProperty, String> {
        self.require_object(object)?;
        if ole_font_owner(object).is_some() {
            return self.property(object, name).map(FormProperty::Scalar);
        }
        let target = self.object(object);
        if name.eq_ignore_ascii_case("value")
            && is_text_editor(&target.base_class)
            && let Some(date) = target
                .properties
                .get("value")
                .and_then(|raw| saved_date(raw))
        {
            return Ok(FormProperty::Date(date));
        }
        self.property(object, name).map(FormProperty::Scalar)
    }

    fn set_property(
        &mut self,
        object: FormObject,
        name: &str,
        mut value: FormValue,
    ) -> Result<(), String> {
        self.require_object(object)?;
        let mut name = name.to_ascii_lowercase();
        if let Some(owner) = ole_font_owner(object) {
            let default = ole_font_default(&name)?;
            if std::mem::discriminant(&value) != std::mem::discriminant(&default) {
                return Err(format!("invalid value type for OLE font property {name}"));
            }
            self.ole_fonts.entry(owner).or_default().insert(name, value);
            return Ok(());
        }
        if name == "hwnd" && runtime_default(&self.object(object).base_class, &name).is_some() {
            return Err("hWnd is read-only".into());
        }
        if self.memory_transfer
            && object == FormObject::ROOT
            && let Some(id) = memory_index(&name)
        {
            if let Some(index) = self.control_index(FormObject(Some(id))) {
                store_control_value(&mut self.controls[index], property_literal(value));
            }
            return Ok(());
        }
        if let Some(custom) = self.custom.get_mut(&object.0)
            && let Some(current) = custom.values.get_mut(&name)
        {
            *current = value.clone();
            self.object_mut(object)
                .properties
                .insert(name, property_literal(value));
            return Ok(());
        }
        let target = self.object(object);
        if matches!(name.as_str(), "text" | "displayvalue") && is_text_editor(&target.base_class) {
            if target.base_class.eq_ignore_ascii_case("spinner")
                && let FormValue::Character(text) = &value
            {
                let number = text
                    .trim()
                    .parse::<f64>()
                    .ok()
                    .filter(|number| number.is_finite())
                    .ok_or("Spinner.Text requires numeric text")?;
                value = FormValue::Number(number);
            }
            name = "value".into();
        }
        let index = self.control_index(object);
        if !standard_member(target, &name) {
            if is_ole_control(&target.base_class) {
                self.custom
                    .entry(object.0)
                    .or_default()
                    .values
                    .insert(name.clone(), value.clone());
                self.object_mut(object)
                    .properties
                    .insert(name, property_literal(value));
                return Ok(());
            }
            if !target.properties.contains_key(&name) {
                return Err(format!("unsupported writable form property {name}"));
            }
        }
        match name.as_str() {
            "name" => {
                let FormValue::Character(name) = value else {
                    return Err("Name requires a character value".into());
                };
                return self.rename(object, &name);
            }
            "listindex" if is_list(target) => return self.set_list_index(object, value),
            "enabled" | "visible" if !matches!(value, FormValue::Logical(_)) => {
                return Err(format!("{name} requires a logical value"));
            }
            "windowstate"
                if target.base_class.eq_ignore_ascii_case("form")
                    && !matches!(form_integer(&value), Some(0..=2)) =>
            {
                return Err("WindowState requires an integer between 0 and 2".into());
            }
            "value" if index.is_some_and(|index| self.field_bound(index)) => {
                return Err("cannot write a read-only ControlSource".into());
            }
            "value"
                if target.base_class.eq_ignore_ascii_case("checkbox")
                    && !matches!(
                        value,
                        FormValue::Logical(_)
                            | FormValue::Null
                            | FormValue::Number(0.0 | 1.0 | 2.0)
                    ) =>
            {
                return Err("CheckBox.Value requires a logical, null, or checkbox integer".into());
            }
            "activepage" if target.base_class.eq_ignore_ascii_case("pageframe") => {
                let FormValue::Number(number) = value else {
                    return Err("ActivePage requires a numeric index".into());
                };
                if number.fract() != 0.0 || number < 1.0 || number > self.controls.len() as f64 {
                    return Err("ActivePage is out of range".into());
                }
            }
            "left" | "top" | "width" | "height" => {
                return self.set_geometry(object, [(name.as_str(), &value)]);
            }
            _ => {}
        }
        if name == "controlsource"
            && let Some(id) = object.0
        {
            let source = property_literal(value.clone());
            let binding = self.resolve_binding(target, literal(&source), id)?;
            self.replace_binding(id, binding)?;
        }
        if name == "value"
            && let Some(id) = object.0
            && matches!(self.bindings.get(&id), Some(Binding::Memory { .. }))
        {
            self.pending_memory.insert(id, value.clone());
        }
        let requery = matches!(name.as_str(), "rowsource" | "rowsourcetype");
        let refresh = name == "controlsource";
        let raw = if name.ends_with("color")
            && let Some(color) =
                form_integer(&value).filter(|color| (0..=0xff_ffff).contains(color))
        {
            let [red, green, blue, _] = color.to_le_bytes();
            format!("{red},{green},{blue}")
        } else {
            property_literal(value)
        };
        if name == "value" {
            if let Some(index) = index
                && self.controls[index]
                    .base_class
                    .eq_ignore_ascii_case("combobox")
                && let Some(list) = self.lists.get_mut(&self.controls[index].name)
            {
                list.selected = list.items.iter().position(|item| item == literal(&raw));
                list.pending = None;
            }
            store_control_value(self.object_mut(object), raw);
        } else {
            self.object_mut(object).properties.insert(name, raw);
        }
        if refresh {
            self.refresh()?;
        } else if requery {
            if let Some(list) = self.list_mut(object) {
                list.cleared = false;
            }
            self.refresh_lists();
        }
        Ok(())
    }

    fn method(&mut self, object: FormObject, name: &str) -> Result<Option<FormMethod>, String> {
        self.require_object(object)?;
        if ole_font_owner(object).is_some() {
            return Ok(None);
        }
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
        self.require_object(object)?;
        if ole_font_owner(object).is_some() {
            return Ok(false);
        }
        let base_class = &self.object(object).base_class;
        let ole = is_ole_control(base_class);
        let name = name.to_ascii_uppercase();
        match (name.as_str(), args) {
            ("ADDITEM", [FormValue::Character(value)]) if !ole => self.add_item(object, value)?,
            ("CLEAR", []) if is_list(self.object(object)) => self.clear_list(object)?,
            (
                "NODES_ADD" | "ADD",
                [
                    parent,
                    _relationship,
                    FormValue::Character(key),
                    FormValue::Character(text),
                    rest @ ..,
                ],
            ) if ole => self.add_tree_node(object, parent, key, text, rest.first())?,
            ("NODES_CLEAR" | "CLEAR", []) if ole => {
                let index = self.control_index(object).expect("live OLE control");
                self.trees.remove(&self.controls[index].name);
            }
            ("SETALL", [FormValue::Character(property), value]) => {
                self.set_all(object, property, value, "")?
            }
            (
                "SETALL",
                [
                    FormValue::Character(property),
                    value,
                    FormValue::Character(class),
                ],
            ) => {
                self.set_all(object, property, value, class)?;
            }
            ("REFRESH", _) => self.refresh()?,
            ("REQUERY", []) => {
                if let Some(list) = self.list_mut(object) {
                    list.cleared = false;
                }
                self.refresh()?;
            }
            ("SHOW", []) => self.set_visibility(object, true)?,
            ("SHOW", [style]) if matches!(form_integer(style), Some(0 | 1)) => {
                if matches!(object, FormObject::ROOT | FORMSET) {
                    self.set_property(FormObject::ROOT, "windowtype", style.clone())?;
                }
                self.set_visibility(object, true)?;
            }
            ("HIDE", []) => self.set_visibility(object, false)?,
            ("MOVE", [_, ..]) if args.len() <= 4 => {
                self.set_geometry(
                    object,
                    ["left", "top", "width", "height"].into_iter().zip(args),
                )?;
            }
            ("SETFOCUS", []) => {
                if object == FormObject::ROOT
                    || self
                        .control_index(object)
                        .is_some_and(|index| !self.disabled(index))
                {
                    self.focus = Some(object);
                }
            }
            ("ZORDER", []) => self.z_order(object, 0),
            ("ZORDER", [order]) if matches!(form_integer(order), Some(0 | 1)) => {
                self.z_order(object, form_integer(order).expect("validated order"));
            }
            ("CLS", []) if object == FormObject::ROOT => {
                for property in ["currentx", "currenty"] {
                    self.object_mut(object).properties.remove(property);
                }
            }
            // Rendering reads the live form state on each response.
            ("DRAW", []) if object == FormObject::ROOT => {}
            ("LINE" | "CIRCLE" | "PSET" | "PRINT", _)
                if base_class.eq_ignore_ascii_case("form") => {}
            ("ADDPROPERTY", [FormValue::Character(property)]) => {
                self.add_property(object, property, FormValue::Logical(false))?;
            }
            ("ADDPROPERTY", [FormValue::Character(property), value]) => {
                self.add_property(object, property, value.clone())?
            }
            (
                "ADDOBJECT" | "NEWOBJECT",
                [FormValue::Character(name), FormValue::Character(class)],
            ) => {
                self.add_object(object, name, class, "")?;
            }
            (
                "NEWOBJECT",
                [
                    FormValue::Character(name),
                    FormValue::Character(class),
                    FormValue::Character(library),
                ],
            ) => {
                self.add_object(object, name, class, library)?;
            }
            ("REMOVEOBJECT", [FormValue::Character(name)]) => self.remove_object(object, name)?,
            ("RESETTODEFAULT", [FormValue::Character(property)]) => {
                self.reset_property(object, property)?
            }
            ("AUTOFIT", []) if !ole => self.autofit(object)?,
            ("ACTIVATECELL", [row, column]) if !ole => self.activate_cell(object, row, column)?,
            ("DOSCROLL", [direction]) if !ole => self.scroll(object, direction)?,
            ("RELEASE", []) if matches!(object, FormObject::ROOT | FORMSET) => {
                self.release_requested = !self.closing;
            }
            _ if ole => {}
            (
                "SETALL" | "SHOW" | "MOVE" | "ZORDER" | "ADDPROPERTY" | "ADDOBJECT" | "NEWOBJECT"
                | "REMOVEOBJECT" | "RESETTODEFAULT" | "ACTIVATECELL" | "DOSCROLL",
                _,
            ) => {
                return Err(format!("invalid arguments for {name}"));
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
    id: usize,
    find_field: impl FnOnce(&str, &str) -> Option<(String, String)>,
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
    if !qualifier.is_some_and(|qualifier| qualifier.eq_ignore_ascii_case("m"))
        && let Some(alias) = qualifier.or(initial_alias)
        && let Some((alias, field)) = find_field(alias, field)
    {
        return Ok(Some(Binding::Field { alias, field }));
    }
    if let Some(alias) = qualifier.filter(|alias| !alias.eq_ignore_ascii_case("m")) {
        return Ok(Some(Binding::Field {
            alias: alias.into(),
            field: field.into(),
        }));
    }
    let name = field.to_ascii_lowercase();
    let write = FormMethod::compile(format!(
        "IF INLIST(TYPE('{name}'), 'C', 'N', 'L', 'D', 'T', 'Y', 'X')
m.{name} = THIS.{MEMORY_PROPERTY}{id}
ENDIF"
    ))
    .map_err(|error| runtime_diagnostic(&error))?;
    Ok(Some(Binding::Memory {
        name,
        write: Rc::new(write),
    }))
}

fn memory_reads(bindings: &BTreeMap<usize, Binding>) -> Result<Option<Rc<FormMethod>>, String> {
    use std::fmt::Write as _;
    let mut reads = String::new();
    for (id, binding) in bindings {
        let Binding::Memory { name, .. } = binding else {
            continue;
        };
        writeln!(
            reads,
            "IF INLIST(TYPE('{name}'), 'C', 'N', 'L', 'D', 'T', 'Y', 'X')
THIS.{MEMORY_PROPERTY}{id} = m.{name}
ENDIF"
        )
        .expect("writing to String");
    }
    if reads.is_empty() {
        return Ok(None);
    }
    FormMethod::compile(reads)
        .map(Rc::new)
        .map(Some)
        .map_err(|error| error.to_string())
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
            b'B' => {
                let value = f64::from_le_bytes(bytes.try_into().ok()?);
                return value.is_finite().then_some(FormValue::Number(value));
            }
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

fn editor_text(object: &Object) -> FormValue {
    let raw = ["displayvalue", "text", "value"]
        .into_iter()
        .find_map(|name| object.properties.get(name).map(String::as_str));
    if let Some(text) = raw.and_then(formatted_date) {
        return FormValue::Character(text);
    }
    let text = match raw {
        Some(raw) if raw.eq_ignore_ascii_case(".NULL.") => "",
        Some(raw) => literal(raw),
        None if object.base_class.eq_ignore_ascii_case("spinner") => "0",
        None => "",
    };
    FormValue::Character(text.into())
}

fn initialize_control_dates(controls: &mut [Object]) -> Result<(), String> {
    let mut values = controls
        .iter_mut()
        .filter(|control| control.base_class.eq_ignore_ascii_case("textbox"))
        .filter_map(|control| control.properties.get_mut("value"))
        .filter(|value| {
            value
                .trim_ascii()
                .strip_prefix('(')
                .and_then(|raw| raw.strip_suffix(')'))
                .is_some_and(|raw| raw.trim_ascii().eq_ignore_ascii_case("DATE()"))
        });
    let Some(first) = values.next() else {
        return Ok(());
    };
    let MathDateValue::Date(date) =
        eval_math_date_function("DATE", &[], &mut MathDateContext::default())
            .map_err(|error| error.to_string())?
    else {
        return Err("DATE() did not return a date".into());
    };
    let literal = format!("{{^{:04}-{:02}-{:02}}}", date.year, date.month, date.day);
    for value in std::iter::once(first).chain(values) {
        value.clone_from(&literal);
    }
    Ok(())
}

fn store_control_value(object: &mut Object, value: String) {
    if is_text_editor(&object.base_class) {
        object.properties.remove("text");
        object.properties.remove("displayvalue");
    }
    object.properties.insert("value".into(), value);
}

fn mark_bound_display(control: &mut Object) {
    if control.base_class.eq_ignore_ascii_case("checkbox") {
        control.properties.insert("enabled".into(), ".F.".into());
    } else {
        control.properties.insert("readonly".into(), ".T.".into());
    }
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

fn stored_property_value(name: &str, raw: &str) -> FormValue {
    if name.ends_with("color")
        && let Some(rgb) = rgb_value(raw)
    {
        FormValue::Number(rgb)
    } else if name == "value"
        && let Some(text) = formatted_date(raw)
    {
        FormValue::Character(text)
    } else {
        property_value(raw)
    }
}

fn saved_date(raw: &str) -> Option<VfpDate> {
    let raw = raw.trim_ascii();
    let raw = raw
        .strip_prefix('(')
        .and_then(|text| text.strip_suffix(')'))
        .map_or(raw, str::trim_ascii);
    let text = raw.strip_prefix('{')?.strip_suffix('}')?.trim_ascii();
    if text.is_empty() {
        return Some(VfpDate::BLANK);
    }
    let mut context = MathDateContext::default();
    let text = if let Some(iso) = text.strip_prefix('^') {
        context.date_format = DateFormat::Ymd;
        iso
    } else {
        text
    };
    match eval_math_date_function(
        "CTOD",
        &[MathDateValue::Character(text.into())],
        &mut context,
    ) {
        Ok(MathDateValue::Date(date)) if !date.is_blank() => Some(date),
        _ => None,
    }
}

fn formatted_date(raw: &str) -> Option<Arc<str>> {
    let date = saved_date(raw)?;
    match eval_math_date_function(
        "DTOC",
        &[MathDateValue::Date(date)],
        &mut MathDateContext::default(),
    ) {
        Ok(MathDateValue::Character(text)) => Some(text),
        _ => None,
    }
}

fn rgb_value(raw: &str) -> Option<f64> {
    let raw = if raw
        .get(..4)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("rgb("))
    {
        raw[4..].strip_suffix(')')?
    } else {
        raw
    };
    let (red, remaining) = raw.split_once(',')?;
    let (green, blue) = remaining.split_once(',')?;
    let bytes = [
        red.trim().parse().ok()?,
        green.trim().parse().ok()?,
        blue.trim().parse().ok()?,
        0,
    ];
    Some(f64::from(u32::from_le_bytes(bytes)))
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
            include_file: String::new(),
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
                source_path: None,
                controls,
                bindings: Vec::new(),
                initial_alias: None,
                initializers: Vec::new(),
                classes: DynamicClasses::default(),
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

    #[test]
    fn indexed_list_properties_use_one_based_items_and_sync_selection() {
        let mut session = open(
            object("Demo", "form", "", &[]),
            vec![
                object("Choices", "listbox", "Demo", &[]),
                object("Options", "combobox", "Demo", &[]),
            ],
        );
        let root = FormObject::ROOT;
        for name in ["Choices", "Options"] {
            let list = session.child(root, name).unwrap();
            assert!(
                session
                    .set_list_indexed_property(list, "Selected", 1, FormValue::Logical(true))
                    .unwrap()
            );
            assert!(matches!(
                session.list_indexed_property(list, "Selected", 1),
                Ok(Some(FormValue::Logical(false)))
            ));
            session.add_item(list, "First").unwrap();
            session.add_item(list, "Second").unwrap();
            assert!(matches!(
                session.list_indexed_property(list, "Selected", 1),
                Ok(Some(FormValue::Logical(true)))
            ));
            assert!(
                session
                    .set_list_indexed_property(list, "Selected", 2, FormValue::Logical(true))
                    .unwrap()
            );
            assert!(matches!(
                session.list_indexed_property(list, "Selected", 1),
                Ok(Some(FormValue::Logical(false)))
            ));
            assert!(matches!(
                session.list_indexed_property(list, "Selected", 2),
                Ok(Some(FormValue::Logical(true)))
            ));
            assert!(matches!(
                session.property(list, "Value"),
                Ok(FormValue::Character(value)) if &*value == "Second"
            ));
            for (index, expected) in [(0, ""), (1, "First"), (2, "Second"), (3, "")] {
                assert!(matches!(
                    session.list_indexed_property(list, "List", index),
                    Ok(Some(FormValue::Character(item))) if &*item == expected
                ));
            }
            assert!(
                session
                    .set_list_indexed_property(list, "Selected", 2, FormValue::Logical(false))
                    .unwrap()
            );
            assert!(matches!(
                session.property(list, "ListIndex"),
                Ok(FormValue::Number(0.0))
            ));
        }
        assert!(matches!(
            session.list_indexed_property(root, "Selected", 1),
            Ok(None)
        ));
    }

    #[test]
    fn form_graphics_methods_run_headlessly_and_windowstate_is_writable() {
        let mut session = open(
            object(
                "Demo",
                "form",
                "",
                &[(
                    "Init",
                    "THIS.Line(1, 2, 3, 4)\n\
                     THIS.Circle(10, 15, 5)\n\
                     THIS.frmfd.PSet(20, 30)\n\
                     THIS.frmfd.Print('Hello', 'world')\n\
                     THIS.frmfd.WindowState = 2",
                )],
            ),
            vec![object("frmfd", "form", "Demo", &[])],
        );
        let root = FormObject::ROOT;
        let child = session.child(root, "frmfd").unwrap();
        assert!(session.output().is_empty());
        assert!(matches!(
            session.property(root, "WindowState"),
            Ok(FormValue::Number(0.0))
        ));
        assert!(matches!(
            session.property(child, "WindowState"),
            Ok(FormValue::Number(2.0))
        ));
        assert!(
            session
                .set_property(child, "WindowState", FormValue::Number(1.5))
                .is_err()
        );
    }

    #[test]
    fn textbox_saved_dates_reach_dtoc_as_typed_values() {
        let form = object("Demo", "form", "", &[]);
        let init = [("Init", "? '[' + DTOC(THIS.Value) + ']'")];
        let controls = [
            ("EmptyDate", "{}"),
            ("IsoDate", "{^1996-01-02}"),
            ("LegacyDate", "{01/02/96}"),
        ]
        .into_iter()
        .map(|(name, date)| properties(object(name, "textbox", "Demo", &init), &[("value", date)]))
        .collect();
        let session = open(form, controls);
        assert_eq!(session.source_path_str(), None);
        assert_eq!(
            session.output(),
            "\r\n[  /  /  ]\r\n[01/02/96]\r\n[01/02/96]"
        );
        let iso_date = session.child(FormObject::ROOT, "IsoDate").unwrap();
        assert!(matches!(
            session.property(iso_date, "Text"),
            Ok(FormValue::Character(text)) if &*text == "01/02/96"
        ));
    }

    #[test]
    fn textbox_date_values_are_typed_in_init_and_interactive_change() {
        let mut session = open(
            object("Demo", "form", "", &[]),
            [
                ("Today", " (dAtE()) "),
                ("Blank", "{}"),
                ("GroupedBlank", "({})"),
                ("LeapDay", "{^2024-02-29}"),
            ]
            .into_iter()
            .map(|(name, value)| {
                properties(
                    object(
                        name,
                        "textbox",
                        "Demo",
                        &[
                            ("Init", "THIS.Formatted = DTOC(THIS.Value)"),
                            ("InteractiveChange", "THIS.Formatted = DTOC(THIS.Value, 1)"),
                        ],
                    ),
                    &[("value", value), ("formatted", "''")],
                )
            })
            .collect(),
        );

        for (index, name, expected) in [
            (0, "Today", None),
            (1, "Blank", Some(VfpDate::BLANK)),
            (2, "GroupedBlank", Some(VfpDate::BLANK)),
            (3, "LeapDay", VfpDate::new(2024, 2, 29)),
        ] {
            let receiver = session.child(FormObject::ROOT, name).unwrap();
            let FormProperty::Date(date) = session.typed_property(receiver, "Value").unwrap()
            else {
                panic!("{name}.Value should be a date");
            };
            assert_eq!(date, expected.unwrap_or(date));
            if expected.is_none() {
                assert!(!date.is_blank());
            }
            let mut context = MathDateContext::default();
            let args = [MathDateValue::Date(date), MathDateValue::Number(1.0)];
            let MathDateValue::Character(formatted) =
                eval_math_date_function("DTOC", &args[..1], &mut context).unwrap()
            else {
                panic!("expected formatted date");
            };
            assert!(
                matches!(session.property(receiver, "Formatted"), Ok(FormValue::Character(text)) if text == formatted)
            );
            session.dispatch(index, "InteractiveChange").unwrap();
            let bytes = date.to_prg_bytes().unwrap();
            assert!(
                matches!(session.property(receiver, "Formatted"), Ok(FormValue::Character(text)) if text.as_bytes() == bytes)
            );
        }
    }

    #[test]
    fn clear_resets_both_list_controls_and_keeps_them_empty_until_requery() {
        let mut session = open(
            object("Demo", "form", "", &[]),
            vec![
                properties(
                    object("Combo", "combobox", "Demo", &[]),
                    &[
                        ("rowsourcetype", "1"),
                        ("rowsource", "'one,two'"),
                        ("displayvalue", "'stale'"),
                    ],
                ),
                properties(
                    object("List", "listbox", "Demo", &[]),
                    &[
                        ("rowsourcetype", "1"),
                        ("rowsource", "'one,two'"),
                        ("displayvalue", "'stale'"),
                    ],
                ),
                object(
                    "Empty",
                    "commandbutton",
                    "Demo",
                    &[("Click", "THISFORM.Combo.Clear()\nTHISFORM.List.Clear()")],
                ),
            ],
        );
        for name in ["Combo", "List"] {
            let control = session.child(FormObject::ROOT, name).unwrap();
            session
                .set_list_index(control, FormValue::Number(2.0))
                .unwrap();
            session
                .set_list_index(control, FormValue::Number(3.0))
                .unwrap();
            assert_eq!(session.lists()[name].selected, Some(1));
            assert_eq!(session.lists()[name].pending, Some(3));
        }
        session.apply(&Action::Click("Empty".into())).unwrap();
        for name in ["Combo", "List"] {
            let control = session.child(FormObject::ROOT, name).unwrap();
            let list = &session.lists()[name];
            assert!(list.items.is_empty());
            assert_eq!(list.selected, None);
            assert_eq!(list.pending, None);
            for property in ["ListIndex", "ListCount"] {
                assert!(matches!(
                    session.property(control, property),
                    Ok(FormValue::Number(0.0))
                ));
            }
            for property in ["Value", "DisplayValue"] {
                assert!(
                    matches!(session.property(control, property), Ok(FormValue::Character(text)) if text.is_empty())
                );
            }
            session.add_item(control, "replacement").unwrap();
            session.refresh().unwrap();
            assert_eq!(session.lists()[name].items, ["replacement"]);
            session.native_method(control, "Requery", &[]).unwrap();
            assert_eq!(session.lists()[name].items, ["one", "two"]);
        }
    }

    #[test]
    fn form_and_formset_expose_a_read_only_numeric_window_handle() {
        for class in ["form", "formset"] {
            let mut session = open(
                properties(object("Demo", class, "", &[]), &[("hwnd", "99")]),
                vec![object("Input", "textbox", "Demo", &[])],
            );
            let root = FormObject::ROOT;
            assert!(matches!(
                session.property(root, "hWnd"),
                Ok(FormValue::Number(1.0))
            ));
            assert_eq!(
                session.set_property(root, "hWnd", FormValue::Number(2.0)),
                Err("hWnd is read-only".into())
            );
            let textbox = session.child(root, "Input").unwrap();
            assert!(session.property(textbox, "hWnd").is_err());
        }
    }

    #[test]
    fn indexed_collections_use_live_direct_children_in_order() {
        let mut session = open(
            properties(object("Demo", "form", "", &[]), &[("controlcount", "91")]),
            vec![
                properties(
                    object("Tabs", "pageframe", "Demo", &[]),
                    &[("pagecount", "92")],
                ),
                object("Tabs.Banner", "label", "Tabs", &[]),
                object("Tabs.General", "Page", "Tabs", &[]),
                object("Tabs.General.Nested", "page", "Tabs.General", &[]),
                object("Tabs.Advanced", "page", "Tabs", &[]),
                properties(
                    object("Grid", "grid", "Demo", &[]),
                    &[("columncount", "93")],
                ),
                object("Grid.Status", "column", "Grid", &[]),
                properties(
                    object("Group", "optiongroup", "Demo", &[]),
                    &[("buttoncount", "94")],
                ),
                object("Group.Choice", "optionbutton", "Group", &[]),
                object("Group.Confirm", "commandbutton", "Group", &[]),
            ],
        );
        let root = FormObject::ROOT;
        let tabs = session.child(root, "Tabs").unwrap();
        let grid = session.child(root, "Grid").unwrap();
        let group = session.child(root, "Group").unwrap();
        for (parent, lookup, actual) in [
            (tabs, "__INDEX_PAGES_1", "General"),
            (tabs, "__index_pages_2", "Advanced"),
            (tabs, "Page1", "General"),
            (tabs, "__index_controls_1", "Banner"),
            (grid, "__index_columns_1", "Status"),
            (grid, "Column1", "Status"),
            (group, "__index_buttons_1", "Choice"),
            (group, "__index_buttons_2", "Confirm"),
        ] {
            let child = session.child(parent, actual).unwrap();
            assert_eq!(session.child(parent, lookup), Some(child), "{lookup}");
        }
        for lookup in [
            "__index_pages_0",
            "__index_pages_3",
            "__index_pages_x",
            "Page0",
        ] {
            assert_eq!(session.child(tabs, lookup), None, "{lookup}");
        }
        for (parent, prop, expected) in [
            (root, "ControlCount", 3.0),
            (tabs, "PageCount", 2.0),
            (tabs, "ControlCount", 3.0),
            (grid, "ColumnCount", 1.0),
            (group, "ButtonCount", 2.0),
        ] {
            assert!(
                matches!(session.property(parent, prop), Ok(FormValue::Number(n)) if n == expected)
            );
        }
        session.remove_object(tabs, "General").unwrap();
        assert_eq!(
            session.child(tabs, "__index_pages_1"),
            session.child(tabs, "Advanced")
        );
        session.remove_object(tabs, "Advanced").unwrap();
        assert!(matches!(
            session.property(tabs, "PageCount"),
            Ok(FormValue::Number(0.0))
        ));
        assert!(matches!(
            session.property(tabs, "ControlCount"),
            Ok(FormValue::Number(1.0))
        ));
    }

    #[test]
    fn editor_text_and_display_value_follow_value_writes_and_list_selection() {
        let mut session = open(
            object("Demo", "form", "", &[]),
            vec![
                properties(
                    object("Input", "textbox", "Demo", &[]),
                    &[("value", "'first'")],
                ),
                object("Notes", "editbox", "Demo", &[]),
                properties(
                    object("Choices", "combobox", "Demo", &[]),
                    &[
                        ("displayvalue", "'one'"),
                        ("rowsourcetype", "1"),
                        ("rowsource", "'one,two'"),
                    ],
                ),
                object("Qty", "spinner", "Demo", &[]),
            ],
        );
        let root = FormObject::ROOT;
        let input = session.child(root, "Input").unwrap();
        let notes = session.child(root, "Notes").unwrap();
        let choices = session.child(root, "Choices").unwrap();
        let qty = session.child(root, "Qty").unwrap();
        for (object, expected) in [(input, "first"), (notes, ""), (choices, "one"), (qty, "0")] {
            assert!(
                matches!(session.property(object, "Text"), Ok(FormValue::Character(text)) if &*text == expected)
            );
        }
        for object in [input, notes, choices] {
            for property in ["Text", "DisplayValue", "Value"] {
                let expected = format!(" {property}\n");
                session
                    .set_property(
                        object,
                        property,
                        FormValue::Character(expected.as_str().into()),
                    )
                    .unwrap();
                for alias in ["Text", "DisplayValue", "Value"] {
                    assert!(
                        matches!(session.property(object, alias), Ok(FormValue::Character(text)) if text.as_ref() == expected.as_str())
                    );
                }
            }
        }
        session
            .set_property(qty, "Text", FormValue::Character("12.5".into()))
            .unwrap();
        assert!(matches!(
            session.property(qty, "Value"),
            Ok(FormValue::Number(12.5))
        ));
        assert!(
            matches!(session.property(qty, "DisplayValue"), Ok(FormValue::Character(text)) if &*text == "12.5")
        );
        session
            .set_property(choices, "Text", FormValue::Character("one".into()))
            .unwrap();
        assert!(matches!(
            session.property(choices, "ListIndex"),
            Ok(FormValue::Number(1.0))
        ));
        session
            .set_property(choices, "ListIndex", FormValue::Number(2.0))
            .unwrap();
        assert!(
            matches!(session.property(choices, "Text"), Ok(FormValue::Character(text)) if &*text == "two")
        );
    }

    #[test]
    fn ole_children_accept_headless_methods_and_preserve_custom_property_types() {
        let mut session = open(
            object(
                "Demo",
                "form",
                "",
                &[(
                    "Init",
                    "? TYPE('THIS.Tabs.TreePage.OleTree'), TYPE('THIS.Tabs.TreePage.OleImages')\n\
                     THIS.Tabs.TreePage.OleTree.Nodes.Clear()\n\
                     THIS.Tabs.TreePage.OleImages.ListImages.Add(1, 'key')\n\
                     THIS.Tabs.TreePage.OleTree.CustomFlag = .T.",
                )],
            ),
            vec![
                object("Tabs", "pageframe", "Demo", &[]),
                object("Tabs.TreePage", "page", "Tabs", &[]),
                object("Tabs.TreePage.OleTree", "olecontrol", "Tabs.TreePage", &[]),
                object(
                    "Tabs.TreePage.OleImages",
                    "oleboundcontrol",
                    "Tabs.TreePage",
                    &[],
                ),
            ],
        );
        let root = FormObject::ROOT;
        let tabs = session.child(root, "Tabs").unwrap();
        let page = session.child(tabs, "TreePage").unwrap();
        let tree = session.child(page, "oleTree").unwrap();
        let images = session.child(page, "oleImages").unwrap();
        assert_eq!(session.output(), "\r\nO O");
        assert_eq!(session.child(tabs, "oleTree"), None);
        assert_eq!(session.parent(tree), Some(page));
        for collection in ["Object", "Nodes", "ListImages"] {
            assert_eq!(session.child(tree, collection), Some(tree));
            assert_eq!(session.child(images, collection), Some(images));
        }
        assert!(matches!(
            session.property(tree, "customFLAG"),
            Ok(FormValue::Logical(true))
        ));
        assert!(matches!(
            session.property(tree, "UnknownProperty"),
            Ok(FormValue::Null)
        ));
        assert!(session.property(page, "UnknownProperty").is_err());
        session
            .set_property(images, "RuntimeName", FormValue::Character("007".into()))
            .unwrap();
        assert!(
            matches!(session.property(images, "runtimename"), Ok(FormValue::Character(text)) if &*text == "007")
        );
        assert!(session.native_method(images, "ForeignMethod", &[]).unwrap());
        assert!(!session.native_method(page, "ForeignMethod", &[]).unwrap());
    }

    #[test]
    fn ole_font_has_independent_properties_and_rolls_back_failed_edits() {
        let mut session = open(
            object(
                "Demo",
                "form",
                "",
                &[(
                    "Init",
                    "? THIS.oleRTF.Font.Name, ALLTRIM(STR(THIS.oleRTF.Font.Size))\n\
                     THIS.oleRTF.Font.Name = 'Tahoma'\n\
                     THIS.oleRTF.Font.Size = 12.5\n\
                     THIS.oleRTF.Font.Bold = .T.",
                )],
            ),
            vec![
                object("oleRTF", "olecontrol", "Demo", &[]),
                object("Other", "olecontrol", "Demo", &[]),
                object(
                    "Fail",
                    "commandbutton",
                    "Demo",
                    &[("Click", "THISFORM.oleRTF.Font.Name = 'Arial'\nERROR 12")],
                ),
            ],
        );
        assert_eq!(session.output(), "\r\nMS Sans Serif 9");
        let root = FormObject::ROOT;
        let rtf = session.child(root, "oleRTF").unwrap();
        let font = session.child(rtf, "Font").unwrap();
        assert_ne!(font, rtf);
        assert_eq!(session.parent(font), Some(rtf));
        assert_eq!(session.child(font, "Font"), None);
        assert!(
            matches!(session.property(rtf, "Name"), Ok(FormValue::Character(name)) if &*name == "oleRTF")
        );
        assert!(
            matches!(session.property(font, "Name"), Ok(FormValue::Character(name)) if &*name == "Tahoma")
        );
        assert!(matches!(
            session.property(font, "Size"),
            Ok(FormValue::Number(12.5))
        ));
        assert!(matches!(
            session.property(font, "Bold"),
            Ok(FormValue::Logical(true))
        ));
        for name in ["Italic", "Underline", "Strikethrough"] {
            assert!(matches!(
                session.property(font, name),
                Ok(FormValue::Logical(false))
            ));
        }
        let other = session.child(root, "Other").unwrap();
        let other_font = session.child(other, "Font").unwrap();
        assert!(matches!(
            session.property(other_font, "Size"),
            Ok(FormValue::Number(9.0))
        ));
        assert!(session.apply(&Action::Click("Fail".into())).is_err());
        assert!(
            matches!(session.property(font, "Name"), Ok(FormValue::Character(name)) if &*name == "Tahoma")
        );
        session.remove_object(root, "oleRTF").unwrap();
        assert_eq!(session.parent(font), None);
        assert!(session.property(font, "Name").is_err());
    }

    #[test]
    fn tree_nodes_follow_control_names_and_roll_back_on_failed_events() {
        let mut session = open(
            object(
                "Demo",
                "form",
                "",
                &[(
                    "Init",
                    "THIS.Panel.Tree.Object.Nodes.Add(.F., 1, 'root', 'Root')\n\
                     THIS.Panel.Tree.Sorted = .T.",
                )],
            ),
            vec![
                object("Panel", "container", "Demo", &[]),
                object("Panel.Tree", "olecontrol", "Panel", &[]),
                object(
                    "Fail",
                    "commandbutton",
                    "Demo",
                    &[("Click", "THISFORM.Panel.Tree.Nodes.Clear()\nERROR 'Failed'")],
                ),
            ],
        );
        let root = FormObject::ROOT;
        let panel = session.child(root, "Panel").unwrap();
        let tree = session.child(panel, "Tree").unwrap();
        assert!(matches!(
            session.property(tree, "Sorted"),
            Ok(FormValue::Logical(true))
        ));
        assert_eq!(session.trees()["Panel.Tree"][0].parent_key, "");
        assert!(
            session
                .native_method(
                    tree,
                    "nodes_add",
                    &[
                        FormValue::Character("root".into()),
                        FormValue::Number(4.0),
                        FormValue::Character("child".into()),
                        FormValue::Character("Child & more".into()),
                        FormValue::Character("image-key".into()),
                    ]
                )
                .unwrap()
        );
        let child = TreeNode {
            parent_key: "root".into(),
            key: "child".into(),
            text: "Child & more".into(),
            image: "image-key".into(),
        };
        assert!(session.apply(&Action::Click("Fail".into())).is_err());
        assert_eq!(session.trees()["Panel.Tree"][1], child);

        session.rename(panel, "Renamed").unwrap();
        assert!(!session.trees().contains_key("Panel.Tree"));
        assert_eq!(session.trees()["Renamed.Tree"][1], child);
        assert!(session.native_method(tree, "nodes_clear", &[]).unwrap());
        assert!(session.trees().is_empty());
        session
            .add_tree_node(tree, &FormValue::Null, "another", "Another", None)
            .unwrap();
        session.remove_object(panel, "Tree").unwrap();
        assert!(session.trees().is_empty());
    }

    #[test]
    fn tree_nodes_are_bounded_and_clear_recovers_capacity() {
        let mut session = open(
            object("Demo", "form", "", &[]),
            vec![object("Tree", "oleboundcontrol", "Demo", &[])],
        );
        let tree = session.child(FormObject::ROOT, "Tree").unwrap();
        for index in 0..MAX_TREE_NODES {
            session
                .add_tree_node(tree, &FormValue::Null, &index.to_string(), "Node", None)
                .unwrap();
        }
        assert!(
            session
                .add_tree_node(tree, &FormValue::Null, "over", "Overflow", None)
                .is_err()
        );
        assert_eq!(session.trees()["Tree"].len(), MAX_TREE_NODES);
        session.native_method(tree, "Clear", &[]).unwrap();
        session
            .add_tree_node(tree, &FormValue::Null, "new", "New", None)
            .unwrap();
        assert_eq!(session.trees()["Tree"].len(), 1);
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
            memo: Some(memo.into()),
        }
    }

    #[test]
    fn live_inputs_edit_the_bound_record_and_preserve_the_selected_area() {
        let controls = [
            ("Text1", "textbox", "customers.name"),
            ("Edit1", "editbox", "customers.notes"),
            ("Check1", "checkbox", "customers.ready"),
            ("Spin1", "spinner", "customers.count"),
            ("Total", "textbox", "customers.total"),
        ]
        .into_iter()
        .map(|(name, class, source)| {
            let events: &[(&str, &str)] = if class == "checkbox" {
                &[
                    ("InteractiveChange", "? customers.ready"),
                    ("Click", "? THIS.Value"),
                ]
            } else {
                &[]
            };
            properties(
                object(name, class, "Demo", events),
                &[("controlsource", source)],
            )
        })
        .collect();
        let mut session = bound_session(
            object("Demo", "form", "", &[]),
            controls,
            vec![
                customer_cursor("customers", &["Ada", "Grace"]),
                customer_cursor("orders", &["One"]),
            ],
            "orders",
        );
        let memo = "café: \"new\"\nsecond line";
        for (name, value) in [
            ("Text1", FormValue::Character("O'Neil".into())),
            ("Edit1", FormValue::Character(memo.into())),
            ("Spin1", FormValue::Number(7.0)),
            ("Total", FormValue::Character("9.25".into())),
            ("Check1", FormValue::Logical(false)),
        ] {
            session.apply(&Action::Input(name.into(), value)).unwrap();
            assert_eq!(session.data.snapshot().selected.as_deref(), Some("ORDERS"));
        }
        assert_eq!(session.output(), "\r\n.F.\r\n.F.");
        assert_eq!(
            session.controls[0].properties["value"],
            quote("O'Neil      ")
        );
        assert_eq!(session.controls[1].properties["value"], quote(memo));
        assert_eq!(session.controls[2].properties["value"], ".F.");
        assert_eq!(session.controls[3].properties["value"], "7");
        assert_eq!(session.controls[4].properties["value"], "9.25");

        session
            .data
            .move_binding("customers", RecordMove::Next)
            .unwrap();
        session.refresh().unwrap();
        assert_eq!(
            session.controls[0].properties["value"],
            quote("Grace       ")
        );
        assert_eq!(session.controls[1].properties["value"], quote("café & tea"));
        session
            .data
            .move_binding("customers", RecordMove::First)
            .unwrap();
        session.refresh().unwrap();
        assert_eq!(session.controls[1].properties["value"], quote(memo));
    }

    #[test]
    fn live_input_rejects_read_only_bindings_without_changing_the_record() {
        let data = DataSession::default();
        let read_only = customer_cursor("customers", &["Ada"]);
        data.bind("customers", read_only.table().unwrap()).unwrap();
        let mut session = Session::open(
            LoadedForm {
                form: object("Demo", "form", "", &[]),
                formset: None,
                source_path: None,
                controls: vec![properties(
                    object("Text1", "textbox", "Demo", &[]),
                    &[("controlsource", "customers.name")],
                )],
                bindings: vec![customer_cursor("orders", &["One"])],
                initial_alias: Some("orders".into()),
                initializers: Vec::new(),
                classes: DynamicClasses::default(),
            },
            Rc::new(RefCell::new(FormExecution::with_data_session(data))),
        )
        .unwrap();
        let result = session.apply(&Action::Input(
            "Text1".into(),
            FormValue::Character("new".into()),
        ));
        assert!(result.unwrap_err().contains("requires a writable DBF"));
        assert_eq!(
            session.controls[0].properties["value"],
            quote("Ada         ")
        );
        assert_eq!(session.data.snapshot().selected.as_deref(), Some("ORDERS"));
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
                source_path: None,
                controls,
                bindings,
                initial_alias: Some(initial_alias.into()),
                initializers: Vec::new(),
                classes: DynamicClasses::default(),
            },
            Rc::new(RefCell::new(FormExecution::default())),
        )
        .unwrap()
    }

    #[test]
    fn set_all_walks_descendants_and_matches_base_and_custom_class_names() {
        let form = object(
            "Demo",
            "form",
            "",
            &[(
                "Init",
                "THISFORM.SetAll('FontName', 'Tahoma')\nTHISFORM.Box.SetAll('Enabled', .F., 'cOmMaNdBuTtOn')\nTHISFORM.SetAll('Caption', 'Apply', 'SaveButton')\nTHISFORM.SetAll('MissingProperty', 10, '')",
            )],
        );
        let mut save = object("Box.Tabs.Page.Save", "commandbutton", "Box.Tabs.Page", &[]);
        save.class = "SaveButton".into();
        let controls = vec![
            object("Box", "container", "Demo", &[]),
            object("Box.Tabs", "pageframe", "Box", &[]),
            object("Box.Tabs.Page", "page", "Box.Tabs", &[]),
            save,
            object("Box.Clock", "timer", "Box", &[]),
            object("Outside", "commandbutton", "Demo", &[]),
        ];
        let session = open(form, controls);
        let control = |name| session.receiver(Some(session.index(name).unwrap()));
        for name in ["Box.Tabs.Page", "Box.Tabs.Page.Save", "Outside"] {
            assert!(
                matches!(session.property(control(name), "FONTNAME").unwrap(),
                FormValue::Character(value) if &*value == "Tahoma")
            );
        }
        assert!(session.property(control("Box.Clock"), "FontName").is_err());
        assert!(matches!(
            session
                .property(control("Box.Tabs.Page.Save"), "Enabled")
                .unwrap(),
            FormValue::Logical(false)
        ));
        assert!(matches!(
            session.property(control("Outside"), "Enabled").unwrap(),
            FormValue::Logical(true)
        ));
        assert!(
            matches!(session.property(control("Box.Tabs.Page.Save"), "Caption").unwrap(),
            FormValue::Character(value) if &*value == "Apply")
        );
        assert!(
            session
                .property(FormObject::ROOT, "MissingProperty")
                .is_err()
        );
    }

    #[test]
    fn stored_methods_can_add_properties_refresh_and_modify_child_controls() {
        let form = properties(
            object(
                "Demo",
                "form",
                "",
                &[(
                    "Init",
                    "THISFORM.AddProperty('lSetFfcPath')\n? THISFORM.lsetffcpath\nTHISFORM.LSETFFCPATH = .T.\nTHISFORM.AddProperty('cSaveSetPath', 'first')\nTHISFORM.AddProperty('csavesetpath', 'second')\nTHISFORM.Other = 12\nTHISFORM.AddObject('Panel', 'Container')\nTHISFORM.Panel.Move(20, 30, 120, 40)\nTHISFORM.Panel.Show()\nTHISFORM.Panel.AddObject('Text', 'TextBox')\nTHISFORM.Panel.Text.Move(5, 6)\nTHISFORM.Panel.Text.Show()\n? THISFORM.Panel.Text.Visible, THISFORM.Panel.Text.Left, THISFORM.Panel.Text.Top\nTHISFORM.Panel.Text.Hide()\n? THISFORM.Panel.Text.Visible, THISFORM.Panel.ControlCount, THISFORM.Other\nTHISFORM.Panel.RemoveObject('Text')\n? THISFORM.Panel.ControlCount, THISFORM.csavesetpath, THISFORM.lSetFfcPath\nGO BOTTOM\nTHISFORM.Refresh()\n? ALLTRIM(THISFORM.Customer.Value)",
                )],
            ),
            &[("other", "11")],
        );
        let controls = vec![properties(
            object("Customer", "textbox", "Demo", &[]),
            &[("controlsource", "customers.name")],
        )];
        let session = bound_session(
            form,
            controls,
            vec![customer_cursor("customers", &["Ada", "Grace"])],
            "customers",
        );
        assert_eq!(
            session.output(),
            "\r\n.F.\r\n.T. 5 6\r\n.F. 1 12\r\n0 second .T.\r\nGrace"
        );
        assert_eq!(geometry(&session.controls()[1]), (20, 30, 120, 40));
        assert_eq!(session.controls().len(), 2);
    }

    #[test]
    fn removing_or_reordering_children_preserves_live_handles_and_bindings() {
        let form = object("Demo", "form", "", &[]);
        let controls = vec![
            object("First", "container", "Demo", &[]),
            object("First.Child", "label", "First", &[]),
            properties(
                object("Bound", "textbox", "Demo", &[]),
                &[("controlsource", "customers.name")],
            ),
        ];
        let mut session = bound_session(
            form,
            controls,
            vec![customer_cursor("customers", &["Ada", "Grace"])],
            "customers",
        );
        let root = FormObject::ROOT;
        let old = session.child(root, "First").unwrap();
        let bound = session.child(root, "Bound").unwrap();
        session.native_method(old, "ZOrder", &[]).unwrap();
        assert_eq!(session.controls().last().unwrap().name, "First");
        session
            .native_method(
                root,
                "RemoveObject",
                &[FormValue::Character("FIRST".into())],
            )
            .unwrap();
        session
            .native_method(
                root,
                "AddObject",
                &[
                    FormValue::Character("First".into()),
                    FormValue::Character("container".into()),
                ],
            )
            .unwrap();
        assert_ne!(session.child(root, "First"), Some(old));
        assert!(session.property(old, "Visible").is_err());
        assert!(session.child(old, "Child").is_none());
        session
            .data
            .move_binding("customers", RecordMove::Next)
            .unwrap();
        session.native_method(root, "Refresh", &[]).unwrap();
        assert!(
            matches!(session.property(bound, "Value").unwrap(), FormValue::Character(value) if value.trim_end() == "Grace")
        );
    }

    #[test]
    fn standard_properties_and_grid_methods_update_live_state() {
        let form = properties(
            object("Demo", "form", "", &[]),
            &[("backcolor", "17,34,51")],
        );
        let grid = properties(
            object("Customers", "grid", "Demo", &[]),
            &[("recordsource", "customers")],
        );
        let column = properties(
            object("Customers.Name", "column", "Customers", &[]),
            &[("controlsource", "customers.name")],
        );
        let mut session = bound_session(
            form,
            vec![grid, column],
            vec![customer_cursor("customers", &["Ada", "Grace"])],
            "customers",
        );
        let root = FormObject::ROOT;
        let grid = session.child(root, "Customers").unwrap();
        let column = session.child(grid, "Name").unwrap();
        assert!(
            matches!(session.property(root, "BackColor").unwrap(), FormValue::Number(color) if color == f64::from(0x33_2211))
        );
        session
            .set_property(root, "FORECOLOR", FormValue::Number(f64::from(0x56_3412)))
            .unwrap();
        assert_eq!(session.form().properties["forecolor"], "18,52,86");
        session
            .set_property(root, "LockScreen", FormValue::Logical(true))
            .unwrap();
        session
            .native_method(
                root,
                "ResetToDefault",
                &[FormValue::Character("lockscreen".into())],
            )
            .unwrap();
        assert!(matches!(
            session.property(root, "LockScreen").unwrap(),
            FormValue::Logical(false)
        ));
        session
            .set_property(root, "CurrentX", FormValue::Number(12.0))
            .unwrap();
        session.native_method(root, "Cls", &[]).unwrap();
        session.native_method(root, "Draw", &[]).unwrap();
        assert!(matches!(
            session.property(root, "CurrentX").unwrap(),
            FormValue::Number(0.0)
        ));
        session.native_method(grid, "AutoFit", &[]).unwrap();
        assert!(matches!(
            session.property(column, "Width").unwrap(),
            FormValue::Number(56.0)
        ));
        session
            .native_method(
                grid,
                "ActivateCell",
                &[FormValue::Number(2.0), FormValue::Number(1.0)],
            )
            .unwrap();
        assert_eq!(session.child(root, "ActiveControl"), Some(grid));
        assert!(matches!(
            session.property(grid, "ActiveRow").unwrap(),
            FormValue::Number(2.0)
        ));
        session
            .native_method(grid, "DoScroll", &[FormValue::Number(1.0)])
            .unwrap();
        assert_eq!(session.grids()["Customers"].rows, [vec!["Grace"]]);
        assert_eq!(session.record(), Some((1, 2)));
        session.native_method(grid, "Requery", &[]).unwrap();
    }

    #[test]
    fn failed_action_rolls_back_object_tree_and_dynamic_properties() {
        let form = object("Demo", "form", "", &[]);
        let controls = vec![
            object("Original", "label", "Demo", &[]),
            object(
                "Fail",
                "commandbutton",
                "Demo",
                &[(
                    "Click",
                    "THISFORM.AddProperty('Added')\nTHISFORM.RemoveObject('Original')\nTHISFORM.AddObject('New', 'Label')\nERROR 12",
                )],
            ),
        ];
        let mut session = open(form, controls);
        let root = FormObject::ROOT;
        let original = session.child(root, "Original").unwrap();
        assert!(session.apply(&Action::Click("Fail".into())).is_err());
        assert_eq!(session.child(root, "Original"), Some(original));
        assert!(session.child(root, "New").is_none());
        assert!(session.property(root, "Added").is_err());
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
        let existing = customer_cursor("existing", &["Retained"]);
        data.bind("existing", existing.table().unwrap()).unwrap();
        let execution = Rc::new(RefCell::new(FormExecution::with_data_session(data.clone())));
        let result = Session::open(
            LoadedForm {
                form: object(
                    "Demo",
                    "form",
                    "",
                    &[("Init", "IF NOT EMPTY(existing.notes)\nERROR 12\nENDIF")],
                ),
                formset: None,
                source_path: None,
                controls: Vec::new(),
                bindings: vec![
                    existing,
                    customer_cursor("one", &["New"]),
                    customer_cursor("two", &["New"]),
                ],
                initial_alias: Some("one".into()),
                initializers: Vec::new(),
                classes: DynamicClasses::default(),
            },
            execution,
        );
        let Err(error) = result else {
            panic!("expected Init to fail after reading the reused cursor's memo");
        };
        assert!(error.contains("12"), "{error}");
        assert!(data.table("one").is_none());
        assert!(data.table("two").is_none());
        assert_eq!(data.open_work_areas().len(), 1);
        assert!(data.open_work_areas()[0].selected);
        let error = heritage_foxpro::prg::CommandSession::with_data_session(data)
            .execute("? existing.notes", &mut std::io::sink())
            .unwrap_err();
        assert!(error.message().contains("truncated file header"));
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
                trees: session.trees(),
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
