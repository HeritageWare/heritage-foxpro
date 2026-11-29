//! Parse a complete PRG before the interpreter executes it.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use super::super::Error;
use super::lexer::{Line, Token, lex};
use super::{
    AreaSelector, Argument, Catch, Child, Class, Command, Expr, ExprKind, ForLoop, Function,
    Located, Op, Program, Property, Routine, Statement, Value,
};

pub(in crate::runtime::prg) const MAX_NESTING: usize = 64;
const MAX_PARAMETERS: usize = 26;
const MAX_AREA_NUMBER: u16 = 32_767;

pub(in crate::runtime::prg) fn parse(source: &str) -> Result<Program, Error> {
    parse_source(source, false)
}

pub(in crate::runtime::prg) fn parse_method(source: &str) -> Result<Program, Error> {
    parse_source(source, true)
}

fn parse_source(source: &str, form_method: bool) -> Result<Program, Error> {
    let lines = lex(source, form_method)?;
    let mut class = false;
    let mut routine_names = HashSet::new();
    for line in &lines {
        match line.as_slice() {
            [verb, kind, ..] if matches!((&verb.value, &kind.value), (Token::Word(verb), Token::Word(kind)) if verb == "DEFINE" && kind == "CLASS") => {
                class = true
            }
            [verb] if matches!(&verb.value, Token::Word(verb) if verb == "ENDDEFINE") => {
                class = false
            }
            [verb, name, ..] if !class => {
                if let (Token::Word(verb), Token::Word(name)) = (&verb.value, &name.value)
                    && matches!(verb.as_str(), "PROCEDURE" | "FUNCTION")
                {
                    routine_names.insert(name.clone());
                }
            }
            _ => {}
        }
    }
    let mut parser = Parser {
        lines: &lines,
        next: 0,
        routine_names: &routine_names,
        in_try: false,
    };
    let (parameters, parameters_local) = parser.parameter_declaration()?;
    let mut main = parser.block(0, false)?;
    let mut routines = HashMap::new();
    let mut classes = HashMap::new();
    while parser.next < lines.len() {
        if parser.at_word("DEFINE") {
            let (name, class) = parser.class()?;
            let line = class.line;
            if classes.insert(name.clone(), Arc::new(class)).is_some() {
                return Err(Error::new(line, format!("duplicate class {name}")));
            }
            main.extend(parser.block(0, false)?);
        } else {
            let (name, routine, line) = parser.routine(false)?;
            if routines.insert(name.clone(), Arc::new(routine)).is_some() {
                return Err(Error::new(line, format!("duplicate routine {name}")));
            }
        }
    }
    Ok(Program {
        main,
        parameters,
        parameters_local,
        routines,
        classes,
    })
}

pub(in crate::runtime::prg) fn parse_property(name: &str, value: &str) -> Result<Property, Error> {
    let source = format!("{name} = {value}");
    let lines = lex(&source, true)?;
    let [line] = lines.as_slice() else {
        return Err(Error::new(
            1,
            "expected one stored class property assignment",
        ));
    };
    let names = HashSet::new();
    let mut cursor = Cursor::new(line, &names);
    let property = cursor.property()?;
    cursor.finish()?;
    Ok(property)
}

pub(in crate::runtime::prg) fn parse_stored_routine(source: &str) -> Result<Routine, Error> {
    let lines = lex(source, true)?;
    if lines.is_empty() {
        return Err(Error::new(1, "expected stored method source"));
    }
    let names = HashSet::new();
    let mut parser = Parser {
        lines: &lines,
        next: 0,
        routine_names: &names,
        in_try: false,
    };
    let (_, routine, _) = parser.routine(true)?;
    if parser.next != lines.len() {
        return Err(Error::new(1, "unexpected source after stored method"));
    }
    Ok(routine)
}

struct Parser<'a> {
    lines: &'a [Line<'a>],
    next: usize,
    routine_names: &'a HashSet<String>,
    in_try: bool,
}

impl Parser<'_> {
    fn parameter_declaration(&mut self) -> Result<(Vec<String>, bool), Error> {
        let local = self.at_word("LPARAMETERS");
        if !local && !self.at_word("PARAMETERS") && !self.at_word("PARAMETER") {
            return Ok((Vec::new(), true));
        }
        let mut cursor = Cursor::new(&self.lines[self.next], self.routine_names);
        cursor.next += 1;
        let parameters = cursor.parameters()?;
        cursor.finish()?;
        self.next += 1;
        Ok((parameters, local))
    }

    fn class(&mut self) -> Result<(String, Class), Error> {
        let mut cursor = Cursor::new(&self.lines[self.next], self.routine_names);
        let line = cursor.line();
        cursor.next += 1;
        if !cursor.take_word("CLASS") {
            return Err(cursor.error("expected DEFINE CLASS"));
        }
        let name = cursor.variable(false)?;
        if !cursor.take_word("AS") {
            return Err(cursor.error("expected AS after class name"));
        }
        let parent = cursor.variable(false)?;
        let library = if cursor.take_word("OF") {
            match cursor.peek() {
                Some(Token::Path(path) | Token::Text(path)) => {
                    cursor.next += 1;
                    Some((*path).to_owned())
                }
                Some(Token::Word(_)) => Some(cursor.variable(false)?),
                _ => return Err(cursor.error("expected class library after OF")),
            }
        } else {
            None
        };
        cursor.finish()?;
        self.next += 1;

        let mut properties = Vec::new();
        let mut children = Vec::new();
        let mut methods = HashMap::new();
        while let Some(tokens) = self.lines.get(self.next) {
            let mut cursor = Cursor::new(tokens, self.routine_names);
            if cursor.word() == Some("ENDDEFINE") && !cursor.starts_assignment() {
                break;
            }
            if matches!(cursor.word(), Some("PROCEDURE" | "FUNCTION"))
                && !cursor.starts_assignment()
            {
                let (name, routine, line) = self.routine(true)?;
                if methods
                    .insert(name.clone(), Ok(Arc::new(routine)))
                    .is_some()
                {
                    return Err(Error::new(line, format!("duplicate class method {name}")));
                }
                continue;
            }
            if cursor.take_word("ADD") && !matches!(cursor.peek(), Some(Token::Symbol(Op::Equal))) {
                if !cursor.take_word("OBJECT") {
                    return Err(cursor.error("expected ADD OBJECT"));
                }
                let name = cursor.variable(false)?;
                if !cursor.take_word("AS") {
                    return Err(cursor.error("expected AS after child object name"));
                }
                let class = cursor.variable(false)?;
                let initialize = !cursor.take_word("NOINIT");
                let mut properties = Vec::new();
                if cursor.take_word("WITH") {
                    properties.push(cursor.property()?);
                    while cursor.comma() {
                        properties.push(cursor.property()?);
                    }
                }
                children.push(Child {
                    name,
                    class,
                    initialize,
                    properties,
                    definition: None,
                });
            } else {
                cursor.next = 0;
                properties.push(cursor.property()?);
            }
            cursor.finish()?;
            self.next += 1;
        }
        self.end_block("ENDDEFINE", line)?;
        Ok((
            name,
            Class {
                line,
                parent,
                library,
                properties,
                children,
                methods,
            },
        ))
    }

    fn routine(&mut self, class_method: bool) -> Result<(String, Routine, usize), Error> {
        let mut cursor = Cursor::new(&self.lines[self.next], self.routine_names);
        let line = cursor.line();
        let terminator = if cursor.take_word("PROCEDURE") {
            "ENDPROC"
        } else if cursor.take_word("FUNCTION") {
            "ENDFUNC"
        } else {
            return Err(cursor.error("expected PROCEDURE or FUNCTION after routine body"));
        };
        let name = cursor.variable(false)?;
        let signature = matches!(cursor.peek(), Some(Token::LeftParen));
        let mut parameters = Vec::new();
        if signature {
            cursor.next += 1;
            if !matches!(cursor.peek(), Some(Token::RightParen)) {
                parameters = cursor.parameters()?;
            }
            cursor.close_paren()?;
        }
        cursor.finish()?;
        self.next += 1;
        if self.at_word("LPARAMETERS")
            || class_method && (self.at_word("PARAMETERS") || self.at_word("PARAMETER"))
        {
            if signature {
                return Err(Error::new(
                    line,
                    "LPARAMETERS duplicates the routine signature",
                ));
            }
            parameters = self.parameter_declaration()?.0;
        }
        let body = self.block(0, false)?;
        if class_method || self.at_word("ENDPROC") || self.at_word("ENDFUNC") {
            self.end_block(terminator, line)?;
        }
        Ok((
            name,
            Routine {
                line,
                parameters,
                body,
            },
            line,
        ))
    }

    fn block(&mut self, depth: usize, in_loop: bool) -> Result<Vec<Statement>, Error> {
        let mut block = Vec::new();
        while let Some(tokens) = self.lines.get(self.next) {
            let mut cursor = Cursor::new(tokens, self.routine_names);
            let keyword = cursor.word();
            let defines_class = keyword == Some("DEFINE")
                && matches!(tokens.get(1).map(|token| &token.value), Some(Token::Word(word)) if word == "CLASS");
            if defines_class || keyword == Some("ENDDEFINE") && !cursor.starts_assignment() {
                if depth != 0 {
                    return Err(cursor.error("class declarations must be outside control blocks"));
                }
                break;
            }
            if matches!(
                keyword,
                Some("PROCEDURE" | "FUNCTION" | "ENDPROC" | "ENDFUNC")
            ) && !cursor.starts_assignment()
            {
                if depth != 0 {
                    return Err(cursor.error("routine declarations must be outside control blocks"));
                }
                break;
            }
            if matches!(
                keyword,
                Some(
                    "ELSE"
                        | "ENDIF"
                        | "ENDDO"
                        | "ENDFOR"
                        | "NEXT"
                        | "CASE"
                        | "OTHERWISE"
                        | "ENDCASE"
                        | "CATCH"
                        | "FINALLY"
                        | "ENDTRY"
                )
            ) && !cursor.starts_assignment()
            {
                if depth == 0 {
                    return Err(cursor.error("unexpected block terminator"));
                }
                break;
            }
            let line = cursor.line();
            self.next += 1;
            let do_kind = match tokens.get(1).map(|token| &token.value) {
                Some(Token::Word(word)) if keyword == Some("DO") => Some(word.as_str()),
                _ => None,
            };
            let command = match keyword {
                Some("DO") if do_kind == Some("CASE") => {
                    self.case_block(&mut cursor, depth, in_loop)?
                }
                Some("DO") if do_kind != Some("WHILE") => cursor.do_command()?,
                Some("FOR") if !cursor.starts_assignment() => self.for_loop(&mut cursor, depth)?,
                Some("READ") if !cursor.starts_assignment() => {
                    cursor.next += 1;
                    if !cursor.take_word("EVENTS") {
                        return Err(cursor.error("expected READ EVENTS"));
                    }
                    Command::ReadEvents
                }
                Some("CLEAR") if !cursor.starts_assignment() => {
                    cursor.next += 1;
                    if !cursor.take_word("EVENTS") {
                        return Err(cursor.error("expected CLEAR EVENTS"));
                    }
                    Command::ClearEvents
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
                Some("TRY") if !cursor.starts_assignment() => self.try_block(&mut cursor, depth)?,
                Some("LOOP" | "EXIT") => {
                    if !(in_loop || self.in_try && keyword == Some("EXIT")) {
                        return Err(
                            cursor.error("LOOP and EXIT require an enclosing DO WHILE or FOR")
                        );
                    }
                    cursor.next += 1;
                    if keyword == Some("LOOP") {
                        Command::Loop
                    } else {
                        Command::Exit
                    }
                }
                Some("ERROR") if !cursor.starts_assignment() => {
                    cursor.next += 1;
                    let value = cursor.expression(0)?;
                    let detail = if cursor.comma() {
                        Some(cursor.expression(0)?)
                    } else {
                        None
                    };
                    Command::Raise(value, detail)
                }
                Some("ON") if !cursor.starts_assignment() => cursor.on_error()?,
                Some("RETRY") if !cursor.starts_assignment() => {
                    cursor.next += 1;
                    if self.in_try {
                        return Err(cursor
                            .error("RETRY is unsupported directly inside TRY, CATCH or FINALLY"));
                    }
                    Command::Retry
                }
                Some("THROW") if !cursor.starts_assignment() => {
                    cursor.next += 1;
                    let value = if cursor.peek().is_some() {
                        Some(cursor.expression(0)?)
                    } else {
                        None
                    };
                    Command::Throw(value)
                }
                Some("RETURN") => {
                    cursor.next += 1;
                    if self.in_try {
                        return Err(cursor
                            .error("RETURN is unsupported directly inside TRY, CATCH or FINALLY"));
                    }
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
                        Command::GoRecord(cursor.expression(0)?)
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
                Some("USE") if !cursor.starts_assignment() => cursor.use_command()?,
                Some("SELECT") if !cursor.starts_assignment() => {
                    cursor.next += 1;
                    if matches!(cursor.peek(), Some(Token::LeftParen)) {
                        Command::SelectAlias(cursor.expression(0)?)
                    } else {
                        Command::SelectArea(cursor.area()?)
                    }
                }
                Some("DODEFAULT")
                    if matches!(
                        cursor.tokens.get(1).map(|token| &token.value),
                        Some(Token::LeftParen)
                    ) =>
                {
                    Command::Evaluate(cursor.expression(0)?)
                }
                _ if cursor.starts_member() => cursor.member_statement()?,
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

    fn for_loop(&mut self, cursor: &mut Cursor<'_>, depth: usize) -> Result<Command, Error> {
        let line = cursor.line();
        if depth == MAX_NESTING {
            return Err(cursor.error("block nesting limit exceeded"));
        }
        cursor.next += 1;
        let counter = cursor.variable(true)?;
        if !cursor.take_symbol(Op::Equal) {
            return Err(cursor.error("expected = after FOR counter"));
        }
        let initial = cursor.expression(0)?;
        if !cursor.take_word("TO") {
            return Err(cursor.error("expected TO after FOR initial value"));
        }
        let limit = cursor.expression(0)?;
        let step = cursor
            .take_word("STEP")
            .then(|| cursor.expression(0))
            .transpose()?;
        cursor.finish()?;
        let body = self.block(depth + 1, true)?;
        self.end_block(
            if self.at_word("NEXT") {
                "NEXT"
            } else {
                "ENDFOR"
            },
            line,
        )?;
        Ok(Command::For(ForLoop {
            counter,
            initial,
            limit,
            step,
            body,
        }))
    }

    fn case_block(
        &mut self,
        cursor: &mut Cursor<'_>,
        depth: usize,
        in_loop: bool,
    ) -> Result<Command, Error> {
        let line = cursor.line();
        if depth == MAX_NESTING {
            return Err(cursor.error("block nesting limit exceeded"));
        }
        cursor.next += 2;
        cursor.finish()?;
        let mut cases = Vec::new();
        while self.at_word("CASE") {
            let mut branch = Cursor::new(&self.lines[self.next], self.routine_names);
            branch.next += 1;
            let condition = branch.expression(0)?;
            branch.finish()?;
            self.next += 1;
            let body = self.block(depth + 1, in_loop)?;
            cases.push((condition, body));
        }
        if cases.is_empty() {
            let next_line = self
                .lines
                .get(self.next)
                .map_or(line, |tokens| tokens[0].line);
            return Err(Error::new(next_line, "expected CASE after DO CASE"));
        }
        let otherwise = if self.at_word("OTHERWISE") {
            self.end_block("OTHERWISE", line)?;
            self.block(depth + 1, in_loop)?
        } else {
            Vec::new()
        };
        self.end_block("ENDCASE", line)?;
        Ok(Command::Case(cases, otherwise))
    }

    fn try_block(&mut self, cursor: &mut Cursor<'_>, depth: usize) -> Result<Command, Error> {
        let line = cursor.line();
        if depth == MAX_NESTING {
            return Err(cursor.error("block nesting limit exceeded"));
        }
        cursor.next += 1;
        cursor.finish()?;
        let inherited = std::mem::replace(&mut self.in_try, true);
        let body = self.block(depth + 1, false)?;
        let mut catches = Vec::new();
        while self.at_word("CATCH") {
            let mut branch = Cursor::new(&self.lines[self.next], self.routine_names);
            branch.next += 1;
            let binding = if branch.take_word("TO") {
                Some(branch.variable(false)?)
            } else {
                None
            };
            let condition = if branch.take_word("WHEN") {
                Some(branch.expression(0)?)
            } else {
                None
            };
            branch.finish()?;
            self.next += 1;
            catches.push(Catch {
                binding,
                condition,
                body: self.block(depth + 1, false)?,
            });
        }
        let finally = if self.at_word("FINALLY") {
            self.end_block("FINALLY", line)?;
            self.block(depth + 1, false)?
        } else {
            Vec::new()
        };
        self.end_block("ENDTRY", line)?;
        self.in_try = inherited;
        Ok(Command::Try {
            body,
            catches,
            finally,
        })
    }

    fn at_word(&self, word: &str) -> bool {
        self.lines.get(self.next).is_some_and(|line| {
            let cursor = Cursor::new(line, self.routine_names);
            cursor.word() == Some(word) && !cursor.starts_assignment()
        })
    }

    fn end_block(&mut self, word: &str, opening_line: usize) -> Result<(), Error> {
        let mut cursor = Cursor::new(
            self.lines.get(self.next).ok_or_else(|| {
                Error::new(opening_line, format!("missing {word} for this block"))
            })?,
            self.routine_names,
        );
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
    routines: &'a HashSet<String>,
    next: usize,
}

impl<'a> Cursor<'a> {
    fn new(tokens: &'a Line<'a>, routines: &'a HashSet<String>) -> Self {
        Self {
            tokens,
            routines,
            next: 0,
        }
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

    fn parameters(&mut self) -> Result<Vec<String>, Error> {
        let names = self.names(false)?;
        if names.len() > MAX_PARAMETERS {
            return Err(self.error("routine parameter limit exceeded"));
        }
        let unique: HashSet<_> = names.iter().collect();
        if unique.len() != names.len() {
            return Err(self.error("duplicate routine parameter"));
        }
        Ok(names)
    }

    fn routine_arguments(&mut self) -> Result<Vec<Argument>, Error> {
        let mut arguments = Vec::new();
        loop {
            let parenthesized = matches!(self.peek(), Some(Token::LeftParen));
            let expression = self.expression(0)?;
            arguments.push(match expression.kind {
                ExprKind::Variable(name) | ExprKind::MemoryVariable(name) if !parenthesized => {
                    Argument::Reference(name, expression.line)
                }
                _ => Argument::Value(expression),
            });
            if !self.comma() {
                break;
            }
        }
        if arguments.len() > MAX_PARAMETERS {
            return Err(self.error("routine argument limit exceeded"));
        }
        Ok(arguments)
    }

    fn on_error(&mut self) -> Result<Command, Error> {
        self.next += 1;
        if !self.take_word("ERROR") {
            return Err(self.error("expected ON ERROR"));
        }
        let line = self.line();
        let action = match self.peek() {
            None => return Ok(Command::OnError(None)),
            Some(Token::Print(newline)) => {
                let newline = *newline;
                self.next += 1;
                Command::Print(newline, self.expressions()?)
            }
            _ if self.word() == Some("DO") => self.do_command()?,
            _ if self.take_word("RETRY") => Command::Retry,
            _ if self.starts_member() => self.member_statement()?,
            _ if self.starts_assignment() => {
                let name = self.variable(true)?;
                self.take_symbol(Op::Equal);
                Command::Store(vec![name], self.expression(0)?)
            }
            _ => return Err(self.error("ON ERROR supports DO, output, assignment or RETRY")),
        };
        Ok(Command::OnError(Some(Arc::new(Located {
            line,
            value: action,
        }))))
    }

    fn do_command(&mut self) -> Result<Command, Error> {
        let line = self.line();
        self.next += 1;
        let form = self.take_word("FORM");
        if !form && let Some(Token::Path(path)) = self.peek() {
            let name = path.to_ascii_uppercase();
            if self.routines.contains(&name) {
                self.next += 1;
                let arguments = if self.take_word("WITH") {
                    self.routine_arguments()?
                } else {
                    Vec::new()
                };
                return Ok(Command::CallRoutine(name, arguments));
            }
        }
        let path = match self.peek() {
            Some(Token::Path(path) | Token::Text(path)) => {
                let value = Value::Character(Arc::from(*path));
                self.next += 1;
                Expr {
                    line,
                    kind: ExprKind::Literal(value),
                }
            }
            Some(Token::LeftParen) => self.expression(0)?,
            _ => {
                return Err(self.error(
                    "expected a project file name or a parenthesized character expression",
                ));
            }
        };
        let arguments = if !form && self.take_word("WITH") {
            self.routine_arguments()?
        } else {
            Vec::new()
        };
        Ok(Command::Launch {
            form,
            path,
            arguments,
        })
    }

    fn area(&mut self) -> Result<AreaSelector, Error> {
        if let Some(Token::Value(Value::Number(number))) = self.peek() {
            if number.fract() != 0.0 || !(0.0..=f64::from(MAX_AREA_NUMBER)).contains(number) {
                return Err(self.error("work area number must be an integer from 0 to 32767"));
            }
            self.next += 1;
            Ok(AreaSelector::Number(*number as u16))
        } else {
            Ok(AreaSelector::Alias(self.variable(false)?))
        }
    }

    fn use_command(&mut self) -> Result<Command, Error> {
        let line = self.line();
        self.next += 1;
        let path = match self.peek() {
            Some(Token::Path(path) | Token::Text(path)) => {
                self.next += 1;
                Some(Expr {
                    line,
                    kind: ExprKind::Literal(Value::Character(Arc::from(*path))),
                })
            }
            Some(Token::LeftParen) => Some(self.expression(0)?),
            _ => None,
        };
        let mut area = None;
        let mut alias = None;
        let mut noupdate = false;
        while self.peek().is_some() {
            match self.word() {
                Some("IN") if area.is_none() => {
                    self.next += 1;
                    area = Some(self.area()?);
                }
                Some("ALIAS") if path.is_some() && alias.is_none() => {
                    self.next += 1;
                    alias = Some(self.variable(false)?);
                }
                Some("NOUPDATE") if path.is_some() && !noupdate => {
                    self.next += 1;
                    noupdate = true;
                }
                _ => return Err(self.error("expected a supported IN, ALIAS or NOUPDATE clause")),
            }
        }
        Ok(Command::Use { path, area, alias })
    }

    fn property(&mut self) -> Result<Property, Error> {
        let mut path = vec![self.variable(false)?];
        while matches!(self.peek(), Some(Token::Dot)) {
            self.next += 1;
            path.push(self.variable(false)?);
        }
        if !self.take_symbol(Op::Equal) {
            return Err(self.error("expected a class property assignment"));
        }
        Ok(Property {
            path,
            value: self.expression(0)?,
        })
    }

    fn starts_member(&self) -> bool {
        let position = self.next + usize::from(matches!(self.peek(), Some(Token::MemoryPrefix)));
        matches!(
            self.tokens.get(position).map(|token| &token.value),
            Some(Token::Word(_))
        ) && matches!(
            self.tokens.get(position + 1).map(|token| &token.value),
            Some(Token::Dot)
        )
    }

    fn member_statement(&mut self) -> Result<Command, Error> {
        let line = self.line();
        let qualified = matches!(self.peek(), Some(Token::MemoryPrefix));
        let root = self.variable(true)?;
        let kind = if qualified {
            ExprKind::MemoryVariable(root)
        } else {
            ExprKind::Variable(root)
        };
        let target = self.members(Expr { line, kind })?;
        match target.kind {
            ExprKind::Property(object, name) if self.take_symbol(Op::Equal) => {
                Ok(Command::SetProperty(*object, name, self.expression(0)?))
            }
            ExprKind::Property(object, name) => Ok(Command::CallMember(*object, name, Vec::new())),
            ExprKind::MemberCall(object, name, args) => {
                Ok(Command::CallMember(*object, name, args))
            }
            _ => Err(self.error("expected an object property or method")),
        }
    }

    fn members(&mut self, mut left: Expr) -> Result<Expr, Error> {
        while matches!(self.peek(), Some(Token::Dot)) {
            self.next += 1;
            let name = self.variable(false)?;
            let line = left.line;
            let kind = if matches!(self.peek(), Some(Token::LeftParen)) {
                self.next += 1;
                let args = if matches!(self.peek(), Some(Token::RightParen)) {
                    Vec::new()
                } else {
                    self.expressions()?
                };
                self.close_paren()?;
                ExprKind::MemberCall(Box::new(left), name, args)
            } else {
                ExprKind::Property(Box::new(left), name)
            };
            left = Expr { line, kind };
        }
        Ok(left)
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
                ExprKind::Literal(Value::Character(Arc::from(*text)))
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
                    let args = if matches!(self.peek(), Some(Token::RightParen)) {
                        Vec::new()
                    } else {
                        self.expressions()?
                    };
                    self.close_paren()?;
                    if let Some((function, arity)) = Function::named(&name) {
                        if !arity.contains(&args.len()) {
                            let expected = if arity.start() == arity.end() {
                                arity.start().to_string()
                            } else if arity.start() + 1 == *arity.end() {
                                format!("{} or {}", arity.start(), arity.end())
                            } else {
                                format!("{} to {}", arity.start(), arity.end())
                            };
                            return Err(Error::new(
                                line,
                                format!("{name} requires {expected} argument(s)"),
                            ));
                        }
                        ExprKind::Call(function, args)
                    } else if self.routines.contains(&name) {
                        if args.len() > MAX_PARAMETERS {
                            return Err(Error::new(line, "routine argument limit exceeded"));
                        }
                        ExprKind::RoutineCall(name, args)
                    } else {
                        return Err(Error::new(line, format!("unsupported function {name}")));
                    }
                } else if qualified {
                    ExprKind::MemoryVariable(name)
                } else {
                    ExprKind::Variable(name)
                }
            }
            _ => return Err(self.error("expected expression")),
        };
        let mut left = self.members(Expr { line, kind })?;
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
