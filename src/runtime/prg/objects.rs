//! Executable PRG classes and workspace-scoped visual class libraries.

use std::collections::HashMap;
use std::sync::Arc;

use crate::forms::{self, Object};

use super::form_method::{FormMembers, FormReference, FormValue};
use super::stdlib::oop_events::{
    DynamicObject, GetKeyResult, IndexOrKey, KeySort, MemberKind, OopError, PemStatus,
    PropertyValue, VfpCollection, VfpException, VfpValue,
};
use super::syntax::{self, Child, Class, Expr, Property, Value};
use super::{Error, MAX_CALL_DEPTH, ProgramFrame, Runtime, Variable};

const MAX_CLASSES: usize = 512;
const MAX_LIBRARIES: usize = 64;
const MAX_OBJECTS: usize = 4096;
pub(super) const MAX_MEMBERS: usize = 512;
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
    dynamic: HashMap<String, Value>,
    collection: Option<VfpCollection<Value>>,
    ole_nodes: Option<FormReference>,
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
    pub(super) form_members: HashMap<FormReference, FormMembers>,
    next_id: usize,
    screen: Option<ObjectId>,
    application: Option<ObjectId>,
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
        let instance = self.instance(id, line)?;
        if let Some(collection) = &instance.collection {
            match name {
                "COUNT" => return Ok(Value::Number(collection.count() as f64)),
                "KEYSORT" => return Ok(Value::Number(f64::from(collection.key_sort as u8))),
                _ => {}
            }
        }
        instance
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
        let instance = self.instance_mut(id, line)?;
        if let Some(collection) = &mut instance.collection {
            match name {
                "COUNT" => return Err(oop_error(line, OopError::ReadOnlyProperty)),
                "KEYSORT" => {
                    let Value::Number(value) = value else {
                        return Err(oop_error(line, OopError::InvalidArgument));
                    };
                    if !(0.0..=3.0).contains(&value) || value.fract() != 0.0 {
                        return Err(oop_error(line, OopError::InvalidArgument));
                    }
                    collection.key_sort =
                        KeySort::try_from(value as u8).map_err(|error| oop_error(line, error))?;
                    return Ok(());
                }
                _ => {}
            }
        }
        let properties = &mut instance.properties;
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

    fn instance_mut(&mut self, id: ObjectId, line: usize) -> Result<&mut Instance, Error> {
        self.instances
            .get_mut(&id)
            .ok_or_else(|| Error::new(line, "object is no longer available"))
    }

    pub(super) fn collection_items(&self, id: ObjectId, line: usize) -> Result<Vec<Value>, Error> {
        self.instance(id, line)?
            .collection
            .as_ref()
            .map(|collection| collection.iter().cloned().collect())
            .ok_or_else(|| Error::new(line, "FOR EACH requires an array or Collection"))
    }

    fn system_object(
        &mut self,
        screen: bool,
        workspace: &std::path::Path,
        line: usize,
    ) -> Result<ObjectId, Error> {
        if let Some(id) = if screen {
            self.screen
        } else {
            self.application
        } {
            return Ok(id);
        }
        let id = self.empty_object(line)?;
        let instance = self.instance_mut(id, line)?;
        if screen {
            instance.properties.extend([
                ("NAME".into(), Value::Character("_SCREEN".into())),
                ("CAPTION".into(), Value::Character("Heritage FoxPro".into())),
                ("WIDTH".into(), Value::Number(1280.0)),
                ("HEIGHT".into(), Value::Number(800.0)),
                ("BACKCOLOR".into(), Value::Number(16_777_215.0)),
                ("SCALEMODE".into(), Value::Number(3.0)),
                ("VISIBLE".into(), Value::Logical(true)),
                ("FONTNAME".into(), Value::Character("Arial".into())),
                ("FONTSIZE".into(), Value::Number(8.0)),
            ]);
            self.screen = Some(id);
        } else {
            instance.properties.extend([
                ("NAME".into(), Value::Character("Visual FoxPro".into())),
                ("VERSION".into(), Value::Character("9.0".into())),
                (
                    "SERVERNAME".into(),
                    Value::Character("Heritage FoxPro".into()),
                ),
                ("CAPTION".into(), Value::Character("Heritage FoxPro".into())),
                ("STATUSBAR".into(), Value::Logical(true)),
                ("AUTOYIELD".into(), Value::Logical(true)),
                ("STARTMODE".into(), Value::Number(0.0)),
                (
                    "DEFAULTFILEPATH".into(),
                    Value::Character(workspace.to_string_lossy().into_owned().into()),
                ),
                (
                    "FULLNAME".into(),
                    Value::Character(
                        workspace
                            .join(format!("heritage-foxpro{}", std::env::consts::EXE_SUFFIX))
                            .to_string_lossy()
                            .into_owned()
                            .into(),
                    ),
                ),
                ("ACTIVEFORM".into(), Value::Null),
                ("LANGUAGEOPTIONS".into(), Value::Number(0.0)),
                ("VISIBLE".into(), Value::Logical(true)),
            ]);
            self.application = Some(id);
        }
        Ok(id)
    }

    pub(super) fn members(
        &self,
        id: ObjectId,
        line: usize,
    ) -> Result<Vec<(String, super::stdlib::arrays::MemberKind)>, Error> {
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
        if instance.collection.is_some() {
            members.extend([
                ("COUNT".into(), MemberKind::Property),
                ("KEYSORT".into(), MemberKind::Property),
                ("ADD".into(), MemberKind::Method),
                ("ITEM".into(), MemberKind::Method),
                ("REMOVE".into(), MemberKind::Method),
                ("GETKEY".into(), MemberKind::Method),
            ]);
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
                dynamic: HashMap::new(),
                collection: None,
                ole_nodes: None,
            },
        );
        Ok(id)
    }

    pub(super) fn form_members_mut(
        &mut self,
        reference: FormReference,
        line: usize,
    ) -> Result<&mut FormMembers, Error> {
        if self.form_members.len() >= MAX_OBJECTS && !self.form_members.contains_key(&reference) {
            return Err(Error::new(line, "form object member limit exceeded"));
        }
        Ok(self.form_members.entry(reference).or_default())
    }

    pub(super) fn create_ole_nodes(
        &mut self,
        reference: FormReference,
        line: usize,
    ) -> Result<ObjectId, Error> {
        let id = self.empty_object(line)?;
        self.instance_mut(id, line)?.ole_nodes = Some(reference);
        Ok(id)
    }

    pub(super) fn object_array_mut(
        &mut self,
        id: ObjectId,
        name: &str,
        line: usize,
    ) -> Result<&mut Arc<super::stdlib::arrays::VfpArray>, Error> {
        match self.instance_mut(id, line)?.properties.get_mut(name) {
            Some(Value::Array(array)) => Ok(array),
            _ => Err(Error::new(line, format!("{name} is not an array property"))),
        }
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
    pub(super) fn system_variable(
        &mut self,
        name: &str,
        line: usize,
    ) -> Result<Option<Value>, Error> {
        if let Some(value) = self.standard.system_variables.get(name) {
            return Ok(Some(value.clone()));
        }
        Ok(Some(match name {
            "_TALLY" | "_MLINE" => Value::Number(0.0),
            "_PAGENO" => Value::Number(1.0),
            "_SCREEN" | "_VFP" | "APPLICATION" => {
                let workspace = self
                    .workspace_root()
                    .unwrap_or_else(|| std::path::Path::new("."))
                    .to_path_buf();
                Value::Object(
                    self.objects
                        .system_object(name == "_SCREEN", &workspace, line)?,
                )
            }
            _ => return Ok(None),
        }))
    }

    pub(super) fn object_function(
        &mut self,
        name: &str,
        arguments: &[Value],
        line: usize,
    ) -> Result<Value, Error> {
        let fail = |error| oop_error(line, error);
        let [object, Value::Character(property), options @ ..] = arguments else {
            return Err(fail(OopError::InvalidArgument));
        };
        if name == "PEMSTATUS" {
            let [Value::Number(attribute)] = options else {
                return Err(fail(OopError::InvalidArgument));
            };
            if !(0.0..=6.0).contains(attribute) || attribute.fract() != 0.0 {
                return Err(fail(OopError::InvalidArgument));
            }
            return self.pem_status(object, property, *attribute as u8, line);
        }
        let Value::Object(id) = object else {
            return Err(fail(OopError::InvalidArgument));
        };
        let instance = self.objects.instance_mut(*id, line)?;
        if name == "REMOVEPROPERTY" {
            let property = property.to_ascii_uppercase();
            let removed = instance.dynamic.remove(&property).is_some();
            if removed {
                instance.properties.remove(&property);
            }
            return Ok(Value::Logical(removed));
        }

        // The standalone object validates the property name and array declaration.
        let mut probe = DynamicObject::empty();
        probe.add_property(property, None).map_err(fail)?;
        let name = property
            .split(['(', '['])
            .next()
            .unwrap_or_default()
            .trim_ascii()
            .to_ascii_uppercase();
        let value = options.first().cloned().unwrap_or(Value::Logical(false));
        let property = match probe.property(&name).map_err(fail)? {
            PropertyValue::Scalar(_) => value,
            PropertyValue::Array(array) => {
                let (rows, columns) = array.dimensions();
                let mut array = super::stdlib::arrays::VfpArray::new(rows, columns.unwrap_or(0))
                    .map_err(|error| super::standard_functions::array_error(line, error))?;
                let initial = super::standard_functions::array_value(value, line)?;
                for index in 1..=rows * columns.unwrap_or(1) {
                    array
                        .set_1d(index, initial.clone())
                        .map_err(|error| super::standard_functions::array_error(line, error))?;
                }
                Value::Array(Arc::new(array))
            }
        };
        if !instance.properties.contains_key(&name) {
            if instance.properties.len() >= MAX_MEMBERS {
                return Err(Error::new(line, "object member limit exceeded"));
            }
            instance.dynamic.insert(name.clone(), property.clone());
        } else if options.is_empty() && !matches!(property, Value::Array(_)) {
            return Ok(Value::Logical(true));
        }
        self.objects.set(*id, &name, property, line)?;
        Ok(Value::Logical(true))
    }

    fn pem_status(
        &mut self,
        object: &Value,
        name: &str,
        attribute: u8,
        line: usize,
    ) -> Result<Value, Error> {
        let fail = |error| oop_error(line, error);
        let name = name.to_ascii_uppercase();
        let (kind, user, inherited, read_only, change) = match object {
            Value::Object(id) => {
                let instance = self.objects.instance(*id, line)?;
                let original = instance.dynamic.get(&name);
                if let Some(original) = original {
                    let mut metadata = DynamicObject::empty();
                    metadata
                        .add_property(&name, oop_value(original))
                        .map_err(fail)?;
                    if let Some(value) = instance.properties.get(&name).and_then(oop_value) {
                        metadata.set_property(&name, value).map_err(fail)?;
                    }
                    return metadata
                        .pem_status(&name, attribute)
                        .map(pem_value)
                        .map_err(fail);
                }
                let kind = self
                    .objects
                    .members(*id, line)?
                    .into_iter()
                    .find_map(|(member, kind)| (member == name).then_some(kind));
                let mut definition = instance.class.as_ref();
                let mut declared = false;
                let mut inherited = false;
                while let Some(class) = definition {
                    if class
                        .definition
                        .class
                        .properties
                        .iter()
                        .any(|property| property.path.first() == Some(&name))
                        || class.definition.class.methods.contains_key(&name)
                        || class
                            .definition
                            .class
                            .children
                            .iter()
                            .any(|child| child.name == name)
                    {
                        declared = true;
                        break;
                    }
                    inherited = true;
                    definition = class.parent.as_ref();
                }
                (
                    kind,
                    declared,
                    declared && inherited,
                    instance.collection.is_some() && name == "COUNT",
                    false,
                )
            }
            Value::FormObject(object, identity) => {
                let object = self.check_receiver(*object, identity, line)?;
                let host = &mut self.form_host(line)?.host;
                let kind = if host.child(object, &name).is_some() {
                    Some(MemberKind::Object)
                } else if host.property(object, &name).is_ok() {
                    Some(MemberKind::Property)
                } else if host
                    .method(object, &name)
                    .is_ok_and(|method| method.is_some())
                {
                    Some(MemberKind::Method)
                } else {
                    None
                };
                (kind, false, false, false, false)
            }
            Value::Exception(_) => {
                let kind = VfpException::default()
                    .property(&name)
                    .map(|_| MemberKind::Property);
                (kind, false, false, true, false)
            }
            _ => return Err(fail(OopError::InvalidArgument)),
        };
        if attribute == 5 {
            return Ok(Value::Logical(kind.is_some()));
        }
        let kind = kind.ok_or_else(|| fail(OopError::PropertyNotFound))?;
        Ok(pem_value(match attribute {
            0 => PemStatus::Logical(change),
            1 => PemStatus::Logical(read_only),
            2 => PemStatus::Logical(false),
            3 => PemStatus::Type(kind),
            4 => PemStatus::Logical(user),
            6 => PemStatus::Logical(inherited),
            _ => unreachable!("validated PEMSTATUS attribute"),
        }))
    }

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
        let args = self.bind_call_arguments(&expressions[first_arg..], false)?;
        self.construct_object(
            ObjectSetup {
                class_name: &name,
                name: &name,
                definition: None,
                source: &source,
                external,
                parent: Value::Null,
            },
            args,
            line,
        )
    }

    fn construct_object(
        &mut self,
        setup: ObjectSetup<'_>,
        args: Vec<Variable>,
        line: usize,
    ) -> Result<Value, Error> {
        let parent = setup.parent.clone();
        let name = setup.name;
        let mut construction = Construction::default();
        let result = (|| {
            let object = self.build_object(setup, &mut construction, 0, line)?;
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
            match parent {
                Value::Object(parent) => {
                    self.objects
                        .set(parent, name, Value::Object(object), line)?
                }
                Value::FormObject(parent, identity) => {
                    self.objects
                        .form_members_mut(FormReference(parent, identity), line)?
                        .add_child(name, object, line)?;
                }
                _ => {}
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

    pub(super) fn add_prg_form_child(
        &mut self,
        parent: FormReference,
        args: &[FormValue],
        line: usize,
    ) -> Result<Option<Value>, Error> {
        let [FormValue::Character(name), FormValue::Character(class)] = args else {
            return Ok(None);
        };
        let class = class.to_ascii_uppercase();
        let source = Arc::clone(&self.program.name);
        let Some(definition) = self.class_definition(&class, &source, false) else {
            return Ok(None);
        };
        let name = name.to_ascii_uppercase();
        self.objects
            .form_members_mut(parent.clone(), line)?
            .check_new_child(&name, line)?;
        self.construct_object(
            ObjectSetup {
                class_name: &class,
                name: &name,
                definition: Some(definition),
                source: &source,
                external: false,
                parent: Value::FormObject(parent.0, parent.1),
            },
            Vec::new(),
            line,
        )
        .map(Some)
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
                let host = self.host.as_deref_mut().expect("class library host");
                let classes = visual_classes(&table, &memo, line, &mut |source| {
                    super::preprocessor::preprocess(source, &name, Some(&mut *host))
                        .and_then(|expanded| syntax::parse_stored_routine(&expanded))
                })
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

    fn class_definition(&self, name: &str, source: &str, external: bool) -> Option<Definition> {
        self.objects.find(source, name, !external).or_else(|| {
            if external {
                return None;
            }
            self.standard
                .class_libraries
                .iter()
                .rev()
                .map(|(_, source)| source)
                .chain(
                    self.standard
                        .procedures
                        .iter()
                        .rev()
                        .map(|(_, frame)| &frame.name),
                )
                .find_map(|source| self.objects.find(source, name, false))
        })
    }

    fn resolve_class(
        &mut self,
        name: &str,
        source: &str,
        external: bool,
        depth: usize,
        line: usize,
    ) -> Result<Option<Arc<Resolved>>, Error> {
        if let Some(definition) = self.class_definition(name, source, external) {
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
        let mut properties = properties;
        if base == "EMPTY" && class.is_none() {
            properties.clear();
        }
        if form_class(base) {
            properties.insert("VISIBLE".into(), Value::Logical(false));
        }
        if base == "EXCEPTION" {
            let exception = VfpException::default();
            for name in [
                "ERRORNO",
                "MESSAGE",
                "PROCEDURE",
                "LINENO",
                "LINECONTENTS",
                "DETAILS",
                "STACKLEVEL",
                "USERVALUE",
            ] {
                if let Some(value) = exception.property(name) {
                    properties.insert(name.to_owned(), from_oop_value(value));
                }
            }
        }
        let collection = (base == "COLLECTION").then(VfpCollection::new);
        let id = ObjectId(self.objects.next_id);
        self.objects.next_id = self
            .objects
            .next_id
            .checked_add(1)
            .ok_or_else(|| Error::new(line, "object identity limit exceeded"))?;
        self.objects.instances.insert(
            id,
            Instance {
                class,
                properties,
                dynamic: HashMap::new(),
                collection,
                ole_nodes: None,
            },
        );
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
            self.install_child_methods(id, definition)?;
        }
        Ok(())
    }

    fn install_child_methods(
        &mut self,
        receiver: ObjectId,
        definition: &Definition,
    ) -> Result<(), Error> {
        let class = &definition.class;
        let mut overrides = HashMap::<_, HashMap<_, _>>::new();
        let mut dotted = class
            .methods
            .iter()
            .filter(|(name, _)| name.contains('.'))
            .collect::<Vec<_>>();
        dotted.sort_unstable_by_key(|(name, _)| *name);
        for (method, routine) in dotted {
            let (path, name) = method.rsplit_once('.').expect("dotted method name");
            let mut child = receiver;
            let line = routine.as_ref().map_or(class.line, |routine| routine.line);
            for part in path.split('.') {
                let Value::Object(next) = self.objects.get(child, part, line)? else {
                    return Err(Error::new(
                        line,
                        format!("expected a child object for {part}"),
                    ));
                };
                child = next;
            }
            overrides
                .entry(child)
                .or_default()
                .insert(name.to_owned(), routine.clone());
        }
        for (child, methods) in overrides {
            let instance = self.objects.instance_mut(child, class.line)?;
            instance.class = Some(Arc::new(Resolved {
                parent: instance.class.take(),
                definition: Definition {
                    frame: Arc::clone(&definition.frame),
                    class: Arc::new(Class {
                        line: class.line,
                        parent: String::new(),
                        library: None,
                        properties: Vec::new(),
                        children: Vec::new(),
                        methods,
                    }),
                },
            }));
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

    pub(super) fn invoke_object(
        &mut self,
        receiver: ObjectId,
        name: &str,
        arguments: Vec<Variable>,
        line: usize,
    ) -> Result<Value, Error> {
        let instance = self.objects.instance(receiver, line)?;
        if let Some(reference) = instance.ole_nodes.clone() {
            return self.call_ole_nodes(reference, name, &arguments, line);
        }
        self.invoke_from(receiver, instance.class.clone(), name, arguments, line)
    }

    pub(super) fn call_scoped_method(
        &mut self,
        class: &str,
        method: &str,
        expressions: &[Expr],
        line: usize,
    ) -> Result<Value, Error> {
        if let Some(ctx) = &self.object_method
            && let Some(mut current) = ctx.class.clone()
        {
            let receiver = ctx.receiver;
            loop {
                let parent = current.parent.clone();
                if current.definition.class.parent == class {
                    let arguments = self.bind_call_arguments(expressions, false)?;
                    return self.invoke_from(receiver, parent, method, arguments, line);
                }
                let Some(parent) = parent else {
                    return Err(Error::new(
                        line,
                        format!("{class} is not an ancestor class"),
                    ));
                };
                current = parent;
            }
        }
        if self.form_method.is_some() {
            self.evaluate_arguments(expressions)?;
            return Ok(Value::Logical(true));
        }
        Err(Error::new(line, "scope resolution requires a class method"))
    }

    pub(super) fn do_default(&mut self, expressions: &[Expr], line: usize) -> Result<Value, Error> {
        if let Some(ctx) = &self.object_method
            && let Some(class) = &ctx.class
        {
            let parent = class.parent.clone();
            let name = ctx.name.clone();
            let receiver = ctx.receiver;
            let arguments = self.bind_call_arguments(expressions, false)?;
            return self.invoke_from(receiver, parent, &name, arguments, line);
        }
        if self.form_method.is_some() {
            self.evaluate_arguments(expressions)?;
            return Ok(Value::Logical(true));
        }
        Err(Error::new(line, "DODEFAULT requires a class method"))
    }

    fn invoke_from(
        &mut self,
        receiver: ObjectId,
        mut class: Option<Arc<Resolved>>,
        name: &str,
        arguments: Vec<Variable>,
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
                let result = self.run_routine(name, &routine, arguments);
                self.program = caller;
                self.object_method = previous;
                return result;
            }
            class = current.parent.clone();
        }
        if name == "INIT" {
            return Ok(Value::Logical(true));
        }
        if let Some(collection) = &mut self.objects.instance_mut(receiver, line)?.collection
            && matches!(name, "ADD" | "ITEM" | "REMOVE" | "GETKEY")
        {
            let values = arguments
                .iter()
                .map(|argument| argument.value.borrow().clone())
                .collect::<Vec<_>>();
            return collection_method(collection, name, &values)
                .map_err(|error| oop_error(line, error));
        }
        if matches!(
            self.objects.instance(receiver, line)?.properties.get("BASECLASS"),
            Some(Value::Character(base)) if form_class(base)
        ) {
            return self.native_form_method(receiver, name, arguments, line);
        }
        Err(Error::new(line, format!("missing object method {name}")))
    }

    fn native_form_method(
        &mut self,
        receiver: ObjectId,
        name: &str,
        arguments: Vec<Variable>,
        line: usize,
    ) -> Result<Value, Error> {
        let invalid = || oop_error(line, OopError::InvalidArgument);
        let values = arguments
            .iter()
            .map(|argument| argument.value.borrow().clone())
            .collect::<Vec<_>>();
        match (name, values.as_slice()) {
            ("SHOW", [] | [Value::Number(_)]) => {
                self.objects
                    .set(receiver, "VISIBLE", Value::Logical(true), line)?;
            }
            ("HIDE" | "RELEASE", []) => {
                self.objects
                    .set(receiver, "VISIBLE", Value::Logical(false), line)?;
            }
            ("DOCK", [Value::Number(_), ..]) => {
                self.objects
                    .set(receiver, "DOCKED", Value::Logical(true), line)?;
            }
            ("UNDOCK", []) => {
                self.objects
                    .set(receiver, "DOCKED", Value::Logical(false), line)?;
            }
            ("ADDITEM" | "CLEAR" | "REMOVEITEM" | "REQUERY", _) => {}
            (
                "REFRESH" | "SETFOCUS" | "ACTIVATE" | "DEACTIVATE" | "LOAD" | "UNLOAD" | "DESTROY",
                [],
            ) => {}
            ("MOVE", positions) if (2..=4).contains(&positions.len()) => {
                if !positions
                    .iter()
                    .all(|value| matches!(value, Value::Number(_)))
                {
                    return Err(invalid());
                }
                for (property, value) in ["LEFT", "TOP", "WIDTH", "HEIGHT"]
                    .into_iter()
                    .zip(positions)
                {
                    self.objects.set(receiver, property, value.clone(), line)?;
                }
            }
            ("ADDPROPERTY", [Value::Character(_), ..]) if arguments.len() <= 2 => {
                let mut args = vec![Value::Object(receiver)];
                args.extend(values);
                return self.object_function(name, &args, line);
            }
            ("ADDOBJECT", [Value::Character(child), Value::Character(class), ..]) => {
                let mut probe = DynamicObject::empty();
                probe
                    .add_property(child, None)
                    .map_err(|error| oop_error(line, error))?;
                let child = child.to_ascii_uppercase();
                let class = class.to_ascii_uppercase();
                let instance = self.objects.instance(receiver, line)?;
                if instance.properties.len() >= MAX_MEMBERS
                    || instance.properties.contains_key(&child)
                {
                    return Err(invalid());
                }
                let source = instance.class.as_ref().map_or_else(
                    || Arc::clone(&self.program.name),
                    |class| Arc::clone(&class.definition.frame.name),
                );
                return self.construct_object(
                    ObjectSetup {
                        class_name: &class,
                        name: &child,
                        definition: None,
                        source: &source,
                        external: false,
                        parent: Value::Object(receiver),
                    },
                    arguments.into_iter().skip(2).collect(),
                    line,
                );
            }
            ("SETALL", [Value::Character(property), value, filter @ ..]) => {
                let filter = match filter {
                    [] => None,
                    [Value::Character(class)] => Some(class.as_ref()),
                    _ => return Err(invalid()),
                };
                let property = property.to_ascii_uppercase();
                let children = self.objects.instances.iter().filter_map(|(&id, instance)| {
                    let is_child = matches!(instance.properties.get("PARENT"), Some(Value::Object(parent)) if *parent == receiver);
                    let class_matches = filter.is_none_or(|name| ["CLASS", "BASECLASS"].iter().any(|key| {
                        matches!(instance.properties.get(*key), Some(Value::Character(class)) if class.eq_ignore_ascii_case(name))
                    }));
                    (is_child && class_matches && instance.properties.contains_key(&property)).then_some(id)
                }).collect::<Vec<_>>();
                for child in children {
                    self.objects.set(child, &property, value.clone(), line)?;
                }
            }
            _ => {
                return Err(Error::new(
                    line,
                    format!("missing object method or invalid arguments: {name}"),
                ));
            }
        }
        Ok(Value::Logical(true))
    }
}

fn form_class(name: &str) -> bool {
    matches!(
        name,
        "FORM"
            | "FORMSET"
            | "TOOLBAR"
            | "CONTAINER"
            | "CONTROL"
            | "COMBOBOX"
            | "LISTBOX"
            | "TEXTBOX"
            | "EDITBOX"
            | "COMMANDBUTTON"
            | "CHECKBOX"
            | "OPTIONGROUP"
            | "OPTIONBUTTON"
            | "COMMANDGROUP"
            | "SPINNER"
            | "LABEL"
            | "PAGEFRAME"
            | "PAGE"
            | "GRID"
            | "COLUMN"
            | "HEADER"
            | "IMAGE"
            | "SHAPE"
            | "LINE"
            | "TIMER"
            | "SEPARATOR"
    )
}

fn collection_selector(value: &Value) -> Result<IndexOrKey<'_>, OopError> {
    match value {
        Value::Number(index)
            if index.fract() == 0.0 && (i32::MIN as f64..=i32::MAX as f64).contains(index) =>
        {
            Ok(IndexOrKey::Index(*index as isize))
        }
        Value::Character(key) => Ok(IndexOrKey::Key(key)),
        _ => Err(OopError::InvalidArgument),
    }
}

fn collection_method(
    collection: &mut VfpCollection<Value>,
    name: &str,
    arguments: &[Value],
) -> Result<Value, OopError> {
    let anchor = |index| {
        arguments
            .get(index)
            .filter(|value| !matches!(value, Value::Null))
            .map(collection_selector)
            .transpose()
    };
    match (name, arguments) {
        ("ADD", [item, rest @ ..]) if rest.len() <= 3 && collection.count() < 16_384 => {
            let key = match rest.first() {
                None | Some(Value::Null) => None,
                Some(Value::Character(key)) => Some(key.to_string()),
                _ => return Err(OopError::InvalidArgument),
            };
            collection.add(item.clone(), key, anchor(2)?, anchor(3)?)?;
            Ok(Value::Logical(true))
        }
        ("ITEM", [item]) => collection.item(collection_selector(item)?).cloned(),
        ("REMOVE", [item]) => {
            collection.remove(collection_selector(item)?)?;
            Ok(Value::Logical(true))
        }
        ("GETKEY", [item]) => Ok(match collection.get_key(collection_selector(item)?) {
            GetKeyResult::Key(key) => Value::Character(key.into()),
            GetKeyResult::Index(index) => Value::Number(index as f64),
        }),
        _ => Err(OopError::InvalidArgument),
    }
}

fn oop_error(line: usize, error: OopError) -> Error {
    match error.code() {
        Some(code) => Error::vfp(line, code, error.to_string()),
        None => Error::new(line, error.to_string()),
    }
}

fn pem_value(status: PemStatus) -> Value {
    match status {
        PemStatus::Logical(value) => Value::Logical(value),
        status => Value::Character(status.type_name().unwrap_or_default().into()),
    }
}

fn oop_value(value: &Value) -> Option<VfpValue> {
    Some(match value {
        Value::Character(value) => VfpValue::Character(Arc::clone(value)),
        Value::Number(value) => VfpValue::Number(*value),
        Value::Logical(value) => VfpValue::Logical(*value),
        Value::Date(value) => VfpValue::Date(*value),
        Value::Currency(value) => VfpValue::Currency(*value),
        Value::Binary(value) => VfpValue::Binary(Arc::clone(value)),
        Value::Null => VfpValue::Null,
        _ => return None,
    })
}

fn from_oop_value(value: VfpValue) -> Value {
    match value {
        VfpValue::Character(value) => Value::Character(value),
        VfpValue::Number(value) => Value::Number(value),
        VfpValue::Logical(value) => Value::Logical(value),
        _ => Value::Null,
    }
}

fn native_class(name: &str) -> bool {
    matches!(
        name,
        "EMPTY"
            | "COLLECTION"
            | "EXCEPTION"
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
            | "SPINNER"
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
    compile: &mut impl FnMut(&str) -> Result<syntax::Routine, Error>,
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
        let class = visual_class(root, &name, &children, 0, line, compile)?;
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
    compile: &mut impl FnMut(&str) -> Result<syntax::Routine, Error>,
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
    let mut properties = Vec::new();
    for (name, value) in &row.properties {
        if name.contains('\0') || value.contains('\0') {
            continue;
        }
        let expr = if value.trim_ascii().is_empty() {
            "''"
        } else {
            value
        };
        if let Ok(parsed) = syntax::parse_property(name, expr) {
            properties.push(parsed);
        }
    }
    let mut methods = HashMap::new();
    for method in forms::stored_methods(&row.methods).map_err(|error| Error::new(line, error))? {
        let name = method.name.to_ascii_uppercase();
        let routine = compile(method.source).map(Arc::new);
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
            let definition = visual_class(
                child,
                &format!("{path}.{name}"),
                rows,
                depth + 1,
                line,
                compile,
            )?;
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
