use crate::text::encode_windows_1252;

use super::{Destination, QueryOptions, QueryOutput, Value, decimal};

const MAX_SOURCE_BYTES: usize = 1024 * 1024;
const MAX_TOKENS: usize = 16_384;
const MAX_NAME_BYTES: usize = 128;
const MAX_NESTING: usize = 64;

#[derive(Debug, Clone)]
pub(super) struct Query {
    pub(super) first: SelectCore,
    pub(super) unions: Vec<(bool, SelectCore)>,
    pub(super) order_by: Vec<Order>,
    pub(super) options: QueryOptions,
}

#[derive(Debug, Clone)]
pub(super) struct SelectCore {
    pub(super) top: Option<Top>,
    pub(super) distinct: bool,
    pub(super) select: Vec<Projection>,
    pub(super) from: Source,
    pub(super) predicate: Option<Predicate<Scalar>>,
    pub(super) group_by: Vec<ColumnRef>,
    pub(super) having: Option<Predicate<Scalar>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Top {
    Rows(usize),
    // Hundredths of one percent.
    Percent(usize),
}

#[derive(Debug, Clone)]
pub(super) enum Predicate<Operand> {
    And(Vec<Self>),
    Or(Vec<Self>),
    Not(Box<Self>),
    Logical(Operand),
    Compare(Comparison, Operand, Operand),
    IsNull(Operand),
    Like(Operand, Operand),
    Between(Operand, Operand, Operand),
    In(Operand, Vec<Operand>),
}

#[derive(Debug, Clone)]
pub(super) enum Scalar {
    Column(ColumnRef),
    Literal(Value),
    Aggregate(Aggregate),
    Function(Function, Vec<Self>),
    Cast(Box<Self>, Cast),
    Predicate(Box<Predicate<Self>>),
}

#[derive(Debug, Clone, Copy)]
pub(super) enum Function {
    Nvl,
    Icase,
    Empty,
    String(&'static str),
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Cast {
    pub(super) kind: u8,
    pub(super) width: u8,
    pub(super) scale: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Comparison {
    Equal,
    NotEqual,
    Less,
    LessEqual,
    Greater,
    GreaterEqual,
}

#[derive(Debug, Clone)]
pub(super) enum Projection {
    Expression(Scalar, Option<String>),
    Wildcard(Option<String>),
}

#[derive(Debug, Clone)]
pub(super) struct ColumnRef {
    pub(super) table: Option<String>,
    pub(super) name: String,
}

#[derive(Debug, Clone)]
pub(super) struct Aggregate {
    pub(super) function: AggregateFunction,
    pub(super) factors: Vec<Scalar>,
}

#[derive(Debug, Clone, Copy)]
pub(super) enum AggregateFunction {
    Count,
    Sum,
    Avg,
    Min,
    Max,
}

impl AggregateFunction {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Count => "COUNT",
            Self::Sum => "SUM",
            Self::Avg => "AVG",
            Self::Min => "MIN",
            Self::Max => "MAX",
        }
    }
}

#[derive(Debug, Clone)]
pub(super) enum Source {
    Table {
        database: Option<String>,
        name: String,
        alias: Option<String>,
    },
    Join {
        kind: JoinKind,
        left: Box<Source>,
        right: Box<Source>,
        on: (ColumnRef, ColumnRef),
    },
}

#[derive(Debug, Clone, Copy)]
pub(super) enum JoinKind {
    Inner,
    Left,
    Right,
    Full,
}

#[derive(Debug, Clone)]
pub(super) struct Order {
    pub(super) key: OrderKey,
    pub(super) descending: bool,
}

#[derive(Debug, Clone)]
pub(super) enum OrderKey {
    Position(usize),
    Expression(Scalar),
}

pub(super) fn parse(source: &str) -> Result<Query, String> {
    Parser {
        tokens: tokenize(source)?.into_iter(),
        joins: 0,
    }
    .query()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Token<'a> {
    Word(&'a str),
    Integer(&'a str),
    Decimal(&'a str),
    Text(&'a str),
    Filename(&'a str),
    Logical(bool),
    Null,
    Comma,
    Dot,
    Bang,
    Star,
    Equal,
    Comparison(Comparison),
    Open,
    Close,
}

impl Token<'_> {
    fn is_word(&self, word: &str) -> bool {
        matches!(self, Self::Word(value) if value.eq_ignore_ascii_case(word))
    }
}

fn quote_end(first: u8) -> Option<u8> {
    match first {
        b'\'' | b'"' => Some(first),
        b'[' => Some(b']'),
        _ => None,
    }
}

fn quoted_length(bytes: &[u8], end: u8) -> Option<usize> {
    let mut position = 1;
    while let Some(&byte) = bytes.get(position) {
        if byte != end {
            position += 1;
        } else if end != b']' && bytes.get(position + 1) == Some(&end) {
            position += 2;
        } else {
            return Some(position + 1);
        }
    }
    None
}

fn unquote(literal: &str) -> String {
    let text = &literal[1..literal.len() - 1];
    match literal.as_bytes()[0] {
        b'\'' => text.replace("''", "'"),
        b'"' => text.replace("\"\"", "\""),
        _ => text.to_owned(),
    }
}

fn negate(predicate: Predicate<Scalar>, not: bool) -> Predicate<Scalar> {
    if not {
        Predicate::Not(Box::new(predicate))
    } else {
        predicate
    }
}

fn strip_comment(line: &str) -> &str {
    let bytes = line.as_bytes();
    let mut position = 0;
    while position < bytes.len() {
        let rest = &bytes[position..];
        if rest.starts_with(b"&&") || rest.starts_with(b"--") {
            return &line[..position];
        }
        position += quote_end(rest[0])
            .map(|end| quoted_length(rest, end).unwrap_or(rest.len()))
            .unwrap_or(1);
    }
    line
}

fn number_token(rest: &str, line: usize) -> Result<(Token<'_>, usize), String> {
    let unsigned = rest.trim_start_matches(['-', '+']);
    let sign = rest.len() - unsigned.len();
    let whole = unsigned.bytes().take_while(u8::is_ascii_digit).count();
    let tail = &unsigned[whole..];
    let fraction = tail.strip_prefix('.').map_or(0, |part| {
        part.bytes().take_while(u8::is_ascii_digit).count()
    });
    let dot = tail.starts_with('.');
    let len = sign + whole + usize::from(dot) + fraction;
    if sign > 1
        || whole + fraction == 0
        || rest
            .as_bytes()
            .get(len)
            .is_some_and(|b| b.is_ascii_alphabetic() || *b == b'_')
    {
        return Err(format!("SQL line {line}: invalid numeric literal"));
    }
    let literal = &rest[..len];
    let token = if sign > 0 || dot {
        Token::Decimal(literal)
    } else {
        Token::Integer(literal)
    };
    Ok((token, len))
}

fn tokenize(source: &str) -> Result<Vec<Token<'_>>, String> {
    if source.len() > MAX_SOURCE_BYTES {
        return Err("SQL source is too large".into());
    }

    let mut tokens: Vec<Token<'_>> = Vec::new();
    let mut continued = false;
    let mut terminated = false;
    for (index, line) in source.lines().enumerate() {
        let line = line.trim_ascii_start();
        if line.starts_with('*')
            || line
                .split_ascii_whitespace()
                .next()
                .is_some_and(|word| word.eq_ignore_ascii_case("NOTE"))
        {
            continue;
        }
        let line = strip_comment(line).trim_ascii_end();
        if line.is_empty() {
            continue;
        }
        if terminated {
            return Err(format!("SQL line {}: unexpected text after ';'", index + 1));
        }
        if line == ";" && !tokens.is_empty() && !continued {
            terminated = true;
            continue;
        }
        continued = line.ends_with(';');
        let statement = line.strip_suffix(';').unwrap_or(line).trim_ascii_end();
        if statement.is_empty() {
            return Err(format!("SQL line {}: unexpected ';'", index + 1));
        }

        let mut rest = statement.trim_ascii_start();
        while let Some(first) = rest.as_bytes().first().copied() {
            let wants_filename = match tokens.as_slice() {
                [.., into, table]
                    if into.is_word("INTO") && (table.is_word("TABLE") || table.is_word("DBF")) =>
                {
                    true
                }
                [.., into, table, _, database]
                    if into.is_word("INTO")
                        && (table.is_word("TABLE") || table.is_word("DBF"))
                        && database.is_word("DATABASE") =>
                {
                    true
                }
                [.., to, file] if to.is_word("TO") && file.is_word("FILE") => true,
                _ => false,
            };
            let (token, len) = match first {
                first if wants_filename && quote_end(first).is_none() => {
                    let len = rest
                        .bytes()
                        .take_while(|byte| !byte.is_ascii_whitespace())
                        .count();
                    (Token::Filename(&rest[..len]), len)
                }
                b'A'..=b'Z' | b'a'..=b'z' | b'_' => {
                    let len = rest
                        .bytes()
                        .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_')
                        .count();
                    if len > MAX_NAME_BYTES {
                        return Err(format!("SQL line {}: identifier is too long", index + 1));
                    }
                    (Token::Word(&rest[..len]), len)
                }
                b'0'..=b'9' | b'-' | b'+' => number_token(rest, index + 1)?,
                b'\'' | b'"' | b'[' => {
                    let len = quoted_length(rest.as_bytes(), quote_end(first).unwrap())
                        .ok_or_else(|| {
                            format!("SQL line {}: unterminated text literal", index + 1)
                        })?;
                    (Token::Text(&rest[..len]), len)
                }
                b',' => (Token::Comma, 1),
                b'.' => {
                    let bytes = rest.as_bytes();
                    if bytes.get(1).is_some_and(u8::is_ascii_digit) {
                        number_token(rest, index + 1)?
                    } else if bytes
                        .get(..3)
                        .is_some_and(|bytes| bytes.eq_ignore_ascii_case(b".T."))
                    {
                        (Token::Logical(true), 3)
                    } else if bytes
                        .get(..3)
                        .is_some_and(|bytes| bytes.eq_ignore_ascii_case(b".F."))
                    {
                        (Token::Logical(false), 3)
                    } else if bytes
                        .get(..6)
                        .is_some_and(|bytes| bytes.eq_ignore_ascii_case(b".NULL."))
                    {
                        (Token::Null, 6)
                    } else {
                        (Token::Dot, 1)
                    }
                }
                b'!' if rest.starts_with("!=") => (Token::Comparison(Comparison::NotEqual), 2),
                b'!' => (Token::Bang, 1),
                b'#' => (Token::Comparison(Comparison::NotEqual), 1),
                b'<' if rest.starts_with("<>") => (Token::Comparison(Comparison::NotEqual), 2),
                b'<' if rest.starts_with("<=") => (Token::Comparison(Comparison::LessEqual), 2),
                b'<' => (Token::Comparison(Comparison::Less), 1),
                b'>' if rest.starts_with(">=") => (Token::Comparison(Comparison::GreaterEqual), 2),
                b'>' => (Token::Comparison(Comparison::Greater), 1),
                b'*' => (Token::Star, 1),
                b'=' if rest.starts_with("=>") => (Token::Comparison(Comparison::GreaterEqual), 2),
                b'=' if rest.starts_with("=<") => (Token::Comparison(Comparison::LessEqual), 2),
                b'=' => (Token::Equal, 1),
                b'(' => (Token::Open, 1),
                b')' => (Token::Close, 1),
                _ => return Err(format!("SQL line {}: unexpected character", index + 1)),
            };
            if tokens.len() == MAX_TOKENS {
                return Err("SQL has too many tokens".into());
            }
            tokens.push(token);
            rest = rest[len..].trim_ascii_start();
        }
    }
    Ok(tokens)
}

struct Parser<'a> {
    tokens: std::vec::IntoIter<Token<'a>>,
    joins: usize,
}

impl Parser<'_> {
    fn query(&mut self) -> Result<Query, String> {
        let first = self.select_core()?;
        let mut unions = Vec::new();
        while self.take_word("UNION") {
            let all = self.take_word("ALL");
            if !all {
                self.take_word("DISTINCT");
            }
            unions.push((all, self.select_core()?));
        }
        let mut order_by = Vec::new();
        let mut options = QueryOptions::default();
        while !self.tokens.as_slice().is_empty() {
            if order_by.is_empty() && self.take_word("ORDER") {
                self.expect_word("BY")?;
                order_by = self.comma_list(Self::order)?;
            } else if options.destination.is_none() && self.take_word("INTO") {
                options.destination = Some(self.destination()?);
            } else if options.output.is_none() && self.take_word("TO") {
                options.output = Some(self.output()?);
            } else if options.preference.is_none() && self.take_word("PREFERENCE") {
                options.preference = Some(self.label()?);
            } else if !options.no_console && self.take_word("NOCONSOLE") {
                options.no_console = true;
            } else if !options.plain && self.take_word("PLAIN") {
                options.plain = true;
            } else if !options.no_wait && self.take_word("NOWAIT") {
                options.no_wait = true;
            } else if !options.no_filter && self.take_word("NOFILTER") {
                options.no_filter = true;
            } else if !options.read_write && self.take_word("READWRITE") {
                options.read_write = true;
            } else {
                return Err("unexpected tokens after SQL query".into());
            }
        }
        Ok(Query {
            first,
            unions,
            order_by,
            options,
        })
    }

    fn select_core(&mut self) -> Result<SelectCore, String> {
        self.expect_word("SELECT")?;
        self.joins = 0;
        let mode = self.select_mode();
        let top = if self.take_word("TOP") {
            Some(self.top()?)
        } else {
            None
        };
        let distinct = mode.or_else(|| self.select_mode()).unwrap_or(false);
        let select = self.comma_list(Self::projection)?;
        self.expect_word("FROM")?;
        let from = self.source(0)?;
        let predicate = if self.take_word("WHERE") {
            Some(self.disjunction(0, false)?)
        } else {
            None
        };
        let group_by = if self.take_word("GROUP") {
            self.expect_word("BY")?;
            self.comma_list(Self::column)?
        } else {
            Vec::new()
        };
        let having = if self.take_word("HAVING") {
            Some(self.disjunction(0, true)?)
        } else {
            None
        };
        Ok(SelectCore {
            top,
            distinct,
            select,
            from,
            predicate,
            group_by,
            having,
        })
    }

    fn select_mode(&mut self) -> Option<bool> {
        if self.take_word("DISTINCT") {
            Some(true)
        } else if self.take_word("ALL") {
            Some(false)
        } else {
            None
        }
    }

    fn top(&mut self) -> Result<Top, String> {
        let token = self.tokens.next();
        if self.take_word("PERCENT") {
            let Some(Token::Integer(value) | Token::Decimal(value)) = token else {
                return Err("expected SQL TOP percentage".into());
            };
            let value = decimal(value.as_bytes()).map_err(|_| "invalid SQL TOP percentage")?;
            if !(100..=999_900).contains(&value) || value % 100 != 0 {
                return Err(
                    "SQL TOP PERCENT must be between 0.01 and 99.99 with at most two decimal places"
                        .into(),
                );
            }
            Ok(Top::Percent((value / 100) as usize))
        } else if let Some(Token::Integer(value)) = token {
            Ok(Top::Rows(
                value.parse().map_err(|_| "SQL integer is too large")?,
            ))
        } else {
            Err("expected SQL integer".into())
        }
    }

    fn destination(&mut self) -> Result<Destination, String> {
        if self.take_word("CURSOR") {
            return self.identifier().map(Destination::Cursor);
        }
        if self.take_word("ARRAY") {
            let mut name = self.identifier()?;
            while self.take(Token::Dot) {
                name.push('.');
                name.push_str(&self.identifier()?);
            }
            return Ok(Destination::Array(name));
        }
        if self.take_word("TABLE") || self.take_word("DBF") {
            let file = self.label()?;
            let database = if self.take_word("DATABASE") {
                Some(self.label()?)
            } else {
                None
            };
            let name = if database.is_some() && self.take_word("NAME") {
                Some(self.label()?)
            } else {
                None
            };
            return Ok(Destination::Table {
                file,
                database,
                name,
            });
        }
        Err("expected SQL CURSOR, TABLE, DBF, or ARRAY after INTO".into())
    }

    fn output(&mut self) -> Result<QueryOutput, String> {
        if self.take_word("SCREEN") {
            Ok(QueryOutput::Screen)
        } else if self.take_word("FILE") {
            Ok(QueryOutput::File {
                file: self.label()?,
                additive: self.take_word("ADDITIVE"),
            })
        } else if self.take_word("PRINTER") {
            Ok(QueryOutput::Printer {
                prompt: self.take_word("PROMPT"),
            })
        } else {
            Err("expected SQL FILE, PRINTER, or SCREEN after TO".into())
        }
    }

    fn label(&mut self) -> Result<String, String> {
        match self.tokens.next() {
            Some(Token::Word(value) | Token::Filename(value)) => Ok(value.to_owned()),
            Some(Token::Text(value)) => Ok(unquote(value)),
            _ => Err("expected SQL destination name".into()),
        }
    }

    fn disjunction(&mut self, depth: usize, having: bool) -> Result<Predicate<Scalar>, String> {
        let first = self.conjunction(depth, having)?;
        if !self.take_word("OR") {
            return Ok(first);
        }
        let mut terms = vec![first, self.conjunction(depth, having)?];
        while self.take_word("OR") {
            terms.push(self.conjunction(depth, having)?);
        }
        Ok(Predicate::Or(terms))
    }

    fn conjunction(&mut self, depth: usize, having: bool) -> Result<Predicate<Scalar>, String> {
        let first = self.predicate(depth, having)?;
        if !self.take_word("AND") {
            return Ok(first);
        }
        let mut terms = vec![first, self.predicate(depth, having)?];
        while self.take_word("AND") {
            terms.push(self.predicate(depth, having)?);
        }
        Ok(Predicate::And(terms))
    }

    fn predicate(&mut self, depth: usize, having: bool) -> Result<Predicate<Scalar>, String> {
        if depth == MAX_NESTING {
            let clause = if having { "HAVING" } else { "WHERE" };
            return Err(format!("SQL {clause} predicate is nested too deeply"));
        }
        if self.take_word("NOT") || self.take(Token::Bang) {
            return Ok(Predicate::Not(Box::new(self.predicate(depth + 1, having)?)));
        }
        let left = self.scalar(depth, having)?;
        if self.take_word("IS") {
            let not = self.take_word("NOT");
            if !self.take(Token::Null) {
                self.expect_word("NULL")?;
            }
            return Ok(negate(Predicate::IsNull(left), not));
        }
        let not = self.take_word("NOT");
        let predicate = if self.take_word("LIKE") {
            Predicate::Like(left, self.scalar(depth, having)?)
        } else if self.take_word("BETWEEN") {
            let lower = self.scalar(depth, having)?;
            self.expect_word("AND")?;
            Predicate::Between(left, lower, self.scalar(depth, having)?)
        } else if self.take_word("IN") {
            self.expect(Token::Open, "'('")?;
            let values = self.scalar_list(depth + 1, having)?;
            self.expect(Token::Close, "')'")?;
            Predicate::In(left, values)
        } else if not {
            return Err("expected SQL LIKE, BETWEEN, or IN after NOT".into());
        } else {
            let comparison = match self.tokens.as_slice().first() {
                Some(Token::Equal) => Comparison::Equal,
                Some(Token::Comparison(comparison)) => *comparison,
                _ => return Ok(Predicate::Logical(left)),
            };
            self.tokens.next();
            Predicate::Compare(comparison, left, self.scalar(depth, having)?)
        };
        Ok(negate(predicate, not))
    }

    fn expression(&mut self, depth: usize, aggregates: bool) -> Result<Scalar, String> {
        Ok(match self.disjunction(depth, aggregates)? {
            Predicate::Logical(value) => value,
            predicate => Scalar::Predicate(Box::new(predicate)),
        })
    }

    fn scalar(&mut self, depth: usize, aggregates: bool) -> Result<Scalar, String> {
        let value = match self.tokens.as_slice().first().copied() {
            Some(Token::Integer(literal) | Token::Decimal(literal)) => Value::Number(
                decimal(literal.as_bytes()).map_err(|error| format!("SQL literal: {error}"))?,
            ),
            Some(Token::Text(literal)) => Value::Text(
                encode_windows_1252(&unquote(literal))
                    .ok_or("SQL text literal requires Windows-1252")?,
            ),
            Some(Token::Logical(value)) => Value::Logical(value),
            Some(Token::Null) => Value::Null,
            Some(Token::Word(word)) if word.eq_ignore_ascii_case("NULL") => Value::Null,
            Some(Token::Open) => {
                self.tokens.next();
                let expr = self.expression(depth + 1, aggregates)?;
                self.expect(Token::Close, "')'")?;
                return Ok(expr);
            }
            Some(Token::Word(name)) if self.tokens.as_slice().get(1) == Some(&Token::Open) => {
                let name = name.to_ascii_uppercase();
                self.tokens.next();
                self.tokens.next();
                return match name.as_str() {
                    "CAST" => {
                        let expr = self.expression(depth + 1, aggregates)?;
                        self.expect_word("AS")?;
                        let target = self.cast_type()?;
                        self.expect(Token::Close, "')'")?;
                        Ok(Scalar::Cast(Box::new(expr), target))
                    }
                    "COUNT" => {
                        self.aggregate_expression(AggregateFunction::Count, depth, aggregates)
                    }
                    "SUM" => self.aggregate_expression(AggregateFunction::Sum, depth, aggregates),
                    "AVG" => self.aggregate_expression(AggregateFunction::Avg, depth, aggregates),
                    "MIN" => self.aggregate_expression(AggregateFunction::Min, depth, aggregates),
                    "MAX" => self.aggregate_expression(AggregateFunction::Max, depth, aggregates),
                    _ => self.function(&name, depth + 1, aggregates),
                };
            }
            _ => return self.column().map(Scalar::Column),
        };
        self.tokens.next();
        Ok(Scalar::Literal(value))
    }

    fn scalar_list(&mut self, depth: usize, aggregates: bool) -> Result<Vec<Scalar>, String> {
        let mut args = vec![self.expression(depth, aggregates)?];
        while self.take(Token::Comma) {
            args.push(self.expression(depth, aggregates)?);
        }
        Ok(args)
    }

    fn function(&mut self, name: &str, depth: usize, aggregates: bool) -> Result<Scalar, String> {
        let (function, min, max) = match name {
            "NVL" => (Function::Nvl, 2, 2),
            "ICASE" => (Function::Icase, 2, 201),
            "EMPTY" => (Function::Empty, 1, 1),
            _ => super::execution::scalar_function(name)
                .ok_or_else(|| format!("unsupported SQL function {name}"))?,
        };
        let args = self.scalar_list(depth, aggregates)?;
        self.expect(Token::Close, "')'")?;
        if !(min..=max).contains(&args.len()) {
            return Err(format!("invalid number of SQL {name} arguments"));
        }
        Ok(Scalar::Function(function, args))
    }

    fn cast_type(&mut self) -> Result<Cast, String> {
        let name = self.identifier()?;
        let (kind, default_width, default_scale) = match name.as_str() {
            "C" | "CHAR" | "CHARACTER" => (b'C', 10, 0),
            "V" | "VARCHAR" => (b'V', 10, 0),
            "N" | "NUMERIC" => (b'N', 10, 0),
            "I" | "INT" | "INTEGER" => (b'I', 4, 0),
            "D" | "DATE" => (b'D', 8, 0),
            "L" | "LOGICAL" => (b'L', 1, 0),
            "Y" | "CURRENCY" => (b'Y', 8, 4),
            _ => return Err(format!("unsupported SQL CAST type {name}")),
        };
        let (width, scale) = if matches!(kind, b'C' | b'V' | b'N') && self.take(Token::Open) {
            let width = self.integer()?;
            let scale = if kind == b'N' && self.take(Token::Comma) {
                self.integer()?
            } else {
                0
            };
            self.expect(Token::Close, "')'")?;
            (width, scale)
        } else {
            (default_width, default_scale)
        };
        let max_width = if kind == b'N' { 20 } else { 254 };
        if !(1..=max_width).contains(&width)
            || scale > 19
            || (kind == b'N' && scale > 0 && scale + 2 > width)
        {
            return Err("invalid SQL CAST width or precision".into());
        }
        Ok(Cast {
            kind,
            width: width as u8,
            scale: scale as u8,
        })
    }

    fn source(&mut self, depth: usize) -> Result<Source, String> {
        if depth == MAX_NESTING {
            return Err("SQL source is nested too deeply".into());
        }
        let mut left = if self.take(Token::Open) {
            let source = self.source(depth + 1)?;
            self.expect(Token::Close, "')'")?;
            source
        } else {
            self.table()?
        };
        while let Some(kind) = self.join_kind()? {
            if self.joins == MAX_NESTING {
                return Err("SQL has too many joins".into());
            }
            self.joins += 1;
            // A join before this join's ON belongs to its right operand.
            let right = self.source(depth + 1)?;
            self.expect_word("ON")?;
            let lhs = self.column()?;
            self.expect(Token::Equal, "'='")?;
            let rhs = self.column()?;
            left = Source::Join {
                kind,
                left: Box::new(left),
                right: Box::new(right),
                on: (lhs, rhs),
            };
        }
        Ok(left)
    }

    fn table(&mut self) -> Result<Source, String> {
        let first = self.identifier()?;
        let (database, name) = if self.take(Token::Bang) {
            (Some(first), self.identifier()?)
        } else {
            (None, first)
        };
        let alias = if self.take_word("AS") {
            Some(self.identifier()?)
        } else {
            None
        };
        Ok(Source::Table {
            database,
            name,
            alias,
        })
    }

    fn join_kind(&mut self) -> Result<Option<JoinKind>, String> {
        if self.take_word("JOIN") {
            return Ok(Some(JoinKind::Inner));
        }
        let kind = if self.take_word("INNER") {
            JoinKind::Inner
        } else if self.take_word("LEFT") {
            JoinKind::Left
        } else if self.take_word("RIGHT") {
            JoinKind::Right
        } else if self.take_word("FULL") {
            JoinKind::Full
        } else {
            return Ok(None);
        };
        if !matches!(kind, JoinKind::Inner) {
            self.take_word("OUTER");
        }
        self.expect_word("JOIN")?;
        Ok(Some(kind))
    }

    fn projection(&mut self) -> Result<Projection, String> {
        if self.take(Token::Star) {
            return Ok(Projection::Wildcard(None));
        }
        if matches!(
            self.tokens.as_slice(),
            [Token::Word(_), Token::Dot, Token::Star, ..]
        ) {
            let name = self.identifier()?;
            self.tokens.next();
            self.tokens.next();
            return Ok(Projection::Wildcard(Some(name)));
        }
        let expr = self.expression(0, true)?;
        Ok(Projection::Expression(expr, self.projection_alias()?))
    }

    fn projection_alias(&mut self) -> Result<Option<String>, String> {
        if self.take_word("AS") {
            Ok(Some(self.identifier()?))
        } else {
            Ok(None)
        }
    }

    fn aggregate_expression(
        &mut self,
        function: AggregateFunction,
        depth: usize,
        aggregates: bool,
    ) -> Result<Scalar, String> {
        if !aggregates {
            return Err("SQL WHERE does not permit aggregates".into());
        }
        let mut factors = Vec::new();
        if !matches!(function, AggregateFunction::Count) || !self.take(Token::Star) {
            loop {
                factors.push(self.expression(depth + 1, aggregates)?);
                if !self.take(Token::Star) {
                    break;
                }
                if factors.len() == MAX_NESTING {
                    return Err(format!("SQL {} has too many factors", function.name()));
                }
            }
        }
        self.expect(Token::Close, "')'")?;
        Ok(Scalar::Aggregate(Aggregate { function, factors }))
    }

    fn column(&mut self) -> Result<ColumnRef, String> {
        let name = self.identifier()?;
        self.column_after_name(name)
    }

    fn column_after_name(&mut self, name: String) -> Result<ColumnRef, String> {
        if self.take(Token::Dot) {
            Ok(ColumnRef {
                table: Some(name),
                name: self.identifier()?,
            })
        } else {
            Ok(ColumnRef { table: None, name })
        }
    }

    fn order(&mut self) -> Result<Order, String> {
        let key = if matches!(self.tokens.as_slice().first(), Some(Token::Integer(_))) {
            let position = self.integer()?;
            if position == 0 {
                return Err("SQL ORDER BY positions start at 1".into());
            }
            OrderKey::Position(position)
        } else {
            OrderKey::Expression(self.expression(0, true)?)
        };
        let descending = self.take_word("DESC");
        if !descending {
            self.take_word("ASC");
        }
        Ok(Order { key, descending })
    }

    fn comma_list<T>(
        &mut self,
        parse_item: fn(&mut Self) -> Result<T, String>,
    ) -> Result<Vec<T>, String> {
        let mut items = vec![parse_item(self)?];
        while self.take(Token::Comma) {
            items.push(parse_item(self)?);
        }
        Ok(items)
    }

    fn identifier(&mut self) -> Result<String, String> {
        match self.tokens.next() {
            Some(Token::Word(word)) => {
                let name = word.to_ascii_uppercase();
                if matches!(
                    name.as_str(),
                    "SELECT"
                        | "TOP"
                        | "DISTINCT"
                        | "ALL"
                        | "UNION"
                        | "FROM"
                        | "AS"
                        | "JOIN"
                        | "INNER"
                        | "LEFT"
                        | "RIGHT"
                        | "FULL"
                        | "OUTER"
                        | "ON"
                        | "WHERE"
                        | "AND"
                        | "OR"
                        | "NOT"
                        | "IS"
                        | "NULL"
                        | "GROUP"
                        | "BY"
                        | "ORDER"
                        | "ASC"
                        | "DESC"
                ) {
                    return Err(format!("expected SQL identifier, found {name}"));
                }
                Ok(name)
            }
            _ => Err("expected SQL identifier".into()),
        }
    }

    fn integer(&mut self) -> Result<usize, String> {
        match self.tokens.next() {
            Some(Token::Integer(value)) => {
                value.parse().map_err(|_| "SQL integer is too large".into())
            }
            _ => Err("expected SQL integer".into()),
        }
    }

    fn expect_word(&mut self, word: &str) -> Result<(), String> {
        if self.take_word(word) {
            Ok(())
        } else {
            Err(format!("expected SQL {word}"))
        }
    }

    fn take_word(&mut self, word: &str) -> bool {
        if self
            .tokens
            .as_slice()
            .first()
            .is_some_and(|token| token.is_word(word))
        {
            self.tokens.next();
            return true;
        }
        false
    }

    fn expect(&mut self, token: Token<'static>, expected: &str) -> Result<(), String> {
        if self.take(token) {
            Ok(())
        } else {
            Err(format!("expected SQL {expected}"))
        }
    }

    fn take(&mut self, token: Token<'static>) -> bool {
        if self.tokens.as_slice().first() == Some(&token) {
            self.tokens.next();
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_qpr_comments_continuations_and_clauses() {
        let query = parse(concat!(
            "* Sample query\r\n",
            "NoTe Test comment\r\n",
            "select top 3 *, it.*, it.category, sum(it.qty * it.price); && continued\r\n",
            "-- Another comment\r\n",
            "from stock!items as it;\r\n",
            "group by it.category; -- continued\r\n",
            "order by 4 desc, it.category asc;\r\n",
        ))
        .unwrap();

        assert_eq!(query.first.top, Some(Top::Rows(3)));
        assert!(matches!(query.first.select[0], Projection::Wildcard(None)));
        assert!(
            matches!(&query.first.select[1], Projection::Wildcard(Some(alias)) if alias == "IT")
        );
        assert!(
            matches!(&query.first.select[2], Projection::Expression(Scalar::Column(col), None) if col.table.as_deref() == Some("IT") && col.name == "CATEGORY")
        );
        let Projection::Expression(Scalar::Aggregate(aggregate), None) = &query.first.select[3]
        else {
            panic!("expected SUM of a product");
        };
        assert!(matches!(aggregate.function, AggregateFunction::Sum));
        assert!(
            matches!(aggregate.factors.as_slice(), [Scalar::Column(lhs), Scalar::Column(rhs)]
                if lhs.name == "QTY" && rhs.name == "PRICE")
        );
        assert!(
            matches!(query.first.from, Source::Table { database: Some(db), name, alias: Some(alias) } if db == "STOCK" && name == "ITEMS" && alias == "IT")
        );
        assert_eq!(query.first.group_by[0].name, "CATEGORY");
        assert!(matches!(
            query.order_by[0],
            Order {
                key: OrderKey::Position(4),
                descending: true
            }
        ));
        assert!(
            matches!(&query.order_by[1], Order { key: OrderKey::Expression(Scalar::Column(col)), descending: false } if col.name == "CATEGORY")
        );
    }

    #[test]
    fn binds_nested_and_chained_joins_to_their_on_clauses() {
        let query = parse(
            "SELECT * FROM a LEFT OUTER JOIN b INNER JOIN c ON b.k = c.k ON a.k = b.k \
             RIGHT JOIN (d FULL OUTER JOIN e ON d.k = e.k) ON c.k = d.k",
        )
        .unwrap();

        let Source::Join {
            kind: JoinKind::Right,
            left,
            right,
            on,
        } = query.first.from
        else {
            panic!("expected outermost RIGHT JOIN");
        };
        assert_eq!(on.0.table.as_deref(), Some("C"));
        assert_eq!(on.1.table.as_deref(), Some("D"));
        assert!(matches!(
            *right,
            Source::Join {
                kind: JoinKind::Full,
                ..
            }
        ));
        let Source::Join {
            kind: JoinKind::Left,
            left,
            right,
            on,
        } = *left
        else {
            panic!("expected LEFT JOIN on the left");
        };
        assert!(matches!(*left, Source::Table { name, .. } if name == "A"));
        assert!(
            matches!(*right, Source::Join { kind: JoinKind::Inner, on, .. }
            if on.0.table.as_deref() == Some("B") && on.1.table.as_deref() == Some("C"))
        );
        assert_eq!(on.0.table.as_deref(), Some("A"));
        assert_eq!(on.1.table.as_deref(), Some("B"));
    }

    #[test]
    fn rejects_malformed_and_unsupported_syntax() {
        for source in [
            "SELECT * FROM a WHERE k =",
            "SELECT * FROM a WHERE NOT",
            "SELECT * FROM a WHERE k IS TRUE",
            "SELECT * FROM a WHERE k = 'unfinished",
            "SELECT * FROM a, b",
            "SELECT * FROM a INNER OUTER JOIN b ON a.k = b.k",
            "SELECT * FROM a JOIN b ON a.k = b.k AND a.x = b.x",
            "SELECT * FROM a JOIN b JOIN c ON b.k = c.k",
            "SELECT * FROM a ORDER BY 0",
            "SELECT TOP 1.5 * FROM a",
            "SELECT TOP 999999999999999999999999999999 * FROM a",
            "SELECT TOP 3k FROM a",
            "SELECT SUM(a *) FROM a",
            "SELECT x, FROM a",
            "SELECT x; FROM a",
            "SELECT * FROM a; SELECT * FROM b",
            "SELECT * FROM a;\n;",
        ] {
            assert!(parse(source).is_err(), "accepted {source:?}");
        }
    }

    #[test]
    fn rejects_malformed_compound_queries_and_expressions() {
        for source in [
            "SELECT DISTINCT ALL id FROM data",
            "SELECT TOP 0.001 PERCENT id FROM data",
            "SELECT TOP 100 PERCENT id FROM data",
            "SELECT id FROM data UNION ALL",
            "SELECT id FROM data INTO CURSOR",
            "SELECT id FROM data INTO TABLE output DATABASE",
            "SELECT id FROM data TO FILE",
            "SELECT id FROM data WHERE id IN ()",
            "SELECT id FROM data WHERE id IN (1,)",
            "SELECT id FROM data WHERE id BETWEEN 1 OR 2",
            "SELECT id FROM data WHERE id NOT 1",
            "SELECT CAST(id AS N(3,2)) FROM data",
            "SELECT CAST(id AS C(0)) FROM data",
            "SELECT NVL(id) FROM data",
        ] {
            assert!(parse(source).is_err(), "accepted {source:?}");
        }
    }

    #[test]
    fn bounds_nested_and_left_associative_trees() {
        let parentheses = "(".repeat(MAX_NESTING);
        let source = format!("SELECT * FROM {parentheses}t{}", ")".repeat(MAX_NESTING));
        assert!(parse(&source).unwrap_err().contains("nested too deeply"));

        let source = format!(
            "SELECT * FROM t{}",
            " JOIN t ON t.k = t.k".repeat(MAX_NESTING + 1)
        );
        assert!(parse(&source).unwrap_err().contains("too many joins"));

        let source = format!("SELECT SUM(k{}) FROM t", " * k".repeat(MAX_NESTING));
        assert!(parse(&source).unwrap_err().contains("too many factors"));

        let source = format!("SELECT * FROM t WHERE {}.T.", "NOT ".repeat(MAX_NESTING));
        assert!(parse(&source).unwrap_err().contains("nested too deeply"));
    }
}
