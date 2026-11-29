//! The SQL mutation entry point backed by the PRG data-command AST.

use std::io;

use super::syntax::{self, Command, Program, Statement, Value};
use super::{CommandSession, Error, ProjectHost};

/// One parsed INSERT, UPDATE, DELETE, or ALTER TABLE statement.
pub struct Mutation {
    source: String,
    program: Program,
}

impl Mutation {
    pub fn parse(source: &str) -> Result<Self, Error> {
        let program = syntax::parse(source)?;
        if !matches!(
            program.main.as_slice(),
            [Statement {
                value: Command::Mutation(..),
                ..
            }]
        ) || !program.routines.is_empty()
            || !program.parameters.is_empty()
            || !program.classes.is_empty()
        {
            return Err(Error::new(1, "expected one SQL mutation"));
        }
        Ok(Self {
            source: source.into(),
            program,
        })
    }

    /// Execute against the command session and resolve unopened tables through the host.
    pub fn execute(
        &self,
        session: &mut CommandSession,
        host: Option<&mut dyn ProjectHost>,
    ) -> Result<usize, Error> {
        session
            .run_parsed(
                &self.source,
                &self.program,
                host,
                None,
                &mut io::sink(),
                None,
            )
            .map_err(Error::into_unhandled)?;
        let tally =
            session
                .variables
                .get("_TALLY")
                .and_then(|variable| match *variable.value.borrow() {
                    Value::Number(count) => Some(count as usize),
                    _ => None,
                });
        Ok(tally.unwrap_or(0))
    }
}
