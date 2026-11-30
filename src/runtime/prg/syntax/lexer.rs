//! Lex physical PRG lines and bounded continuations.

use super::super::{Error, finite, preprocessor};
use super::{Located, Op, Value};

pub(in crate::runtime::prg) const MAX_SOURCE_BYTES: usize = 1024 * 1024;
const MAX_STATEMENTS: usize = 16_384;
pub(in crate::runtime::prg) const MAX_LINE_TOKENS: usize = 256;
const MAX_NAME_BYTES: usize = 128;

#[derive(Debug)]
pub(super) enum Token<'a> {
    Word(String),
    Value(Value),
    Symbol(Op),
    Text(&'a str),
    Path(&'a str),
    Print(bool),
    LeftParen,
    RightParen,
    LeftBracket,
    RightBracket,
    Comma,
    Dot,
    At,
    Scope,
    MemoryPrefix,
    Macro(&'a str),
    Dynamic(String),
    Sql(String),
    Standard(String),
    TextBlock(String),
}

enum Raw {
    Sql,
    Dynamic,
    Standard,
}

const BLANK_DATE: [u8; 8] = *b"        ";

pub(in crate::runtime::prg) fn starts_text(code: &str) -> bool {
    let mut tokens = code.splitn(2, |c: char| c.is_ascii_whitespace());
    tokens
        .next()
        .is_some_and(|word| word.eq_ignore_ascii_case("TEXT"))
        && !tokens
            .next()
            .is_some_and(|tail| tail.trim_ascii_start().starts_with('='))
}

pub(super) type Line<'a> = Vec<Located<Token<'a>>>;

pub(super) fn lex(source: &str, form_method: bool) -> Result<Vec<Line<'_>>, Error> {
    lex_with_commands(source, form_method, true, true)
}

pub(super) fn lex_expression(source: &str) -> Result<Vec<Line<'_>>, Error> {
    lex_with_commands(source, true, false, false)
}

pub(super) fn lex_command_operands(source: &str) -> Result<Vec<Line<'_>>, Error> {
    lex_with_commands(source, true, true, false)
}

fn lex_with_commands(
    source: &str,
    form_method: bool,
    commands: bool,
    raw_commands: bool,
) -> Result<Vec<Line<'_>>, Error> {
    if source.len() > MAX_SOURCE_BYTES {
        return Err(Error::new(1, "source size limit exceeded"));
    }

    let mut lines = Vec::new();
    let mut tokens = Vec::new();
    let mut continuation = None;
    let mut note_continues = false;
    let mut raw: Option<(usize, String, Raw)> = None;
    let mut text_block: Option<(usize, String)> = None;
    let mut brackets = 0usize;
    let source = source.strip_prefix('\u{feff}').unwrap_or(source);
    let mut physical_lines = source
        .split('\n')
        .flat_map(|line| line.strip_suffix('\r').unwrap_or(line).split('\r'))
        .enumerate();
    while let Some((index, physical)) = physical_lines.next() {
        let line = index + 1;
        let mut rest = physical.trim_ascii_start();
        if let Some((opening, text)) = &mut text_block {
            if rest[..preprocessor::code_end(rest)]
                .trim_end()
                .eq_ignore_ascii_case("ENDTEXT")
            {
                if lines.len() == MAX_STATEMENTS {
                    return Err(Error::new(line, "statement limit exceeded"));
                }
                lines.push(vec![Located {
                    line: *opening,
                    value: Token::TextBlock(std::mem::take(text)),
                }]);
                text_block = None;
            } else {
                text.push_str(physical);
                text.push_str("\r\n");
            }
            continue;
        }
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
        let code = rest[..preprocessor::code_end(rest)].trim_ascii_end();
        if raw_commands && raw.is_none() && tokens.is_empty() {
            let keyword = first_word.unwrap_or_default().to_ascii_uppercase();
            let tail = code.get(keyword.len()..).unwrap_or("").trim_ascii_start();
            let select = keyword == "SELECT"
                && !tail.starts_with(['(', '='])
                && (tail.ends_with(';') || tail.split_ascii_whitespace().count() > 1);
            let dynamic = !matches!(
                keyword.as_str(),
                "IF" | "ELSEIF" | "CASE" | "FOR" | "CATCH" | "FUNCTION" | "PROCEDURE" | "DEFINE"
            ) && !(keyword == "DO"
                && tail.to_ascii_uppercase().starts_with("WHILE "))
                && preprocessor::macro_position(code).is_some();
            if starts_text(code) {
                let mut text = code.to_owned();
                text.push('\n');
                text_block = Some((line, text));
                continue;
            }
            let operand = tail
                .split_ascii_whitespace()
                .next()
                .unwrap_or("")
                .to_ascii_uppercase();
            let standard = !tail.starts_with('=')
                && !(keyword == "SET" && tail.starts_with('('))
                && (super::parser::ui_command(&keyword, &operand).is_some()
                    || match keyword.as_str() {
                        "SET" => !matches!(
                            operand.as_str(),
                            "EXACT" | "DELETED" | "ENGINEBEHAVIOR" | "MULTILOCKS" | "DATABASE"
                        ),
                        "SCAN" | "SUM" | "AVERAGE" | "CALCULATE" | "SCATTER" | "GATHER"
                        | "COPY" | "ZAP" | "ASSERT" | "WAIT" | "CLOSE" | "CLOS" | "PUSH"
                        | "POP" | "RELEASE" => true,
                        "CD" | "CHDIR" | "MD" | "MKDIR" | "RD" | "RMDIR" => true,
                        "DECLARE" => {
                            dll_declaration(tail, physical_lines.clone().map(|(_, line)| line))
                        }
                        "APPEND" => matches!(operand.as_str(), "FROM" | "GENERAL"),
                        "ON" => operand == "KEY",
                        "CREATE" => operand == "CURSOR",
                        "MODIFY" => operand == "DATABASE",
                        "USE" => !code[keyword.len()..].starts_with(['(', '[']),
                        "PRIVATE" | "PUBLIC" => operand != "ARRAY",
                        "CLEAR" => operand != "EVENTS",
                        _ => false,
                    });
            let kind = if dynamic
                && (!standard
                    || matches!(
                        keyword.as_str(),
                        "SET"
                            | "ON"
                            | "CREATE"
                            | "MODIFY"
                            | "USE"
                            | "PRIVATE"
                            | "PUBLIC"
                            | "RELEASE"
                            | "CD"
                            | "CHDIR"
                            | "MD"
                            | "MKDIR"
                            | "RD"
                            | "RMDIR"
                    )) {
                Some(Raw::Dynamic)
            } else if standard {
                Some(Raw::Standard)
            } else if select {
                Some(Raw::Sql)
            } else {
                None
            };
            if let Some(kind) = kind {
                raw = Some((line, String::new(), kind));
            }
        }
        if let Some((first, text, kind)) = &mut raw {
            if let Some(part) = code.strip_suffix(';') {
                text.push_str(part);
                text.push(' ');
                continuation = Some(line);
            } else {
                text.push_str(code);
                let source = std::mem::take(text);
                let value = match kind {
                    Raw::Dynamic => Token::Dynamic(source),
                    Raw::Sql => Token::Sql(source),
                    Raw::Standard => Token::Standard(source),
                };
                if lines.len() == MAX_STATEMENTS {
                    return Err(Error::new(line, "statement limit exceeded"));
                }
                lines.push(vec![Located {
                    line: *first,
                    value,
                }]);
                raw = None;
                continuation = None;
            }
            continue;
        }
        continuation = None;
        let mut adjacent_word = false;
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
            let (token, width) = match commands.then(|| command_path(&tokens, rest)).flatten() {
                Some(path) => (Token::Path(path), path.len()),
                None if adjacent_word && rest.starts_with('[') => {
                    brackets += 1;
                    (Token::LeftBracket, 1)
                }
                None if brackets > 0 && rest.starts_with(']') => {
                    brackets -= 1;
                    (Token::RightBracket, 1)
                }
                None => lex_token(rest, line, form_method)?,
            };
            let after = &rest[width..];
            rest = after.trim_ascii_start();
            adjacent_word = after.len() == rest.len() && matches!(token, Token::Word(_));
            tokens.push(Located { line, value: token });
        }
        if continuation.is_none() {
            if lines.len() == MAX_STATEMENTS {
                return Err(Error::new(line, "statement limit exceeded"));
            }
            lines.push(std::mem::take(&mut tokens));
        }
    }
    if let Some((line, _)) = text_block {
        return Err(Error::new(line, "missing ENDTEXT for this block"));
    }
    if let Some(line) = continuation {
        return Err(Error::new(line, "unfinished line continuation"));
    }
    Ok(lines)
}

fn dll_declaration<'a>(tail: &str, lines: impl Iterator<Item = &'a str>) -> bool {
    let Some(first) = tail.strip_suffix(';') else {
        return super::parser::dll_declaration(tail);
    };
    if super::parser::dll_declaration(first) {
        return true;
    }
    let mut declaration = first.to_owned();
    for line in lines {
        let line = line.trim_ascii_start();
        if line.is_empty() || line.starts_with("&&") || line.starts_with('*') {
            continue;
        }
        let code = line[..preprocessor::code_end(line)].trim_ascii_end();
        let continued = code.strip_suffix(';');
        declaration.push(' ');
        declaration.push_str(continued.unwrap_or(code));
        if super::parser::dll_declaration(&declaration) {
            return true;
        }
        if continued.is_none() {
            break;
        }
    }
    false
}

fn command_path<'a>(tokens: &[Located<Token<'_>>], rest: &'a str) -> Option<&'a str> {
    let keyword = |token: &Located<Token<'_>>, expected: &str| matches!(&token.value, Token::Word(word) if word == expected);
    let tokens = match tokens {
        [on, error, tail @ ..] if keyword(on, "ON") && keyword(error, "ERROR") => tail,
        _ => tokens,
    };
    let release_path = match tokens {
        [verb, target, paths @ ..]
            if keyword(verb, "RELEASE")
                && matches!(&target.value, Token::Word(word) if super::release_library_class(word).is_some())
                && !matches!(paths.first().map(|token| &token.value), Some(Token::Comma)) =>
        {
            paths.is_empty()
                || matches!(paths.last().map(|token| &token.value), Some(Token::Comma))
                    && paths.iter().fold(0_i32, |depth, token| match token.value {
                        Token::LeftParen | Token::LeftBracket => depth + 1,
                        Token::RightParen | Token::RightBracket => depth - 1,
                        _ => depth,
                    }) == 0
        }
        _ => false,
    };
    let operand = rest
        .split(|c: char| {
            c.is_ascii_whitespace() || matches!(c, ';' | '&' | '(') || release_path && c == ','
        })
        .next()?;
    let expecting_path = match tokens {
        [define, class, _, as_word, _, of]
            if keyword(define, "DEFINE")
                && keyword(class, "CLASS")
                && keyword(as_word, "AS")
                && keyword(of, "OF") =>
        {
            true
        }
        [verb] if keyword(verb, "DO") => !["CASE", "FORM", "WHILE"]
            .iter()
            .any(|word| operand.eq_ignore_ascii_case(word)),
        [verb, target]
            if keyword(verb, "CREATE")
                && (keyword(target, "TABLE") || keyword(target, "DATABASE")) =>
        {
            true
        }
        [verb, database]
            if (keyword(verb, "OPEN") || keyword(verb, "MODIFY"))
                && (keyword(database, "DATABASE")
                    || keyword(verb, "OPEN") && keyword(database, "DATA"))
                && !["SHARED", "EXCLUSIVE", "NOUPDATE", "NOWAIT", "NOEDIT"]
                    .iter()
                    .any(|flag| operand.eq_ignore_ascii_case(flag)) =>
        {
            true
        }
        [verb, database, to]
            if keyword(verb, "SET") && keyword(database, "DATABASE") && keyword(to, "TO") =>
        {
            true
        }
        [verb, general, _, .., clause]
            if keyword(verb, "APPEND")
                && keyword(general, "GENERAL")
                && (keyword(clause, "FROM") || keyword(clause, "CLASS")) =>
        {
            true
        }
        [verb, form] if keyword(verb, "REPORT") && keyword(form, "FORM") => true,
        [verb, form, _, to, file]
            if keyword(verb, "REPORT")
                && keyword(form, "FORM")
                && keyword(to, "TO")
                && keyword(file, "FILE") =>
        {
            true
        }
        [verb] if keyword(verb, "UPDATE") => true,
        [verb, into] if keyword(verb, "INSERT") && keyword(into, "INTO") => true,
        [verb, from] if keyword(verb, "DELETE") && keyword(from, "FROM") => true,
        [verb, table] if keyword(verb, "ALTER") && keyword(table, "TABLE") => true,
        [verb, .., to] if keyword(verb, "INDEX") && keyword(to, "TO") => true,
        [verb, order, to]
            if keyword(verb, "SET")
                && keyword(order, "ORDER")
                && keyword(to, "TO")
                && operand
                    .bytes()
                    .any(|byte| byte == b'.' || byte == b'/' || byte == b'\\') =>
        {
            true
        }
        [verb, .., marker]
            if keyword(verb, "USE")
                && (keyword(marker, "ORDER")
                    || keyword(marker, "TAG")
                    || keyword(marker, "OF")) =>
        {
            operand.bytes().any(|byte| b"./\\".contains(&byte))
        }
        [verb] if keyword(verb, "USE") => ![
            "IN",
            "ALIAS",
            "NOUPDATE",
            "NODATA",
            "AGAIN",
            "SHARED",
            "EXCLUSIVE",
            "ORDER",
        ]
        .iter()
        .any(|word| operand.eq_ignore_ascii_case(word)),
        [verb, form] => keyword(verb, "DO") && keyword(form, "FORM"),
        _ => false,
    };
    let expression_operand = tokens.first().is_some_and(|verb| {
        keyword(verb, "OPEN")
            || keyword(verb, "MODIFY")
            || keyword(verb, "USE")
            || keyword(verb, "APPEND")
    });
    let is_expression = expression_operand && {
        let after = &rest[operand.len()..];
        after.trim_ascii_start().starts_with(['(', '+'])
            || operand
                .get(..2)
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case("m."))
                && !["dbf", "dbc", "cdx"]
                    .iter()
                    .any(|ext| operand[2..].eq_ignore_ascii_case(ext))
    };
    ((expecting_path || release_path)
        && !is_expression
        && !operand.is_empty()
        && operand
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_./\\-!".contains(&byte)))
    .then_some(operand)
}

fn lex_token(rest: &str, line: usize, form_method: bool) -> Result<(Token<'_>, usize), Error> {
    let bytes = rest.as_bytes();
    let first = bytes[0];
    if let Some((name, width)) = preprocessor::macro_name(rest) {
        return Ok((Token::Macro(name), width));
    }
    if rest.starts_with("{}") {
        return Ok((Token::Value(Value::Date(BLANK_DATE)), 2));
    }
    if let Some(date) = rest.strip_prefix("{^") {
        let end = date
            .find('}')
            .ok_or_else(|| Error::new(line, "unterminated date literal"))?;
        let value = super::super::date_literal(&date[..end])
            .ok_or_else(|| Error::new(line, "expected a date in YYYY-MM-DD format"))?;
        return Ok((Token::Value(Value::Date(value)), end + 3));
    }
    if matches!(first, b'\'' | b'"' | b'[') {
        let delimiter = if first == b'[' { b']' } else { first };
        let end = bytes[1..]
            .iter()
            .position(|byte| *byte == delimiter)
            .map(|offset| offset + 1)
            .ok_or_else(|| Error::new(line, "unterminated character literal"))?;
        let value = &rest[1..end];
        if (!form_method && !value.is_ascii()) || value.contains('\0') {
            return Err(Error::new(
                line,
                "character literals must use ASCII without NUL",
            ));
        }
        return Ok((Token::Text(value), end + 1));
    }
    if matches!(bytes, [b'0', b'x' | b'X', ..]) {
        let digits = bytes[2..]
            .iter()
            .take_while(|byte| byte.is_ascii_hexdigit())
            .count();
        let width = digits + 2;
        let number = u64::from_str_radix(&rest[2..width], 16)
            .map_err(|_| Error::new(line, "invalid hexadecimal literal"))?;
        return Ok((Token::Value(Value::Number(number as f64)), width));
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
                && (!matches!(token, Token::Value(_))
                    || !bytes
                        .get(spelling.len())
                        .is_some_and(|byte| byte.is_ascii_alphanumeric() || *byte == b'_'))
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
        [b':', b':', ..] => Some((Token::Scope, 2)),
        [b'?', b'?', ..] => Some((Token::Print(false), 2)),
        [b'*', b'*', ..] => Some((Token::Symbol(Op::Power), 2)),
        [b'=', b'=', ..] => Some((Token::Symbol(Op::ExactEqual), 2)),
        [b'<', b'>', ..] | [b'!', b'=', ..] => Some((Token::Symbol(Op::NotEqual), 2)),
        [b'<', b'=', ..] | [b'=', b'<', ..] => Some((Token::Symbol(Op::LessEqual), 2)),
        [b'>', b'=', ..] | [b'=', b'>', ..] => Some((Token::Symbol(Op::GreaterEqual), 2)),
        _ => None,
    } {
        return Ok((token, width));
    }
    let token = match first {
        b'?' => Token::Print(true),
        b'(' => Token::LeftParen,
        b')' => Token::RightParen,
        b',' => Token::Comma,
        b'.' => Token::Dot,
        b'@' => Token::At,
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

pub(in crate::runtime::prg) fn numeric_prefix(bytes: &[u8]) -> usize {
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

impl Token<'_> {
    pub(super) fn spelling(&self) -> String {
        let text = match self {
            Self::Word(word) => {
                return match word.as_str() {
                    "NOT" | "AND" | "OR" => format!(" {word} "),
                    _ => word.clone(),
                };
            }
            Self::Text(text) => {
                return ['"', '\'', '[']
                    .into_iter()
                    .find_map(|start| {
                        let end = if start == '[' { ']' } else { start };
                        (!text.contains(end)).then(|| format!("{start}{text}{end}"))
                    })
                    .expect("one string delimiter was used in the source");
            }
            Self::Value(Value::Number(number)) => return number.to_string(),
            Self::Value(Value::Logical(true)) => ".T.",
            Self::Value(Value::Logical(false)) => ".F.",
            Self::Value(Value::Null) => ".NULL.",
            Self::Value(Value::Date(BLANK_DATE)) => "{}",
            Self::Value(Value::Date(date)) => {
                return format!(
                    "{{^{}-{}-{}}}",
                    String::from_utf8_lossy(&date[..4]),
                    String::from_utf8_lossy(&date[4..6]),
                    String::from_utf8_lossy(&date[6..])
                );
            }
            Self::Symbol(operator) => match operator {
                Op::Add => "+",
                Op::Subtract => "-",
                Op::Multiply => "*",
                Op::Divide => "/",
                Op::Modulo => "%",
                Op::Power => "^",
                Op::Contains => "$",
                Op::Equal => "=",
                Op::ExactEqual => "==",
                Op::NotEqual => "<>",
                Op::Less => "<",
                Op::LessEqual => "<=",
                Op::Greater => ">",
                Op::GreaterEqual => ">=",
                Op::Not => "!",
                Op::And => ".AND.",
                Op::Or => ".OR.",
            },
            Self::LeftParen => "(",
            Self::RightParen => ")",
            Self::LeftBracket => "[",
            Self::RightBracket => "]",
            Self::Comma => ",",
            Self::Dot => ".",
            Self::MemoryPrefix => "M.",
            Self::Macro(name) => return format!("&{name}."),
            _ => unreachable!("only expression tokens are rendered"),
        };
        text.to_owned()
    }
}
