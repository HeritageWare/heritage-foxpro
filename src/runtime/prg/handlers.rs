//! Procedural handlers and structured exceptions for the PRG runtime.

use std::sync::Arc;

use super::diagnostic::{SourceContext, USER_THROWN};
use super::syntax::{Catch, Expr, Function, Statement, Value};
use super::{
    Error, Flow, ProgramFrame, Runtime, USER_ERROR, VARIABLE_NOT_FOUND, error_reference, truth,
};

#[derive(Clone)]
pub(super) struct RegisteredHandler {
    statement: Arc<Statement>,
    pub(super) source: Arc<str>,
    program: Arc<ProgramFrame>,
    procedure: Arc<str>,
    procedure_line: usize,
}

#[derive(Default)]
pub(super) struct Handlers {
    pub(super) on_error: Option<RegisteredHandler>,
    pub(super) last_message: Option<Arc<str>>,
    pub(super) active: Option<Error>,
    current_exception: Option<Arc<Error>>,
    protected: usize,
    structured_depth: usize,
    retry: bool,
}

impl Handlers {
    pub(super) fn new(on_error: Option<RegisteredHandler>, last_message: Option<Arc<str>>) -> Self {
        Self {
            on_error,
            last_message,
            ..Self::default()
        }
    }
}

impl Runtime<'_, '_, '_> {
    pub(super) fn capture_error(&self, mut error: Error) -> Error {
        if error.code().is_some() && error.context.is_none() {
            let contents = self.program.line_contents(error.line());
            if !self.program.name.is_empty() {
                error = error.with_program(self.program.name.to_string());
            }
            error.context = Some(Arc::new(SourceContext {
                procedure: Arc::clone(&self.procedure),
                contents,
                stack_level: self.callers.len() + 1,
                relative_line: error.line().saturating_sub(self.procedure_line),
            }));
        }
        error
    }

    pub(super) fn register_handler(&mut self, statement: Option<&Arc<Statement>>, line: usize) {
        self.handlers.on_error = if self.handlers.active.is_some() {
            None
        } else {
            statement.map(|statement| RegisteredHandler {
                statement: Arc::clone(statement),
                source: match &statement.value {
                    super::syntax::Command::Dynamic(source) => Arc::from(source.as_str()),
                    _ => self.handler_source(line),
                },
                program: Arc::clone(&self.program),
                procedure: Arc::clone(&self.procedure),
                procedure_line: self.procedure_line,
            })
        };
    }

    fn handler_source(&self, line: usize) -> Arc<str> {
        let mut source = String::new();
        for line in line.. {
            let Some(contents) = self.program.line_contents(line) else {
                break;
            };
            let code = contents[..super::preprocessor::code_end(&contents)].trim_ascii();
            let continuation = code.strip_suffix(';');
            source.push_str(continuation.unwrap_or(code));
            if continuation.is_none() {
                break;
            }
            source.push(' ');
        }
        let mut action = source.as_str();
        for _ in 0..2 {
            action = action
                .find(char::is_whitespace)
                .map_or("", |index| action[index..].trim_ascii_start());
        }
        Arc::from(action)
    }

    // A handled error resumes after this statement, or repeats it after RETRY.
    pub(super) fn dispatch_error(&mut self, error: Error) -> Result<bool, Error> {
        if error.code().is_none()
            || self.suppress_on_error
            || error.skip_procedural
            || self.handlers.protected > 0
            || self.handlers.active.is_some()
            || error.structured && (self.handlers.structured_depth > 0 || !self.callers.is_empty())
        {
            return Err(error);
        }
        let Some(handler) = self.handlers.on_error.clone() else {
            return Err(error);
        };
        let retryable = !error.structured;
        let error = error.into_unhandled();
        self.handlers.last_message = Some(Arc::from(error.message()));
        self.handlers.active = Some(error);
        self.handlers.retry = false;
        let old_program = std::mem::replace(&mut self.program, handler.program);
        let old_procedure = std::mem::replace(&mut self.procedure, handler.procedure);
        let old_line = std::mem::replace(&mut self.procedure_line, handler.procedure_line);
        let result = self
            .run_statement(&handler.statement)
            .map_err(|error| self.capture_error(error));
        self.program = old_program;
        self.procedure = old_procedure;
        self.procedure_line = old_line;
        let retry = std::mem::take(&mut self.handlers.retry);
        self.handlers.active = None;
        result.map_err(|mut error| {
            error.skip_procedural = true;
            error
        })?;
        Ok(retry && retryable)
    }

    pub(super) fn retry(&mut self, line: usize) -> Result<Flow, Error> {
        if self.handlers.active.is_none() {
            return Err(Error::new(
                line,
                "RETRY requires an active ON ERROR handler",
            ));
        }
        self.handlers.retry = true;
        Ok(Flow::Return(Value::Logical(true)))
    }

    pub(super) fn try_block(
        &mut self,
        body: &[Statement],
        catches: &[Catch],
        finally: &[Statement],
    ) -> Result<Flow, Error> {
        self.handlers.structured_depth += 1;
        self.handlers.protected += 1;
        let outcome = self.block(body);
        self.handlers.protected -= 1;

        let previous = self.handlers.current_exception.clone();
        let outcome = match outcome {
            Err(error) if error.code().is_some() => {
                let exception = Arc::new(error);
                self.handlers.current_exception = Some(Arc::clone(&exception));
                self.catch_exception(catches, exception)
            }
            other => other,
        };

        let cleanup = self.block(finally);
        self.handlers.current_exception = previous;
        self.handlers.structured_depth -= 1;
        let outcome = match cleanup {
            Ok(Flow::Next | Flow::Exit) => outcome,
            other => other,
        };
        match outcome {
            Ok(Flow::Exit) => Ok(Flow::Next),
            Err(mut error) => {
                error.structured = error.code().is_some();
                Err(error)
            }
            other => other,
        }
    }

    fn catch_exception(&mut self, catches: &[Catch], error: Arc<Error>) -> Result<Flow, Error> {
        for branch in catches {
            if let Some(binding) = &branch.binding {
                self.store(binding, Value::Exception(Arc::clone(&error)));
            }
            if let Some(condition) = &branch.condition {
                let result = self
                    .eval(condition)
                    .and_then(|value| truth(&value, condition.line));
                if !matches!(result, Ok(true)) {
                    if let Some(binding) = &branch.binding {
                        self.store(binding, Value::Null);
                    }
                    result?;
                    continue;
                }
            }
            return self.block(&branch.body);
        }
        Err(Arc::unwrap_or_clone(error))
    }

    pub(super) fn throw(&mut self, value: Option<&Expr>, line: usize) -> Result<Flow, Error> {
        let mut error = Error::vfp(line, USER_THROWN, "User Thrown Error.");
        if let Some(value) = value {
            let value = self.eval(value)?;
            let mut link = &value;
            for _ in 0..64 {
                let Value::Exception(exception) = link else {
                    break;
                };
                let Some(next) = &exception.user_value else {
                    break;
                };
                link = next;
            }
            if matches!(link, Value::Exception(exception) if exception.user_value.is_some()) {
                return Err(Error::new(line, "exception chain limit exceeded"));
            }
            error.user_value = Some(Arc::new(value));
        } else if let Some(current) = &self.handlers.current_exception {
            error = current.as_ref().clone();
        }
        error.structured = true;
        Err(error)
    }

    pub(super) fn raise(
        &mut self,
        value: &Expr,
        detail: Option<&Expr>,
        line: usize,
    ) -> Result<Flow, Error> {
        let value = self.eval(value)?;
        let code = match value {
            Value::Character(message) if detail.is_none() => {
                self.string_work(message.len(), line)?;
                return Err(Error::vfp(line, USER_ERROR, message.as_ref()));
            }
            Value::Number(number)
                if number.fract() == 0.0 && (1.0..=f64::from(u16::MAX)).contains(&number) =>
            {
                number as u16
            }
            _ => {
                return Err(Error::new(
                    line,
                    "ERROR requires a documented integer code or a character message",
                ));
            }
        };
        let reference = error_reference(code).ok_or_else(|| {
            Error::new(
                line,
                format!("ERROR number {code} is outside the documented profile"),
            )
        })?;
        if let Some(detail) = detail {
            if code != VARIABLE_NOT_FOUND {
                return Err(Error::new(
                    line,
                    "ERROR message substitution is supported for error 12 only",
                ));
            }
            let Value::Character(name) = self.eval(detail)? else {
                return Err(Error::new(
                    line,
                    "ERROR message substitution requires character data",
                ));
            };
            self.string_work(name.len(), line)?;
            let mut error = Error::vfp(line, code, format!("Variable '{name}' not found."));
            error.details = Some(name);
            return Err(error);
        }
        let message = if code == VARIABLE_NOT_FOUND {
            "Variable not found."
        } else {
            reference.title
        };
        Err(Error::vfp(line, code, message))
    }

    pub(super) fn exception_property(
        &self,
        value: Value,
        name: &str,
        line: usize,
    ) -> Result<Value, Error> {
        let Value::Exception(error) = value else {
            return Err(Error::new(
                line,
                "exception property requires an Exception object",
            ));
        };
        let context = error.context.as_ref();
        let number = |value: usize| Value::Number(value as f64);
        let text = |value: &str| Value::Character(value.into());
        Ok(match name {
            "ERRORNO" => Value::Number(f64::from(error.code().unwrap_or_default())),
            "MESSAGE" => text(error.message()),
            "LINENO" => number(error.line()),
            "PROCEDURE" => text(context.map_or("", |context| &context.procedure)),
            "LINECONTENTS" => Value::Character(
                context
                    .and_then(|context| context.contents.clone())
                    .unwrap_or_default(),
            ),
            "STACKLEVEL" => number(context.map_or(0, |context| context.stack_level)),
            "DETAILS" => Value::Character(error.details.clone().unwrap_or_default()),
            "USERVALUE" => error.user_value.as_deref().cloned().unwrap_or(Value::Null),
            _ => {
                return Err(Error::new(
                    line,
                    format!("unsupported Exception property {name}"),
                ));
            }
        })
    }

    pub(super) fn program_info(&self, path: bool, level: Option<i32>) -> Value {
        if level == Some(-1) {
            return Value::Number(self.execution_stack.len().max(1) as f64);
        }
        if level == Some(0) {
            let value = self
                .handlers
                .active
                .as_ref()
                .and_then(|error| {
                    if path {
                        error.program().map(Arc::from)
                    } else {
                        error
                            .context
                            .as_ref()
                            .map(|context| Arc::clone(&context.procedure))
                    }
                })
                .unwrap_or_default();
            return Value::Character(value);
        }
        if let Some(level) = level {
            let index = level.saturating_sub(1).max(0) as usize;
            let value = self
                .execution_stack
                .get(index)
                .map(|(name, frame)| {
                    if path {
                        self.form_procedure_path(name, frame)
                            .unwrap_or_else(|| Arc::clone(&frame.name))
                    } else {
                        Arc::clone(name)
                    }
                })
                .unwrap_or_default();
            return Value::Character(value);
        }
        let error = self.handlers.active.as_ref();
        let current = if path {
            self.form_procedure_path(&self.procedure, &self.program)
                .or_else(|| error.and_then(Error::program).map(Arc::from))
                .unwrap_or_else(|| Arc::clone(&self.program.name))
        } else {
            error.and_then(|error| error.context.as_ref()).map_or_else(
                || Arc::clone(&self.procedure),
                |context| Arc::clone(&context.procedure),
            )
        };
        Value::Character(current)
    }

    pub(super) fn error_function(
        &mut self,
        function: Function,
        args: &[Expr],
        line: usize,
    ) -> Result<Value, Error> {
        if matches!(function, Function::ProgramName) {
            let level = args
                .first()
                .map(|argument| match self.eval(argument)? {
                    Value::Number(value)
                        if value.fract() == 0.0
                            && (-1.0..=f64::from(i32::MAX)).contains(&value) =>
                    {
                        Ok(value as i32)
                    }
                    _ => Err(Error::new(line, "PROGRAM requires a valid stack level")),
                })
                .transpose()?;
            return Ok(self.program_info(false, level));
        }
        let relative_or_source = if let Some(argument) = args.first() {
            if !matches!(self.eval(argument)?, Value::Number(1.0)) {
                return Err(Error::new(
                    line,
                    "MESSAGE and LINENO accept only 1 as an optional argument",
                ));
            }
            true
        } else {
            false
        };
        let active = self.handlers.active.as_ref();
        let context = active.and_then(|error| error.context.as_ref());
        Ok(match function {
            Function::ErrorNumber => {
                Value::Number(f64::from(active.and_then(Error::code).unwrap_or_default()))
            }
            Function::Message if relative_or_source => Value::Character(
                context
                    .and_then(|context| context.contents.clone())
                    .unwrap_or_default(),
            ),
            Function::Message => {
                Value::Character(self.handlers.last_message.clone().unwrap_or_default())
            }
            Function::LineNumber => {
                let line = if relative_or_source {
                    context.map_or(line.saturating_sub(self.procedure_line), |context| {
                        context.relative_line
                    })
                } else {
                    active.map_or(line, Error::line)
                };
                Value::Number(line as f64)
            }
            _ => unreachable!("diagnostic function dispatch"),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::{CommandSession, run};

    #[test]
    fn procedural_handler_resumes_and_retains_message() {
        let mut output = Vec::new();
        run(
            "ON ERROR DO trap WITH ERROR(), MESSAGE(), LINENO(), PROGRAM()\n\
             DO failing\n\
             ? ERROR(), MESSAGE()\n\
             ON ERROR\n\
             RETURN\n\
             PROCEDURE failing\n\
             ERROR 'test message'\n\
             ? 'continued'\n\
             ENDPROC\n\
             PROCEDURE trap\n\
             LPARAMETERS code, description, sourceLine, procedureName\n\
             ? code, description, sourceLine, procedureName\n\
             ? MESSAGE(1), LINENO(1)\n\
             ENDPROC",
            &mut output,
        )
        .unwrap();
        assert_eq!(output, b"\r\n1098 test message 7 FAILING\r\nERROR 'test message' 1\r\ncontinued\r\n0 test message");
    }

    #[test]
    fn retry_reexecutes_statement_and_session_handler_can_be_reset() {
        let mut output = Vec::new();
        run(
            "attempt = 0\n\
             ON ERROR DO retryOnce WITH attempt\n\
             result = 1 / attempt\n\
             ? result\n\
             PROCEDURE retryOnce\n\
             LPARAMETERS counter\n\
             counter = 1\n\
             RETRY\n\
             ENDPROC",
            &mut output,
        )
        .unwrap();
        assert_eq!(output, b"\r\n1");

        let mut session = CommandSession::default();
        output.clear();
        session.execute("ON ERROR ? ERROR()", &mut output).unwrap();
        session
            .execute("ERROR 'next command'", &mut output)
            .unwrap();
        assert_eq!(output, b"\r\n1098");
        session.execute("ON ERROR", &mut output).unwrap();
        assert_eq!(
            session
                .execute("ERROR 'unhandled'", &mut output)
                .unwrap_err()
                .code(),
            Some(1098)
        );
    }

    #[test]
    fn catch_filters_finally_and_procedural_priority() {
        let mut output = Vec::new();
        run(
            "ON ERROR ? 'handler', ERROR()\n\
             TRY\n\
             ERROR 12, 'item'\n\
             ? 'unreachable'\n\
             CATCH TO rejected WHEN rejected.ErrorNo = 9\n\
             ? 'unreachable'\n\
             CATCH TO picked WHEN picked.ErrorNo = 12\n\
             ? picked.ErrorNo, picked.Message, picked.Details, picked.LineNo\n\
             ERROR 'in catch'\n\
             ? 'after handler'\n\
             FINALLY\n\
             ? ISNULL(rejected), picked.LineContents\n\
             ENDTRY\n\
             ? 'done'",
            &mut output,
        )
        .unwrap();
        assert_eq!(output, b"\r\n12 Variable 'item' not found. item 3\r\nhandler 1098\r\nafter handler\r\n.T. ERROR 12, 'item'\r\ndone");
    }

    #[test]
    fn nested_throw_carries_original_or_user_value_and_runs_cleanup() {
        let mut output = Vec::new();
        run(
            "TRY\n\
             TRY\n\
             TRY\n\
             ERROR 1307\n\
             CATCH TO inner\n\
             THROW\n\
             FINALLY\n\
             ? 'inner cleanup'\n\
             ENDTRY\n\
             CATCH TO middle\n\
             ? middle.ErrorNo, middle.LineNo\n\
             THROW middle\n\
             ENDTRY\n\
             CATCH TO outer\n\
             ? outer.ErrorNo, outer.UserValue.ErrorNo, outer.UserValue.LineNo\n\
             EXIT\n\
             ? 'unreachable'\n\
             FINALLY\n\
             ? 'outer cleanup'\n\
             ENDTRY",
            &mut output,
        )
        .unwrap();
        assert_eq!(
            output,
            b"\r\ninner cleanup\r\n1307 4\r\n2071 1307 4\r\nouter cleanup"
        );
    }

    #[test]
    fn unhandled_structured_errors_run_finally_before_escalating() {
        let source = "TRY\nERROR 'first'\nFINALLY\n? 'cleanup'\nENDTRY";
        let mut output = Vec::new();
        let error = run(source, &mut output).unwrap_err();
        assert_eq!(error.code(), Some(2059));
        assert_eq!(error.line(), 2);
        assert!(error.message().contains("Original error 1098: first"));
        assert_eq!(output, b"\r\ncleanup");

        output.clear();
        run(
            &format!("ON ERROR ? ERROR()\n{source}\n? 'done'"),
            &mut output,
        )
        .unwrap();
        assert_eq!(output, b"\r\ncleanup\r\n2059\r\ndone");
    }

    #[test]
    fn procedural_failures_are_not_recursive_and_retry_respects_limits() {
        let mut output = Vec::new();
        let error = run(
            "ON ERROR ? missing\nIF .T.\nERROR 'first'\nENDIF",
            &mut output,
        )
        .unwrap_err();
        assert_eq!(error.code(), Some(12));
        assert_eq!(output, b"\r\n");

        let error = run("ON ERROR RETRY\nERROR 12", &mut Vec::new()).unwrap_err();
        assert_eq!(error.code(), None);
        assert!(error.message().contains("execution step limit"));
    }
}
