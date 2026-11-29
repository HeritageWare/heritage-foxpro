//! Documentation-backed Visual FoxPro error codes and runtime diagnostics.

use std::fmt;
use std::sync::Arc;

use super::syntax::Value;

/// The VFPX numerical error index for Visual FoxPro 9.0 SP2.
pub const ERROR_INDEX_URL: &str = "https://www.vfphelp.com/vfp9/_5wn12q0uf.htm";

/// An entry in the public numerical error index.
#[derive(Clone, Copy, Debug)]
pub struct ErrorReference {
    /// The documented Visual FoxPro error number.
    pub code: u16,
    /// The heading in the public index. It may contain example placeholders.
    pub title: &'static str,
    topic: &'static str,
}

impl ErrorReference {
    /// The documentation topic for this error.
    pub fn url(self) -> String {
        format!("https://www.vfphelp.com/vfp9/{}", self.topic)
    }

    /// The runtime condition mapped to this number, if one is implemented.
    pub fn runtime_condition(self) -> Option<&'static str> {
        match self.code {
            END_OF_FILE => Some("SKIP forward from end of file"),
            RECORD_OUT_OF_RANGE => Some("GO with a physical record number outside the table"),
            DATA_TYPE_MISMATCH => Some("Binary operation with incompatible operand types"),
            VARIABLE_NOT_FOUND => Some("Unresolved memory variable"),
            ALIAS_NOT_FOUND => Some("Unresolved work-area alias"),
            BEGINNING_OF_FILE => Some("SKIP backward from beginning of file"),
            NO_OPEN_TABLE => Some("GO or SKIP with no open table"),
            USER_ERROR => Some("ERROR with a character message"),
            DIVIDE_BY_ZERO => Some("Numeric division by zero"),
            UNHANDLED_EXCEPTION => {
                Some("Structured exception reaching the procedural or system handler")
            }
            USER_THROWN => Some("THROW with a user value or without a current exception"),
            _ => None,
        }
    }
}

/// Enumerates documented numbers in ascending order.
pub fn error_catalog() -> impl Iterator<Item = ErrorReference> {
    include_str!("../../../coverage/vfp-errors.tsv")
        .lines()
        .skip(1)
        .map(|row| {
            let (code, rest) = row.split_once('\t').expect("generated error number");
            let (title, topic) = rest.split_once('\t').expect("generated error topic");
            ErrorReference {
                code: code.parse().expect("generated error number is numeric"),
                title,
                topic,
            }
        })
}

/// Looks up a documented error by number.
pub fn error_reference(code: u16) -> Option<ErrorReference> {
    error_catalog().find(|entry| entry.code == code)
}

pub(in crate::runtime) const END_OF_FILE: u16 = 4;
pub(in crate::runtime) const RECORD_OUT_OF_RANGE: u16 = 5;
pub(super) const DATA_TYPE_MISMATCH: u16 = 9;
pub(super) const VARIABLE_NOT_FOUND: u16 = 12;
pub(super) const ALIAS_NOT_FOUND: u16 = 13;
pub(in crate::runtime) const BEGINNING_OF_FILE: u16 = 38;
pub(super) const NO_OPEN_TABLE: u16 = 52;
pub(super) const USER_ERROR: u16 = 1098;
pub(super) const DIVIDE_BY_ZERO: u16 = 1307;
pub(super) const UNHANDLED_EXCEPTION: u16 = 2059;
pub(super) const USER_THROWN: u16 = 2071;

/// The origin of a PRG diagnostic.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ErrorKind {
    /// A failure associated with a documented Visual FoxPro error number.
    VisualFoxPro(u16),
    /// A diagnostic from the Heritage runtime without a verified VFP number.
    Heritage,
    /// A failure reported by the embedding host or output sink.
    Host,
}

/// A PRG diagnostic on a one-based physical source line.
#[derive(Clone, Debug)]
pub struct Error {
    line: usize,
    message: String,
    kind: ErrorKind,
    program: Option<String>,
    pub(super) context: Option<Arc<SourceContext>>,
    pub(super) structured: bool,
    pub(super) skip_procedural: bool,
    pub(super) user_value: Option<Arc<Value>>,
    pub(super) details: Option<Arc<str>>,
}

#[derive(Debug)]
pub(super) struct SourceContext {
    pub(super) procedure: Arc<str>,
    pub(super) contents: Option<Arc<str>>,
    pub(super) stack_level: usize,
    pub(super) relative_line: usize,
}

impl Error {
    pub(in crate::runtime) fn new(line: usize, message: impl Into<String>) -> Self {
        Self {
            line,
            message: message.into(),
            kind: ErrorKind::Heritage,
            program: None,
            context: None,
            structured: false,
            skip_procedural: false,
            user_value: None,
            details: None,
        }
    }

    pub(in crate::runtime) fn vfp(line: usize, code: u16, message: impl Into<String>) -> Self {
        Self {
            kind: ErrorKind::VisualFoxPro(code),
            ..Self::new(line, message)
        }
    }

    pub(super) fn into_unhandled(mut self) -> Self {
        if self.structured
            && let Some(code) = self.code()
        {
            self.message = format!(
                "Unhandled Structured Exception. Original error {code}: {}",
                self.message
            );
            self.kind = ErrorKind::VisualFoxPro(UNHANDLED_EXCEPTION);
            self.structured = false;
        }
        self
    }

    /// Creates a diagnostic for a host failure that has no VFP number.
    pub fn host(line: usize, message: impl Into<String>) -> Self {
        Self {
            kind: ErrorKind::Host,
            ..Self::new(line, message)
        }
    }

    /// Identifies the source program unless an inner program already supplied it.
    pub fn with_program(mut self, name: String) -> Self {
        if self.program.is_none() {
            self.program = Some(name);
        }
        self
    }

    /// The one-based physical source line that caused the diagnostic.
    pub fn line(&self) -> usize {
        self.line
    }

    /// The runtime detail for this occurrence.
    pub fn message(&self) -> &str {
        &self.message
    }

    /// The origin of the diagnostic.
    pub fn kind(&self) -> ErrorKind {
        self.kind
    }

    /// The associated Visual FoxPro number, when available.
    pub fn code(&self) -> Option<u16> {
        match self.kind {
            ErrorKind::VisualFoxPro(code) => Some(code),
            ErrorKind::Heritage | ErrorKind::Host => None,
        }
    }

    /// The source program as supplied by the host, when available.
    pub fn program(&self) -> Option<&str> {
        self.program.as_deref()
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(program) = &self.program {
            write!(f, "{program}: ")?;
        }
        write!(f, "line {}: {}", self.line, self.message)
    }
}

impl std::error::Error for Error {}
