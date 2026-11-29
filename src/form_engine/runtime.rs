//! Read-only form session with explicitly dispatched, bounded event handlers.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::io::Write;
use std::rc::Rc;

use heritage_foxpro::dbf::Value;
use heritage_foxpro::forms::Object;
use heritage_foxpro::prg::{FormCaptions, FormErrorEvent, FormMethod};
use heritage_foxpro::text::decode_windows_1252;

use super::events::{Instruction, Method, body, handler, method};
use super::navigation::{Condition, Statement, compile};
use crate::application::{
    forms::{LoadedBinding, LoadedForm},
    program::FormExecution,
};
use crate::output::write_escaped;

const MAX_LIST_ITEMS: usize = 512;
const MAX_CONTROLS: usize = 256;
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

#[derive(Clone)]
enum ClickMethod {
    Navigation(Rc<[Statement]>),
    Scalar(Rc<FormMethod>),
}

impl ClickMethod {
    fn moves_record(&self) -> bool {
        matches!(self, Self::Navigation(program) if moves_record(program))
    }
}

pub struct Session {
    form: Object,
    controls: Vec<Object>,
    names: HashMap<String, usize>,
    binding: Option<LoadedBinding>,
    record_count: Option<usize>,
    bindings: Vec<(usize, usize)>,
    /// Zero-based physical record number, with no record for an empty table.
    position: Option<usize>,
    lists: Lists,
    alias: Option<String>,
    clicks: HashMap<usize, ClickMethod>,
    bof: bool,
    closed: bool,
    execution: Rc<RefCell<FormExecution>>,
    output: String,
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
        let mut session = Self::new(form, controls, binding, execution)?;
        session.execution.borrow_mut().begin_action();
        session.refresh()?;
        for name in &initializers {
            if name.eq_ignore_ascii_case(&session.form.name) {
                let program = scalar_method(&session.form, "Init")?
                    .ok_or("Form has no stored Init handler")?;
                session.execute_scalar(None, "Init", &program)?;
            } else {
                let index = session.index(name)?;
                session.dispatch(index, "Init")?;
            }
        }
        let navigator_parents = if session.binding.is_some() {
            session.navigator_parents()
        } else {
            Vec::new()
        };
        for &index in &navigator_parents {
            if let Some(program) = navigation(&session.controls[index], "Init")? {
                session.execute_method(index, &program)?;
            }
        }
        for index in 0..session.controls.len() {
            let object = &session.controls[index];
            if !navigator_parents.contains(&index)
                && !initializers
                    .iter()
                    .any(|name| name.eq_ignore_ascii_case(&object.name))
                && let Ok(Some(program)) = scalar_method(object, "Init")
            {
                session.execute_scalar(Some(index), "Init", &program)?;
            }
        }
        if !initializers
            .iter()
            .any(|name| name.eq_ignore_ascii_case(&session.form.name))
            && let Ok(Some(program)) = scalar_method(&session.form, "Init")
        {
            session.execute_scalar(None, "Init", &program)?;
        }
        session.output = session.execution.borrow().output().into_owned();
        Ok(session)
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
        self.record_count
            .map(|count| (self.position.map_or(0, |position| position + 1), count))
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
        self.clicks
            .iter()
            .any(|(&index, program)| self.parent(index).is_ok() && program.moves_record())
    }

    pub fn output(&self) -> &str {
        &self.output
    }

    pub fn apply(&mut self, action: &Action) -> Result<String, String> {
        if self.closed {
            return Err("the form has been closed".into());
        }
        self.execution.borrow_mut().begin_action();
        let result = self.apply_action(action);
        self.output = self.execution.borrow().output().into_owned();
        result
    }

    fn apply_action(&mut self, action: &Action) -> Result<String, String> {
        match action {
            Action::Close => {
                self.closed = true;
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
    ) -> Result<Self, String> {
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
                .enumerate()
                .filter(|(_, item)| item.name.eq_ignore_ascii_case(field));
            let (field_index, field) = fields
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
            bindings.push((index, field_index));
        }

        let clicks = controls
            .iter()
            .enumerate()
            .filter_map(|(index, object)| {
                if !object.base_class.eq_ignore_ascii_case("commandbutton") {
                    return None;
                }
                let navigation = navigation(object, "Click").ok().flatten();
                if navigation
                    .as_ref()
                    .is_some_and(|program| table.is_some() || !moves_record(program))
                {
                    return navigation
                        .map(|program| (index, ClickMethod::Navigation(program.into())));
                }
                let program = scalar_method(object, "Click")
                    .ok()
                    .flatten()
                    .map(|program| ClickMethod::Scalar(Rc::new(program)))
                    .or_else(|| navigation.map(|program| ClickMethod::Navigation(program.into())));
                program.map(|program| (index, program))
            })
            .collect();
        let record_count = table.as_ref().map(|table| table.record_count);
        let alias = binding.as_ref().map(|binding| binding.alias.clone());
        Ok(Self {
            form,
            controls,
            names,
            binding,
            record_count,
            bindings,
            position: record_count.filter(|count| *count > 0).map(|_| 0),
            lists: Lists::new(),
            alias,
            clicks,
            bof: false,
            closed: false,
            execution,
            output: String::new(),
        })
    }

    fn index(&self, name: &str) -> Result<usize, String> {
        self.names
            .get(&name.to_ascii_lowercase())
            .copied()
            .ok_or_else(|| format!("unknown form control {name}"))
    }

    fn refresh(&mut self) -> Result<(), String> {
        if let Some(binding) = &self.binding {
            let table = binding.table().map_err(|error| error.to_string())?;
            let record = self
                .position
                .and_then(|position| table.records().nth(position));
            let mut values = Vec::with_capacity(self.bindings.len());
            for &(control, field) in &self.bindings {
                let value = record
                    .as_ref()
                    .map(|record| record.value(&table.fields[field]))
                    .transpose()
                    .map_err(|error| error.to_string())?;
                let property = match value {
                    Some(Value::Bytes(bytes)) if table.fields[field].kind == b'C' => {
                        quote(&decode_windows_1252(bytes))
                    }
                    Some(Value::Logical(Some(value))) => if value { ".T." } else { ".F." }.into(),
                    Some(Value::Null) => ".NULL.".into(),
                    Some(_) => {
                        return Err(format!(
                            "unsupported bound value for {}",
                            self.controls[control].name
                        ));
                    }
                    None => String::new(),
                };
                values.push((control, property));
            }
            for (control, property) in values {
                let control = &mut self.controls[control];
                control.properties.insert("value".into(), property);
                if control.base_class.eq_ignore_ascii_case("checkbox") {
                    control.properties.insert("enabled".into(), ".F.".into());
                } else {
                    control.properties.insert("readonly".into(), ".T.".into());
                }
            }
        }
        Ok(())
    }

    fn navigate(&mut self, direction: Move) -> Result<(), String> {
        let count = self
            .record_count
            .ok_or("navigation requires a bound table")?;
        let original = self.position;
        if let Some(position) = self.position {
            let last = count - 1;
            self.position = Some(match direction {
                Move::First => 0,
                Move::Previous => position.saturating_sub(1),
                Move::Next => (position + 1).min(last),
                Move::Last => last,
            });
        }
        if let Err(error) = self.refresh() {
            self.position = original;
            return Err(error);
        }
        Ok(())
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
        let name = self.controls[control].name.clone();
        let list = self.lists.get(&name).cloned();
        let values: Vec<_> = self
            .controls
            .iter()
            .map(|object| object.properties.get("value").cloned())
            .collect();
        self.select(control, choice)?;
        if let Err(error) = self.dispatch(control, "InteractiveChange") {
            for (object, value) in self.controls.iter_mut().zip(values) {
                if let Some(value) = value {
                    object.properties.insert("value".into(), value);
                } else {
                    object.properties.remove("value");
                }
            }
            if let Some(list) = list {
                self.lists.insert(name, list);
            }
            return Err(error);
        }
        Ok(())
    }

    fn dispatch(&mut self, control: usize, event: &str) -> Result<(), String> {
        let object = &self.controls[control];
        if is_disabled(object) && event.eq_ignore_ascii_case("InteractiveChange") {
            return Err(format!("control {} is disabled or hidden", object.name));
        }
        let instructions =
            method_sources(object).find_map(|source| handler(source, event).transpose());
        let instructions = match instructions {
            Some(Ok(instructions)) => instructions,
            Some(Err(error)) => {
                if let Ok(Some(program)) = scalar_method(object, event) {
                    return self.execute_scalar(Some(control), event, &program);
                }
                return Err(format!("{}.{event}: {error}", object.name));
            }
            None => return Err(format!("{}.{event} has no stored handler", object.name)),
        };
        if !object.base_class.eq_ignore_ascii_case("combobox") && !instructions.is_empty() {
            return Err(format!(
                "event source {} is outside the ComboBox profile",
                object.name
            ));
        }
        for instruction in instructions {
            match instruction {
                Instruction::AddItem(value) => {
                    let list = self
                        .lists
                        .entry(self.controls[control].name.clone())
                        .or_default();
                    if list.items.len() >= MAX_LIST_ITEMS {
                        return Err("form list item limit exceeded".into());
                    }
                    list.items.push(value);
                }
                Instruction::ListIndex(index) => self.select(control, index)?,
                Instruction::CopyLiteralValue { control: target } => {
                    let target = self.index(&target)?;
                    if !self.controls[target]
                        .base_class
                        .eq_ignore_ascii_case("checkbox")
                        || self.bindings.iter().any(|&(index, _)| index == target)
                    {
                        return Err("literal change requires an unbound CheckBox".into());
                    }
                    let value = self.controls[control]
                        .properties
                        .get("value")
                        .map_or("", |raw| literal(raw));
                    let supported =
                        match value.to_ascii_uppercase().as_str() {
                            ".T." => ".T.",
                            ".F." => ".F.",
                            ".NULL." => ".NULL.",
                            "0" => "0",
                            "1" => "1",
                            "2" => "2",
                            _ => return Err(
                                "form change requires a logical, null, or checkbox integer literal"
                                    .into(),
                            ),
                        };
                    self.controls[target]
                        .properties
                        .insert("value".into(), supported.into());
                }
            }
        }
        Ok(())
    }

    fn execute_scalar(
        &mut self,
        index: Option<usize>,
        event: &str,
        program: &FormMethod,
    ) -> Result<(), String> {
        let object = index.map_or(&self.form, |index| &self.controls[index]);
        let object_name = object.name.clone();
        let handler = stored_method(object, "Error")
            .map_err(|error| format!("{object_name}.Error: {error}"))?;
        let mut captions = FormCaptions::new(index.is_none());
        let result = self.execution.borrow_mut().run_method(
            program,
            event,
            None,
            handler.is_some(),
            &mut captions,
        );
        if let Err(error) = result {
            let (Some(code), Some(handler)) = (error.code(), handler) else {
                return Err(format!(
                    "{object_name}.{event}: {}",
                    runtime_diagnostic(&error)
                ));
            };
            let (target, handler) =
                self.resolve_error_method(index, handler)
                    .map_err(|failure| {
                        format!("{object_name}.Error could not handle VFP error {code}: {failure}")
                    })?;
            let args = FormErrorEvent {
                code,
                method: event,
                line: error.line(),
            };
            if target == index {
                self.execution
                    .borrow_mut()
                    .run_method(&handler, "Error", Some(args), true, &mut captions)
                    .map_err(|failure| {
                        format!(
                            "{object_name}.Error failed while handling VFP error {code}: {}",
                            runtime_diagnostic(&failure)
                        )
                    })?;
            } else {
                let mut forwarded = FormCaptions::new(target.is_none());
                self.execution
                    .borrow_mut()
                    .run_method(&handler, "Error", Some(args), true, &mut forwarded)
                    .map_err(|failure| {
                        format!(
                            "{object_name}.Error failed while forwarding VFP error {code}: {}",
                            runtime_diagnostic(&failure)
                        )
                    })?;
                self.apply_captions(index, captions);
                self.apply_captions(target, forwarded);
                return Ok(());
            }
        }
        self.apply_captions(index, captions);
        Ok(())
    }

    fn resolve_error_method<'method>(
        &'method self,
        mut index: Option<usize>,
        mut handler: Method<'method>,
    ) -> Result<(Option<usize>, FormMethod), String> {
        for _ in 0..32 {
            if !forwards_parent_error(&handler) {
                return Ok((index, compile_scalar(handler)?));
            }
            let member = index.ok_or("the root form has no parent Error handler")?;
            let parent = &self.controls[member].parent;
            index = if parent.eq_ignore_ascii_case(&self.form.name) {
                None
            } else {
                Some(self.index(parent)?)
            };
            let object = index.map_or(&self.form, |index| &self.controls[index]);
            handler = stored_method(object, "Error")?
                .ok_or_else(|| format!("{} has no stored Error handler", object.name))?;
        }
        Err("parent Error forwarding limit exceeded".into())
    }

    fn apply_captions(&mut self, index: Option<usize>, captions: FormCaptions) {
        if let Some(value) = captions.control {
            let target = index.map_or(&mut self.form, |index| &mut self.controls[index]);
            target.properties.insert("caption".into(), quote(&value));
        }
        if let Some(value) = captions.form {
            self.form.properties.insert("caption".into(), quote(&value));
        }
    }

    fn snapshot(&self, action: &str, output: &mut Vec<u8>) -> Result<(), String> {
        let recno = self.position.map_or(0, |position| position + 1);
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

fn forwards_parent_error(handler: &Method<'_>) -> bool {
    let [(_, declaration), (_, call)] = handler.lines.as_slice() else {
        return false;
    };
    let comment = |line: &str| line.find("&&").unwrap_or(line.len());
    let declaration = &declaration[..comment(declaration)];
    let Some((keyword, parameters)) = declaration.split_once(char::is_whitespace) else {
        return false;
    };
    if !keyword.eq_ignore_ascii_case("LPARAMETERS") && !keyword.eq_ignore_ascii_case("PARAMETERS") {
        return false;
    }
    let parameters: Vec<_> = parameters.split(',').map(str::trim_ascii).collect();
    if parameters.len() != 3
        || parameters.iter().any(|parameter| {
            parameter.is_empty()
                || !parameter
                    .bytes()
                    .all(|ch| ch.is_ascii_alphanumeric() || ch == b'_')
        })
    {
        return false;
    }
    let call: String = call[..comment(call)]
        .chars()
        .filter(|ch| !ch.is_ascii_whitespace())
        .collect();
    call.eq_ignore_ascii_case(&format!("THIS.Parent.Error({})", parameters.join(",")))
}

fn scalar_method(object: &Object, event: &str) -> Result<Option<FormMethod>, String> {
    stored_method(object, event)?
        .map(compile_scalar)
        .transpose()
}

fn compile_scalar(method: Method<'_>) -> Result<FormMethod, String> {
    let mut script = String::new();
    let mut line = method.declaration + 1;
    for (number, text) in method.lines {
        if script
            .len()
            .saturating_add(number - line)
            .saturating_add(text.len())
            >= 64 * 1024
        {
            return Err("scalar form method source limit exceeded".into());
        }
        for _ in line..number {
            script.push('\n');
        }
        script.push_str(text);
        script.push('\n');
        line = number + 1;
    }
    FormMethod::compile(script).map_err(|error| error.to_string())
}

fn navigation(object: &Object, method: &str) -> Result<Option<Vec<Statement>>, String> {
    for source in method_sources(object) {
        if let Some(lines) = body(source, method)? {
            let text: Vec<_> = lines.iter().map(|&(_, line)| line).collect();
            return compile(&text)
                .map(Some)
                .map_err(|error| format!("{}.{method}: {error}", object.name));
        }
    }
    Ok(None)
}

impl Session {
    fn parent(&self, object: usize) -> Result<usize, String> {
        self.index(&self.controls[object].parent)
    }

    fn navigator_parents(&self) -> Vec<usize> {
        let mut parents: Vec<_> = self
            .clicks
            .iter()
            .filter(|(_, program)| program.moves_record())
            .filter_map(|(&index, _)| self.parent(index).ok())
            .collect();
        parents.sort_unstable();
        parents.dedup();
        parents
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
        let program = match program {
            ClickMethod::Navigation(program) => program,
            ClickMethod::Scalar(program) => {
                return self.execute_scalar(Some(index), "Click", &program);
            }
        };
        let original = (self.position, self.bof, self.closed);
        let old_properties: Vec<_> = self
            .controls
            .iter()
            .map(|object| object.properties.clone())
            .collect();
        if let Err(error) = self.execute_method(index, &program) {
            (self.position, self.bof, self.closed) = original;
            for (object, properties) in self.controls.iter_mut().zip(old_properties) {
                object.properties = properties;
            }
            return Err(error);
        }
        Ok(())
    }

    fn execute_method(&mut self, index: usize, program: &[Statement]) -> Result<(), String> {
        self.execute_block(index, program, &mut HashMap::new(), 0, &mut 4096)?;
        Ok(())
    }

    fn execute_block(
        &mut self,
        index: usize,
        program: &[Statement],
        locals: &mut HashMap<String, usize>,
        depth: usize,
        fuel: &mut usize,
    ) -> Result<bool, String> {
        if depth >= 32 {
            return Err("form method nesting limit exceeded".into());
        }
        for statement in program {
            *fuel = fuel
                .checked_sub(1)
                .ok_or("form method instruction limit exceeded")?;
            let branch = match statement {
                Statement::If(condition, yes) => {
                    if self.condition(index, condition, locals)? {
                        Some(yes)
                    } else {
                        None
                    }
                }
                Statement::IfElse(condition, yes, no) => {
                    Some(if self.condition(index, condition, locals)? {
                        yes
                    } else {
                        no
                    })
                }
                Statement::Case(cases, otherwise) => {
                    let mut branch = otherwise;
                    for (condition, instructions) in cases {
                        if self.condition(index, condition, locals)? {
                            branch = instructions;
                            break;
                        }
                    }
                    Some(branch)
                }
                Statement::Return => return Ok(true),
                Statement::ReleaseForm => {
                    self.closed = true;
                    return Ok(true);
                }
                Statement::ReleaseFormSet => {
                    return Err("form sets are outside the session profile".into());
                }
                other => {
                    self.execute_command(index, other, locals, depth, fuel)?;
                    None
                }
            };
            if self.closed {
                return Ok(true);
            }
            if let Some(branch) = branch
                && self.execute_block(index, branch, locals, depth + 1, fuel)?
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn execute_command(
        &mut self,
        index: usize,
        statement: &Statement,
        locals: &mut HashMap<String, usize>,
        depth: usize,
        fuel: &mut usize,
    ) -> Result<(), String> {
        match statement {
            Statement::Call { parent, method } => {
                let target = if *parent { self.parent(index)? } else { index };
                let source = navigation(&self.controls[target], method)?.ok_or_else(|| {
                    format!("missing method {method} on {}", self.controls[target].name)
                })?;
                self.execute_block(target, &source, &mut HashMap::new(), depth + 1, fuel)?;
            }
            Statement::GoTop
            | Statement::GoBottom
            | Statement::GoRecord(_)
            | Statement::Skip(_) => {
                self.move_method_pointer(statement, locals)?;
            }
            Statement::Refresh => self.refresh()?,
            Statement::RequireCurrentAlias => {
                let alias = self.control_literal(index, "skiptable");
                if !self
                    .alias
                    .as_ref()
                    .is_some_and(|current| current.eq_ignore_ascii_case(alias))
                {
                    return Err(format!("unbound navigation alias {alias}"));
                }
            }
            Statement::LetRecno(name) => {
                let (_, count) = self.record().ok_or("RECNO requires a bound table")?;
                locals.insert(
                    name.clone(),
                    self.position.map_or(count + 1, |position| position + 1),
                );
            }
            Statement::SetEnabled { child, enabled } => {
                let parent = &self.controls[index].name;
                let targets = if let Some(child) = child {
                    vec![self.index(&format!("{parent}.{child}"))?]
                } else {
                    self.controls
                        .iter()
                        .enumerate()
                        .filter(|(_, object)| object.parent.eq_ignore_ascii_case(parent))
                        .map(|(index, _)| index)
                        .collect()
                };
                for target in targets {
                    self.controls[target].properties.insert(
                        "enabled".into(),
                        if *enabled { ".T." } else { ".F." }.into(),
                    );
                }
            }
            _ => return Err("unexpected form control-flow instruction".into()),
        }
        Ok(())
    }

    fn move_method_pointer(
        &mut self,
        statement: &Statement,
        locals: &HashMap<String, usize>,
    ) -> Result<(), String> {
        let count = self
            .record_count
            .ok_or("navigation requires a bound table")?;
        let prior_bof = self.bof;
        self.bof = count == 0;
        self.position = match statement {
            Statement::GoTop => (count > 0).then_some(0),
            Statement::GoBottom => count.checked_sub(1),
            Statement::GoRecord(name) => {
                let record = local(locals, name)?;
                Some(
                    record
                        .checked_sub(1)
                        .filter(|&position| position < count)
                        .ok_or("GO record is out of range")?,
                )
            }
            Statement::Skip(1) => self
                .position
                .and_then(|position| (position + 1 < count).then_some(position + 1)),
            Statement::Skip(-1) => {
                self.bof = prior_bof || self.position == Some(0) || count == 0;
                self.position
                    .map(|position| position.saturating_sub(1))
                    .or_else(|| count.checked_sub(1))
            }
            _ => return Err("unsupported navigation operation".into()),
        };
        Ok(())
    }

    fn control_literal(&self, index: usize, property: &str) -> &str {
        self.controls[index]
            .properties
            .get(property)
            .map_or("", |raw| literal(raw))
    }

    fn condition(
        &self,
        index: usize,
        condition: &Condition,
        locals: &HashMap<String, usize>,
    ) -> Result<bool, String> {
        Ok(match condition {
            Condition::Eof => {
                self.record_count.ok_or("EOF requires a bound table")?;
                self.position.is_none()
            }
            Condition::Bof => self.bof,
            Condition::LocalEquals(a, b) => local(locals, a)? == local(locals, b)?,
            Condition::ParentExists => false, // The current form is a top-level Form.
            Condition::HasActiveForm => !self.closed,
            Condition::HasSkipTable => !self.control_literal(index, "skiptable").trim().is_empty(),
            Condition::EnabledOnInit => self
                .control_literal(index, "enabledisableoninit")
                .eq_ignore_ascii_case(".T."),
        })
    }
}

fn local(locals: &HashMap<String, usize>, name: &str) -> Result<usize, String> {
    locals
        .get(name)
        .copied()
        .ok_or_else(|| format!("undefined record variable {name}"))
}

fn moves_record(program: &[Statement]) -> bool {
    program.iter().any(|statement| match statement {
        Statement::GoTop | Statement::GoBottom | Statement::GoRecord(_) | Statement::Skip(_) => {
            true
        }
        Statement::If(_, body) => moves_record(body),
        Statement::IfElse(_, yes, no) => moves_record(yes) || moves_record(no),
        Statement::Case(cases, other) => {
            moves_record(other) || cases.iter().any(|(_, body)| moves_record(body))
        }
        _ => false,
    })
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
