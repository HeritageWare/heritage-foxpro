//! Executable PRG classes and workspace-scoped visual class libraries.

use std::collections::HashMap;
use std::sync::Arc;

use crate::forms::{self, Object};

use super::syntax::{self, Child, Class, Expr, Property, Value};
use super::{Error, MAX_CALL_DEPTH, ProgramFrame, Runtime, Variable};

const MAX_CLASSES: usize = 512;
const MAX_LIBRARIES: usize = 64;
const MAX_OBJECTS: usize = 4096;
const MAX_MEMBERS: usize = 512;
const MAX_CLASS_DEPTH: usize = 24;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(super) struct ObjectId(usize);

/// Workspace-relative class library contents resolved by a project host.
pub enum ClassLibrary {
    Program(super::ProjectSource),
    Compiled {
        name: String,
        ir: super::ir::HeritageIrV1,
    },
    Visual {
        name: String,
        table: Vec<u8>,
        memo: Vec<u8>,
    },
}

fn compiled_library(
    name: String,
    ir: super::ir::HeritageIrV1,
) -> (Arc<str>, Arc<ProgramFrame>, HashMap<String, Arc<Class>>) {
    let name: Arc<str> = name.into();
    let frame = Arc::new(ProgramFrame::new(
        ir.diagnostics,
        Arc::clone(&name),
        ir.program.routines,
    ));
    (name, frame, ir.program.classes)
}

#[derive(Clone)]
struct Definition {
    class: Arc<Class>,
    frame: Arc<ProgramFrame>,
}

struct Resolved {
    definition: Definition,
    parent: Option<Arc<Self>>,
}

#[derive(Clone)]
struct Instance {
    class: Option<Arc<Resolved>>,
    properties: HashMap<String, Value>,
}

pub(super) struct MethodContext {
    pub(super) receiver: ObjectId,
    class: Option<Arc<Resolved>>,
    name: String,
}

struct ObjectSetup<'a> {
    class_name: &'a str,
    name: &'a str,
    definition: Option<Definition>,
    source: &'a str,
    external: bool,
    parent: Value,
}

#[derive(Default)]
struct Construction {
    allocated: Vec<ObjectId>,
    initializers: Vec<ObjectId>,
}

#[derive(Clone, Default)]
pub(super) struct Objects {
    definitions: HashMap<Arc<str>, HashMap<String, Definition>>,
    visible: HashMap<String, Arc<str>>,
    libraries: HashMap<(Arc<str>, String), Arc<str>>,
    instances: HashMap<ObjectId, Instance>,
    next_id: usize,
}

impl Objects {
    pub(super) fn register(
        &mut self,
        frame: &Arc<ProgramFrame>,
        classes: HashMap<String, Arc<Class>>,
        visible: bool,
        line: usize,
    ) -> Result<(), Error> {
        if classes.is_empty() {
            return Ok(());
        }
        let previous = self.definitions.get(&frame.name);
        let replacing = previous.map_or(0, |previous| {
            if frame.name.is_empty() {
                classes
                    .keys()
                    .filter(|name| previous.contains_key(*name))
                    .count()
            } else {
                previous.len()
            }
        });
        let total: usize = self.definitions.values().map(HashMap::len).sum();
        if total - replacing + classes.len() > MAX_CLASSES {
            return Err(Error::new(line, "class definition limit exceeded"));
        }
        if visible {
            if !frame.name.is_empty() {
                self.visible.retain(|_, source| source != &frame.name);
            }
            for name in classes.keys() {
                self.visible.insert(name.clone(), Arc::clone(&frame.name));
            }
        }
        let definitions = classes.into_iter().map(|(name, class)| {
            (
                name,
                Definition {
                    class,
                    frame: Arc::clone(frame),
                },
            )
        });
        let registered = self.definitions.entry(Arc::clone(&frame.name)).or_default();
        if !frame.name.is_empty() {
            registered.clear();
        }
        registered.extend(definitions);
        Ok(())
    }

    pub(super) fn get(&self, id: ObjectId, name: &str, line: usize) -> Result<Value, Error> {
        self.instance(id, line)?
            .properties
            .get(name)
            .cloned()
            .ok_or_else(|| Error::new(line, format!("unknown object property {name}")))
    }

    pub(super) fn set(
        &mut self,
        id: ObjectId,
        name: &str,
        value: Value,
        line: usize,
    ) -> Result<(), Error> {
        let properties = &mut self
            .instances
            .get_mut(&id)
            .ok_or_else(|| Error::new(line, "object is no longer available"))?
            .properties;
        if properties.len() >= MAX_MEMBERS && !properties.contains_key(name) {
            return Err(Error::new(line, "object member limit exceeded"));
        }
        properties.insert(name.to_owned(), value);
        Ok(())
    }

    fn instance(&self, id: ObjectId, line: usize) -> Result<&Instance, Error> {
        self.instances
            .get(&id)
            .ok_or_else(|| Error::new(line, "object is no longer available"))
    }

    pub(super) fn members(
        &self,
        id: ObjectId,
        line: usize,
    ) -> Result<Vec<(String, super::stdlib::arrays::MemberKind)>, Error> {
        use super::stdlib::arrays::MemberKind;
        let instance = self.instance(id, line)?;
        let mut members = std::collections::BTreeMap::new();
        for (name, value) in &instance.properties {
            let kind = if matches!(value, Value::Object(_)) && name != "PARENT" {
                MemberKind::Object
            } else {
                MemberKind::Property
            };
            members.insert(name.clone(), kind);
        }
        let mut class = instance.class.as_ref();
        while let Some(definition) = class {
            for name in definition.definition.class.methods.keys() {
                members.entry(name.clone()).or_insert(MemberKind::Method);
            }
            class = definition.parent.as_ref();
        }
        Ok(members.into_iter().collect())
    }

    pub(super) fn empty_object(&mut self, line: usize) -> Result<ObjectId, Error> {
        if self.instances.len() >= MAX_OBJECTS {
            return Err(Error::new(line, "object heap limit exceeded"));
        }
        let id = ObjectId(self.next_id);
        self.next_id = self
            .next_id
            .checked_add(1)
            .ok_or_else(|| Error::new(line, "object identity limit exceeded"))?;
        self.instances.insert(
            id,
            Instance {
                class: None,
                properties: HashMap::new(),
            },
        );
        Ok(id)
    }

    fn find(&self, source: &str, name: &str, visible: bool) -> Option<Definition> {
        self.definitions
            .get(source)
            .and_then(|classes| classes.get(name))
            .or_else(|| {
                let source = visible.then(|| self.visible.get(name)).flatten()?;
                self.definitions.get(source)?.get(name)
            })
            .cloned()
    }
}

impl Runtime<'_, '_, '_> {
    pub(super) fn new_object(
        &mut self,
        external: bool,
        expressions: &[Expr],
        line: usize,
    ) -> Result<Value, Error> {
        let name = self
            .class_operand(&expressions[0], "class name")?
            .to_ascii_uppercase();
        let mut source = Arc::clone(&self.program.name);
        let mut first_arg = 1;
        if external {
            let library = self.class_operand(&expressions[1], "class library")?;
            source = self.load_library(&library, &source, line)?;
            first_arg = 2;
        }
        let args = self.object_arguments(&expressions[first_arg..])?;
        let mut construction = Construction::default();
        let result = (|| {
            let object = self.build_object(
                ObjectSetup {
                    class_name: &name,
                    name: &name,
                    definition: None,
                    source: &source,
                    external,
                    parent: Value::Null,
                },
                &mut construction,
                0,
                line,
            )?;
            for child in std::mem::take(&mut construction.initializers) {
                if matches!(
                    self.invoke_object(child, "INIT", Vec::new(), line)?,
                    Value::Logical(false)
                ) {
                    return Ok(Value::Null);
                }
            }
            if matches!(
                self.invoke_object(object, "INIT", args, line)?,
                Value::Logical(false)
            ) {
                return Ok(Value::Null);
            }
            Ok(Value::Object(object))
        })();
        if !matches!(result, Ok(Value::Object(_))) {
            for id in construction.allocated {
                self.objects.instances.remove(&id);
            }
        }
        result
    }

    fn class_operand(&mut self, expr: &Expr, operand: &str) -> Result<Arc<str>, Error> {
        match self.eval(expr)? {
            Value::Character(text) if !text.trim_ascii().is_empty() && text.len() <= 1024 => {
                Ok(text)
            }
            _ => Err(Error::new(
                expr.line,
                format!("expected a character {operand}"),
            )),
        }
    }

    pub(super) fn load_library(
        &mut self,
        library: &str,
        source: &Arc<str>,
        line: usize,
    ) -> Result<Arc<str>, Error> {
        let key = (Arc::clone(source), library.to_ascii_lowercase());
        if let Some(name) = self.objects.libraries.get(&key) {
            return Ok(Arc::clone(name));
        }
        if self.objects.libraries.len() >= MAX_LIBRARIES {
            return Err(Error::new(line, "class library limit exceeded"));
        }
        let input = self
            .host
            .as_deref_mut()
            .ok_or_else(|| Error::new(line, "opening a class library requires a scoped workspace"))?
            .read_class_library(library, source)
            .map_err(|message| Error::new(line, message))?;
        let (name, frame, classes) = match input {
            ClassLibrary::Program(program) => {
                let ir = super::ir::HeritageIrV1::compile(
                    &program.source,
                    &program.name,
                    self.host
                        .as_deref_mut()
                        .map(|host| &mut *host as &mut dyn super::ProjectHost),
                )?;
                compiled_library(program.name, ir)
            }
            ClassLibrary::Compiled { name, ir } => compiled_library(name, ir),
            ClassLibrary::Visual { name, table, memo } => {
                let name: Arc<str> = name.into();
                let classes = visual_classes(&table, &memo, line)
                    .map_err(|error| error.with_program(name.to_string()))?;
                let frame = Arc::new(ProgramFrame::new("", Arc::clone(&name), HashMap::new()));
                (name, frame, classes)
            }
        };
        // A running PRG may supply the same classes as an explicitly named library.
        if !self.objects.definitions.contains_key(&name) {
            self.objects.register(&frame, classes, false, line)?;
        }
        self.objects.libraries.insert(key, Arc::clone(&name));
        Ok(name)
    }

    fn resolve_class(
        &mut self,
        name: &str,
        source: &str,
        external: bool,
        depth: usize,
        line: usize,
    ) -> Result<Option<Arc<Resolved>>, Error> {
        let definition = self.objects.find(source, name, !external).or_else(|| {
            if external {
                return None;
            }
            self.standard
                .class_libraries
                .iter()
                .rev()
                .find_map(|(_, source)| self.objects.find(source, name, false))
        });
        if let Some(definition) = definition {
            return self.resolve_definition(definition, depth, line).map(Some);
        }
        if !external && native_class(name) {
            return Ok(None);
        }
        Err(Error::new(line, format!("unknown class {name}")))
    }

    fn resolve_definition(
        &mut self,
        definition: Definition,
        depth: usize,
        line: usize,
    ) -> Result<Arc<Resolved>, Error> {
        if depth == MAX_CLASS_DEPTH {
            return Err(Error::new(
                line,
                "class inheritance is cyclic or exceeds the depth limit",
            ));
        }
        let class = &definition.class;
        let source = &definition.frame.name;
        let parent = if let Some(library) = &class.library {
            let origin = self.load_library(library, source, line)?;
            self.resolve_class(&class.parent, &origin, true, depth + 1, line)?
        } else {
            self.resolve_class(&class.parent, source, false, depth + 1, line)?
        };
        Ok(Arc::new(Resolved { definition, parent }))
    }

    fn build_object(
        &mut self,
        setup: ObjectSetup<'_>,
        construction: &mut Construction,
        depth: usize,
        line: usize,
    ) -> Result<ObjectId, Error> {
        self.step(line)?;
        if depth == MAX_CLASS_DEPTH {
            return Err(Error::new(
                line,
                "nested object construction limit exceeded",
            ));
        }
        if self.objects.instances.len() >= MAX_OBJECTS {
            return Err(Error::new(line, "object heap limit exceeded"));
        }
        let ObjectSetup {
            class_name,
            name,
            definition,
            source,
            external,
            parent,
        } = setup;
        let class = match definition {
            Some(definition) => Some(self.resolve_definition(definition, 0, line)?),
            None => self.resolve_class(class_name, source, external, 0, line)?,
        };
        let mut chain = Vec::new();
        let mut ancestor = class.as_ref();
        while let Some(resolved) = ancestor {
            chain.push(Arc::clone(resolved));
            ancestor = resolved.parent.as_ref();
        }
        chain.reverse();
        let base = chain
            .first()
            .map_or(class_name, |base| base.definition.class.parent.as_str());
        let properties = HashMap::from([
            ("NAME".to_owned(), Value::Character(name.into())),
            ("CLASS".to_owned(), Value::Character(class_name.into())),
            ("BASECLASS".to_owned(), Value::Character(base.into())),
            ("PARENT".to_owned(), parent),
        ]);
        let id = ObjectId(self.objects.next_id);
        self.objects.next_id = self
            .objects
            .next_id
            .checked_add(1)
            .ok_or_else(|| Error::new(line, "object identity limit exceeded"))?;
        self.objects
            .instances
            .insert(id, Instance { class, properties });
        construction.allocated.push(id);
        self.enter(line)?;
        let result = self.build_members(id, &chain, construction, depth, line);
        self.nesting -= 1;
        result?;
        Ok(id)
    }

    fn build_members(
        &mut self,
        id: ObjectId,
        chain: &[Arc<Resolved>],
        construction: &mut Construction,
        depth: usize,
        line: usize,
    ) -> Result<(), Error> {
        let mut children: Vec<(&Child, &Arc<ProgramFrame>)> = Vec::new();
        for class in chain {
            let definition = &class.definition;
            for property in definition
                .class
                .properties
                .iter()
                .filter(|property| property.path.len() == 1)
            {
                self.initialize_property(id, id, property, &definition.frame)?;
            }
            for child in &definition.class.children {
                if let Some(slot) = children
                    .iter_mut()
                    .find(|(previous, _)| previous.name == child.name)
                {
                    *slot = (child, &definition.frame);
                } else {
                    children.push((child, &definition.frame));
                }
            }
        }

        for (child, frame) in children {
            let definition = child.definition.as_ref().map(|class| Definition {
                class: Arc::clone(class),
                frame: Arc::clone(frame),
            });
            let child_id = self.build_object(
                ObjectSetup {
                    class_name: &child.class,
                    name: &child.name,
                    definition,
                    source: &frame.name,
                    external: false,
                    parent: Value::Object(id),
                },
                construction,
                depth + 1,
                line,
            )?;
            self.objects
                .set(id, &child.name, Value::Object(child_id), line)?;
            for property in &child.properties {
                self.initialize_property(child_id, id, property, frame)?;
            }
            if child.initialize {
                construction.initializers.push(child_id);
            }
        }
        for class in chain {
            let definition = &class.definition;
            for property in definition
                .class
                .properties
                .iter()
                .filter(|property| property.path.len() > 1)
            {
                self.initialize_property(id, id, property, &definition.frame)?;
            }
        }
        Ok(())
    }

    fn initialize_property(
        &mut self,
        mut target: ObjectId,
        receiver: ObjectId,
        property: &Property,
        frame: &Arc<ProgramFrame>,
    ) -> Result<(), Error> {
        let line = property.value.line;
        let (name, parents) = property
            .path
            .split_last()
            .ok_or_else(|| Error::new(property.value.line, "property has no name"))?;
        for parent in parents {
            let Value::Object(child) = self.objects.get(target, parent, line)? else {
                return Err(Error::new(
                    line,
                    format!("expected an object property for {parent}"),
                ));
            };
            target = child;
        }
        let previous = self.object_method.replace(MethodContext {
            receiver,
            class: None,
            name: String::new(),
        });
        let caller = std::mem::replace(&mut self.program, Arc::clone(frame));
        let result = self.eval(&property.value);
        self.program = caller;
        self.object_method = previous;
        self.objects.set(target, name, result?, line)
    }

    pub(super) fn object_arguments(&mut self, expressions: &[Expr]) -> Result<Vec<Value>, Error> {
        expressions
            .iter()
            .map(|expression| self.eval(expression))
            .collect()
    }

    pub(super) fn invoke_object(
        &mut self,
        receiver: ObjectId,
        name: &str,
        arguments: Vec<Value>,
        line: usize,
    ) -> Result<Value, Error> {
        let class = self.objects.instance(receiver, line)?.class.clone();
        self.invoke_from(receiver, class, name, arguments, line)
    }

    pub(super) fn do_default(&mut self, expressions: &[Expr], line: usize) -> Result<Value, Error> {
        let ctx = self
            .object_method
            .as_ref()
            .filter(|ctx| ctx.class.is_some())
            .ok_or_else(|| Error::new(line, "DODEFAULT requires a class method"))?;
        let parent = ctx.class.as_ref().and_then(|class| class.parent.clone());
        let name = ctx.name.clone();
        let receiver = ctx.receiver;
        let arguments = self.object_arguments(expressions)?;
        self.invoke_from(receiver, parent, &name, arguments, line)
    }

    fn invoke_from(
        &mut self,
        receiver: ObjectId,
        mut class: Option<Arc<Resolved>>,
        name: &str,
        arguments: Vec<Value>,
        line: usize,
    ) -> Result<Value, Error> {
        if self.callers.len() >= MAX_CALL_DEPTH {
            return Err(Error::new(line, "class method call depth limit exceeded"));
        }
        while let Some(current) = class {
            let definition = &current.definition;
            if let Some(routine) = definition.class.methods.get(name).cloned() {
                let routine = routine
                    .map_err(|error| error.with_program(definition.frame.name.to_string()))?;
                if arguments.len() > routine.parameters.len() {
                    return Err(Error::new(line, format!("too many arguments to {name}")));
                }
                let frame = Arc::clone(&definition.frame);
                let previous = self.object_method.replace(MethodContext {
                    receiver,
                    class: Some(current),
                    name: name.to_owned(),
                });
                let caller = std::mem::replace(&mut self.program, frame);
                let result = self.run_routine(
                    name,
                    &routine,
                    arguments
                        .into_iter()
                        .map(|value| Variable::new(true, value))
                        .collect(),
                );
                self.program = caller;
                self.object_method = previous;
                return result;
            }
            class = current.parent.clone();
        }
        if name == "INIT" {
            return Ok(Value::Logical(true));
        }
        Err(Error::new(line, format!("missing object method {name}")))
    }
}

fn native_class(name: &str) -> bool {
    matches!(
        name,
        "EMPTY"
            | "CUSTOM"
            | "SESSION"
            | "FORM"
            | "CONTAINER"
            | "LABEL"
            | "TEXTBOX"
            | "EDITBOX"
            | "COMBOBOX"
            | "LISTBOX"
            | "CHECKBOX"
            | "COMMANDBUTTON"
            | "OPTIONBUTTON"
            | "OPTIONGROUP"
            | "COMMANDGROUP"
            | "PAGE"
            | "PAGEFRAME"
            | "GRID"
            | "COLUMN"
            | "HEADER"
            | "IMAGE"
            | "LINE"
            | "SHAPE"
            | "TIMER"
            | "TOOLBAR"
            | "SEPARATOR"
            | "HYPERLINK"
            | "FORMSET"
            | "OLECONTROL"
            | "OLEBOUNDCONTROL"
    )
}

fn visual_classes(
    table: &[u8],
    memo: &[u8],
    line: usize,
) -> Result<HashMap<String, Arc<Class>>, Error> {
    let rows = forms::parse_with_methods(table, memo)
        .map_err(|error| Error::new(line, error.to_string()))?;
    let mut children: HashMap<String, Vec<&Object>> = HashMap::new();
    for row in &rows {
        children
            .entry(row.parent.to_ascii_uppercase())
            .or_default()
            .push(row);
    }
    let mut classes = HashMap::new();
    for root in children
        .get("")
        .into_iter()
        .flatten()
        .filter(|row| !row.base_class.is_empty())
    {
        let name = root.name.to_ascii_uppercase();
        let class = visual_class(root, &name, &children, 0, line)?;
        if classes.insert(name.clone(), class).is_some() {
            return Err(Error::new(line, format!("duplicate visual class {name}")));
        }
        if classes.len() > MAX_CLASSES {
            return Err(Error::new(line, "class definition limit exceeded"));
        }
    }
    Ok(classes)
}

fn visual_class(
    row: &Object,
    path: &str,
    rows: &HashMap<String, Vec<&Object>>,
    depth: usize,
    line: usize,
) -> Result<Arc<Class>, Error> {
    if depth == MAX_CLASS_DEPTH {
        return Err(Error::new(
            line,
            "visual class control depth limit exceeded",
        ));
    }
    let base = row.base_class.to_ascii_uppercase();
    let parent = if row.class.is_empty() {
        base
    } else {
        row.class.to_ascii_uppercase()
    };
    let library = (!row.class_location.is_empty()).then(|| row.class_location.clone());
    let properties = row
        .properties
        .iter()
        .map(|(name, value)| {
            syntax::parse_property(
                name,
                if value.trim_ascii().is_empty() {
                    "''"
                } else {
                    value
                },
            )
        })
        .collect::<Result<Vec<_>, _>>()?;
    let mut methods = HashMap::new();
    for method in forms::stored_methods(&row.methods).map_err(|error| Error::new(line, error))? {
        let name = method.name.to_ascii_uppercase();
        let routine = syntax::parse_stored_routine(method.source).map(Arc::new);
        if methods.insert(name.clone(), routine).is_some() {
            return Err(Error::new(
                line,
                format!("duplicate visual class method {name}"),
            ));
        }
    }
    let children = rows
        .get(path)
        .into_iter()
        .flatten()
        .map(|child| {
            let name = child.name.to_ascii_uppercase();
            let definition = visual_class(child, &format!("{path}.{name}"), rows, depth + 1, line)?;
            Ok(Child {
                name,
                class: definition.parent.clone(),
                initialize: true,
                properties: Vec::new(),
                definition: Some(definition),
            })
        })
        .collect::<Result<_, Error>>()?;
    Ok(Arc::new(Class {
        line,
        parent,
        library,
        properties,
        children,
        methods,
    }))
}

#[cfg(test)]
mod tests {
    use super::super::{CommandSession, run};

    #[test]
    fn class_methods_keep_identity_and_dispatch_to_the_defining_superclass() {
        let source = r#"
DEFINE CLASS Branch AS Base
    Total = 12
    ADD OBJECT Active AS Item WITH Value = 5
    ADD OBJECT Passive AS Item NOINIT WITH Value = 8
    PROCEDURE Init(start)
        DODEFAULT(start + 1)
    ENDPROC
    FUNCTION ReadTotal()
        RETURN DODEFAULT() + THIS.Active.ReadValue()
    ENDFUNC
ENDDEFINE

first = CREATEOBJECT("Branch", 20)
second = first
other = CREATEOBJECT("Branch", 30)
m.second.Active.Value = 32
? first.Total, first.ReadTotal(), first.Passive.Value, other.ReadTotal()
? first == second, first == other, first.Active.Parent == second, TYPE("first")

DEFINE CLASS Base AS Custom
    Total = 0
    PROCEDURE Init
        LPARAMETERS start
        THIS.Total = start
    ENDPROC
    PROCEDURE ReadTotal
        RETURN THIS.Total
    ENDPROC
ENDDEFINE
DEFINE CLASS Item AS Custom
    Value = 0
    PROCEDURE Init
        THIS.Value = THIS.Value + 1
    ENDPROC
    FUNCTION ReadValue
        RETURN THIS.Value
    ENDFUNC
ENDDEFINE
"#;
        let mut out = Vec::new();
        run(source, &mut out).unwrap();
        assert_eq!(out, b"\r\n21 53 8 37\r\n.T. .F. .T. O");
    }

    #[test]
    fn failed_init_returns_null_and_later_commands_retain_live_instances() {
        let mut session = CommandSession::default();
        let mut out = Vec::new();
        session
            .execute(
                "DEFINE CLASS Reject AS Custom\nPROCEDURE Init\nRETURN .F.\nENDPROC\nENDDEFINE",
                &mut out,
            )
            .unwrap();
        session
            .execute(
                "DEFINE CLASS Keep AS Custom\nValue = 1\nENDDEFINE",
                &mut out,
            )
            .unwrap();
        session
            .execute(
                "one = CREATEOBJECT('Keep')\n? ISNULL(CREATEOBJECT('Reject'))",
                &mut out,
            )
            .unwrap();
        session
            .execute("two = one\ntwo.Value = 42\n? one.Value", &mut out)
            .unwrap();
        assert_eq!(out, b"\r\n.T.\r\n42");
    }

    #[test]
    fn cyclic_inheritance_and_recursive_members_are_bounded() {
        for class in [
            "DEFINE CLASS Cycle AS Cycle\nENDDEFINE",
            "DEFINE CLASS Cycle AS Custom\nADD OBJECT Child AS Cycle\nENDDEFINE",
        ] {
            let source = format!("value = CREATEOBJECT('Cycle')\n{class}");
            let error = run(&source, &mut Vec::new()).unwrap_err();
            assert!(error.to_string().contains("limit"), "{error}");
        }
    }
}
