//! A bounded, independent subset of Visual FoxPro 9.0 SP2 PRG source.
//!
//! Supports scalar memory variables, expression output, IF, DO WHILE, and a
//! small set of scalar functions. A caller can supply one read-only work area
//! for metadata, record counts, and forward navigation. Character expressions
//! and identifiers are ASCII. Numeric expressions use finite f64 values and
//! the writer receives Rust's decimal rendering, without Visual FoxPro's
//! display-width and decimal settings. Language behavior is specification-derived
//! from the [VFP 9 SP2 Help] and the [Hacker's Guide to Visual FoxPro], with
//! synthetic tests.
//!
//! A project host may provide bounded DO, DO FORM, and terminal READ EVENTS.
//! Opening tables from PRG code, SQL, the shell, macros, preprocessing,
//! procedures, objects, arrays, dates, currency, and display options are
//! outside this subset.
//!
//! [VFP 9 SP2 Help]: https://www.vfphelp.com/vfp9/index.htm
//! [Hacker's Guide to Visual FoxPro]: https://hackfox.github.io/section4/s4g038.html

use std::cmp::Ordering;
use std::collections::HashMap;
use std::fmt;
use std::io::Write;
use std::rc::Rc;

use crate::dbf::Table;

const MAX_SOURCE_BYTES: usize = 1024 * 1024;
const MAX_STATEMENTS: usize = 16_384;
const MAX_LINE_TOKENS: usize = 256;
const MAX_NAME_BYTES: usize = 128;
const MAX_NESTING: usize = 64;
const MAX_STEPS: usize = 100_000;
const MAX_STRING_WORK_BYTES: usize = 8 * 1024 * 1024;

/// A syntax, execution, limit, or output error on a physical source line.
#[derive(Debug)]
pub struct Error {
    line: usize,
    message: String,
}

impl Error {
    fn new(line: usize, message: impl Into<String>) -> Self {
        Self {
            line,
            message: message.into(),
        }
    }

    /// The one-based physical source line that caused the error.
    pub fn line(&self) -> usize {
        self.line
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "line {}: {}", self.line, self.message)
    }
}

impl std::error::Error for Error {}

/// Parses and runs a single PRG, writing the results of ? and ?? to `output`.
///
/// The entire program is parsed before execution. A runtime error can leave
/// partial output. The writer remains owned by the caller.
pub fn run(source: &str, output: &mut impl Write) -> Result<(), Error> {
    CommandSession::default().execute(source, output)
}

/// Runs a PRG with the supplied table in its current work area.
///
/// Each run starts with `SET DELETED OFF`. `RECCOUNT()` counts physical
/// records, `FCOUNT()` counts user fields, and `CPDBF()` returns the numeric
/// code page or 0 when the mark is absent or unrecognized. `COUNT TO` stores a
/// count across the whole table, with deletion visibility applied and talk
/// output disabled, and leaves the record pointer at EOF.
///
/// Navigation starts at the first physical record. `GO TOP` selects the
/// first visible record and `SKIP` advances to the next visible record, in
/// physical order. Changing `SET DELETED` leaves the current position alone.
/// If no visible record is found, `EOF()` is true, `RECNO()` is one past the
/// physical record count (1 for an empty table), and `DELETED()` is false.
/// `SKIP` with the pointer already at EOF is outside the supported subset.
pub fn run_with_table(
    source: &str,
    table: &Table<'_>,
    output: &mut impl Write,
) -> Result<(), Error> {
    CommandSession::default().run_program(source, Some(table), None, output)
}

/// Operations that require a project workspace rather than a standalone PRG.
#[derive(Debug, PartialEq, Eq)]
pub enum ProjectCommand<'a> {
    Do(&'a str),
    DoForm(&'a str),
    ReadEvents,
}

/// The host resolves project-relative paths and supplies the form event loop.
pub trait ProjectHost {
    fn execute(
        &mut self,
        command: ProjectCommand<'_>,
        output: &mut dyn Write,
    ) -> Result<(), String>;
}

/// Run a program with project commands enabled and a fresh memory scope.
pub fn run_in_project(
    source: &str,
    host: &mut dyn ProjectHost,
    output: &mut dyn Write,
) -> Result<(), Error> {
    CommandSession::default().run_program(source, None, Some(host), output)
}

/// A bounded Command Window data session. Memory variables and SET EXACT
/// persist between successful parses. Each command has a fresh step budget.
pub struct CommandSession {
    variables: HashMap<String, Variable>,
    exact: bool,
    string_work_left: usize,
}

impl Default for CommandSession {
    fn default() -> Self {
        Self {
            variables: HashMap::new(),
            exact: false,
            string_work_left: MAX_STRING_WORK_BYTES,
        }
    }
}

impl CommandSession {
    pub fn execute(&mut self, source: &str, output: &mut impl Write) -> Result<(), Error> {
        self.run_program(source, None, None, output)
    }

    fn run_program<'run>(
        &mut self,
        source: &str,
        table: Option<&Table<'_>>,
        host: Option<&'run mut dyn ProjectHost>,
        output: &'run mut dyn Write,
    ) -> Result<(), Error> {
        let lines = lex(source)?;
        let program = Parser {
            lines: &lines,
            next: 0,
        }
        .block(0, false)?;
        let mut runtime = Runtime {
            output,
            host,
            variables: std::mem::take(&mut self.variables),
            work_area: table.map(|table| WorkArea {
                table,
                hide_deleted: false,
                undeleted_count: None,
                first_undeleted: None,
                position: 0,
            }),
            exact: self.exact,
            steps_left: MAX_STEPS,
            string_work_left: self.string_work_left,
        };
        let result = runtime.block(&program);
        self.variables = runtime.variables;
        self.exact = runtime.exact;
        self.string_work_left = runtime.string_work_left;
        result.map(|_| ())
    }
}

#[derive(Clone, Debug)]
enum Value {
    Character(Rc<str>),
    Number(f64),
    Logical(bool),
    Null,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Op {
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

#[derive(Debug)]
enum Token<'a> {
    Word(String),
    Value(Value),
    Symbol(Op),
    Text(&'a str),
    Path(&'a str),
    Print(bool),
    LeftParen,
    RightParen,
    Comma,
    MemoryPrefix,
}

struct Located<T> {
    line: usize,
    value: T,
}

type Line<'a> = Vec<Located<Token<'a>>>;

fn lex(source: &str) -> Result<Vec<Line<'_>>, Error> {
    if source.len() > MAX_SOURCE_BYTES {
        return Err(Error::new(1, "source size limit exceeded"));
    }

    let mut lines = Vec::new();
    let mut tokens = Vec::new();
    let mut continuation = None;
    let mut note_continues = false;
    let source = source.strip_prefix('\u{feff}').unwrap_or(source);
    let physical_lines = source
        .split('\n')
        .flat_map(|line| line.strip_suffix('\r').unwrap_or(line).split('\r'));
    for (index, physical) in physical_lines.enumerate() {
        let line = index + 1;
        let mut rest = physical.trim_ascii_start();
        if note_continues {
            note_continues = rest.trim_ascii_end().ends_with(';');
            continue;
        }
        if rest.is_empty() || rest.starts_with("&&") || rest.starts_with('*') && tokens.is_empty() {
            continue;
        }
        let first_word = rest
            .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .next();
        if tokens.is_empty() && first_word.is_some_and(|word| word.eq_ignore_ascii_case("NOTE")) {
            note_continues = rest.trim_ascii_end().ends_with(';');
            continue;
        }
        continuation = None;
        while !rest.is_empty() && !rest.starts_with("&&") {
            if let Some(after) = rest.strip_prefix(';') {
                let after = after.trim_ascii_start();
                if !after.is_empty() && !after.starts_with("&&") {
                    return Err(Error::new(
                        line,
                        "expected end of line after continuation marker",
                    ));
                }
                if tokens.is_empty() {
                    return Err(Error::new(line, "continuation requires a statement"));
                }
                continuation = Some(line);
                break;
            }
            if tokens.len() == MAX_LINE_TOKENS {
                return Err(Error::new(line, "statement token limit exceeded"));
            }
            let (token, width) = match command_path(&tokens, rest) {
                Some(path) => (Token::Path(path), path.len()),
                None => lex_token(rest, line)?,
            };
            tokens.push(Located { line, value: token });
            rest = rest[width..].trim_ascii_start();
        }
        if continuation.is_none() {
            if lines.len() == MAX_STATEMENTS {
                return Err(Error::new(line, "statement limit exceeded"));
            }
            lines.push(std::mem::take(&mut tokens));
        }
    }
    if let Some(line) = continuation {
        return Err(Error::new(line, "unfinished line continuation"));
    }
    Ok(lines)
}

fn command_path<'a>(tokens: &[Located<Token<'_>>], rest: &'a str) -> Option<&'a str> {
    let operand = rest
        .split(|c: char| c.is_ascii_whitespace() || c == ';' || c == '&')
        .next()?;
    let keyword = |token: &Located<Token<'_>>, expected: &str| matches!(&token.value, Token::Word(word) if word == expected);
    let expecting_path = match tokens {
        [verb] if keyword(verb, "DO") => {
            !operand.eq_ignore_ascii_case("FORM") && !operand.eq_ignore_ascii_case("WHILE")
        }
        [verb, form] => keyword(verb, "DO") && keyword(form, "FORM"),
        _ => false,
    };
    (expecting_path
        && !operand.is_empty()
        && operand
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_./\\-".contains(&byte)))
    .then_some(operand)
}

fn lex_token(rest: &str, line: usize) -> Result<(Token<'_>, usize), Error> {
    let bytes = rest.as_bytes();
    let first = bytes[0];
    if matches!(first, b'\'' | b'"' | b'[') {
        let delimiter = if first == b'[' { b']' } else { first };
        let end = bytes[1..]
            .iter()
            .position(|byte| *byte == delimiter)
            .map(|offset| offset + 1)
            .ok_or_else(|| Error::new(line, "unterminated character literal"))?;
        let value = &rest[1..end];
        if !value.is_ascii() || value.contains('\0') {
            return Err(Error::new(
                line,
                "character literals must use ASCII without NUL",
            ));
        }
        return Ok((Token::Text(value), end + 1));
    }
    if first.is_ascii_digit() || first == b'.' && bytes.get(1).is_some_and(u8::is_ascii_digit) {
        let width = numeric_prefix(bytes);
        let number = rest[..width]
            .parse::<f64>()
            .map_err(|_| Error::new(line, "invalid numeric literal"))?;
        return Ok((Token::Value(finite(number, line)?), width));
    }
    if first == b'.' {
        for (spelling, token) in [
            (".T.", Token::Value(Value::Logical(true))),
            (".F.", Token::Value(Value::Logical(false))),
            (".NULL.", Token::Value(Value::Null)),
            (".AND.", Token::Symbol(Op::And)),
            (".OR.", Token::Symbol(Op::Or)),
            (".NOT.", Token::Symbol(Op::Not)),
        ] {
            if rest
                .get(..spelling.len())
                .is_some_and(|s| s.eq_ignore_ascii_case(spelling))
            {
                return Ok((token, spelling.len()));
            }
        }
    }
    if first.is_ascii_alphabetic() || first == b'_' {
        let width = bytes
            .iter()
            .take_while(|c| c.is_ascii_alphanumeric() || **c == b'_')
            .count();
        if width > MAX_NAME_BYTES {
            return Err(Error::new(line, "identifier length limit exceeded"));
        }
        let word = rest[..width].to_ascii_uppercase();
        if word == "M" && rest[width..].starts_with('.') {
            return Ok((Token::MemoryPrefix, width + 1));
        }
        return Ok((Token::Word(word), width));
    }
    if let Some((token, width)) = match bytes {
        [b'?', b'?', ..] => Some((Token::Print(false), 2)),
        [b'*', b'*', ..] => Some((Token::Symbol(Op::Power), 2)),
        [b'=', b'=', ..] => Some((Token::Symbol(Op::ExactEqual), 2)),
        [b'<', b'>', ..] | [b'!', b'=', ..] => Some((Token::Symbol(Op::NotEqual), 2)),
        [b'<', b'=', ..] => Some((Token::Symbol(Op::LessEqual), 2)),
        [b'>', b'=', ..] => Some((Token::Symbol(Op::GreaterEqual), 2)),
        _ => None,
    } {
        return Ok((token, width));
    }
    let token = match first {
        b'?' => Token::Print(true),
        b'(' => Token::LeftParen,
        b')' => Token::RightParen,
        b',' => Token::Comma,
        b'+' => Token::Symbol(Op::Add),
        b'-' => Token::Symbol(Op::Subtract),
        b'*' => Token::Symbol(Op::Multiply),
        b'/' => Token::Symbol(Op::Divide),
        b'%' => Token::Symbol(Op::Modulo),
        b'^' => Token::Symbol(Op::Power),
        b'$' => Token::Symbol(Op::Contains),
        b'=' => Token::Symbol(Op::Equal),
        b'#' => Token::Symbol(Op::NotEqual),
        b'<' => Token::Symbol(Op::Less),
        b'>' => Token::Symbol(Op::Greater),
        b'!' => Token::Symbol(Op::Not),
        _ => {
            let c = rest.chars().next().expect("nonempty token input");
            return Err(Error::new(line, format!("unsupported character {c:?}")));
        }
    };
    Ok((token, 1))
}

fn numeric_prefix(bytes: &[u8]) -> usize {
    let digits = |bytes: &[u8]| bytes.iter().take_while(|c| c.is_ascii_digit()).count();
    let mut end = digits(bytes);
    if bytes.get(end) == Some(&b'.') {
        end += 1 + digits(&bytes[end + 1..]);
    }
    if matches!(bytes.get(end), Some(b'e' | b'E')) {
        let mut exponent = end + 1;
        if matches!(bytes.get(exponent), Some(b'+' | b'-')) {
            exponent += 1;
        }
        let count = digits(&bytes[exponent..]);
        if count != 0 {
            end = exponent + count;
        }
    }
    end
}

struct Expr {
    line: usize,
    kind: ExprKind,
}

enum ExprKind {
    Literal(Value),
    Variable(String),
    Unary(Op, Box<Expr>),
    Binary(Op, Box<Expr>, Box<Expr>),
    Call(Function, Vec<Expr>),
}

#[derive(Clone, Copy)]
enum Function {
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
enum TableFunction {
    Reccount,
    Fcount,
    Cpdbf,
    Recno,
    Deleted,
    Eof,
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
            _ => return None,
        })
    }
}

type Statement = Located<Command>;

enum Command {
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
    Skip,
    Launch { form: bool, path: Expr },
    ReadEvents,
}

struct Parser<'a> {
    lines: &'a [Line<'a>],
    next: usize,
}

impl Parser<'_> {
    fn block(&mut self, depth: usize, in_loop: bool) -> Result<Vec<Statement>, Error> {
        let mut block = Vec::new();
        while let Some(tokens) = self.lines.get(self.next) {
            let mut cursor = Cursor::new(tokens);
            let keyword = cursor.word();
            if matches!(keyword, Some("ELSE" | "ENDIF" | "ENDDO")) {
                if depth == 0 {
                    return Err(cursor.error("unexpected block terminator"));
                }
                break;
            }
            let line = cursor.line();
            self.next += 1;
            let command = match keyword {
                Some("DO")
                    if !matches!(tokens.get(1).map(|token| &token.value),
                    Some(Token::Word(word)) if word == "WHILE") =>
                {
                    cursor.next += 1;
                    let form = cursor.take_word("FORM");
                    let path = match cursor.peek() {
                        Some(Token::Path(path) | Token::Text(path)) => {
                            let value = Value::Character(Rc::from(*path));
                            cursor.next += 1;
                            Expr {
                                line,
                                kind: ExprKind::Literal(value),
                            }
                        }
                        Some(Token::LeftParen) => cursor.expression(0)?,
                        _ => return Err(cursor.error(
                            "expected a project file name or a parenthesized character expression",
                        )),
                    };
                    Command::Launch { form, path }
                }
                Some("READ") if !cursor.starts_assignment() => {
                    cursor.next += 1;
                    if !cursor.take_word("EVENTS") || depth != 0 || self.next != self.lines.len() {
                        return Err(
                            cursor.error("only terminal, top-level READ EVENTS is supported")
                        );
                    }
                    Command::ReadEvents
                }
                Some("IF" | "DO") => {
                    if depth == MAX_NESTING {
                        return Err(cursor.error("block nesting limit exceeded"));
                    }
                    cursor.next += 1;
                    let is_loop = keyword == Some("DO");
                    if is_loop {
                        cursor.take_word("WHILE");
                    }
                    let condition = cursor.expression(0)?;
                    if !is_loop {
                        cursor.take_word("THEN");
                    }
                    cursor.finish()?;
                    let body = self.block(depth + 1, in_loop || is_loop)?;
                    if is_loop {
                        self.end_block("ENDDO", line)?;
                        Command::While(condition, body)
                    } else {
                        let otherwise = if self.at_word("ELSE") {
                            self.end_block("ELSE", line)?;
                            self.block(depth + 1, in_loop)?
                        } else {
                            Vec::new()
                        };
                        self.end_block("ENDIF", line)?;
                        Command::If(condition, body, otherwise)
                    }
                }
                Some("LOCAL") => {
                    cursor.next += 1;
                    Command::Local(cursor.names(false)?)
                }
                Some("STORE") => {
                    cursor.next += 1;
                    let expr = cursor.expression(0)?;
                    if !cursor.take_word("TO") {
                        return Err(cursor.error("expected TO after STORE expression"));
                    }
                    Command::Store(cursor.names(true)?, expr)
                }
                Some("LOOP" | "EXIT") => {
                    if !in_loop {
                        return Err(cursor.error("LOOP and EXIT require an enclosing DO WHILE"));
                    }
                    cursor.next += 1;
                    if keyword == Some("LOOP") {
                        Command::Loop
                    } else {
                        Command::Exit
                    }
                }
                Some("RETURN") => {
                    cursor.next += 1;
                    if cursor.word() == Some("TO") {
                        return Err(cursor.error("RETURN TO is unsupported"));
                    }
                    let value = if cursor.peek().is_some() {
                        Some(cursor.expression(0)?)
                    } else {
                        None
                    };
                    Command::Return(value)
                }
                Some("SET") => {
                    cursor.next += 1;
                    let setting = match cursor.word() {
                        Some(setting @ ("EXACT" | "DELETED")) => setting,
                        _ => return Err(cursor.error("expected SET EXACT or SET DELETED")),
                    };
                    cursor.next += 1;
                    let on = match cursor.word() {
                        Some("ON") => true,
                        Some("OFF") => false,
                        _ => {
                            return Err(
                                cursor.error(format!("expected ON or OFF after SET {setting}"))
                            );
                        }
                    };
                    cursor.next += 1;
                    if setting == "EXACT" {
                        Command::Exact(on)
                    } else {
                        Command::Deleted(on)
                    }
                }
                Some("COUNT") if !cursor.starts_assignment() => {
                    cursor.next += 1;
                    if !cursor.take_word("TO") {
                        return Err(cursor.error("expected TO after COUNT"));
                    }
                    Command::Count(cursor.variable(true)?)
                }
                Some("GO" | "GOTO") if !cursor.starts_assignment() => {
                    cursor.next += 1;
                    if !cursor.take_word("TOP") {
                        return Err(cursor.error("only GO TOP is supported"));
                    }
                    Command::GoTop
                }
                Some("SKIP") if !cursor.starts_assignment() => {
                    cursor.next += 1;
                    Command::Skip
                }
                _ => match cursor.peek() {
                    Some(Token::Print(newline)) => {
                        let newline = *newline;
                        cursor.next += 1;
                        let items = if cursor.peek().is_some() {
                            cursor.expressions()?
                        } else {
                            Vec::new()
                        };
                        Command::Print(newline, items)
                    }
                    Some(Token::Word(_) | Token::MemoryPrefix) => {
                        let name = cursor.variable(true)?;
                        if !cursor.take_symbol(Op::Equal) {
                            return Err(Error::new(
                                line,
                                format!("unsupported statement beginning with {name}"),
                            ));
                        }
                        Command::Store(vec![name], cursor.expression(0)?)
                    }
                    _ => return Err(cursor.error("unsupported statement")),
                },
            };
            cursor.finish()?;
            block.push(Located {
                line,
                value: command,
            });
        }
        Ok(block)
    }

    fn at_word(&self, word: &str) -> bool {
        self.lines
            .get(self.next)
            .is_some_and(|line| Cursor::new(line).word() == Some(word))
    }

    fn end_block(&mut self, word: &str, opening_line: usize) -> Result<(), Error> {
        let mut cursor =
            Cursor::new(self.lines.get(self.next).ok_or_else(|| {
                Error::new(opening_line, format!("missing {word} for this block"))
            })?);
        if !cursor.take_word(word) {
            return Err(cursor.error(format!(
                "expected {word} to close block from line {opening_line}"
            )));
        }
        cursor.finish()?;
        self.next += 1;
        Ok(())
    }
}

struct Cursor<'a> {
    tokens: &'a [Located<Token<'a>>],
    next: usize,
}

impl<'a> Cursor<'a> {
    fn new(tokens: &'a Line<'a>) -> Self {
        Self { tokens, next: 0 }
    }

    fn peek(&self) -> Option<&'a Token<'a>> {
        self.tokens.get(self.next).map(|token| &token.value)
    }

    fn word(&self) -> Option<&'a str> {
        match self.peek()? {
            Token::Word(word) => Some(word),
            _ => None,
        }
    }

    fn line(&self) -> usize {
        self.tokens
            .get(self.next)
            .or_else(|| self.tokens.last())
            .map_or(1, |token| token.line)
    }

    fn error(&self, message: impl Into<String>) -> Error {
        Error::new(self.line(), message)
    }

    fn take_word(&mut self, word: &str) -> bool {
        let matches = self.word() == Some(word);
        self.next += usize::from(matches);
        matches
    }

    fn take_symbol(&mut self, operator: Op) -> bool {
        let matches = matches!(self.peek(), Some(Token::Symbol(op)) if *op == operator);
        self.next += usize::from(matches);
        matches
    }

    fn starts_assignment(&self) -> bool {
        self.tokens
            .get(self.next + 1)
            .is_some_and(|token| matches!(token.value, Token::Symbol(Op::Equal)))
    }

    fn comma(&mut self) -> bool {
        let matches = matches!(self.peek(), Some(Token::Comma));
        self.next += usize::from(matches);
        matches
    }

    fn finish(&self) -> Result<(), Error> {
        if self.peek().is_some() {
            return Err(self.error("unexpected token after statement"));
        }
        Ok(())
    }

    fn variable(&mut self, allow_prefix: bool) -> Result<String, Error> {
        if allow_prefix && matches!(self.peek(), Some(Token::MemoryPrefix)) {
            self.next += 1;
        }
        let name = self
            .word()
            .ok_or_else(|| self.error("expected memory variable name"))?;
        self.next += 1;
        Ok(name.to_owned())
    }

    fn names(&mut self, allow_prefix: bool) -> Result<Vec<String>, Error> {
        let mut names = vec![self.variable(allow_prefix)?];
        while self.comma() {
            names.push(self.variable(allow_prefix)?);
        }
        Ok(names)
    }

    fn expressions(&mut self) -> Result<Vec<Expr>, Error> {
        let mut items = vec![self.expression(0)?];
        while self.comma() {
            items.push(self.expression(0)?);
        }
        Ok(items)
    }

    fn expression(&mut self, minimum: u8) -> Result<Expr, Error> {
        let mut line = self.line();
        let kind = match self.peek() {
            Some(Token::Value(value)) => {
                self.next += 1;
                ExprKind::Literal(value.clone())
            }
            Some(Token::Text(text)) => {
                self.next += 1;
                ExprKind::Literal(Value::Character(Rc::from(*text)))
            }
            Some(Token::LeftParen) => {
                self.next += 1;
                let expr = self.expression(0)?;
                self.close_paren()?;
                line = expr.line;
                expr.kind
            }
            Some(Token::Symbol(Op::Not) | Token::Word(_))
                if matches!(self.peek(), Some(Token::Symbol(Op::Not)))
                    || self.word() == Some("NOT") =>
            {
                self.next += 1;
                ExprKind::Unary(Op::Not, Box::new(self.expression(3)?))
            }
            Some(Token::Symbol(op @ (Op::Add | Op::Subtract))) => {
                self.next += 1;
                ExprKind::Unary(*op, Box::new(self.expression(9)?))
            }
            Some(Token::Word(_) | Token::MemoryPrefix) => {
                let qualified = matches!(self.peek(), Some(Token::MemoryPrefix));
                let name = self.variable(true)?;
                if !qualified && matches!(self.peek(), Some(Token::LeftParen)) {
                    self.next += 1;
                    let (function, arity) = Function::named(&name)
                        .ok_or_else(|| Error::new(line, format!("unsupported function {name}")))?;
                    let args = if matches!(self.peek(), Some(Token::RightParen)) {
                        Vec::new()
                    } else {
                        self.expressions()?
                    };
                    self.close_paren()?;
                    if args.len() != arity {
                        return Err(Error::new(
                            line,
                            format!("{name} requires {arity} argument(s)"),
                        ));
                    }
                    ExprKind::Call(function, args)
                } else {
                    ExprKind::Variable(name)
                }
            }
            _ => return Err(self.error("expected expression")),
        };
        let mut left = Expr { line, kind };
        while let Some(op) = self.binary_op() {
            let precedence = op.precedence().expect("binary operator has precedence");
            if precedence < minimum {
                break;
            }
            let line = self.line();
            self.next += 1;
            let right = self.expression(precedence + 1)?;
            left = Expr {
                line,
                kind: ExprKind::Binary(op, Box::new(left), Box::new(right)),
            };
        }
        Ok(left)
    }

    fn binary_op(&self) -> Option<Op> {
        match self.peek() {
            Some(Token::Symbol(op)) if *op != Op::Not => Some(*op),
            Some(Token::Word(word)) if word == "AND" => Some(Op::And),
            Some(Token::Word(word)) if word == "OR" => Some(Op::Or),
            _ => None,
        }
    }

    fn close_paren(&mut self) -> Result<(), Error> {
        if !matches!(self.peek(), Some(Token::RightParen)) {
            return Err(self.error("expected closing parenthesis"));
        }
        self.next += 1;
        Ok(())
    }
}

struct Variable {
    local: bool,
    value: Value,
}

struct WorkArea<'a> {
    table: &'a Table<'a>,
    hide_deleted: bool,
    undeleted_count: Option<usize>,
    first_undeleted: Option<usize>,
    position: usize,
}

impl WorkArea<'_> {
    fn count(&mut self) -> usize {
        self.position = self.table.record_count;
        if !self.hide_deleted {
            return self.table.record_count;
        }
        *self.undeleted_count.get_or_insert_with(|| {
            self.table
                .records()
                .filter(|record| !record.deleted)
                .count()
        })
    }

    fn eof(&self) -> bool {
        self.position == self.table.record_count
    }

    fn go_top(&mut self) {
        if !self.hide_deleted {
            self.position = 0;
            return;
        }
        let first = self.first_undeleted.unwrap_or_else(|| self.next_visible(0));
        self.first_undeleted = Some(first);
        self.position = first;
    }

    fn next_visible(&self, start: usize) -> usize {
        if self.hide_deleted {
            self.table
                .records()
                .skip(start)
                .position(|record| !record.deleted)
                .map_or(self.table.record_count, |offset| start + offset)
        } else {
            start
        }
    }
}

struct Runtime<'a, 'table> {
    output: &'a mut dyn Write,
    host: Option<&'a mut dyn ProjectHost>,
    variables: HashMap<String, Variable>,
    work_area: Option<WorkArea<'table>>,
    exact: bool,
    steps_left: usize,
    string_work_left: usize,
}

#[derive(Clone, Copy)]
enum Flow {
    Next,
    Loop,
    Exit,
    Return,
}

impl<'table> Runtime<'_, 'table> {
    fn work_area(&mut self, line: usize, operation: &str) -> Result<&mut WorkArea<'table>, Error> {
        self.work_area.as_mut().ok_or_else(|| {
            Error::new(
                line,
                format!("{operation} requires an open table in the current work area"),
            )
        })
    }

    fn store(&mut self, name: &str, value: Value) {
        if let Some(variable) = self.variables.get_mut(name) {
            variable.value = value;
        } else {
            self.variables.insert(
                name.to_owned(),
                Variable {
                    local: false,
                    value,
                },
            );
        }
    }

    fn step(&mut self, line: usize) -> Result<(), Error> {
        self.steps_left = self
            .steps_left
            .checked_sub(1)
            .ok_or_else(|| Error::new(line, "execution step limit exceeded"))?;
        Ok(())
    }

    fn string_work(&mut self, bytes: usize, line: usize) -> Result<(), Error> {
        self.string_work_left = self
            .string_work_left
            .checked_sub(bytes)
            .ok_or_else(|| Error::new(line, "string work or output limit exceeded"))?;
        Ok(())
    }

    fn write(&mut self, text: &str, line: usize) -> Result<(), Error> {
        self.string_work(text.len(), line)?;
        self.output
            .write_all(text.as_bytes())
            .map_err(|err| Error::new(line, format!("output error: {err}")))
    }

    fn block(&mut self, statements: &[Statement]) -> Result<Flow, Error> {
        for statement in statements {
            let line = statement.line;
            self.step(line)?;
            match &statement.value {
                Command::Local(names) => {
                    for name in names {
                        let var = self.variables.entry(name.clone()).or_insert(Variable {
                            local: true,
                            value: Value::Logical(false),
                        });
                        if !var.local {
                            return Err(Error::new(
                                line,
                                format!("LOCAL follows assignment to {name}"),
                            ));
                        }
                    }
                }
                Command::Store(names, expr) => {
                    let value = self.eval(expr)?;
                    for name in names {
                        self.store(name, value.clone());
                    }
                }
                Command::Print(newline, expressions) => {
                    if *newline {
                        self.write("\r\n", line)?;
                    }
                    for (index, expr) in expressions.iter().enumerate() {
                        let value = self.eval(expr)?;
                        if index > 0 {
                            self.write(" ", line)?;
                        }
                        match value {
                            Value::Character(text) => self.write(&text, line)?,
                            Value::Number(number) => self.write(&number.to_string(), line)?,
                            Value::Logical(true) => self.write(".T.", line)?,
                            Value::Logical(false) => self.write(".F.", line)?,
                            Value::Null => self.write(".NULL.", line)?,
                        }
                    }
                }
                Command::If(condition, yes, no) => {
                    let branch = if truth(&self.eval(condition)?, condition.line)? {
                        yes
                    } else {
                        no
                    };
                    match self.block(branch)? {
                        Flow::Next => {}
                        flow => return Ok(flow),
                    }
                }
                Command::While(condition, body) => {
                    while truth(&self.eval(condition)?, condition.line)? {
                        match self.block(body)? {
                            Flow::Next | Flow::Loop => {}
                            Flow::Exit => break,
                            Flow::Return => return Ok(Flow::Return),
                        }
                    }
                }
                Command::Loop => return Ok(Flow::Loop),
                Command::Exit => return Ok(Flow::Exit),
                Command::Return(value) => {
                    if let Some(value) = value {
                        self.eval(value)?;
                    }
                    return Ok(Flow::Return);
                }
                Command::Launch { form, path } => {
                    let Value::Character(path) = self.eval(path)? else {
                        return Err(Error::new(line, "project file name must be character data"));
                    };
                    let command = if *form {
                        ProjectCommand::DoForm(&path)
                    } else {
                        ProjectCommand::Do(&path)
                    };
                    self.project_command(command, line)?;
                }
                Command::ReadEvents => self.project_command(ProjectCommand::ReadEvents, line)?,
                Command::Exact(on) => self.exact = *on,
                Command::Deleted(on) => {
                    self.work_area(line, "SET DELETED")?.hide_deleted = *on;
                }
                Command::Count(name) => {
                    let count = self.work_area(line, "COUNT")?.count();
                    self.store(name, Value::Number(count as f64));
                }
                Command::GoTop => self.work_area(line, "GO TOP")?.go_top(),
                Command::Skip => {
                    let area = self.work_area(line, "SKIP")?;
                    if area.eof() {
                        return Err(Error::new(line, "SKIP at EOF is unsupported"));
                    }
                    area.position = area.next_visible(area.position + 1);
                }
            }
        }
        Ok(Flow::Next)
    }

    fn project_command(&mut self, command: ProjectCommand<'_>, line: usize) -> Result<(), Error> {
        self.host
            .as_deref_mut()
            .ok_or_else(|| Error::new(line, "command requires a project workspace"))?
            .execute(command, self.output)
            .map_err(|message| Error::new(line, message))
    }

    fn eval(&mut self, expr: &Expr) -> Result<Value, Error> {
        let line = expr.line;
        self.step(line)?;
        match &expr.kind {
            ExprKind::Literal(value) => Ok(value.clone()),
            ExprKind::Variable(name) => self
                .variables
                .get(name)
                .map(|var| var.value.clone())
                .ok_or_else(|| Error::new(line, format!("undefined memory variable {name}"))),
            ExprKind::Unary(op, arg) => match (op, self.eval(arg)?) {
                (_, Value::Null) => Ok(Value::Null),
                (Op::Not, Value::Logical(value)) => Ok(Value::Logical(!value)),
                (Op::Add, Value::Number(number)) => Ok(Value::Number(number)),
                (Op::Subtract, Value::Number(number)) => finite(-number, line),
                _ => Err(Error::new(line, "invalid type for unary operator")),
            },
            ExprKind::Binary(op, left, right) => {
                let left = self.eval(left)?;
                match (op, &left) {
                    (Op::And, Value::Logical(false)) | (Op::Or, Value::Logical(true)) => {
                        return Ok(left);
                    }
                    _ => {}
                }
                let right = self.eval(right)?;
                self.binary(*op, left, right, line)
            }
            ExprKind::Call(function, args) => self.call(*function, args, line),
        }
    }

    fn binary(&mut self, op: Op, left: Value, right: Value, line: usize) -> Result<Value, Error> {
        if matches!(op, Op::And | Op::Or) {
            return logic(op, left, right, line);
        }
        match (left, right) {
            (Value::Null, _) | (_, Value::Null) => Ok(Value::Null),
            (Value::Number(left), Value::Number(right)) => {
                let number = match op {
                    Op::Add => left + right,
                    Op::Subtract => left - right,
                    Op::Multiply => left * right,
                    Op::Divide | Op::Modulo if right == 0.0 => {
                        return Err(Error::new(line, "division by zero"));
                    }
                    Op::Divide => left / right,
                    Op::Modulo => {
                        let remainder = left % right;
                        if remainder != 0.0
                            && remainder.is_sign_negative() != right.is_sign_negative()
                        {
                            remainder + right
                        } else {
                            remainder
                        }
                    }
                    Op::Power => left.powf(right),
                    _ => {
                        let order = left.partial_cmp(&right).expect("finite numeric operands");
                        return comparison(op, order, line);
                    }
                };
                finite(number, line)
            }
            (Value::Character(left), Value::Character(right)) => {
                self.string_work(left.len() + right.len(), line)?;
                let order = match op {
                    Op::Add | Op::Subtract => {
                        let left = if op == Op::Subtract {
                            left.trim_end_matches(' ')
                        } else {
                            &left
                        };
                        let mut text = String::with_capacity(left.len() + right.len());
                        text.push_str(left);
                        text.push_str(&right);
                        return Ok(Value::Character(text.into()));
                    }
                    Op::Contains => return Ok(Value::Logical(right.contains(left.as_ref()))),
                    Op::ExactEqual => left.cmp(&right),
                    _ if self.exact => left.trim_end_matches(' ').cmp(right.trim_end_matches(' ')),
                    _ if left.starts_with(right.as_ref()) => Ordering::Equal,
                    _ => left.cmp(&right),
                };
                comparison(op, order, line)
            }
            (Value::Logical(left), Value::Logical(right)) => comparison(op, left.cmp(&right), line),
            _ => Err(Error::new(line, "operands have incompatible types")),
        }
    }

    fn call(&mut self, function: Function, args: &[Expr], line: usize) -> Result<Value, Error> {
        if let Function::Table(function) = function {
            let operation = match function {
                TableFunction::Reccount => "RECCOUNT()",
                TableFunction::Fcount => "FCOUNT()",
                TableFunction::Cpdbf => "CPDBF()",
                TableFunction::Recno => "RECNO()",
                TableFunction::Deleted => "DELETED()",
                TableFunction::Eof => "EOF()",
            };
            let area = self.work_area(line, operation)?;
            let table = area.table;
            return Ok(match function {
                TableFunction::Reccount => Value::Number(table.record_count as f64),
                TableFunction::Fcount => Value::Number(table.fields.len() as f64),
                TableFunction::Cpdbf => Value::Number(f64::from(table.code_page().unwrap_or(0))),
                TableFunction::Recno => Value::Number((area.position + 1) as f64),
                TableFunction::Deleted => Value::Logical(
                    table
                        .records()
                        .nth(area.position)
                        .is_some_and(|record| record.deleted),
                ),
                TableFunction::Eof => Value::Logical(area.eof()),
            });
        }
        let first = self.eval(&args[0])?;
        match function {
            Function::Iif => {
                let index = if truth(&first, args[0].line)? { 1 } else { 2 };
                return self.eval(&args[index]);
            }
            Function::Nvl => {
                let fallback = self.eval(&args[1])?;
                return Ok(if matches!(first, Value::Null) {
                    fallback
                } else {
                    first
                });
            }
            Function::Isnull => return Ok(Value::Logical(matches!(first, Value::Null))),
            _ => {}
        }
        match (function, first) {
            (_, Value::Null) => Ok(Value::Null),
            (Function::Abs, Value::Number(number)) => finite(number.abs(), line),
            (Function::Int, Value::Number(number)) => finite(number.trunc(), line),
            (function, Value::Character(text)) => {
                self.string_work(text.len(), line)?;
                match function {
                    Function::Len => Ok(Value::Number(text.len() as f64)),
                    Function::Upper => Ok(Value::Character(text.to_ascii_uppercase().into())),
                    Function::Lower => Ok(Value::Character(text.to_ascii_lowercase().into())),
                    Function::Alltrim => Ok(Value::Character(text.trim_matches(' ').into())),
                    Function::Ltrim => Ok(Value::Character(text.trim_start_matches(' ').into())),
                    Function::Rtrim => Ok(Value::Character(text.trim_end_matches(' ').into())),
                    Function::Val => val(&text, line),
                    _ => Err(Error::new(line, "function requires a numeric argument")),
                }
            }
            _ => Err(Error::new(line, "function requires a character argument")),
        }
    }
}

fn val(text: &str, line: usize) -> Result<Value, Error> {
    let text = text.trim_start_matches(' ');
    if text.starts_with('$') {
        return Err(Error::new(line, "VAL currency conversion is unsupported"));
    }
    let sign = usize::from(text.starts_with(['+', '-']));
    let length = sign + numeric_prefix(&text.as_bytes()[sign..]);
    if length == sign || &text[sign..length] == "." {
        return Ok(Value::Number(0.0));
    }
    let number = text[..length]
        .parse::<f64>()
        .map_err(|_| Error::new(line, "invalid numeric value in VAL"))?;
    finite(number, line)
}

fn finite(number: f64, line: usize) -> Result<Value, Error> {
    if !number.is_finite() {
        return Err(Error::new(
            line,
            "numeric result is out of range or undefined",
        ));
    }
    Ok(Value::Number(if number == 0.0 { 0.0 } else { number }))
}

fn truth(value: &Value, line: usize) -> Result<bool, Error> {
    match value {
        Value::Logical(value) => Ok(*value),
        Value::Null => Ok(false),
        _ => Err(Error::new(line, "condition requires a logical value")),
    }
}

fn logic(op: Op, left: Value, right: Value, line: usize) -> Result<Value, Error> {
    if !matches!(left, Value::Logical(_) | Value::Null)
        || !matches!(right, Value::Logical(_) | Value::Null)
    {
        return Err(Error::new(
            line,
            "logical operator requires logical operands",
        ));
    }
    let dominant = op == Op::Or;
    match (left, right) {
        (Value::Logical(value), _) | (_, Value::Logical(value)) if value == dominant => {
            Ok(Value::Logical(dominant))
        }
        (Value::Null, _) | (_, Value::Null) => Ok(Value::Null),
        _ => Ok(Value::Logical(!dominant)),
    }
}

fn comparison(op: Op, order: Ordering, line: usize) -> Result<Value, Error> {
    Ok(Value::Logical(match op {
        Op::Equal | Op::ExactEqual => order == Ordering::Equal,
        Op::NotEqual => order != Ordering::Equal,
        Op::Less => order == Ordering::Less,
        Op::LessEqual => order != Ordering::Greater,
        Op::Greater => order == Ordering::Greater,
        Op::GreaterEqual => order != Ordering::Less,
        _ => return Err(Error::new(line, "unsupported operator for these operands")),
    }))
}

#[cfg(test)]
mod tests {
    #[test]
    fn project_commands_follow_control_flow_and_require_terminal_read_events() {
        #[derive(Default)]
        struct Host(Vec<String>);
        impl ProjectHost for Host {
            fn execute(
                &mut self,
                command: ProjectCommand<'_>,
                _: &mut dyn Write,
            ) -> Result<(), String> {
                self.0.push(format!("{command:?}"));
                Ok(())
            }
        }

        let mut host = Host::default();
        let mut output = Vec::new();
        let program = r#"DO support\prepare.prg && a comment
IF .F.
  DO other
ENDIF
target = "forms\sample form.scx"
DO FORM (target)
READ EVENTS
"#;
        run_in_project(program, &mut host, &mut output).unwrap();
        assert_eq!(
            host.0,
            [
                format!("{:?}", ProjectCommand::Do(r"support\prepare.prg")),
                format!("{:?}", ProjectCommand::DoForm(r"forms\sample form.scx")),
                "ReadEvents".to_owned(),
            ]
        );
        host.0.clear();
        let error = run_in_project(
            "DO helper
READ EVENTS
? 1",
            &mut host,
            &mut output,
        )
        .unwrap_err();
        assert_eq!(error.line(), 2);
        assert!(host.0.is_empty());
        assert!(
            run("DO helper", &mut output)
                .unwrap_err()
                .to_string()
                .contains("project workspace")
        );
    }

    use super::*;

    fn output(source: &str) -> String {
        let mut bytes = Vec::new();
        run(source, &mut bytes).unwrap();
        String::from_utf8(bytes).unwrap()
    }

    // Independently constructed fixed-width VFP table with two user fields,
    // the hidden null bitmap, and one deletion marker per physical row.
    fn table_bytes(code_page_mark: u8, deletions: &[bool]) -> Vec<u8> {
        const HEADER_LEN: u16 = 32 + 3 * 32 + 1 + 263;
        let mut bytes = vec![0; usize::from(HEADER_LEN)];
        bytes[0] = 0x30;
        bytes[4..8].copy_from_slice(&(deletions.len() as u32).to_le_bytes());
        bytes[8..10].copy_from_slice(&HEADER_LEN.to_le_bytes());
        bytes[10..12].copy_from_slice(&4_u16.to_le_bytes());
        bytes[29] = code_page_mark;
        for (index, (name, kind, flags)) in [
            ("LABEL", b'C', 0),
            ("READY", b'L', 0x02),
            ("_NullFlags", b'0', 0x01),
        ]
        .into_iter()
        .enumerate()
        {
            let offset = 32 + 32 * index;
            bytes[offset..offset + name.len()].copy_from_slice(name.as_bytes());
            bytes[offset + 11] = kind;
            bytes[offset + 12..offset + 16].copy_from_slice(&(index as u32 + 1).to_le_bytes());
            bytes[offset + 16] = 1;
            bytes[offset + 18] = flags;
        }
        bytes[32 + 3 * 32] = 0x0D;
        for &deleted in deletions {
            bytes.extend([if deleted { b'*' } else { b' ' }, b'X', b'T', 0]);
        }
        bytes
    }

    fn table_output(source: &str, code_page_mark: u8, deletions: &[bool]) -> String {
        let bytes = table_bytes(code_page_mark, deletions);
        let table = Table::parse(&bytes).unwrap();
        let mut output = Vec::new();
        run_with_table(source, &table, &mut output).unwrap();
        String::from_utf8(output).unwrap()
    }

    #[test]
    fn metadata_and_count_use_the_current_work_area() {
        let source = "
LOCAL total
COUNT TO m.total
? RECCOUNT(), FCOUNT(), CPDBF(), total
SET DELETED ON
COUNT TO m.total
COUNT TO visible
? RECCOUNT(), total, visible
SET DELETED OFF
COUNT TO total
? total";
        assert_eq!(
            table_output(source, 0x03, &[true, false, true, false, true]),
            "\r\n5 2 1252 5\r\n5 2 2\r\n5"
        );
        assert_eq!(table_output("? CPDBF()", 0, &[]), "\r\n0");
    }

    #[test]
    fn navigation_uses_physical_record_numbers_and_visibility() {
        let source = "
? RECNO(), DELETED(), EOF()
SET DELETED ON
? RECNO(), DELETED()
GOTO TOP
DO WHILE NOT EOF()
    ? RECNO(), DELETED()
    SKIP
ENDDO
? RECNO(), DELETED(), EOF()
SET DELETED OFF
GO TOP
SKIP
SKIP
? RECNO(), DELETED()
COUNT TO n
? n, RECNO(), EOF()";
        assert_eq!(
            table_output(source, 0, &[true, false, true, false, true]),
            "\r\n1 .T. .F.\r\n1 .T.\r\n2 .F.\r\n4 .F.\r\n6 .F. .T.\r\n3 .T.\r\n5 6 .T."
        );
    }

    #[test]
    fn empty_and_fully_hidden_tables_report_eof_after_go_top() {
        let source = "
SET DELETED ON
GO TOP
? RECCOUNT(), RECNO(), EOF(), DELETED()
COUNT TO visible
? visible, RECNO(), EOF()";
        assert_eq!(table_output(source, 0, &[]), "\r\n0 1 .T. .F.\r\n0 1 .T.");
        assert_eq!(
            table_output(source, 0, &[true, true]),
            "\r\n2 3 .T. .F.\r\n0 3 .T."
        );
    }

    #[test]
    fn table_operations_report_the_source_line_without_a_work_area() {
        for (source, operation) in [
            ("? RECCOUNT()", "RECCOUNT()"),
            ("? FCOUNT()", "FCOUNT()"),
            ("? CPDBF()", "CPDBF()"),
            ("? RECNO()", "RECNO()"),
            ("? DELETED()", "DELETED()"),
            ("? EOF()", "EOF()"),
            ("COUNT TO n", "COUNT"),
            ("SET DELETED OFF", "SET DELETED"),
            ("GO TOP", "GO TOP"),
            ("SKIP", "SKIP"),
        ] {
            let error = run(&format!("* comment\n{source}"), &mut Vec::new()).unwrap_err();
            assert_eq!(
                error.to_string(),
                format!("line 2: {operation} requires an open table in the current work area")
            );
        }
        assert_eq!(
            output("count = 1\ngo = 2\nskip = 3\n? count, go, skip"),
            "\r\n1 2 3"
        );
    }

    #[test]
    fn source_is_case_insensitive_and_output_precedes_values_with_crlf() {
        let source = "\u{feff}  * comment\r\n\
                      NoTe continued comment;\r\n\
                      ? 'ignored'\r\n\
                      lOcAl lcText, llInitial\r\n\
                      m.lcTEXT = ['quoted' \"words\"] && comment\r\n\
                      ? m.lctext, llInitial\r\n\
                      ?? '!', '!'\r\n\
                      ?\r\n\
                      ?? 'x; && y'\r\n";
        assert_eq!(output(source), "\r\n'quoted' \"words\" .F.! !\r\nx; && y");
    }

    #[test]
    fn arithmetic_precedence_and_continuation() {
        assert_eq!(
            output(
                "? 2 + 3 * ; && continued\n 4, (2 + 3) * 4, 3 ** 2, -2 ^ 2\n? 20 % 3 * 2, -5 % 3, 5 % -3, 7 / 2, +.5, 1.25e2"
            ),
            "\r\n14 20 9 -4\r\n2 1 -1 3.5 0.5 125"
        );
    }

    #[test]
    fn character_equality_and_concatenation() {
        let source = "
? 'abc' = 'ab', 'ab' = 'abc', 'abc' == 'ab', 'ab ' # 'ab'
SET EXACT ON
? 'ab' = 'ab ', 'ab' == 'ab ', 'ab' != 'ab '
SET EXACT OFF
? 'ab' <= 'abc', 'ab' <> 'abc', 'ab' > 'aa', 'ab' $ 'cabc'
? 'a ' + 'b', 'a ' - 'b'";
        assert_eq!(
            output(source),
            "\r\n.T. .F. .F. .F.\r\n.T. .F. .F.\r\n.T. .T. .T. .T.\r\na b ab"
        );
    }

    #[test]
    fn functions_and_three_valued_logic() {
        let source = "
? len('abc '), upper('aBc'), lower('A--B'), '[' + alltrim(' x ') + ']'
? '[' + ltrim(' x ') + ']', '[' + rtrim(' x ') + ']', trim('y ')
? val('  -1.25e2end'), val('xyz'), val('+.8'), abs(-2), int(-2.8)
? isnull(.null.), isnull(.F.), nvl(.NULL., 'nvl'), nvl(8, 9), len(.NULL.)
? .F. and (1 / 0 = 0), .T. .OR. undefined, iif(.NULL., 1 / 0, 'else')
? .NULL. AND .F., .F. AND .NULL., .NULL. AND .T., .NULL. OR .F.
? .NULL. OR .T., .T. OR .NULL., .NOT. .NULL., 2 + .NULL., .NULL. = .NULL.
? NOT 1 = 2 AND .t., !.F., .F. .OR. .F. .AND. .T.";
        assert_eq!(
            output(source),
            concat!(
                "\r\n4 ABC a--b [x]\r\n[x ] [ x] y\r\n-125 0 0.8 2 -2",
                "\r\n.T. .F. nvl 8 .NULL.\r\n.F. .T. else",
                "\r\n.F. .F. .NULL. .NULL.\r\n.T. .T. .NULL. .NULL. .NULL.",
                "\r\n.T. .T. .F."
            )
        );
    }

    #[test]
    fn bounded_control_and_memory_variables() {
        let source = "
LOCAL lnIndex, lcLetter
STORE 0 TO m.lnIndex, lnSum
DO WHILE lnIndex < 20
    m.lnIndex = lnIndex + 1
    IF lnIndex = 2 THEN
        LOOP
    ENDIF
    IF lnIndex = 5
        EXIT
    ENDIF
    lnSum = lnSum + lnIndex
ENDDO
IF .NULL.
    ? 'unreached'
ELSE
    IF lnSum = 8
        lcLetter = 'ok'
    ENDIF
    ? lcLetter, lnIndex, lnSum
ENDIf
RETURN 123
? 'unreached'";
        assert_eq!(output(source), "\r\nok 5 8");
    }

    #[test]
    fn validates_all_syntax_before_output() {
        let mut bytes = Vec::new();
        for (source, line, message) in [
            (
                "? 1\r\nIF .F.\r\n? fopen('data')\r\nENDIF",
                3,
                "unsupported function",
            ),
            ("? 1\r? 2\rRUN hostname", 3, "unsupported statement"),
            ("IF .T.\nENDDO", 2, "expected ENDIF"),
            ("DO WHILE .T.\nEXIT", 1, "missing ENDDO"),
            ("? 1\nEXIT", 2, "enclosing DO WHILE"),
            ("? 1\n? 2 ;", 2, "unfinished line continuation"),
            ("? 1 ; ? 2", 1, "continuation marker"),
            ("? 1 ;\n + @", 2, "unsupported character"),
            ("LOCAL var AS Character", 1, "unexpected token"),
            ("? LEN('a', 'b')", 1, "requires 1 argument"),
            ("? 'café'", 1, "must use ASCII"),
        ] {
            let error = run(source, &mut bytes).unwrap_err();
            assert_eq!(error.line(), line, "{source}");
            assert!(error.to_string().contains(message), "{error}");
            assert!(bytes.is_empty(), "{source}");
        }
    }

    #[test]
    fn reports_runtime_and_output_errors_with_lines() {
        let error = run("? 1\r\n? (;\r\n  1 / 0)", &mut Vec::new()).unwrap_err();
        assert_eq!(error.to_string(), "line 3: division by zero");
        let error = run("testValue = 4\nLOCAL testValue", &mut Vec::new()).unwrap_err();
        assert_eq!(
            error.to_string(),
            "line 2: LOCAL follows assignment to TESTVALUE"
        );

        struct Broken;
        impl Write for Broken {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                Err(std::io::Error::other("unwritable"))
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let error = run("* comment\n?? 'text'", &mut Broken).unwrap_err();
        assert_eq!(error.to_string(), "line 2: output error: unwritable");
    }

    #[test]
    fn enforces_execution_limit_even_for_an_empty_loop() {
        let error = run("DO WHILE .T.\nENDDO", &mut Vec::new()).unwrap_err();
        assert_eq!(error.to_string(), "line 1: execution step limit exceeded");
    }

    #[test]
    fn bounds_lexing_and_evaluation() {
        let cases = [
            (" ".repeat(MAX_SOURCE_BYTES + 1), "source size"),
            (
                format!("? {}", "1+".repeat(MAX_LINE_TOKENS)),
                "statement token",
            ),
            (
                format!(
                    "{}{}",
                    "IF .T.\n".repeat(MAX_NESTING + 1),
                    "ENDIF\n".repeat(MAX_NESTING + 1)
                ),
                "block nesting",
            ),
            (
                "cText = 'x'\nDO WHILE .T.\ncText = cText + cText\nENDDO".to_owned(),
                "string work",
            ),
        ];
        for (source, message) in cases {
            let error = run(&source, &mut Vec::new()).unwrap_err();
            assert!(error.to_string().contains(message), "{error}");
        }
    }
}
