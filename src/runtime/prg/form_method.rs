//! Form receivers and their host interface for the PRG executor.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::io::Write;
use std::sync::Arc;

use super::{
    CommandSession, Error, MAX_STRING_WORK_BYTES, ProceduralState, ProjectHost, Runtime, Value,
    Variable,
    objects::ObjectId,
    preprocessor,
    standard_functions::{
        MAX_LIVE_CELLS, array_cell, array_error, array_value, make_array, set_array_cell,
    },
    stdlib::arrays::{ArrayError, MemberKind, VfpArray},
    stdlib::math_date::{VfpDate, VfpDateTime},
    syntax::{self, Command, Statement},
};

const MAX_METHOD_BYTES: usize = 64 * 1024;

/// The root form or a control in the host's object tree.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct FormObject(pub Option<usize>);

impl FormObject {
    pub const ROOT: Self = Self(None);
}

/// A form receiver together with the identity of its live form instance.
#[derive(Clone, Debug)]
pub struct FormReference(pub(super) FormObject, pub(super) Arc<()>);

impl PartialEq for FormReference {
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0 && Arc::ptr_eq(&self.1, &other.1)
    }
}

impl Eq for FormReference {}

impl Hash for FormReference {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.0.hash(state);
        Arc::as_ptr(&self.1).hash(state);
    }
}

#[derive(Clone, Default)]
pub(super) struct FormMembers {
    arrays: HashMap<String, FormArray>,
    live_properties: HashMap<String, Value>,
    ole_properties: HashMap<String, Value>,
    nodes: Option<ObjectId>,
}

#[derive(Clone)]
struct FormArray {
    values: Arc<VfpArray>,
    inferred: bool,
}

impl FormMembers {
    fn check_capacity(&self, name: &str, line: usize) -> Result<(), Error> {
        if self.arrays.len() + self.live_properties.len() >= super::objects::MAX_MEMBERS
            && !self.arrays.contains_key(name)
            && !self.live_properties.contains_key(name)
        {
            return Err(Error::new(line, "form property limit exceeded"));
        }
        Ok(())
    }

    pub(super) fn check_new_child(&self, name: &str, line: usize) -> Result<(), Error> {
        if self.arrays.contains_key(name) || self.live_properties.contains_key(name) {
            return Err(Error::new(line, format!("duplicate object member {name}")));
        }
        self.check_capacity(name, line)
    }

    pub(super) fn add_child(
        &mut self,
        name: &str,
        child: ObjectId,
        line: usize,
    ) -> Result<(), Error> {
        self.check_new_child(name, line)?;
        self.live_properties
            .insert(name.to_owned(), Value::Object(child));
        Ok(())
    }
}

fn ole_property(name: &str) -> bool {
    matches!(name, "IMAGELIST" | "SORTED" | "SELECTEDITEM")
}

fn is_ole(host: &dyn FormHost, object: FormObject) -> bool {
    matches!(
        host.property(object, "BASECLASS"),
        Ok(FormValue::Character(class))
            if class.eq_ignore_ascii_case("olecontrol") || class.eq_ignore_ascii_case("oleboundcontrol")
    )
}

impl Runtime<'_, '_, '_> {
    pub(super) fn form_reference(
        &mut self,
        object: FormObject,
        line: usize,
    ) -> Result<FormReference, Error> {
        Ok(FormReference(
            object,
            Arc::clone(self.form_host(line)?.host.identity()),
        ))
    }

    pub(super) fn form_array(&self, object: &FormReference, name: &str) -> Option<&Arc<VfpArray>> {
        self.objects
            .form_members
            .get(object)?
            .arrays
            .get(name)
            .map(|array| &array.values)
    }

    pub(super) fn form_array_operand(
        &mut self,
        reference: &FormReference,
        name: &str,
        line: usize,
    ) -> Result<Arc<VfpArray>, Error> {
        if let Some(array) = self.form_array(reference, name) {
            return Ok(Arc::clone(array));
        }
        if self.live_form_property(reference, name).is_some() {
            return Err(array_error(line, ArrayError::InvalidArgument));
        }
        let host = &*self.form_host(line)?.host;
        let initial = host.property(reference.0, &indexed_form_property(name, 1, None));
        if initial.is_err()
            && !matches!(
                host.property(reference.0, name),
                Ok(FormValue::Logical(false))
            )
        {
            return Err(array_error(line, ArrayError::InvalidArgument));
        }
        // A form's array declaration may be exposed as a logical-false
        // placeholder. Materialize its first cell before ALEN or DIMENSION.
        let mut values = VfpArray::new(1, 0).map_err(|error| array_error(line, error))?;
        if let Ok(initial) = initial {
            let initial = array_value(initial.into_value(), line)?;
            set_array_cell(&mut values, 1, None, initial)
                .map_err(|error| array_error(line, error))?;
        }
        let values = Arc::new(values);
        self.store_form_array(reference.clone(), name, Arc::clone(&values), true, line)?;
        Ok(values)
    }

    pub(super) fn form_array_mut(
        &mut self,
        object: &FormReference,
        name: &str,
        line: usize,
    ) -> Result<&mut Arc<VfpArray>, Error> {
        if self.form_array(object, name).is_none() {
            self.form_array_operand(object, name, line)?;
        }
        Ok(&mut self
            .objects
            .form_members_mut(object.clone(), line)?
            .arrays
            .get_mut(name)
            .expect("form array property")
            .values)
    }

    pub(super) fn live_form_property(&self, object: &FormReference, name: &str) -> Option<Value> {
        let members = self.objects.form_members.get(object)?;
        members
            .arrays
            .get(name)
            .map(|array| Value::Array(Arc::clone(&array.values)))
            .or_else(|| members.live_properties.get(name).cloned())
    }

    pub(super) fn form_member_metadata(
        &mut self,
        object: &FormReference,
        line: usize,
    ) -> Result<Vec<(String, MemberKind)>, Error> {
        const PROPERTIES: &[&str] = &[
            "NAME",
            "CLASS",
            "BASECLASS",
            "CLASSLIBRARY",
            "CAPTION",
            "VALUE",
            "CONTROLCOUNT",
            "CONTROLS",
            "ENABLED",
            "HEIGHT",
            "LEFT",
            "TOP",
            "VISIBLE",
            "WIDTH",
            "TAG",
        ];
        self.check_receiver(object.0, &object.1, line)?;
        let host = &*self.form_host(line)?.host;
        let mut members = PROPERTIES
            .iter()
            .filter(|name| host.property(object.0, name).is_ok())
            .map(|&name| (name.to_owned(), MemberKind::Property))
            .collect::<std::collections::BTreeMap<_, _>>();
        if host.parent(object.0).is_some() {
            members.insert("PARENT".into(), MemberKind::Property);
        }
        if let Some(form) = self.objects.form_members.get(object) {
            members.extend(
                form.arrays
                    .keys()
                    .cloned()
                    .map(|name| (name, MemberKind::Property)),
            );
            members.extend(
                form.live_properties
                    .keys()
                    .cloned()
                    .map(|name| (name, MemberKind::Object)),
            );
        }
        Ok(members.into_iter().collect())
    }

    pub(super) fn set_form_property(
        &mut self,
        object: FormObject,
        name: &str,
        value: Value,
        line: usize,
    ) -> Result<(), Error> {
        let reference = self.form_reference(object, line)?;
        let live = matches!(
            value,
            Value::Object(_) | Value::FormObject(..) | Value::Array(_)
        );
        if live {
            self.objects
                .form_members_mut(reference.clone(), line)?
                .check_capacity(name, line)?;
        }
        self.form_host(line)?
            .host
            .set_property(object, name, FormValue::from_value(value.clone()))
            .map_err(|message| Error::new(line, message))?;
        if let Value::Array(values) = value {
            self.store_form_array(reference, name, values, false, line)?;
        } else if let Some(members) = self.objects.form_members.get_mut(&reference) {
            members.arrays.remove(name);
            if live {
                members.live_properties.insert(name.to_owned(), value);
            } else {
                members.live_properties.remove(name);
            }
        }
        Ok(())
    }

    pub(super) fn dimension_form_array(
        &mut self,
        object: FormReference,
        name: &str,
        rows: usize,
        columns: usize,
        line: usize,
    ) -> Result<(), Error> {
        let array = self
            .objects
            .form_members
            .get_mut(&object)
            .and_then(|members| members.arrays.get_mut(name));
        if let Some(array) = array {
            Arc::make_mut(&mut array.values)
                .redimension(rows, columns)
                .map_err(|error| array_error(line, error))?;
            array.inferred = false;
        } else {
            self.add_form_array(object, name, rows, columns, false, line)?;
        }
        Ok(())
    }

    fn add_form_array(
        &mut self,
        object: FormReference,
        name: &str,
        rows: usize,
        columns: usize,
        inferred: bool,
        line: usize,
    ) -> Result<(), Error> {
        let Value::Array(values) = make_array(rows, columns, line)? else {
            unreachable!();
        };
        self.store_form_array(object, name, values, inferred, line)
    }

    pub(super) fn store_form_array(
        &mut self,
        object: FormReference,
        name: &str,
        values: Arc<VfpArray>,
        inferred: bool,
        line: usize,
    ) -> Result<(), Error> {
        let members = self.objects.form_members_mut(object, line)?;
        members.check_capacity(name, line)?;
        members.live_properties.remove(name);
        members
            .arrays
            .insert(name.to_owned(), FormArray { values, inferred });
        Ok(())
    }

    pub(super) fn store_form_array_element(
        &mut self,
        object: FormReference,
        name: &str,
        row: usize,
        column: Option<usize>,
        value: Value,
        line: usize,
    ) -> Result<(), Error> {
        let fail = |error| array_error(line, error);
        if row == 0 || column == Some(0) {
            return Err(fail(ArrayError::SubscriptOutOfRange));
        }
        let local_array = self.form_array(&object, name).is_some();
        if !local_array
            && column.is_none()
            && self
                .form_host(line)?
                .host
                .set_indexed_property(object.0, name, row, FormValue::from_value(value.clone()))
                .map_err(|message| Error::new(line, message))?
        {
            return Ok(());
        }
        let value = array_value(value, line)?;
        if !local_array {
            if self.live_form_property(&object, name).is_some() {
                return Err(fail(ArrayError::InvalidArgument));
            }
            // The form host exposes persisted array elements as scalar properties.
            // Reserved3 declarations are currently exposed as logical false.
            let host = &*self.form_host(line)?.host;
            let indexed = indexed_form_property(name, row, column);
            if !matches!(host.property(object.0, name), Ok(FormValue::Logical(false)))
                && host.property(object.0, &indexed).is_err()
            {
                return Err(Error::new(line, format!("{name} is not an array property")));
            }
            self.add_form_array(object.clone(), name, row, column.unwrap_or(0), true, line)?;
        }
        let array = self
            .objects
            .form_members_mut(object, line)?
            .arrays
            .get_mut(name)
            .expect("form array property");
        let target = Arc::make_mut(&mut array.values);
        if array.inferred {
            target
                .grow_to_include(row, column, MAX_LIVE_CELLS)
                .map_err(fail)?;
        }
        set_array_cell(target, row, column, value).map_err(fail)
    }

    pub(super) fn form_array_element(
        &mut self,
        object: FormObject,
        name: &str,
        row: usize,
        column: Option<usize>,
        line: usize,
    ) -> Result<Value, Error> {
        let reference = self.form_reference(object, line)?;
        if let Some(array) = self.form_array(&reference, name) {
            return array_cell(array, row, column, line);
        }
        if row == 0 || column == Some(0) {
            return Err(array_error(line, ArrayError::SubscriptOutOfRange));
        }
        if column.is_none()
            && let Some(value) = self.read_form_indexed_property(object, name, row, line)?
        {
            return Ok(value);
        }
        if self.live_form_property(&reference, name).is_some() {
            return Err(array_error(line, ArrayError::InvalidArgument));
        }
        let property = indexed_form_property(name, row, column);
        let host = &*self.form_host(line)?.host;
        match host.typed_property(object, &property) {
            Ok(value) => return value.into_value(line),
            Err(message) if matches!(host.property(object, name), Ok(value) if !matches!(value, FormValue::Logical(false))) =>
            {
                return Err(Error::new(line, message));
            }
            Err(_) => {}
        }
        if row != 1 || column.is_some() {
            return Err(array_error(line, ArrayError::SubscriptOutOfRange));
        }
        self.add_form_array(reference.clone(), name, 1, 0, true, line)?;
        array_cell(
            self.form_array(&reference, name)
                .expect("form array property"),
            row,
            column,
            line,
        )
    }

    pub(super) fn read_form_indexed_property(
        &mut self,
        object: FormObject,
        name: &str,
        index: usize,
        line: usize,
    ) -> Result<Option<Value>, Error> {
        self.form_host(line)?
            .host
            .indexed_property(object, name, index)
            .map(|value| value.map(FormValue::into_value))
            .map_err(|message| Error::new(line, message))
    }

    pub(super) fn ole_member(
        &mut self,
        object: &FormReference,
        name: &str,
        child: Option<FormObject>,
        line: usize,
    ) -> Result<Option<Value>, Error> {
        if !ole_property(name) && !matches!(name, "NODES" | "LISTIMAGES" | "OBJECT") {
            return Ok(None);
        }
        let known = self
            .objects
            .form_members
            .get(object)
            .is_some_and(|members| members.nodes.is_some());
        let host = &*self.form_host(line)?.host;
        if !(known
            || is_ole(host, object.0)
            || child == Some(object.0)
            || name == "NODES" && child.is_some() && host.property(object.0, "BASECLASS").is_err())
        {
            return Ok(None);
        }
        let value = match name {
            "NODES" => {
                if let Some(nodes) = self
                    .objects
                    .form_members
                    .get(object)
                    .and_then(|members| members.nodes)
                {
                    return Ok(Some(Value::Object(nodes)));
                }
                let nodes = self.objects.create_ole_nodes(object.clone(), line)?;
                self.objects.form_members_mut(object.clone(), line)?.nodes = Some(nodes);
                Value::Object(nodes)
            }
            "LISTIMAGES" | "OBJECT" => {
                Value::FormObject(child.unwrap_or(object.0), Arc::clone(&object.1))
            }
            _ => {
                if let Some(value) = self
                    .objects
                    .form_members
                    .get(object)
                    .and_then(|members| members.ole_properties.get(name))
                {
                    return Ok(Some(value.clone()));
                }
                match self.form_host(line)?.host.typed_property(object.0, name) {
                    Ok(property) => return property.into_value(line).map(Some),
                    Err(_) if name == "SORTED" => Value::Logical(false),
                    Err(_) => Value::Null,
                }
            }
        };
        Ok(Some(value))
    }

    pub(super) fn set_ole_property(
        &mut self,
        object: FormObject,
        name: &str,
        value: &Value,
        line: usize,
    ) -> Result<bool, Error> {
        if !ole_property(name) {
            return Ok(false);
        }
        let reference = self.form_reference(object, line)?;
        let known = self
            .objects
            .form_members
            .get(&reference)
            .is_some_and(|members| members.nodes.is_some());
        let host = &mut *self.form_host(line)?.host;
        if !known && !is_ole(host, object) {
            return Ok(false);
        }
        // The host's scalar property interface cannot retain an object reference.
        let _ = host.set_property(object, name, FormValue::from_value(value.clone()));
        self.objects
            .form_members_mut(reference, line)?
            .ole_properties
            .insert(name.to_owned(), value.clone());
        Ok(true)
    }

    pub(super) fn call_ole_nodes(
        &mut self,
        reference: FormReference,
        name: &str,
        arguments: &[Variable],
        line: usize,
    ) -> Result<Value, Error> {
        let object = self.check_receiver(reference.0, &reference.1, line)?;
        let method = match name {
            "ADD" => "nodes_add",
            "CLEAR" if arguments.is_empty() => "nodes_clear",
            _ => return Err(Error::new(line, format!("missing form method {name}"))),
        };
        let values: Vec<_> = arguments
            .iter()
            .map(|argument| argument.value.borrow().clone())
            .collect();
        let args: Vec<_> = values.iter().cloned().map(FormValue::from_value).collect();
        self.form_host(line)?
            .host
            .native_method(object, method, &args)
            .map_err(|message| Error::new(line, message))?;
        if name == "CLEAR" {
            self.objects
                .form_members_mut(reference, line)?
                .ole_properties
                .insert("SELECTEDITEM".into(), Value::Null);
            return Ok(Value::Logical(true));
        }

        let node = self.objects.empty_object(line)?;
        let value = |index| values.get(index).cloned().unwrap_or(Value::Logical(false));
        for (name, value) in [
            ("KEY", value(2)),
            ("TEXT", value(3)),
            ("IMAGE", value(4)),
            ("SELECTEDIMAGE", value(5)),
            ("TAG", Value::Null),
            ("EXPANDED", Value::Logical(false)),
        ] {
            self.objects.set(node, name, value, line)?;
        }
        Ok(Value::Object(node))
    }
}

fn indexed_form_property(name: &str, row: usize, column: Option<usize>) -> String {
    match column {
        Some(column) => format!("{name}[{row},{column}]"),
        None => format!("{name}[{row}]"),
    }
}

/// A scalar property or argument exchanged with the form host.
#[derive(Clone, Debug)]
pub enum FormValue {
    Character(Arc<str>),
    Number(f64),
    Logical(bool),
    Null,
}

impl FormValue {
    pub(super) fn from_value(value: Value) -> Self {
        match value {
            Value::Character(value) => Self::Character(value),
            Value::Number(value) => Self::Number(value),
            Value::Logical(value) => Self::Logical(value),
            Value::Null => Self::Null,
            Value::Date(value) => {
                Self::Character(String::from_utf8_lossy(&value).into_owned().into())
            }
            Value::Currency(value) => Self::Number(value as f64 / 10_000.0),
            Value::DateTime(_) => Self::Character(super::report::display_value(&value).into()),
            Value::Object(_)
            | Value::FormObject(..)
            | Value::Exception(_)
            | Value::Array(_)
            | Value::Binary(_) => Self::Null,
        }
    }

    pub(super) fn into_value(self) -> Value {
        match self {
            Self::Character(value) => Value::Character(value),
            Self::Number(value) => Value::Number(value),
            Self::Logical(value) => Value::Logical(value),
            Self::Null => Value::Null,
        }
    }
}

/// A live form property, including the types that require dedicated PRG values.
#[derive(Clone, Debug)]
pub enum FormProperty {
    Scalar(FormValue),
    Date(VfpDate),
    DateTime(VfpDateTime),
    /// Fixed-point currency as a number of ten-thousandths.
    Currency(i64),
}

impl FormProperty {
    pub(super) fn into_value(self, line: usize) -> Result<Value, Error> {
        match self {
            Self::Scalar(value) => Ok(value.into_value()),
            Self::Date(value) => value
                .to_prg_bytes()
                .map(Value::Date)
                .ok_or_else(|| Error::new(line, "invalid date property")),
            Self::DateTime(value) => VfpDateTime::new(value.date, value.seconds)
                .map(Value::DateTime)
                .ok_or_else(|| Error::new(line, "invalid datetime property")),
            Self::Currency(value) => Ok(Value::Currency(value)),
        }
    }
}

use crate::data_session::DataSession;

/// Object lookup, live properties and native controls provided by a form session.
pub trait FormHost {
    fn data_session(&self) -> Option<DataSession> {
        None
    }

    /// Source file associated with the live form, when available.
    fn source_path(&self) -> Option<&str> {
        None
    }

    /// Stable identity for one live form instance.
    fn identity(&self) -> &Arc<()>;
    fn parent(&self, object: FormObject) -> Option<FormObject>;
    fn child(&self, object: FormObject, name: &str) -> Option<FormObject>;
    fn property(&self, object: FormObject, name: &str) -> Result<FormValue, String>;

    /// Read a property while retaining its runtime type.
    fn typed_property(&self, object: FormObject, name: &str) -> Result<FormProperty, String> {
        self.property(object, name).map(FormProperty::Scalar)
    }

    fn set_property(
        &mut self,
        object: FormObject,
        name: &str,
        value: FormValue,
    ) -> Result<(), String>;

    /// Read a native indexed property using a one-based index.
    fn indexed_property(
        &self,
        _object: FormObject,
        _name: &str,
        _index: usize,
    ) -> Result<Option<FormValue>, String> {
        Ok(None)
    }

    /// Write a native indexed property, returning true if it was handled.
    fn set_indexed_property(
        &mut self,
        _object: FormObject,
        _name: &str,
        _index: usize,
        _value: FormValue,
    ) -> Result<bool, String> {
        Ok(false)
    }

    fn method(&mut self, object: FormObject, name: &str) -> Result<Option<FormMethod>, String>;
    /// Returns true if the native form host handled the call.
    fn native_method(
        &mut self,
        object: FormObject,
        name: &str,
        args: &[FormValue],
    ) -> Result<bool, String>;
    fn released(&self) -> bool;
}

pub(super) struct FormContext<'a> {
    pub(super) host: &'a mut dyn FormHost,
    pub(super) receiver: FormObject,
    pub(super) suppress_on_error: bool,
}

/// Positional parameters of the Visual FoxPro Error event.
pub struct FormErrorEvent<'a> {
    pub code: u16,
    pub method: &'a str,
    pub line: usize,
}

/// Runtime services retained while a form runs its methods.
pub struct FormMethodSession<'a> {
    pub procedural: &'a mut ProceduralState,
    pub host: Option<&'a mut dyn ProjectHost>,
    pub output: &'a mut dyn Write,
    pub objects: &'a mut dyn FormHost,
}

/// A bounded form method parsed by the PRG parser.
pub struct FormMethod {
    pub(super) source: String,
    pub(super) program: Option<syntax::Program>,
}

impl FormMethod {
    /// Parse method source and its optional leading parameter declaration.
    /// Methods with active includes finish compiling when a project host runs them.
    pub fn compile(source: String) -> Result<Self, Error> {
        if source.len() > MAX_METHOD_BYTES {
            return Err(Error::new(1, "form method source limit exceeded"));
        }
        match preprocessor::preprocess_form(&source, None)? {
            Some(expanded) => Self::parse(expanded),
            None => Ok(Self {
                source,
                program: None,
            }),
        }
    }

    fn parse(source: String) -> Result<Self, Error> {
        if source.len() > MAX_METHOD_BYTES {
            return Err(Error::new(1, "expanded form method source limit exceeded"));
        }
        let program = syntax::parse_method(&source)?;
        Ok(Self {
            source,
            program: Some(program),
        })
    }

    pub(super) fn resolve(
        &self,
        host: &mut Option<&mut dyn ProjectHost>,
    ) -> Result<Option<Self>, Error> {
        if self.program.is_some() {
            return Ok(None);
        }
        // Method callers provide the project workspace at execution time.
        let source = match host {
            Some(host) => preprocessor::preprocess_form(&self.source, Some(&mut **host))?
                .expect("scoped form preprocessor"),
            None => preprocessor::preprocess(&self.source, "", None)?,
        };
        Self::parse(source).map(Some)
    }

    /// Whether this method may contain a physical record movement.
    pub fn moves_record(&self) -> bool {
        self.program
            .as_ref()
            .is_none_or(|program| moves_record(&program.main))
    }

    /// Run a method with its object receiver, shared data and procedural handlers.
    pub fn run_in_session(
        &self,
        method: &str,
        event: Option<FormErrorEvent<'_>>,
        object_handler: bool,
        receiver: FormObject,
        execution: FormMethodSession<'_>,
    ) -> Result<(), Error> {
        self.run_event(method, event, object_handler, receiver, execution)
            .map(drop)
    }

    /// Run an event and report whether it returned a value other than logical false.
    pub fn run_event(
        &self,
        method: &str,
        event: Option<FormErrorEvent<'_>>,
        object_handler: bool,
        receiver: FormObject,
        mut execution: FormMethodSession<'_>,
    ) -> Result<bool, Error> {
        let resolved = self.resolve(&mut execution.host)?;
        let compiled = resolved.as_ref().unwrap_or(self);
        let program = compiled.program.as_ref().expect("resolved form method");
        let mut session = CommandSession {
            program_name: method.into(),
            data: execution
                .objects
                .data_session()
                .unwrap_or_else(|| execution.procedural.data_session()),
            string_work_left: execution
                .procedural
                .startup_work_left
                .unwrap_or(MAX_STRING_WORK_BYTES),
            procedural: std::mem::take(execution.procedural),
            ..CommandSession::default()
        };
        if let Some(event) = &event {
            let arguments = [
                Value::Number(f64::from(event.code)),
                Value::Character(event.method.into()),
                Value::Number(event.line as f64),
            ];
            session.argument_count = arguments.len();
            for (name, value) in program.parameters.iter().zip(arguments) {
                session
                    .variables
                    .insert(name.clone(), Variable::new(program.parameters_local, value));
            }
        }
        let result = session
            .run_parsed(
                &compiled.source,
                program,
                execution.host,
                None,
                execution.output,
                Some(FormContext {
                    host: execution.objects,
                    receiver,
                    suppress_on_error: object_handler || event.is_some(),
                }),
            )
            .map_err(Error::into_unhandled);
        if session.procedural.startup_work_left.is_some() {
            session.procedural.startup_work_left = Some(session.string_work_left);
        }
        *execution.procedural = session.procedural;
        result.map(|value| !matches!(value, Value::Logical(false)))
    }
}

fn moves_record(body: &[Statement]) -> bool {
    body.iter().any(|statement| match &statement.value {
        Command::GoTop
        | Command::GoBottom
        | Command::GoRecord(_)
        | Command::Skip(_)
        | Command::Scan(..) => true,
        Command::If(_, yes, no) => moves_record(yes) || moves_record(no),
        Command::While(_, body) | Command::With(_, body) | Command::ForEach(_, _, body) => {
            moves_record(body)
        }
        Command::For(loop_) => moves_record(&loop_.body),
        Command::Case(cases, otherwise) => {
            cases.iter().any(|(_, body)| moves_record(body)) || moves_record(otherwise)
        }
        Command::Try {
            body,
            catches,
            finally,
        } => {
            moves_record(body)
                || catches.iter().any(|catch| moves_record(&catch.body))
                || moves_record(finally)
        }
        _ => false,
    })
}
