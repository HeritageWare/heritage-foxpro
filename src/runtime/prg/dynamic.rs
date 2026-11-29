//! Evaluate expressions and macro substitutions in the current PRG scope.

use std::sync::Arc;

use super::preprocessor::{macro_name, quoted};
use super::syntax::{self, Value};
use super::{Error, Flow, Runtime, VARIABLE_NOT_FOUND};

const MAX_DYNAMIC_BYTES: usize = 64 * 1024;
const MAX_MACRO_DEPTH: usize = 16;

impl Runtime<'_, '_, '_> {
    pub(super) fn macro_value(&self, name: &str, line: usize) -> Result<Arc<str>, Error> {
        let variable = self.variable(name).ok_or_else(|| {
            Error::vfp(
                line,
                VARIABLE_NOT_FOUND,
                format!("undefined macro variable {name}"),
            )
        })?;
        match &*variable.value.borrow() {
            Value::Character(text) => Ok(Arc::clone(text)),
            _ => Err(Error::new(
                line,
                "macro variable must contain character data",
            )),
        }
    }

    pub(super) fn evaluate_text(&mut self, source: &str, line: usize) -> Result<Value, Error> {
        let source = self.expand_macros(source, line)?;
        let routines = super::data_commands::routine_names(self);
        let expression = syntax::parse_expression(&source, &routines)
            .map_err(|error| Error::new(line, error.message()))?;
        self.eval(&expression)
    }

    pub(super) fn dynamic_command(&mut self, source: &str, line: usize) -> Result<Flow, Error> {
        let source = self.expand_macros(source, line)?;
        let routines = super::data_commands::routine_names(self);
        let statement = syntax::parse_dynamic_command(&source, &routines, line)?;
        self.run_statement(&statement)
    }

    fn expand_macros(&mut self, source: &str, line: usize) -> Result<String, Error> {
        let mut source = source.to_owned();
        for _ in 0..MAX_MACRO_DEPTH {
            if source.len() > MAX_DYNAMIC_BYTES {
                return Err(Error::new(line, "dynamic source size limit exceeded"));
            }
            self.string_work(source.len(), line)?;
            let mut output = String::with_capacity(source.len());
            let mut rest = source.as_str();
            let mut replaced = false;
            while !rest.is_empty() && !rest.starts_with("&&") {
                if let Some((name, width)) = macro_name(rest) {
                    let value = self.macro_value(&name.to_ascii_uppercase(), line)?;
                    if value.contains(['\r', '\n']) {
                        return Err(Error::new(line, "macro values must fit on one source line"));
                    }
                    if output.len() + value.len() > MAX_DYNAMIC_BYTES {
                        return Err(Error::new(line, "dynamic source size limit exceeded"));
                    }
                    output.push_str(&value);
                    rest = &rest[width..];
                    replaced = true;
                } else {
                    let width = quoted(rest)
                        .unwrap_or_else(|| rest.chars().next().expect("nonempty text").len_utf8());
                    output.push_str(&rest[..width]);
                    rest = &rest[width..];
                }
            }
            if !replaced {
                return Ok(source);
            }
            source = output;
        }
        Err(Error::new(line, "macro expansion depth exceeded"))
    }
}
