//! PRG syntax and the operands shared with the interpreter.

use std::collections::HashMap;
use std::ops::RangeInclusive;
use std::sync::Arc;

use super::stdlib::{arrays::VfpArray, commands, filesys::CastType, math_date::VfpDateTime};

mod lexer;
mod parser;

#[cfg(test)]
pub(super) use lexer::{MAX_LINE_TOKENS, MAX_SOURCE_BYTES};
pub(super) use lexer::{numeric_prefix, starts_text};
#[cfg(test)]
pub(super) use parser::MAX_NESTING;
pub(super) use parser::{
    MAX_AREA_NUMBER, parse, parse_dynamic_command, parse_expression, parse_for_session,
    parse_method, parse_property, parse_sql_command, parse_standard_command, parse_stored_routine,
    parse_target,
};

#[derive(Clone, Debug)]
pub(super) enum Value {
    Character(Arc<str>),
    Exception(Arc<super::Error>),
    Object(super::objects::ObjectId),
    FormObject(super::FormObject, Arc<()>),
    Number(f64),
    Date([u8; 8]),
    DateTime(VfpDateTime),
    Currency(i64),
    Binary(Arc<[u8]>),
    Array(Arc<VfpArray>),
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

impl Expr {
    // The v1 wire format stores a call's explicit reference as a memory operand.
    pub(super) fn explicit_reference(&self) -> Option<&str> {
        match &self.kind {
            ExprKind::MemoryVariable(name) => name.strip_prefix('@'),
            _ => None,
        }
    }
}

pub(super) enum ExprKind {
    Literal(Value),
    Variable(String),
    MemoryVariable(String),
    Macro(String),
    Unary(Op, Box<Expr>),
    Binary(Op, Box<Expr>, Box<Expr>),
    Call(Function, Vec<Expr>),
    RoutineCall(String, Vec<Expr>),
    Builtin(String, Vec<Expr>),
    ArrayIndex(String, Vec<Expr>),
    Cast(Box<Expr>, CastType),
    Grouped(Box<Expr>),
    WithReceiver,
    Property(Box<Expr>, String),
    MemberCall(Box<Expr>, String, Vec<Expr>),
}

// Bracket indices travel through the existing member-call opcode.
pub(super) const MEMBER_INDEX_PREFIX: &str = "[]";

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
    Evaluate,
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
    Session(SessionFunction),
}

#[derive(Clone, Copy)]
pub(super) enum SessionFunction {
    Dbc,
    TxnLevel,
    CursorSetProp,
    CursorGetProp,
    GetFldState,
    OldVal,
    TableUpdate,
    TableRevert,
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
    Found,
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
    pub(super) fn arity(self) -> RangeInclusive<usize> {
        use FileFunction as File;
        use SessionFunction as Session;
        match self {
            Self::Session(Session::Dbc | Session::TxnLevel) => 0..=0,
            Self::Session(Session::CursorSetProp) => 2..=3,
            Self::Session(Session::CursorGetProp | Session::GetFldState | Session::OldVal) => 1..=2,
            Self::Session(Session::TableUpdate) => 0..=3,
            Self::Session(Session::TableRevert) => 0..=2,
            Self::Used
            | Self::ErrorNumber
            | Self::Table(TableFunction::Cpdbf | TableFunction::Found)
            | Self::File(File::Error) => 0..=0,
            Self::Alias | Self::SelectedArea | Self::Table(_) => 0..=1,
            Self::Message | Self::LineNumber | Self::ProgramName => 0..=1,
            Self::DoDefault => 0..=26,
            Self::CreateObject => 1..=27,
            Self::NewObject => 2..=28,
            Self::File(File::Open | File::Create) => 1..=2,
            Self::File(File::Write | File::Seek) => 2..=3,
            Self::File(File::Read) | Self::Nvl => 2..=2,
            Self::Iif | Self::Cpconvert => 3..=3,
            _ => 1..=1,
        }
    }

    fn named(name: &str) -> Option<(Self, RangeInclusive<usize>)> {
        use FileFunction as File;
        use SessionFunction as Session;
        let function = match name {
            "DBC" => Self::Session(Session::Dbc),
            "TXNLEVEL" => Self::Session(Session::TxnLevel),
            "CURSORSETPROP" => Self::Session(Session::CursorSetProp),
            "CURSORGETPROP" => Self::Session(Session::CursorGetProp),
            "GETFLDSTATE" => Self::Session(Session::GetFldState),
            "OLDVAL" => Self::Session(Session::OldVal),
            "TABLEUPDATE" => Self::Session(Session::TableUpdate),
            "TABLEREVERT" => Self::Session(Session::TableRevert),
            "LEN" => Self::Len,
            "ASC" => Self::Asc,
            "CHR" => Self::Chr,
            "CPCONVERT" => Self::Cpconvert,
            "UPPER" => Self::Upper,
            "LOWER" => Self::Lower,
            "ALLTRIM" => Self::Alltrim,
            "LTRIM" => Self::Ltrim,
            "RTRIM" | "TRIM" => Self::Rtrim,
            "VAL" => Self::Val,
            "ISNULL" => Self::Isnull,
            "NVL" => Self::Nvl,
            "IIF" => Self::Iif,
            "ABS" => Self::Abs,
            "INT" => Self::Int,
            "EMPTY" => Self::Empty,
            "TYPE" => Self::Type,
            "EVAL" => Self::EvalLiteral,
            "EVALUATE" => Self::Evaluate,
            "ALIAS" => Self::Alias,
            "USED" => Self::Used,
            "SELECT" => Self::SelectedArea,
            "ERROR" => Self::ErrorNumber,
            "MESSAGE" => Self::Message,
            "LINENO" => Self::LineNumber,
            "PROGRAM" | "PROG" => Self::ProgramName,
            "CREATEOBJECT" => Self::CreateObject,
            "NEWOBJECT" => Self::NewObject,
            "DODEFAULT" => Self::DoDefault,
            "RECCOUNT" => Self::Table(TableFunction::Reccount),
            "FCOUNT" => Self::Table(TableFunction::Fcount),
            "CPDBF" => Self::Table(TableFunction::Cpdbf),
            "RECNO" => Self::Table(TableFunction::Recno),
            "DELETED" => Self::Table(TableFunction::Deleted),
            "EOF" => Self::Table(TableFunction::Eof),
            "FOUND" => Self::Table(TableFunction::Found),
            "BOF" => Self::Table(TableFunction::Bof),
            "FOPEN" => Self::File(File::Open),
            "FCREATE" => Self::File(File::Create),
            "FREAD" => Self::File(File::Read),
            "FWRITE" => Self::File(File::Write),
            "FSEEK" => Self::File(File::Seek),
            "FCLOSE" => Self::File(File::Close),
            "FERROR" => Self::File(File::Error),
            _ => return None,
        };
        Some((function, function.arity()))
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

pub(super) enum Transaction {
    Begin,
    End,
    Rollback,
}

pub(super) enum Mutation {
    Insert(Vec<String>, Vec<Expr>),
    Update(Vec<(String, Expr)>, Option<Expr>),
    Delete(Option<Expr>),
    AddColumn(FieldDefinition),
}

pub(super) struct Target {
    pub name: String,
    pub indices: Vec<Expr>,
}

impl Target {
    // Keep the receiver in the existing target operand list for compiled PRGs.
    fn for_member(receiver: Expr, name: String, indices: Vec<Expr>) -> Self {
        let mut operands = Vec::with_capacity(indices.len() + 1);
        operands.push(receiver);
        operands.extend(indices);
        Self {
            name: format!(".{name}"),
            indices: operands,
        }
    }

    pub(super) fn member(&self) -> Option<(&Expr, &str, &[Expr])> {
        let name = self.name.strip_prefix('.')?;
        let (receiver, indices) = self.indices.split_first()?;
        Some((receiver, name, indices))
    }
}

pub(super) enum UseArea {
    Fixed(AreaSelector),
    Expression(Expr),
}

#[derive(Clone, Copy)]
pub(super) enum ArrayScope {
    Existing,
    Local,
    Private,
    Public,
}

pub(super) struct StandardStatement {
    pub source: String,
    pub command: StandardCommand,
}

pub(super) enum StandardCommand {
    Private(NameSelection),
    Public(Vec<String>),
    ReleaseVariables(NameSelection),
    ReleaseLibraries {
        class: bool,
        paths: Vec<Expr>,
    },
    Session(SessionCommand),
    CreateCursor,
    Use {
        path: Option<Expr>,
        area: Option<UseArea>,
        alias: Option<String>,
        options: UseOptions,
    },
    ModifyDatabase(Option<Expr>),
    SetText(String, String),
    SetPoint(Option<Expr>),
    SetDirectory {
        path: bool,
        expression: Expr,
        additive: bool,
    },
    Set(commands::SetAction),
    Directory(DirectoryAction, Expr),
    SetFilter(Option<String>),
    SetOrder(Option<String>, bool),
    SetExternalLibrary(String, bool),
    DeclareDll(String),
    SetLibrary {
        class: bool,
        path: Expr,
        additive: bool,
    },
    Aggregate(commands::AggregateSpec),
    Scatter(commands::ScatterSpec),
    Gather(commands::GatherSpec),
    Copy(commands::CopySpec),
    AppendGeneral,
    Append(commands::AppendFromSpec),
    Assert(commands::AssertSpec),
    Wait(commands::WaitSpec),
    Zap(commands::ZapSpec),
}

pub(super) enum NameSelection {
    Names(Vec<String>),
    All,
    Like(String),
    Except(String),
}

fn release_library_class(keyword: &str) -> Option<bool> {
    match keyword {
        "PROC" | "PROCED" | "PROCEDU" | "PROCEDUR" | "PROCEDURE" | "PROCEDURES" | "PROCE" => {
            Some(false)
        }
        "CLASSLIB" => Some(true),
        _ => None,
    }
}

impl NameSelection {
    pub(super) fn matches(&self, name: &str) -> bool {
        match self {
            Self::Names(names) => names.iter().any(|candidate| candidate == name),
            Self::All => true,
            Self::Like(pattern) => wildcard_name(pattern, name),
            Self::Except(pattern) => !wildcard_name(pattern, name),
        }
    }
}

fn wildcard_name(pattern: &str, name: &str) -> bool {
    let pattern = pattern.as_bytes();
    let name = name.as_bytes();
    let (mut p, mut n) = (0, 0);
    let mut star = None;
    while n < name.len() {
        match pattern.get(p) {
            Some(&byte) if byte == b'?' || byte.eq_ignore_ascii_case(&name[n]) => {
                p += 1;
                n += 1;
            }
            Some(b'*') => {
                p += 1;
                star = Some((p, n));
            }
            _ => {
                let Some((after_star, consumed)) = star else {
                    return false;
                };
                p = after_star;
                n = consumed + 1;
                star = Some((p, n));
            }
        }
    }
    pattern[p..].iter().all(|&byte| byte == b'*')
}

#[derive(Clone, Copy)]
pub(super) enum DirectoryAction {
    Change,
    Create,
    Remove,
}

#[derive(Clone, Copy)]
pub(super) enum UiAction {
    Define,
    Show,
    Hide,
    Manage,
    Bind,
}

pub(super) enum SessionCommand {
    Clear(String),
    Close(String, bool),
    Release(String),
    Key {
        push: bool,
        modifier: bool,
    },
    Menu {
        push: bool,
        name: String,
    },
    OnKey(String, String),
    Ui {
        action: UiAction,
        target: String,
        names: Vec<String>,
    },
}

pub(super) enum Command {
    Local(Vec<String>),
    Store(Vec<String>, Expr),
    StoreTargets(Vec<Target>, Expr),
    Dimension(ArrayScope, Vec<Target>),
    Standard(Box<StandardStatement>),
    Scan(String, Vec<Statement>),
    Text(commands::TextOptions, String),
    With(Expr, Vec<Statement>),
    ForEach(String, Expr, Vec<Statement>),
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
    EngineBehavior(crate::data_session::EngineBehavior),
    MultiLocks(bool),
    Transaction(Transaction),
    OpenDatabase(Expr),
    CreateDatabase(String),
    SetDatabase(Option<String>),
    CloseDatabases,
    Mutation(String, Mutation),
    Report(String, Option<String>, bool),
    CreateTable(Expr, Vec<FieldDefinition>),
    AppendBlank,
    Replace(Vec<(String, Expr)>, Option<Expr>),
    Mark(bool, Option<Expr>),
    Pack,
    Index(Expr, String, IndexTarget),
    SetOrder(Option<String>),
    Seek(Expr),
    Sql(String),
    Dynamic(String),
    Count(String),
    GoTop,
    GoBottom,
    GoRecord(Expr),
    Skip(Option<Expr>),
    Use {
        path: Option<Expr>,
        area: Option<AreaSelector>,
        alias: Option<String>,
        noupdate: bool,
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

#[derive(Default)]
pub(super) struct UseOptions {
    pub(super) noupdate: bool,
    pub(super) again: bool,
    pub(super) order: Option<UseOrder>,
}

pub(super) struct UseOrder {
    pub(super) name: Option<String>,
    pub(super) file: Option<String>,
    pub(super) descending: bool,
}

pub(super) struct Catch {
    pub(super) binding: Option<String>,
    pub(super) condition: Option<Expr>,
    pub(super) body: Vec<Statement>,
}

pub(super) struct FieldDefinition {
    pub(super) name: String,
    pub(super) kind: u8,
    pub(super) width: u8,
    pub(super) decimals: u8,
}

pub(super) enum IndexTarget {
    File(String),
    Tag(String),
}
