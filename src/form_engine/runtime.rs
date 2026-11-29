//! Read-only form sessions backed by the shared data session and PRG executor.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::io::Write;
use std::rc::Rc;
use std::sync::{Arc, Weak};

use heritage_foxpro::data_session::{DataSession, FormBinding, RecordMove};
use heritage_foxpro::dbf::{Table, Value};
use heritage_foxpro::forms::Object;
use heritage_foxpro::prg::{FormErrorEvent, FormHost, FormMethod, FormObject, FormValue};
use heritage_foxpro::text::decode_windows_1252;

use super::events::{Method, method};
use crate::application::{
    forms::{LoadedBinding, LoadedForm},
    program::FormExecution,
};
use crate::output::write_escaped;

const MAX_LIST_ITEMS: usize = 512;
const MAX_CONTROLS: usize = 256;
const MAX_METHOD_LOOKUP_BYTES: usize = 16 * 1024 * 1024;
const MAX_TRACE_BYTES: usize = 8 * 1024 * 1024;

#[derive(Debug)]
pub enum Action {
    Select(String, usize),
    Move(Move),
    Click(String),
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
}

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

pub struct Session {
    identity: Arc<()>,
    form: Object,
    controls: Vec<Object>,
    names: HashMap<String, usize>,
    data: DataSession,
    bindings: Vec<(usize, String, u8)>,
    bound_record: Option<(Weak<Table<'static>>, usize)>,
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

impl Session {
    pub fn open(
        prepared: LoadedForm,
        execution: Rc<RefCell<FormExecution>>,
    ) -> Result<Self, String> {
        let LoadedForm {
            form,
            controls,
            binding,
            initializers,
        } = prepared;
        let (mut session, binding) = Self::new(form, controls, binding, execution)?;
        session.execution.borrow_mut().begin_action();
        let result = session.open_lifecycle(&initializers);
        if !matches!(result, Ok(true)) {
            if let Some(binding) = binding {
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
            if compile_method(self.object(FormObject(index)), "Init")?.is_none() {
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
        Ok(true)
    }

    fn lifecycle(&mut self, index: Option<usize>, event: &str) -> Result<bool, String> {
        let object = self.object(FormObject(index));
        let program = compile_method(object, event)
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
            .filter(|(index, _)| self.clicks.contains_key(index))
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
        let bound_record = self.bound_record.clone();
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
            self.bound_record = bound_record;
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
                self.click(index)?;
                Ok(format!("click:{control}"))
            }
        }
    }

    fn new(
        form: Object,
        controls: Vec<Object>,
        binding: Option<LoadedBinding>,
        execution: Rc<RefCell<FormExecution>>,
    ) -> Result<(Self, Option<FormBinding>), String> {
        if controls.len() > MAX_CONTROLS {
            return Err("form session control limit exceeded".into());
        }
        let table = binding
            .as_ref()
            .map(LoadedBinding::table)
            .transpose()
            .map_err(|error| error.to_string())?;
        let mut names = HashMap::new();
        let mut bindings = Vec::new();
        for (index, control) in controls.iter().enumerate() {
            if names
                .insert(control.name.to_ascii_lowercase(), index)
                .is_some()
            {
                return Err(format!("duplicate control {}", control.name));
            }
            let source = control
                .properties
                .get("controlsource")
                .map_or("", |text| literal(text));
            if source.is_empty() {
                continue;
            }
            let table = table
                .as_ref()
                .ok_or_else(|| format!("{} requires a bound table", control.name))?;
            let alias = &binding.as_ref().expect("a table has a binding").alias;
            let (source_alias, field) = source
                .split_once('.')
                .ok_or_else(|| format!("unsupported ControlSource for {}", control.name))?;
            if !source_alias.eq_ignore_ascii_case(alias) {
                return Err(format!("unbound alias {source_alias}"));
            }
            let mut fields = table
                .fields
                .iter()
                .filter(|item| item.name.eq_ignore_ascii_case(field));
            let field = fields
                .next()
                .ok_or_else(|| format!("unknown bound field {field}"))?;
            if fields.next().is_some() {
                return Err(format!("ambiguous bound field {}", field.name));
            }
            match (control.base_class.to_ascii_lowercase().as_str(), field.kind) {
                ("textbox" | "editbox", b'C') | ("checkbox", b'L') => {}
                _ => {
                    return Err(format!(
                        "unsupported ControlSource type for {}",
                        control.name
                    ));
                }
            }
            bindings.push((index, field.name.clone(), field.kind));
        }

        let clicks = controls
            .iter()
            .enumerate()
            .filter_map(|(index, object)| {
                if !object.base_class.eq_ignore_ascii_case("commandbutton") {
                    return None;
                }
                compile_method(object, "Click")
                    .ok()
                    .flatten()
                    .map(|program| (index, Rc::new(program)))
            })
            .collect();
        let data = if loaded_private_session(&form) {
            DataSession::default()
        } else {
            execution.borrow().data_session()
        };
        let (alias, binding) = if let Some((binding, table)) = binding.as_ref().zip(table) {
            let bound = data.bind_for_form(&binding.alias, table, binding.path.clone())?;
            (Some(binding.alias.clone()), Some(bound))
        } else {
            (None, None)
        };
        Ok((
            Self {
                identity: Arc::new(()),
                form,
                controls,
                names,
                data,
                bindings,
                bound_record: None,
                lists: Lists::new(),
                alias,
                clicks,
                closed: false,
                closing: false,
                release_requested: false,
                execution,
                output: String::new(),
                method_lookup_left: MAX_METHOD_LOOKUP_BYTES,
            },
            binding,
        ))
    }

    fn index(&self, name: &str) -> Result<usize, String> {
        self.names
            .get(&name.to_ascii_lowercase())
            .copied()
            .ok_or_else(|| format!("unknown form control {name}"))
    }

    pub fn refresh(&mut self) -> Result<(), String> {
        let Some(alias) = &self.alias else {
            return Ok(());
        };
        let (table, position) = self
            .data
            .record_snapshot(alias)
            .ok_or_else(|| format!("unbound navigation alias {alias}"))?;
        let image = Arc::downgrade(&table);
        if self
            .bound_record
            .as_ref()
            .is_some_and(|(previous, record)| *record == position && previous.ptr_eq(&image))
        {
            return Ok(());
        }
        let record = table.record(position);
        let mut values = Vec::with_capacity(self.bindings.len());
        for (control, name, kind) in &self.bindings {
            let field = table
                .fields
                .iter()
                .find(|field| field.kind == *kind && field.name.eq_ignore_ascii_case(name))
                .ok_or("bound DBF layout changed")?;
            let value = record
                .as_ref()
                .map(|record| record.value(field))
                .transpose()
                .map_err(|error| error.to_string())?;
            let property = match value {
                Some(Value::Bytes(bytes)) if field.kind == b'C' => {
                    quote(&decode_windows_1252(bytes))
                }
                Some(Value::Logical(Some(value))) => if value { ".T." } else { ".F." }.into(),
                Some(Value::Null) => ".NULL.".into(),
                Some(_) => {
                    return Err(format!(
                        "unsupported bound value for {}",
                        self.controls[*control].name
                    ));
                }
                None => String::new(),
            };
            values.push(property);
        }
        self.bound_record = Some((image, position));
        for ((control, _, _), property) in self.bindings.iter().zip(values) {
            let control = &mut self.controls[*control];
            control.properties.insert("value".into(), property);
            if control.base_class.eq_ignore_ascii_case("checkbox") {
                control.properties.insert("enabled".into(), ".F.".into());
            } else {
                control.properties.insert("readonly".into(), ".T.".into());
            }
        }
        Ok(())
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
        let value = list.items.get(index).ok_or_else(invalid)?;
        list.selected = Some(index);
        object.properties.insert("value".into(), quote(value));
        Ok(())
    }

    fn change(&mut self, control: usize, choice: usize) -> Result<(), String> {
        let object = &self.controls[control];
        if is_disabled(object) {
            return Err(format!("control {} is disabled or hidden", object.name));
        }
        self.select(control, choice)?;
        self.dispatch(control, "InteractiveChange")
    }

    fn dispatch(&mut self, control: usize, event: &str) -> Result<(), String> {
        let object = &self.controls[control];
        let program = compile_method(object, event)?
            .ok_or_else(|| format!("{}.{event} has no stored handler", object.name))?;
        self.execute_method(Some(control), event, &program)
            .map(drop)
    }

    fn execute_method(
        &mut self,
        index: Option<usize>,
        event: &str,
        program: &FormMethod,
    ) -> Result<bool, String> {
        if let Some(alias) = &self.alias {
            self.data.select(alias)?;
        }
        let receiver = FormObject(index);
        let object = self.object(receiver);
        let object_name = object.name.clone();
        let object_handler = stored_method(object, "Error")
            .map_err(|error| format!("{object_name}.Error: {error}"))?
            .is_some();
        let execution = Rc::clone(&self.execution);
        let mut execution = execution.borrow_mut();
        let result = execution.run_method(program, event, None, object_handler, receiver, self);
        let error = match result {
            Ok(proceed) => return Ok(proceed),
            Err(error) => error,
        };
        let Some(code) = error.code().filter(|_| object_handler) else {
            return Err(format!(
                "{object_name}.{event}: {}",
                runtime_diagnostic(&error)
            ));
        };
        let handler = compile_method(self.object(receiver), "Error")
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
            && (!event.eq_ignore_ascii_case("Error") || !method.lines.is_empty())
        {
            return Ok(Some(method));
        }
    }
    Ok(None)
}

fn compile_method(object: &Object, event: &str) -> Result<Option<FormMethod>, String> {
    stored_method(object, event)?
        .map(Method::compile)
        .transpose()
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

    fn click(&mut self, index: usize) -> Result<(), String> {
        let object = &self.controls[index];
        if is_disabled(object) {
            return Err(format!("control {} is disabled or hidden", object.name));
        }
        let program = self
            .clicks
            .get(&index)
            .ok_or_else(|| format!("{} has no supported Click handler", object.name))?
            .clone();
        self.execute_method(Some(index), "Click", &program)
            .map(drop)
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
        let object = self.object(object);
        let name = name.to_ascii_lowercase();
        let value = match name.as_str() {
            "windowtype" if object.base_class.eq_ignore_ascii_case("form") => {
                FormValue::Number(f64::from(crate::application::forms::window_type(object)))
            }
            "name" => FormValue::Character(object.name.as_str().into()),
            "listindex" => FormValue::Number(
                self.lists
                    .get(&object.name)
                    .and_then(|list| list.selected)
                    .map_or(0, |index| index + 1) as f64,
            ),
            _ => {
                if let Some(raw) = object.properties.get(&name) {
                    property_value(raw)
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
        match name.as_str() {
            "listindex" => {
                let index = object.0.ok_or("ListIndex requires a list control")?;
                let FormValue::Number(choice) = value else {
                    return Err("ListIndex requires a numeric index".into());
                };
                if choice.fract() != 0.0 || !(0.0..=MAX_LIST_ITEMS as f64).contains(&choice) {
                    return Err("ListIndex is out of range".into());
                }
                if choice == 0.0 {
                    let object = &mut self.controls[index];
                    let list = self
                        .lists
                        .get_mut(&object.name)
                        .ok_or("ListIndex requires a list control")?;
                    list.selected = None;
                    object.properties.insert("value".into(), quote(""));
                    return Ok(());
                }
                return self.select(index, choice as usize);
            }
            "enabled" | "visible" if !matches!(value, FormValue::Logical(_)) => {
                return Err(format!("{name} requires a logical value"));
            }
            "value"
                if object.0.is_some_and(|index| {
                    self.bindings
                        .iter()
                        .any(|(control, _, _)| *control == index)
                }) =>
            {
                return Err("cannot write a read-only ControlSource".into());
            }
            "caption" | "value" | "enabled" | "visible" => {}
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
        self.object_mut(object)
            .properties
            .insert(name, property_literal(value));
        Ok(())
    }

    fn method(&mut self, object: FormObject, name: &str) -> Result<Option<FormMethod>, String> {
        let bytes = method_sources(self.object(object)).map(str::len).sum();
        self.method_lookup_left = self
            .method_lookup_left
            .checked_sub(bytes)
            .ok_or("form method lookup work limit exceeded")?;
        compile_method(self.object(object), name)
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
            }
            ("REFRESH", []) => self.refresh()?,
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
    ["enabled", "visible"].into_iter().any(|key| {
        control.properties.get(key).is_some_and(|value| {
            [".F.", "0"]
                .iter()
                .any(|off| value.eq_ignore_ascii_case(off))
        })
    })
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
                controls,
                binding: None,
                initializers: Vec::new(),
            },
            Rc::new(RefCell::new(FormExecution::default())),
        )
        .unwrap()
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
