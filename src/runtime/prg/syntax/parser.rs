//! Parse a complete PRG before the interpreter executes it.

use std::rc::Rc;

use super::super::Error;
use super::lexer::{Line, Token, lex};
use super::{Command, Expr, ExprKind, Function, Located, Op, Statement, Value};

pub(in crate::runtime::prg) const MAX_NESTING: usize = 64;

pub(in crate::runtime::prg) fn parse(source: &str) -> Result<Vec<Statement>, Error> {
    let lines = lex(source)?;
    Parser {
        lines: &lines,
        next: 0,
    }
    .block(0, false)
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
                    if cursor.take_word("TOP") {
                        Command::GoTop
                    } else if cursor.take_word("BOTTOM") {
                        Command::GoBottom
                    } else {
                        return Err(cursor.error("expected GO TOP or GO BOTTOM"));
                    }
                }
                Some("SKIP") if !cursor.starts_assignment() => {
                    cursor.next += 1;
                    let offset = if cursor.peek().is_some() {
                        Some(cursor.expression(0)?)
                    } else {
                        None
                    };
                    Command::Skip(offset)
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
