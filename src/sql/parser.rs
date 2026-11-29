use crate::text::encode_windows_1252;

use super::{Value, decimal};

const MAX_SOURCE_BYTES: usize = 1024 * 1024;
const MAX_TOKENS: usize = 16_384;
const MAX_NAME_BYTES: usize = 128;
const MAX_NESTING: usize = 64;

#[derive(Debug, Clone)]
pub(super) struct Query {
    pub(super) top: Option<usize>,
    pub(super) cursor: Option<String>,
    pub(super) select: Vec<Projection>,
    pub(super) from: Source,
    pub(super) predicate: Option<Predicate<Scalar>>,
    pub(super) group_by: Vec<ColumnRef>,
    pub(super) having: Option<Predicate<Scalar>>,
    pub(super) order_by: Vec<Order>,
}

#[derive(Debug, Clone)]
pub(super) enum Predicate<Operand> {
    And(Vec<Self>),
    Or(Vec<Self>),
    Not(Box<Self>),
    Logical(Operand),
    Compare(Comparison, Operand, Operand),
    IsNull(Operand),
}

#[derive(Debug, Clone)]
pub(super) enum Scalar {
    Column(ColumnRef),
    Literal(Value),
    Aggregate(NumberExpr),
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
    Column(ColumnRef, Option<String>),
    Wildcard(Option<String>),
    Aggregate(NumberExpr, Option<String>),
}

#[derive(Debug, Clone)]
pub(super) struct ColumnRef {
    pub(super) table: Option<String>,
    pub(super) name: String,
}

#[derive(Debug, Clone)]
pub(super) enum NumberExpr {
    Column(ColumnRef),
    Multiply(Box<NumberExpr>, Box<NumberExpr>),
    Count(Option<ColumnRef>),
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
    Column(ColumnRef),
}

pub(super) fn parse(source: &str) -> Result<Query, String> {
    Parser {
        tokens: tokenize(source)?.into_iter().peekable(),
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

    let mut tokens = Vec::new();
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
            let (token, len) = match first {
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
    tokens: std::iter::Peekable<std::vec::IntoIter<Token<'a>>>,
    joins: usize,
}

impl Parser<'_> {
    fn query(&mut self) -> Result<Query, String> {
        self.expect_word("SELECT")?;
        let top = if self.take_word("TOP") {
            Some(self.integer()?)
        } else {
            None
        };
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
        let order_by = if self.take_word("ORDER") {
            self.expect_word("BY")?;
            self.comma_list(Self::order)?
        } else {
            Vec::new()
        };
        let cursor = if self.take_word("INTO") {
            self.expect_word("CURSOR")?;
            Some(self.identifier()?)
        } else {
            None
        };
        if self.tokens.peek().is_some() {
            return Err("unexpected tokens after SQL query".into());
        }
        Ok(Query {
            top,
            cursor,
            select,
            from,
            predicate,
            group_by,
            having,
            order_by,
        })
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
        if self.take_word("NOT") {
            return Ok(Predicate::Not(Box::new(self.predicate(depth + 1, having)?)));
        }
        if self.take(Token::Open) {
            let value = self.disjunction(depth + 1, having)?;
            self.expect(Token::Close, "')'")?;
            return Ok(value);
        }

        let left = self.scalar(having)?;
        if self.take_word("IS") {
            let not = self.take_word("NOT");
            self.expect_word("NULL")?;
            let predicate = Predicate::IsNull(left);
            return Ok(if not {
                Predicate::Not(Box::new(predicate))
            } else {
                predicate
            });
        }
        let comparison = match self.tokens.peek() {
            Some(Token::Equal) => Comparison::Equal,
            Some(Token::Comparison(comparison)) => *comparison,
            _ => return Ok(Predicate::Logical(left)),
        };
        self.tokens.next();
        let right = self.scalar(having)?;
        Ok(Predicate::Compare(comparison, left, right))
    }

    fn scalar(&mut self, having: bool) -> Result<Scalar, String> {
        let value = match self.tokens.peek().copied() {
            Some(Token::Integer(literal) | Token::Decimal(literal)) => Value::Number(
                decimal(literal.as_bytes()).map_err(|error| format!("SQL literal: {error}"))?,
            ),
            Some(Token::Text(literal)) => {
                let text = &literal[1..literal.len() - 1];
                let text = match literal.as_bytes()[0] {
                    b'\'' => text.replace("''", "'"),
                    b'"' => text.replace("\"\"", "\""),
                    _ => text.to_owned(),
                };
                Value::Text(
                    encode_windows_1252(&text).ok_or("SQL text literal requires Windows-1252")?,
                )
            }
            Some(Token::Logical(value)) => Value::Logical(value),
            Some(Token::Null) => Value::Null,
            Some(Token::Word(word)) if word.eq_ignore_ascii_case("NULL") => Value::Null,
            _ => {
                let name = self.identifier()?;
                if having && matches!(name.as_str(), "SUM" | "COUNT") && self.take(Token::Open) {
                    return self.aggregate_expression(&name).map(Scalar::Aggregate);
                }
                return self.column_after_name(name).map(Scalar::Column);
            }
        };
        self.tokens.next();
        Ok(Scalar::Literal(value))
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
        let name = self.identifier()?;
        if matches!(name.as_str(), "SUM" | "COUNT") && self.take(Token::Open) {
            let expr = self.aggregate_expression(&name)?;
            return Ok(Projection::Aggregate(expr, self.projection_alias()?));
        }
        let column = if self.take(Token::Dot) {
            if self.take(Token::Star) {
                return Ok(Projection::Wildcard(Some(name)));
            }
            ColumnRef {
                table: Some(name),
                name: self.identifier()?,
            }
        } else {
            ColumnRef { table: None, name }
        };
        Ok(Projection::Column(column, self.projection_alias()?))
    }

    fn projection_alias(&mut self) -> Result<Option<String>, String> {
        if self.take_word("AS") {
            Ok(Some(self.identifier()?))
        } else {
            Ok(None)
        }
    }

    fn aggregate_expression(&mut self, function: &str) -> Result<NumberExpr, String> {
        if function == "COUNT" {
            let column = if self.take(Token::Star) {
                None
            } else {
                Some(self.column()?)
            };
            self.expect(Token::Close, "')'")?;
            return Ok(NumberExpr::Count(column));
        }
        let mut expr = NumberExpr::Column(self.column()?);
        let mut factors = 1;
        while self.take(Token::Star) {
            if factors == MAX_NESTING {
                return Err("SQL SUM has too many factors".into());
            }
            let rhs = NumberExpr::Column(self.column()?);
            expr = NumberExpr::Multiply(Box::new(expr), Box::new(rhs));
            factors += 1;
        }
        self.expect(Token::Close, "')'")?;
        Ok(expr)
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
        let key = if matches!(self.tokens.peek(), Some(Token::Integer(_))) {
            let position = self.integer()?;
            if position == 0 {
                return Err("SQL ORDER BY positions start at 1".into());
            }
            OrderKey::Position(position)
        } else {
            OrderKey::Column(self.column()?)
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
        if matches!(self.tokens.peek(), Some(Token::Word(value)) if value.eq_ignore_ascii_case(word))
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
        self.tokens.next_if_eq(&token).is_some()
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

        assert_eq!(query.top, Some(3));
        assert!(matches!(query.select[0], Projection::Wildcard(None)));
        assert!(matches!(&query.select[1], Projection::Wildcard(Some(alias)) if alias == "IT"));
        assert!(
            matches!(&query.select[2], Projection::Column(col, None) if col.table.as_deref() == Some("IT") && col.name == "CATEGORY")
        );
        let Projection::Aggregate(NumberExpr::Multiply(lhs, rhs), None) = &query.select[3] else {
            panic!("expected SUM of a product");
        };
        assert!(matches!(lhs.as_ref(), NumberExpr::Column(col) if col.name == "QTY"));
        assert!(matches!(rhs.as_ref(), NumberExpr::Column(col) if col.name == "PRICE"));
        assert!(
            matches!(query.from, Source::Table { database: Some(db), name, alias: Some(alias) } if db == "STOCK" && name == "ITEMS" && alias == "IT")
        );
        assert_eq!(query.group_by[0].name, "CATEGORY");
        assert!(matches!(
            query.order_by[0],
            Order {
                key: OrderKey::Position(4),
                descending: true
            }
        ));
        assert!(
            matches!(&query.order_by[1], Order { key: OrderKey::Column(col), descending: false } if col.name == "CATEGORY")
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
        } = query.from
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
            "SELECT SUM(a * 3) FROM a",
            "SELECT x, FROM a",
            "SELECT x; FROM a",
            "SELECT * FROM a; SELECT * FROM b",
            "SELECT * FROM a;\n;",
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
