//! Form receivers and their host interface for the PRG executor.

use std::io::Write;
use std::sync::Arc;

use super::{
    CommandSession, Error, MAX_STRING_WORK_BYTES, ProceduralState, ProjectHost, Value, Variable,
    syntax::{self, Command, Statement},
};

const MAX_METHOD_BYTES: usize = 64 * 1024;

/// The root form or a control in the host's object tree.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FormObject(pub Option<usize>);

impl FormObject {
    pub const ROOT: Self = Self(None);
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
    pub(super) fn from_value(value: Value, line: usize) -> Result<Self, Error> {
        match value {
            Value::Character(value) => Ok(Self::Character(value)),
            Value::Number(value) => Ok(Self::Number(value)),
            Value::Logical(value) => Ok(Self::Logical(value)),
            Value::Null => Ok(Self::Null),
            Value::Date(value) => Ok(Self::Character(
                String::from_utf8_lossy(&value).into_owned().into(),
            )),
            Value::Currency(value) => Ok(Self::Number(value as f64 / 10_000.0)),
            Value::DateTime(_) => Ok(Self::Character(super::report::display_value(&value).into())),
            Value::Object(_)
            | Value::FormObject(..)
            | Value::Exception(_)
            | Value::Array(_)
            | Value::Binary(_) => Err(Error::new(line, "form properties require scalar values")),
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

use crate::data_session::DataSession;

/// Object lookup, live properties and native controls provided by a form session.
pub trait FormHost {
    fn data_session(&self) -> Option<DataSession> {
        None
    }

    /// Stable identity for one live form instance.
    fn identity(&self) -> &Arc<()>;
    fn parent(&self, object: FormObject) -> Option<FormObject>;
    fn child(&self, object: FormObject, name: &str) -> Option<FormObject>;
    fn property(&self, object: FormObject, name: &str) -> Result<FormValue, String>;
    fn set_property(
        &mut self,
        object: FormObject,
        name: &str,
        value: FormValue,
    ) -> Result<(), String>;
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
    pub(super) program: syntax::Program,
}

impl FormMethod {
    /// Parse method source, including an optional leading PARAMETERS or LPARAMETERS declaration.
    pub fn compile(source: String) -> Result<Self, Error> {
        if source.len() > MAX_METHOD_BYTES {
            return Err(Error::new(1, "form method source limit exceeded"));
        }
        let program = syntax::parse_method(&source)?;
        Ok(Self { source, program })
    }

    /// Whether this method contains a physical record movement.
    pub fn moves_record(&self) -> bool {
        moves_record(&self.program.main)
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
        execution: FormMethodSession<'_>,
    ) -> Result<bool, Error> {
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
            for (name, value) in self.program.parameters.iter().zip(arguments) {
                session.variables.insert(
                    name.clone(),
                    Variable::new(self.program.parameters_local, value),
                );
            }
        }
        let result = session
            .run_parsed(
                &self.source,
                &self.program,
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
