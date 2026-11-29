//! Bounded conditional compilation and textual substitution before PRG lexing.

use std::collections::{HashMap, HashSet};

use super::syntax::{self, Expr, ExprKind, Function, Value};
use super::{CommandSession, Error, ProjectHost};

const MAX_BYTES: usize = 1024 * 1024;
const MAX_DEPTH: usize = 16;
const MAX_DEFINITIONS: usize = 4096;

pub(super) fn preprocess(
    source: &str,
    name: &str,
    host: Option<&mut dyn ProjectHost>,
) -> Result<String, Error> {
    let mut pass = Pass::new(host, false);
    pass.file(source, name, 0)?;
    Ok(pass.output)
}

pub(super) fn preprocess_form(
    source: &str,
    host: Option<&mut dyn ProjectHost>,
) -> Result<Option<String>, Error> {
    let mut pass = Pass::new(host, true);
    pass.file(source, "", 0)?;
    Ok((!pass.needs_host).then_some(pass.output))
}

struct Pass<'a> {
    host: Option<&'a mut dyn ProjectHost>,
    definitions: HashMap<String, String>,
    output: String,
    bytes_left: usize,
    form_method: bool,
    needs_host: bool,
}

struct Condition {
    parent: bool,
    branch: bool,
    alternate: bool,
    line: usize,
}

impl<'a> Pass<'a> {
    fn new(host: Option<&'a mut dyn ProjectHost>, form_method: bool) -> Self {
        Self {
            host,
            definitions: HashMap::new(),
            output: String::new(),
            bytes_left: MAX_BYTES,
            form_method,
            needs_host: false,
        }
    }

    fn file(&mut self, source: &str, name: &str, depth: usize) -> Result<(), Error> {
        if depth == MAX_DEPTH {
            return Err(Error::new(1, "preprocessor include depth exceeded"));
        }
        self.bytes_left = self
            .bytes_left
            .checked_sub(source.len())
            .ok_or_else(|| Error::new(1, "source size limit exceeded"))?;
        let source = source.strip_prefix('\u{feff}').unwrap_or(source);
        let lines = source
            .split_terminator('\n')
            .flat_map(|line| line.strip_suffix('\r').unwrap_or(line).split('\r'));
        let mut conditions: Vec<Condition> = Vec::new();
        let mut active = true;
        let mut note_continues = false;
        let mut text_block = false;
        for (line, text) in lines.enumerate() {
            let line = line + 1;
            let error = |message| Error::new(line, message);
            if text_block {
                self.output.push_str(text);
                self.output.push('\n');
                text_block = !text[..code_end(text)]
                    .trim_ascii()
                    .eq_ignore_ascii_case("ENDTEXT");
                if self.output.len() > MAX_BYTES {
                    return Err(error("preprocessor output size limit exceeded"));
                }
                continue;
            }
            if note_continues {
                self.output.push_str(text);
                self.output.push('\n');
                note_continues = text.trim_ascii_end().ends_with(';');
                if self.output.len() > MAX_BYTES {
                    return Err(error("preprocessor output size limit exceeded"));
                }
                continue;
            }
            if let Some(rest) = text.trim_ascii_start().strip_prefix('#') {
                let (directive, args) = head(rest[..code_end(rest)].trim_ascii());
                let directive = directive.to_ascii_uppercase();
                match directive.as_str() {
                    "IF" | "IFDEF" | "IFNDEF" => {
                        if conditions.len() == MAX_DEPTH {
                            return Err(error("preprocessor conditional depth exceeded"));
                        }
                        let branch = if directive == "IF" {
                            active && self.test(args, line)?
                        } else {
                            let key = identifier(args)
                                .ok_or_else(|| error("expected a preprocessor identifier"))?;
                            self.definitions.contains_key(&key) == (directive == "IFDEF")
                        };
                        conditions.push(Condition {
                            parent: active,
                            branch,
                            alternate: false,
                            line,
                        });
                        active &= branch;
                    }
                    "ELIF" => {
                        let condition = conditions
                            .last_mut()
                            .ok_or_else(|| error("unexpected #ELIF"))?;
                        if condition.alternate {
                            return Err(error("unexpected #ELIF after #ELSE"));
                        }
                        active = condition.parent && !condition.branch && self.test(args, line)?;
                        condition.branch |= active;
                    }
                    "ELSE" => {
                        let condition = conditions
                            .last_mut()
                            .ok_or_else(|| error("unexpected #ELSE"))?;
                        if condition.alternate || !args.is_empty() {
                            return Err(error("invalid #ELSE"));
                        }
                        condition.alternate = true;
                        active = condition.parent && !condition.branch;
                    }
                    "ENDIF" => {
                        if !args.is_empty() {
                            return Err(error("invalid #ENDIF"));
                        }
                        active = conditions
                            .pop()
                            .ok_or_else(|| error("unexpected #ENDIF"))?
                            .parent;
                    }
                    _ if !active => {}
                    "DEFINE" => {
                        let (key, value) = head(args);
                        let key = identifier(key)
                            .ok_or_else(|| error("expected a preprocessor identifier"))?;
                        if self.definitions.len() == MAX_DEFINITIONS
                            && !self.definitions.contains_key(&key)
                        {
                            return Err(error("preprocessor definition limit exceeded"));
                        }
                        self.definitions.insert(key, value.to_owned());
                    }
                    "UNDEF" => {
                        let key = identifier(args)
                            .ok_or_else(|| error("expected a preprocessor identifier"))?;
                        self.definitions.remove(&key);
                    }
                    "INCLUDE" => {
                        let path = include_path(args)
                            .ok_or_else(|| error("expected an include file name"))?;
                        if self.form_method && self.host.is_none() {
                            self.needs_host = true;
                            return Ok(());
                        }
                        let include = self
                            .host
                            .as_deref_mut()
                            .ok_or_else(|| error("#INCLUDE requires a scoped project workspace"))?
                            .read_include(path, name)
                            .map_err(|message| Error::new(line, message))?;
                        let output_start = self.output.len();
                        self.file(&include.source, &include.name, depth + 1)
                            .map_err(|error| error.with_program(include.name))?;
                        if self.form_method && self.output[output_start..].trim_ascii().is_empty() {
                            self.output.truncate(output_start);
                        }
                    }
                    _ => return Err(error("unsupported preprocessor directive")),
                }
            } else if active {
                let first = text.trim_ascii_start();
                text_block = super::syntax::starts_text(first[..code_end(first)].trim_ascii_end());
                let note = head(first).0.eq_ignore_ascii_case("NOTE");
                note_continues = note && text.trim_ascii_end().ends_with(';');
                if first.starts_with('*') || note || self.definitions.is_empty() {
                    self.output.push_str(text);
                } else {
                    let remaining = MAX_BYTES.saturating_sub(self.output.len());
                    self.output
                        .push_str(&self.substitute(text, line, 0, remaining)?);
                }
            }
            self.output.push('\n');
            if self.output.len() > MAX_BYTES {
                return Err(error("preprocessor output size limit exceeded"));
            }
        }
        if let Some(condition) = conditions.last() {
            return Err(Error::new(condition.line, "missing #ENDIF"));
        }
        Ok(())
    }

    fn test(&self, source: &str, line: usize) -> Result<bool, Error> {
        let error = |message: &str| Error::new(line, message);
        let source = self.substitute(source, line, 0, 4096)?;
        let expression = syntax::parse_expression(&source, &HashSet::new())
            .map_err(|problem| error(problem.message()))?;
        if !constant_expression(&expression) {
            return Err(error("#IF requires a compile-time expression"));
        }
        let program = syntax::parse("")?;
        let value = CommandSession::default()
            .with_runtime(
                "",
                &program,
                None,
                None,
                &mut std::io::sink(),
                None,
                |runtime| runtime.eval(&expression),
            )
            .map_err(|problem| error(problem.message()))?;
        match value {
            Value::Logical(value) => Ok(value),
            Value::Number(value) => Ok(value != 0.0),
            _ => Err(error("#IF requires a numeric or logical condition")),
        }
    }

    fn substitute(
        &self,
        text: &str,
        line: usize,
        depth: usize,
        limit: usize,
    ) -> Result<String, Error> {
        if depth == MAX_DEPTH {
            return Err(Error::new(line, "preprocessor substitution depth exceeded"));
        }
        let mut out = String::new();
        let mut rest = text;
        while !rest.is_empty() {
            let byte = rest.as_bytes()[0];
            let width = if rest.starts_with("&&") {
                rest.len()
            } else if let Some(width) = quoted(rest) {
                width
            } else if byte == b'&' {
                macro_name(rest).map_or(1, |(_, width)| width)
            } else if byte.is_ascii_alphanumeric() || byte == b'_' {
                let width = word_len(rest);
                if let Some(value) = self.definitions.get(&rest[..width].to_ascii_uppercase()) {
                    out.push_str(&self.substitute(
                        value,
                        line,
                        depth + 1,
                        limit.saturating_sub(out.len()),
                    )?);
                    rest = &rest[width..];
                    continue;
                }
                width
            } else {
                rest.chars().next().expect("nonempty text").len_utf8()
            };
            if out.len() + width > limit {
                return Err(Error::new(line, "preprocessor output size limit exceeded"));
            }
            out.push_str(&rest[..width]);
            rest = &rest[width..];
        }
        Ok(out)
    }
}

fn constant_expression(expression: &Expr) -> bool {
    match &expression.kind {
        ExprKind::Literal(_) => true,
        ExprKind::Grouped(inner) | ExprKind::Unary(_, inner) => constant_expression(inner),
        ExprKind::Binary(_, left, right) => constant_expression(left) && constant_expression(right),
        ExprKind::Call(function, arguments) => {
            matches!(
                function,
                Function::Len
                    | Function::Asc
                    | Function::Chr
                    | Function::Upper
                    | Function::Lower
                    | Function::Alltrim
                    | Function::Ltrim
                    | Function::Rtrim
                    | Function::Val
                    | Function::Empty
                    | Function::Isnull
                    | Function::Nvl
                    | Function::Abs
                    | Function::Int
                    | Function::Iif
            ) && arguments.iter().all(constant_expression)
        }
        ExprKind::Builtin(name, arguments) => {
            matches!(name.as_str(), "VERSION" | "OS") && arguments.iter().all(constant_expression)
        }
        _ => false,
    }
}

fn include_path(args: &str) -> Option<&str> {
    let path = if quoted(args).is_some() {
        let first = args.chars().next()?;
        let last = if first == '[' { ']' } else { first };
        let path = args.strip_prefix(first)?.strip_suffix(last)?;
        if path.contains(last) {
            return None;
        }
        path
    } else {
        if args.contains(char::is_whitespace) {
            return None;
        }
        args
    };
    (!path.is_empty()).then_some(path)
}

fn head(text: &str) -> (&str, &str) {
    let (left, right) = text
        .split_once(|c: char| c.is_ascii_whitespace())
        .unwrap_or((text, ""));
    (left, right.trim_ascii_start())
}

fn identifier(text: &str) -> Option<String> {
    (text.len() <= 128
        && text
            .as_bytes()
            .first()
            .is_some_and(|&b| b.is_ascii_alphabetic() || b == b'_')
        && word_len(text) == text.len())
    .then(|| text.to_ascii_uppercase())
}

fn word_len(text: &str) -> usize {
    text.bytes()
        .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_')
        .count()
}

pub(super) fn quoted(text: &str) -> Option<usize> {
    let end = match *text.as_bytes().first()? {
        b'[' => b']',
        byte @ (b'"' | b'\'') => byte,
        _ => return None,
    };
    Some(
        text.as_bytes()[1..]
            .iter()
            .position(|&b| b == end)
            .map_or(text.len(), |end| end + 2),
    )
}

pub(super) fn code_end(text: &str) -> usize {
    let mut rest = text;
    while !rest.is_empty() && !rest.starts_with("&&") {
        let width =
            quoted(rest).unwrap_or_else(|| rest.chars().next().expect("nonempty text").len_utf8());
        rest = &rest[width..];
    }
    text.len() - rest.len()
}

pub(super) fn macro_name(rest: &str) -> Option<(&str, usize)> {
    let body = rest.strip_prefix('&')?;
    let width = word_len(body);
    let name = &body[..width];
    identifier(name)?;
    Some((
        name,
        1 + width + usize::from(body[width..].starts_with('.')),
    ))
}

pub(super) fn macro_position(text: &str) -> Option<usize> {
    let mut rest = text;
    while !rest.is_empty() && !rest.starts_with("&&") {
        if macro_name(rest).is_some() {
            return Some(text.len() - rest.len());
        }
        let width =
            quoted(rest).unwrap_or_else(|| rest.chars().next().expect("nonempty text").len_utf8());
        rest = &rest[width..];
    }
    None
}
