//! Read-only form session with explicitly dispatched, bounded event handlers.

use std::collections::{BTreeMap, HashMap};
use std::io::Write;

use heritage_foxpro::dbf::{Table, Value};
use heritage_foxpro::forms::Object;
use heritage_foxpro::text::decode_windows_1252;

use crate::form_events::{Instruction, handler};
use crate::write_escaped;

const MAX_LIST_ITEMS: usize = 512;
const MAX_CONTROLS: usize = 256;
const MAX_TRACE_BYTES: usize = 8 * 1024 * 1024;

#[derive(Debug)]
pub enum Action {
    Select(String, usize),
    Move(Move),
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

    fn name(self) -> &'static str {
        match self {
            Self::First => "first",
            Self::Previous => "previous",
            Self::Next => "next",
            Self::Last => "last",
        }
    }
}

pub type Lists = BTreeMap<String, List>;

#[derive(Default)]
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
) -> Result<Lists, String> {
    let mut session = Session::new(controls, table)?;
    session.refresh()?;
    for name in initializers {
        let index = session.index(name)?;
        session.dispatch(index, "Init")?;
    }
    let mut rows = Vec::new();
    if trace.is_some() {
        rows.extend_from_slice(b"action\trecno\tcontrol\tclass\tvalue\titems\n");
        session.snapshot("open", &mut rows)?;
    }
    for action in actions {
        let name = match action {
            Action::Move(direction) => {
                session.navigate(*direction)?;
                direction.name().to_owned()
            }
            Action::Select(control, choice) => {
                let index = session.index(control)?;
                session.select(index, *choice)?;
                session.dispatch(index, "InteractiveChange")?;
                format!("select:{control}:{choice}")
            }
        };
        if trace.is_some() {
            session.snapshot(&name, &mut rows)?;
        }
    }
    if let Some(writer) = trace {
        writer.write_all(&rows).map_err(|error| error.to_string())?;
    }
    Ok(session.lists)
}

struct Session<'a, 'table> {
    controls: &'a mut [Object],
    names: HashMap<String, usize>,
    table: Option<&'table Table<'table>>,
    bindings: Vec<(usize, usize)>,
    /// Zero-based physical record number, with no record for an empty table.
    position: Option<usize>,
    lists: Lists,
}

impl<'a, 'table> Session<'a, 'table> {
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
        Ok(Self {
            controls,
            names,
            table,
            bindings,
            position: table.filter(|table| table.record_count > 0).map(|_| 0),
            lists: Lists::new(),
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
        if let Some(position) = self.position {
            let last = table.record_count - 1;
            self.position = Some(match direction {
                Move::First => 0,
                Move::Previous => position.saturating_sub(1),
                Move::Next => (position + 1).min(last),
                Move::Last => last,
            });
        }
        self.refresh()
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
        let instructions = handler(&object.methods, event)
            .map_err(|error| format!("{}.{}: {error}", object.name, event))?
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
