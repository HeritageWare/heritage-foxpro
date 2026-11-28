//! PRG syntax and the operands shared with the interpreter.

use std::rc::Rc;

mod lexer;
mod parser;

pub(super) use lexer::numeric_prefix;
#[cfg(test)]
pub(super) use lexer::{MAX_LINE_TOKENS, MAX_SOURCE_BYTES};
#[cfg(test)]
pub(super) use parser::MAX_NESTING;
pub(super) use parser::parse;

#[derive(Clone, Debug)]
pub(super) enum Value {
    Character(Rc<str>),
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
    Unary(Op, Box<Expr>),
    Binary(Op, Box<Expr>, Box<Expr>),
    Call(Function, Vec<Expr>),
}

#[derive(Clone, Copy)]
pub(super) enum Function {
    Len,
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

impl Function {
    fn named(name: &str) -> Option<(Self, usize)> {
        Some(match name {
            "LEN" => (Self::Len, 1),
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
            "RECCOUNT" => (Self::Table(TableFunction::Reccount), 0),
            "FCOUNT" => (Self::Table(TableFunction::Fcount), 0),
            "CPDBF" => (Self::Table(TableFunction::Cpdbf), 0),
            "RECNO" => (Self::Table(TableFunction::Recno), 0),
            "DELETED" => (Self::Table(TableFunction::Deleted), 0),
            "EOF" => (Self::Table(TableFunction::Eof), 0),
            "BOF" => (Self::Table(TableFunction::Bof), 0),
            _ => return None,
        })
    }
}

pub(super) type Statement = Located<Command>;

pub(super) enum Command {
    Local(Vec<String>),
    Store(Vec<String>, Expr),
    Print(bool, Vec<Expr>),
    If(Expr, Vec<Statement>, Vec<Statement>),
    While(Expr, Vec<Statement>),
    Loop,
    Exit,
    Return(Option<Expr>),
    Exact(bool),
    Deleted(bool),
    Count(String),
    GoTop,
    GoBottom,
    Skip(Option<Expr>),
    Launch { form: bool, path: Expr },
    ReadEvents,
}
