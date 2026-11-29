//! PRG syntax and the operands shared with the interpreter.

use std::collections::HashMap;
use std::ops::RangeInclusive;
use std::sync::Arc;

mod lexer;
mod parser;

pub(super) use lexer::numeric_prefix;
#[cfg(test)]
pub(super) use lexer::{MAX_LINE_TOKENS, MAX_SOURCE_BYTES};
#[cfg(test)]
pub(super) use parser::MAX_NESTING;
pub(super) use parser::{parse, parse_method, parse_property, parse_stored_routine};

#[derive(Clone, Debug)]
pub(super) enum Value {
    Character(Arc<str>),
    Exception(Arc<super::Error>),
    Object(super::objects::ObjectId),
    FormObject(super::FormObject, Arc<()>),
    Number(f64),
    Logical(bool),
    Null,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Op {
    Add,
    Subtract,
    Multiply,
    Divide,
    Modulo,
    Power,
    Contains,
    Equal,
    ExactEqual,
    NotEqual,
    Less,
    LessEqual,
    Greater,
    GreaterEqual,
    Not,
    And,
    Or,
}

impl Op {
    fn precedence(self) -> Option<u8> {
        Some(match self {
            Self::Or => 1,
            Self::And => 2,
            Self::Not => return None,
            Self::Equal
            | Self::ExactEqual
            | Self::NotEqual
            | Self::Less
            | Self::LessEqual
            | Self::Greater
            | Self::GreaterEqual => 4,
            Self::Contains => 5,
            Self::Add | Self::Subtract => 6,
            Self::Modulo => 7,
            Self::Multiply | Self::Divide => 8,
            Self::Power => 10,
        })
    }
}

pub(super) struct Located<T> {
    pub(super) line: usize,
    pub(super) value: T,
}

pub(super) struct Expr {
    pub(super) line: usize,
    pub(super) kind: ExprKind,
}

pub(super) enum ExprKind {
    Literal(Value),
    Variable(String),
    MemoryVariable(String),
    Unary(Op, Box<Expr>),
    Binary(Op, Box<Expr>, Box<Expr>),
    Call(Function, Vec<Expr>),
    RoutineCall(String, Vec<Expr>),
    Property(Box<Expr>, String),
    MemberCall(Box<Expr>, String, Vec<Expr>),
}

#[derive(Clone, Copy)]
pub(super) enum Function {
    Len,
    Asc,
    Chr,
    Cpconvert,
    Upper,
    Lower,
    Alltrim,
    Ltrim,
    Rtrim,
    Val,
    Isnull,
    Nvl,
    Iif,
    Abs,
    Int,
    Empty,
    Type,
    EvalLiteral,
    Alias,
    Used,
    SelectedArea,
    ErrorNumber,
    Message,
    LineNumber,
    ProgramName,
    CreateObject,
    NewObject,
    DoDefault,
    File(FileFunction),
    Table(TableFunction),
}

#[derive(Clone, Copy)]
pub(super) enum TableFunction {
    Reccount,
    Fcount,
    Cpdbf,
    Recno,
    Deleted,
    Eof,
    Bof,
}

#[derive(Clone, Copy)]
pub(super) enum FileFunction {
    Open,
    Create,
    Read,
    Write,
    Seek,
    Close,
    Error,
}

impl Function {
    fn named(name: &str) -> Option<(Self, RangeInclusive<usize>)> {
        use FileFunction as File;
        let (function, minimum) = match name {
            "LEN" => (Self::Len, 1),
            "ASC" => (Self::Asc, 1),
            "CHR" => (Self::Chr, 1),
            "CPCONVERT" => (Self::Cpconvert, 3),
            "UPPER" => (Self::Upper, 1),
            "LOWER" => (Self::Lower, 1),
            "ALLTRIM" => (Self::Alltrim, 1),
            "LTRIM" => (Self::Ltrim, 1),
            "RTRIM" | "TRIM" => (Self::Rtrim, 1),
            "VAL" => (Self::Val, 1),
            "ISNULL" => (Self::Isnull, 1),
            "NVL" => (Self::Nvl, 2),
            "IIF" => (Self::Iif, 3),
            "ABS" => (Self::Abs, 1),
            "INT" => (Self::Int, 1),
            "EMPTY" => (Self::Empty, 1),
            "TYPE" => (Self::Type, 1),
            "EVAL" => (Self::EvalLiteral, 1),
            "ALIAS" => (Self::Alias, 0),
            "USED" => (Self::Used, 0),
            "SELECT" => (Self::SelectedArea, 0),
            "ERROR" => (Self::ErrorNumber, 0),
            "MESSAGE" => return Some((Self::Message, 0..=1)),
            "LINENO" => return Some((Self::LineNumber, 0..=1)),
            "PROGRAM" => (Self::ProgramName, 0),
            "CREATEOBJECT" => return Some((Self::CreateObject, 1..=27)),
            "NEWOBJECT" => return Some((Self::NewObject, 2..=28)),
            "DODEFAULT" => return Some((Self::DoDefault, 0..=26)),
            "RECCOUNT" => (Self::Table(TableFunction::Reccount), 0),
            "FCOUNT" => (Self::Table(TableFunction::Fcount), 0),
            "CPDBF" => (Self::Table(TableFunction::Cpdbf), 0),
            "RECNO" => (Self::Table(TableFunction::Recno), 0),
            "DELETED" => (Self::Table(TableFunction::Deleted), 0),
            "EOF" => (Self::Table(TableFunction::Eof), 0),
            "BOF" => (Self::Table(TableFunction::Bof), 0),
            "FOPEN" => (Self::File(File::Open), 1),
            "FCREATE" => (Self::File(File::Create), 1),
            "FREAD" => (Self::File(File::Read), 2),
            "FWRITE" => (Self::File(File::Write), 2),
            "FSEEK" => (Self::File(File::Seek), 2),
            "FCLOSE" => (Self::File(File::Close), 1),
            "FERROR" => (Self::File(File::Error), 0),
            _ => return None,
        };
        let optional = matches!(
            function,
            Self::File(File::Open | File::Create | File::Write | File::Seek)
        );
        Some((function, minimum..=minimum + usize::from(optional)))
    }
}

pub(super) type Statement = Located<Command>;

pub(super) struct Program {
    pub(super) main: Vec<Statement>,
    pub(super) parameters: Vec<String>,
    pub(super) parameters_local: bool,
    pub(super) routines: HashMap<String, Arc<Routine>>,
    pub(super) classes: HashMap<String, Arc<Class>>,
}

pub(super) struct Class {
    pub(super) line: usize,
    pub(super) parent: String,
    pub(super) library: Option<String>,
    pub(super) properties: Vec<Property>,
    pub(super) children: Vec<Child>,
    pub(super) methods: HashMap<String, Result<Arc<Routine>, super::Error>>,
}

pub(super) struct Property {
    pub(super) path: Vec<String>,
    pub(super) value: Expr,
}

pub(super) struct Child {
    pub(super) name: String,
    pub(super) class: String,
    pub(super) initialize: bool,
    pub(super) properties: Vec<Property>,
    pub(super) definition: Option<Arc<Class>>,
}

pub(super) struct Routine {
    pub(super) line: usize,
    pub(super) parameters: Vec<String>,
    pub(super) body: Vec<Statement>,
}

pub(super) enum Argument {
    Value(Expr),
    Reference(String, usize),
}

pub(super) enum AreaSelector {
    Number(u16),
    Alias(String),
}

pub(super) struct ForLoop {
    pub(super) counter: String,
    pub(super) initial: Expr,
    pub(super) limit: Expr,
    pub(super) step: Option<Expr>,
    pub(super) body: Vec<Statement>,
}

pub(super) enum Command {
    Local(Vec<String>),
    Store(Vec<String>, Expr),
    SetProperty(Expr, String, Expr),
    CallMember(Expr, String, Vec<Expr>),
    Evaluate(Expr),
    Print(bool, Vec<Expr>),
    If(Expr, Vec<Statement>, Vec<Statement>),
    While(Expr, Vec<Statement>),
    For(ForLoop),
    Case(Vec<(Expr, Vec<Statement>)>, Vec<Statement>),
    Loop,
    Exit,
    Return(Option<Expr>),
    Raise(Expr, Option<Expr>),
    OnError(Option<Arc<Statement>>),
    Retry,
    Try {
        body: Vec<Statement>,
        catches: Vec<Catch>,
        finally: Vec<Statement>,
    },
    Throw(Option<Expr>),
    Exact(bool),
    Deleted(bool),
    Count(String),
    GoTop,
    GoBottom,
    GoRecord(Expr),
    Skip(Option<Expr>),
    Use {
        path: Option<Expr>,
        area: Option<AreaSelector>,
        alias: Option<String>,
    },
    SelectArea(AreaSelector),
    SelectAlias(Expr),
    CallRoutine(String, Vec<Argument>),
    Launch {
        form: bool,
        path: Expr,
        arguments: Vec<Argument>,
    },
    ReadEvents,
    ClearEvents,
}

pub(super) struct Catch {
    pub(super) binding: Option<String>,
    pub(super) condition: Option<Expr>,
    pub(super) body: Vec<Statement>,
}
