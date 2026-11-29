//! Scalar PRG entry points for methods hosted by the form engine.

use std::io::{self, Write};

use super::{
    CommandSession, Error, MAX_STRING_WORK_BYTES, ProceduralState, ProjectHost, Value, Variable,
    syntax,
};

const MAX_METHOD_BYTES: usize = 64 * 1024;

/// Caption writes to apply to the originating object and its enclosing form.
pub struct FormCaptions {
    root: bool,
    pub control: Option<String>,
    pub form: Option<String>,
}

impl FormCaptions {
    /// Start a method whose THIS is either a form or a member control.
    pub fn new(root: bool) -> Self {
        Self {
            root,
            control: None,
            form: None,
        }
    }

    pub(super) fn set(&mut self, form: bool, caption: String) {
        if self.root || form {
            self.form = Some(caption);
        } else {
            self.control = Some(caption);
        }
    }
}

/// Positional parameters of the Visual FoxPro Error event.
pub struct FormErrorEvent<'a> {
    pub code: u16,
    pub method: &'a str,
    pub line: usize,
}

/// Runtime services retained while a form runs its scalar methods.
pub struct FormMethodSession<'a> {
    pub procedural: &'a mut ProceduralState,
    pub host: Option<&'a mut dyn ProjectHost>,
    pub output: &'a mut dyn Write,
}

/// A bounded, parsed scalar form method.
pub struct FormMethod {
    source: String,
    program: syntax::Program,
}

impl FormMethod {
    /// Parse method source, including an optional leading PARAMETERS or LPARAMETERS declaration.
    pub fn compile(source: String) -> Result<Self, Error> {
        if source.len() > MAX_METHOD_BYTES {
            return Err(Error::new(1, "scalar form method source limit exceeded"));
        }
        let program = syntax::parse(&source)?;
        Ok(Self { source, program })
    }

    /// Run a method and report its caption writes even if a later statement fails.
    /// Object-handled errors bypass the procedural ON ERROR path.
    pub fn run(
        &self,
        method: &str,
        event: Option<FormErrorEvent<'_>>,
        object_handler: bool,
        captions: &mut FormCaptions,
    ) -> Result<(), Error> {
        self.run_in_session(
            method,
            event,
            object_handler,
            captions,
            FormMethodSession {
                procedural: &mut ProceduralState::default(),
                host: None,
                output: &mut io::sink(),
            },
        )
    }

    /// Run a method in an interactive session with inherited procedural handling.
    pub fn run_in_session(
        &self,
        method: &str,
        event: Option<FormErrorEvent<'_>>,
        object_handler: bool,
        captions: &mut FormCaptions,
        execution: FormMethodSession<'_>,
    ) -> Result<(), Error> {
        let root = captions.root;
        let mut session = CommandSession {
            program_name: method.into(),
            form_method: Some(std::mem::replace(captions, FormCaptions::new(root))),
            suppress_on_error: object_handler || event.is_some(),
            string_work_left: execution
                .procedural
                .startup_work_left
                .unwrap_or(MAX_STRING_WORK_BYTES),
            procedural: std::mem::take(execution.procedural),
            ..CommandSession::default()
        };
        if let Some(event) = event {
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
                None,
                execution.host,
                None,
                execution.output,
            )
            .map_err(Error::into_unhandled);
        *captions = session
            .form_method
            .expect("scalar form method retains caption writes");
        if session.procedural.startup_work_left.is_some() {
            session.procedural.startup_work_left = Some(session.string_work_left);
        }
        *execution.procedural = session.procedural;
        result
    }
}
