//! Read-only form session with explicitly dispatched, bounded event handlers.

use std::collections::{BTreeMap, HashMap};
use std::io::Write;

use heritage_foxpro::dbf::{Table, Value};
use heritage_foxpro::forms::Object;
use heritage_foxpro::text::decode_windows_1252;

use super::events::{Instruction, body, handler};
use super::navigation::{Condition, Statement, compile};
use crate::output::write_escaped;

const MAX_LIST_ITEMS: usize = 512;
const MAX_CONTROLS: usize = 256;
const MAX_TRACE_BYTES: usize = 8 * 1024 * 1024;

#[derive(Debug)]
pub enum Action {
    Select(String, usize),
    Move(Move),
    Click(String),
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
    pub lists: Lists,
    pub closed: bool,
}

#[derive(Clone, Default)]
pub struct List {
    pub items: Vec<String>,
    pub selected: Option<usize>,
}

pub fn run(
    controls: &mut [Object],
    table: Option<(&str, &Table<'_>)>,
    initializers: &[String],
    actions: &[Action],
    trace: Option<&mut dyn Write>,
) -> Result<RunResult, String> {
    let mut session = Session::open(controls, table, initializers)?;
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
        lists: session.lists,
        closed: session.closed,
    })
}

pub struct Session<'a, 'table> {
    controls: &'a mut [Object],
    names: HashMap<String, usize>,
    table: Option<&'table Table<'table>>,
    bindings: Vec<(usize, usize)>,
    /// Zero-based physical record number, with no record for an empty table.
    position: Option<usize>,
    lists: Lists,
    alias: Option<String>,
    clicks: HashMap<usize, Vec<Statement>>,
    bof: bool,
    closed: bool,
}

impl<'a, 'table> Session<'a, 'table> {
    pub fn open(
        controls: &'a mut [Object],
        input: Option<(&str, &'table Table<'table>)>,
        initializers: &[String],
    ) -> Result<Self, String> {
        let mut session = Self::new(controls, input)?;
        session.refresh()?;
        for name in initializers {
            let index = session.index(name)?;
            session.dispatch(index, "Init")?;
        }
        if session.table.is_some() {
            for index in session.navigator_parents() {
                if let Some(program) = navigation(&session.controls[index], "Init")? {
                    session.execute_method(index, &program)?;
                }
            }
        }
        Ok(session)
    }

    pub fn controls(&self) -> &[Object] {
        self.controls
    }

    pub fn lists(&self) -> &Lists {
        &self.lists
    }

    pub fn record(&self) -> Option<(usize, usize)> {
        self.table.map(|table| {
            (
                self.position.map_or(0, |position| position + 1),
                table.record_count,
            )
        })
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
            .any(|(&index, program)| self.parent(index).is_ok() && moves_record(program))
    }

    pub fn apply(&mut self, action: &Action) -> Result<String, String> {
        if self.closed {
            return Err("the form has been closed".into());
        }
        match action {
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
        controls: &'a mut [Object],
        input: Option<(&str, &'table Table<'table>)>,
    ) -> Result<Self, String> {
        if controls.len() > MAX_CONTROLS {
            return Err("form session control limit exceeded".into());
        }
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
            let (alias, table) =
                input.ok_or_else(|| format!("{} requires a bound table", control.name))?;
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
        let table = input.map(|(_, table)| table);
        let clicks = controls
            .iter()
            .enumerate()
            .filter_map(|(index, object)| {
                if !object.base_class.eq_ignore_ascii_case("commandbutton") {
                    return None;
                }
                navigation(object, "Click")
                    .ok()
                    .flatten()
                    .map(|program| (index, program))
            })
            .collect();
        Ok(Self {
            controls,
            names,
            table,
            bindings,
            position: table.filter(|table| table.record_count > 0).map(|_| 0),
            lists: Lists::new(),
            alias: input.map(|(alias, _)| alias.to_owned()),
            clicks,
            bof: false,
            closed: false,
        })
    }

    fn index(&self, name: &str) -> Result<usize, String> {
        self.names
            .get(&name.to_ascii_lowercase())
            .copied()
            .ok_or_else(|| format!("unknown form control {name}"))
    }

    fn refresh(&mut self) -> Result<(), String> {
        if let Some(table) = self.table {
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
        let table = self.table.ok_or("navigation requires a bound table")?;
        let original = self.position;
        if let Some(position) = self.position {
            let last = table.record_count - 1;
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
        if !object.base_class.eq_ignore_ascii_case("combobox") {
            return Err(format!(
                "event source {} is outside the ComboBox profile",
                object.name
            ));
        }
        if is_disabled(object) && event.eq_ignore_ascii_case("InteractiveChange") {
            return Err(format!("control {} is disabled or hidden", object.name));
        }
        let mut instructions = None;
        for source in method_sources(object) {
            instructions = handler(source, event)
                .map_err(|error| format!("{}.{}: {error}", object.name, event))?;
            if instructions.is_some() {
                break;
            }
        }
        let instructions = instructions
            .ok_or_else(|| format!("{}.{} has no stored handler", object.name, event))?;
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

fn method_sources(object: &Object) -> impl Iterator<Item = &str> {
    std::iter::once(object.methods.as_str())
        .chain(object.inherited_methods.iter().map(String::as_str))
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

impl Session<'_, '_> {
    fn parent(&self, object: usize) -> Result<usize, String> {
        self.index(&self.controls[object].parent)
    }

    fn navigator_parents(&self) -> Vec<usize> {
        let mut parents: Vec<_> = self
            .clicks
            .iter()
            .filter(|(_, program)| moves_record(program))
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
            .table
            .ok_or("navigation requires a bound table")?
            .record_count;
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
                self.table.ok_or("EOF requires a bound table")?;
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
