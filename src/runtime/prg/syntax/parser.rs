//! Parse a complete PRG before the interpreter executes it.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use super::super::{
    Error, standard_functions,
    stdlib::{commands, filesys::CastType},
};
use super::lexer::{Line, Token, lex};
use super::{
    AreaSelector, Argument, ArrayScope, Catch, Child, Class, Command, DirectoryAction, Expr,
    ExprKind, FieldDefinition, ForLoop, Function, IndexTarget, Located, MEMBER_INDEX_PREFIX,
    Mutation, NameSelection, Op, Program, Property, Routine, SessionCommand, StandardCommand,
    StandardStatement, Statement, Target, Transaction, UiAction, UseArea, UseOptions, UseOrder,
    Value,
};

pub(in crate::runtime::prg) const MAX_NESTING: usize = 64;
const MAX_PARAMETERS: usize = 26;
// Form expressions can resolve DLL declarations made by earlier events.
const FORM_EXPRESSION_ROUTINES: &str = "<form expression routines>";
pub(in crate::runtime::prg) const MAX_AREA_NUMBER: u16 = 32_767;

pub(in crate::runtime::prg) fn parse(source: &str) -> Result<Program, Error> {
    parse_source(source, false, false)
}

pub(in crate::runtime::prg) fn parse_for_session(
    source: &str,
    database: bool,
) -> Result<Program, Error> {
    parse_source(source, false, database)
}

pub(in crate::runtime::prg) fn parse_method(source: &str) -> Result<Program, Error> {
    parse_source(source, true, false)
}

pub(in crate::runtime::prg) fn parse_expression(
    source: &str,
    routines: &HashSet<String>,
) -> Result<Expr, Error> {
    let lines = super::lexer::lex_expression(source)?;
    let [line] = lines.as_slice() else {
        return Err(Error::new(1, "expected a single expression"));
    };
    let mut cursor = Cursor::new(line, routines);
    let expr = cursor.expression(0)?;
    cursor.finish()?;
    Ok(expr)
}

pub(in crate::runtime::prg) fn parse_target(
    source: &str,
    routines: &HashSet<String>,
) -> Result<Target, Error> {
    let lines = super::lexer::lex_expression(source)?;
    let [line] = lines.as_slice() else {
        return Err(Error::new(1, "expected one assignment target"));
    };
    let mut cursor = Cursor::new(line, routines);
    let target = cursor.target()?;
    cursor.finish()?;
    Ok(target)
}

pub(in crate::runtime::prg) fn parse_dynamic_command(
    source: &str,
    routines: &HashSet<String>,
    line: usize,
) -> Result<Statement, Error> {
    let parse = || {
        let mut lines = lex(source, true)?;
        for token in lines.iter_mut().flatten() {
            token.line = line;
        }
        let mut parser = Parser {
            lines: &lines,
            next: 0,
            routine_names: routines,
            in_try: false,
        };
        let mut body = parser.block(0, false)?;
        if body.len() != 1 || parser.next != lines.len() {
            return Err(Error::new(line, "macro must expand to one command"));
        }
        let mut statement = body.remove(0);
        if let Command::OnError(Some(action)) = &mut statement.value {
            let action_source = command_head(command_head(source).1).1;
            *action = Arc::new(Located {
                line,
                value: Command::Dynamic(action_source.to_owned()),
            });
        }
        Ok(statement)
    };
    parse().map_err(|error| Error::new(line, error.message()))
}

fn command_head(source: &str) -> (&str, &str) {
    source
        .trim()
        .split_once(char::is_whitespace)
        .map_or((source.trim(), ""), |(head, tail)| {
            (head, tail.trim_start())
        })
}

pub(super) fn ui_command(verb: &str, target: &str) -> Option<(UiAction, &'static str)> {
    let target = match target {
        "WINDOW" | "WIND" => "WINDOW",
        "WINDOWS" => "WINDOWS",
        "SCREEN" | "SCRE" => "SCREEN",
        "MENU" => "MENU",
        "MENUS" => "MENUS",
        "POPUP" | "POPU" => "POPUP",
        "POPUPS" => "POPUPS",
        "PAD" => "PAD",
        "BAR" => "BAR",
        "SELECTION" | "SELE" => "SELECTION",
        _ => return None,
    };
    let action = match (verb, target) {
        ("ACTIVATE" | "ACTI", "WINDOW" | "SCREEN" | "MENU" | "POPUP")
        | ("SHOW", "WINDOW" | "MENU" | "POPUP") => UiAction::Show,
        ("DEACTIVATE" | "DEAC" | "HIDE", "WINDOW" | "MENU" | "POPUP") => UiAction::Hide,
        ("DEFINE" | "DEFI", "WINDOW" | "MENU" | "POPUP" | "PAD" | "BAR") => UiAction::Define,
        ("MODIFY" | "MODI" | "MOVE" | "ZOOM", "WINDOW") => UiAction::Manage,
        ("ON", "SELECTION" | "PAD") => UiAction::Bind,
        ("CLEA", "WINDOWS" | "MENUS" | "POPUPS") => return Some((UiAction::Manage, target)),
        _ => return None,
    };
    Some((action, target))
}

pub(super) fn order_direction(tail: &str) -> Option<(&str, bool)> {
    let (head, direction) = tail.trim_end().rsplit_once(char::is_whitespace)?;
    let descending = match direction.to_ascii_uppercase().as_str() {
        "ASCENDING" | "ASCE" | "ASCEND" => false,
        "DESCENDING" | "DESC" | "DESCEND" => true,
        _ => return None,
    };
    Some((head.trim_end(), descending))
}

pub(super) fn dll_declaration(tail: &str) -> bool {
    dll_function(tail).is_some()
}

fn dll_function(tail: &str) -> Option<(&str, &str)> {
    let (first, rest) = command_head(tail);
    let (second, rest) = command_head(rest);
    if second.eq_ignore_ascii_case("IN") && identifier(first) {
        return Some((first, rest));
    }
    let (third, rest) = command_head(rest);
    (third.eq_ignore_ascii_case("IN") && identifier(first) && identifier(second))
        .then_some((second, rest))
}

fn identifier(value: &str) -> bool {
    let mut bytes = value.bytes();
    value.len() <= 128
        && bytes
            .next()
            .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

pub(in crate::runtime::prg) fn parse_sql_command(
    source: &str,
) -> Result<(crate::sql::Select, Option<Expr>), String> {
    use crate::sql::{Destination, Select};

    match Select::parse(source) {
        Ok(query) => {
            let target = match &query.options().destination {
                Some(Destination::Array(name)) if name.contains('.') => {
                    Some(parse_expression(name, &HashSet::new()).map_err(|err| err.to_string())?)
                }
                _ => None,
            };
            Ok((query, target))
        }
        Err(original) => {
            let operand = sql_array_operand(source).ok_or_else(|| original.to_string())?;
            let mut end = sql_word_len(operand);
            while let Some(tail) = operand[end..].trim_ascii_start().strip_prefix('.') {
                let tail = tail.trim_ascii_start();
                let width = sql_word_len(tail);
                if width == 0 {
                    return Err(original.to_string());
                }
                end = operand.len() - tail.len() + width;
            }
            let target = parse_expression(&operand[..end], &HashSet::new())
                .ok()
                .filter(|expr| matches!(expr.kind, ExprKind::Property(..)))
                .ok_or_else(|| original.to_string())?;
            // The SQL engine sees an ordinary destination. PRG resolves the live receiver.
            let prefix = &source[..source.len() - operand.len()];
            let rewritten = format!("{prefix}__prg_array{}", &operand[end..]);
            let query = Select::parse(&rewritten).map_err(|err| err.to_string())?;
            Ok((query, Some(target)))
        }
    }
}

fn sql_array_operand(mut rest: &str) -> Option<&str> {
    let mut depth = 0usize;
    while let Some(first) = rest.chars().next() {
        if let Some(width) = super::super::preprocessor::quoted(rest) {
            rest = &rest[width..];
            continue;
        }
        let width = sql_word_len(rest);
        if width > 0 {
            let (word, tail) = rest.split_at(width);
            if depth == 0 && word.eq_ignore_ascii_case("INTO") {
                let (kind, operand) = command_head(tail);
                if kind.eq_ignore_ascii_case("ARRAY") {
                    return Some(operand.trim_ascii_end());
                }
            }
            rest = tail;
            continue;
        }
        match first {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            _ => {}
        }
        rest = &rest[first.len_utf8()..];
    }
    None
}

fn sql_word_len(source: &str) -> usize {
    source
        .bytes()
        .take_while(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
        .count()
}

fn declared_name(tail: &str) -> Result<String, String> {
    let (name, rest) = dll_function(tail).ok_or("expected DECLARE [type] function IN library")?;
    let (library, rest) = super::super::preprocessor::quoted(rest).map_or_else(
        || command_head(rest),
        |width| (&rest[..width], rest[width..].trim_start()),
    );
    if library.trim_matches(['"', '\'', '[', ']']).is_empty() {
        return Err("expected a library name after DECLARE ... IN".into());
    }
    let (clause, rest) = command_head(rest);
    let name = if clause.eq_ignore_ascii_case("AS") {
        let name = command_head(rest).0;
        if !identifier(name) {
            return Err("expected a function alias after AS".into());
        }
        name
    } else {
        name
    };
    Ok(name.to_ascii_uppercase())
}

fn set_toggle(key: &str, value: &str) -> Result<StandardCommand, String> {
    let value = value.to_ascii_uppercase();
    if !matches!(value.as_str(), "ON" | "OFF") {
        return Err(format!("expected ON or OFF after SET {key}"));
    }
    Ok(StandardCommand::SetText(key.to_owned(), value))
}

pub(in crate::runtime::prg) fn parse_standard_command(
    source: &str,
) -> Result<StandardCommand, String> {
    let (verb, tail) = command_head(source);
    let keyword = verb.to_ascii_uppercase();
    let (target, operands) = command_head(tail);
    if let Some((action, target)) = ui_command(&keyword, &target.to_ascii_uppercase()) {
        if keyword == "CLEA" {
            return Ok(StandardCommand::Session(SessionCommand::Clear(
                target.into(),
            )));
        }
        let name_limit = if matches!(action, UiAction::Show | UiAction::Hide) {
            usize::MAX
        } else {
            1
        };
        let names = operands
            .split(',')
            .take(name_limit)
            .map(|part| command_head(part).0.trim_matches(['"', '\'', '[', ']']))
            .filter(|name| !name.is_empty())
            .map(str::to_ascii_uppercase)
            .collect();
        return Ok(StandardCommand::Session(SessionCommand::Ui {
            action,
            target: target.into(),
            names,
        }));
    }
    Ok(match keyword.as_str() {
        "CD" | "CHDIR" | "MD" | "MKDIR" | "RD" | "RMDIR" => {
            if tail.is_empty() {
                return Err("expected a directory".into());
            }
            let expression = if tail.starts_with(['(', '"', '\'', '[']) {
                parse_expression(tail, &HashSet::from([String::new()]))
                    .map_err(|error| error.message().to_owned())?
            } else {
                Expr {
                    line: 1,
                    kind: ExprKind::Literal(Value::Character(tail.into())),
                }
            };
            let action = match keyword.as_str() {
                "CD" | "CHDIR" => DirectoryAction::Change,
                "MD" | "MKDIR" => DirectoryAction::Create,
                _ => DirectoryAction::Remove,
            };
            StandardCommand::Directory(action, expression)
        }
        "DECLARE" => StandardCommand::DeclareDll(declared_name(tail)?),
        "SET" => {
            let (setting, operand) = command_head(tail);
            let setting = setting.to_ascii_uppercase();
            if matches!(setting.as_str(), "PROCEDURE" | "CLASSLIB") {
                let (verb, operand) = command_head(operand);
                if !verb.eq_ignore_ascii_case("TO") {
                    return Err("expected SET PROCEDURE or CLASSLIB TO".into());
                }
                let additive = operand
                    .rsplit_once(char::is_whitespace)
                    .filter(|(_, flag)| flag.eq_ignore_ascii_case("ADDITIVE"));
                let path = additive.map_or(operand, |(path, _)| path.trim_end());
                let path = if path.starts_with('(') {
                    parse_expression(path, &HashSet::from([String::new()]))
                        .map_err(|error| error.message().to_owned())?
                } else {
                    Expr {
                        line: 1,
                        kind: ExprKind::Literal(super::Value::Character(
                            path.trim_matches(['"', '\'', '[', ']']).into(),
                        )),
                    }
                };
                StandardCommand::SetLibrary {
                    class: setting == "CLASSLIB",
                    path,
                    additive: additive.is_some(),
                }
            } else if setting == "POINT" {
                let (to, value) = command_head(operand);
                if !to.eq_ignore_ascii_case("TO") {
                    return Err("expected SET POINT TO".into());
                }
                let expression = if value.is_empty() {
                    None
                } else {
                    Some(
                        parse_expression(value, &HashSet::from([String::new()]))
                            .map_err(|error| error.message().to_owned())?,
                    )
                };
                StandardCommand::SetPoint(expression)
            } else if matches!(setting.as_str(), "MESSAGE" | "LIBRARY" | "FILTER") {
                let (to, value) = command_head(operand);
                if !to.eq_ignore_ascii_case("TO") {
                    return Err(format!("expected SET {setting} TO"));
                }
                match setting.as_str() {
                    "FILTER" => {
                        if !value.is_empty() {
                            parse_expression(value, &HashSet::from([String::new()]))
                                .map_err(|error| error.message().to_owned())?;
                        }
                        StandardCommand::SetFilter((!value.is_empty()).then(|| value.to_owned()))
                    }
                    "LIBRARY" => {
                        let (path, additive) = value
                            .rsplit_once(char::is_whitespace)
                            .filter(|(_, flag)| flag.eq_ignore_ascii_case("ADDITIVE"))
                            .map_or((value, false), |(path, _)| (path.trim_end(), true));
                        StandardCommand::SetExternalLibrary(
                            path.trim_matches(['"', '\'', '[', ']']).to_owned(),
                            additive,
                        )
                    }
                    _ => StandardCommand::SetText(setting, value.to_owned()),
                }
            } else if setting == "ORDER" {
                let (command, descending) = order_direction(source).unwrap_or((source, false));
                let lines = super::lexer::lex_command_operands(command)
                    .map_err(|error| error.message().to_owned())?;
                let [tokens] = lines.as_slice() else {
                    return Err("expected one SET ORDER command".into());
                };
                let routines = HashSet::new();
                let mut cursor = Cursor::new(tokens, &routines);
                let Command::SetOrder(name) = cursor
                    .setting()
                    .map_err(|error| error.message().to_owned())?
                else {
                    return Err("expected SET ORDER TO".into());
                };
                cursor
                    .finish()
                    .map_err(|error| error.message().to_owned())?;
                StandardCommand::SetOrder(name, descending)
            } else if matches!(
                setting.as_str(),
                "SYSMENU" | "STATUS" | "RESOURCE" | "NOTIFY" | "HEADINGS" | "CURSOR"
            ) {
                let key = if setting == "STATUS" {
                    let (bar, value) = command_head(operand);
                    if !bar.eq_ignore_ascii_case("BAR") {
                        return Err("expected SET STATUS BAR".into());
                    }
                    return set_toggle("STATUS BAR", value);
                } else {
                    setting
                };
                if key != "SYSMENU" {
                    return set_toggle(&key, operand);
                }
                let value = operand
                    .split_ascii_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .to_ascii_uppercase();
                if value.is_empty() {
                    return Err("expected SET SYSMENU option".into());
                }
                StandardCommand::SetText(key, value)
            } else if matches!(setting.as_str(), "PATH" | "DEFAULT")
                && let (to, expression) = command_head(operand)
                && to.eq_ignore_ascii_case("TO")
                && !expression.is_empty()
            {
                let path = setting == "PATH";
                let (expression, additive) = expression
                    .rsplit_once(char::is_whitespace)
                    .filter(|(_, flag)| path && flag.eq_ignore_ascii_case("ADDITIVE"))
                    .map_or((expression, false), |(value, _)| (value.trim_end(), true));
                match parse_expression(expression, &HashSet::new()) {
                    Ok(expression) if !matches!(expression.kind, ExprKind::Variable(_)) => {
                        StandardCommand::SetDirectory {
                            path,
                            expression,
                            additive,
                        }
                    }
                    _ => StandardCommand::Set(commands::parse_set_command(source)?),
                }
            } else {
                StandardCommand::Set(commands::parse_set_command(source)?)
            }
        }
        "USE" | "MODIFY" | "APPEND"
            if keyword != "APPEND" || target.eq_ignore_ascii_case("GENERAL") =>
        {
            let lines = super::lexer::lex_command_operands(source)
                .map_err(|error| error.message().to_owned())?;
            let [tokens] = lines.as_slice() else {
                return Err("expected one data command".into());
            };
            let routines = HashSet::from([String::new()]);
            let mut cursor = Cursor::new(tokens, &routines);
            let command = match keyword.as_str() {
                "USE" => cursor.use_command(),
                "MODIFY" => cursor.modify_database(),
                _ => cursor.append_general(),
            }
            .map_err(|error| error.message().to_owned())?;
            cursor
                .finish()
                .map_err(|error| error.message().to_owned())?;
            command
        }
        "CREATE" => {
            super::super::stdlib::xml_cursor::parse_create_cursor(source)
                .map_err(|error| error.to_string())?;
            StandardCommand::CreateCursor
        }
        "ON" => {
            let (_, tail) = command_head(tail);
            let (label, rest) = command_head(tail);
            let (key, action) = command_head(rest);
            if !label.eq_ignore_ascii_case("LABEL") || key.is_empty() {
                return Err("expected ON KEY LABEL and a key name".into());
            }
            StandardCommand::Session(SessionCommand::OnKey(
                key.to_ascii_uppercase(),
                action.into(),
            ))
        }
        "PRIVATE" | "RELEASE" if command_head(tail).0.eq_ignore_ascii_case("ALL") => {
            let (qualifier, pattern) = command_head(command_head(tail).1);
            let pattern = pattern.trim_matches(['"', '\'', '[', ']']);
            if pattern.len() > 128 {
                return Err("memory variable pattern exceeds length limit".into());
            }
            let selection = match qualifier.to_ascii_uppercase().as_str() {
                "" => NameSelection::All,
                "LIKE" if !pattern.is_empty() => NameSelection::Like(pattern.to_owned()),
                "EXCEPT" if !pattern.is_empty() => NameSelection::Except(pattern.to_owned()),
                _ => return Err("expected LIKE or EXCEPT with a memory variable pattern".into()),
            };
            if verb.eq_ignore_ascii_case("PRIVATE") {
                StandardCommand::Private(selection)
            } else {
                StandardCommand::ReleaseVariables(selection)
            }
        }
        "PRIVATE" | "PUBLIC" | "RELEASE" | "CLOSE" | "CLOS" | "CLEAR" | "PUSH" | "POP" => {
            let lines = super::lexer::lex_command_operands(source)
                .map_err(|error| error.message().to_owned())?;
            let [tokens] = lines.as_slice() else {
                return Err("expected one session command".into());
            };
            let routines = HashSet::from([String::new()]);
            let mut cursor = Cursor::new(tokens, &routines);
            let command = cursor
                .session_command()
                .map_err(|error| error.message().to_owned())?;
            cursor
                .finish()
                .map_err(|error| error.message().to_owned())?;
            command
        }
        "SUM" | "AVERAGE" | "CALCULATE" => {
            StandardCommand::Aggregate(commands::parse_aggregate_command(source)?)
        }
        "SCATTER" => StandardCommand::Scatter(commands::parse_scatter_command(source)?),
        "GATHER" => StandardCommand::Gather(commands::parse_gather_command(source)?),
        "COPY" => StandardCommand::Copy(commands::parse_copy_runtime(source)?),
        "APPEND" => StandardCommand::Append(commands::parse_append_runtime(source)?),
        "ASSERT" => StandardCommand::Assert(commands::parse_assert_command(source)?),
        "WAIT" => StandardCommand::Wait(commands::parse_wait_command(source)?),
        "ZAP" => StandardCommand::Zap(commands::parse_zap_command(source)?),
        _ => return Err("unsupported standard command".into()),
    })
}

fn store_command(targets: Vec<Target>, expression: Expr) -> Command {
    if targets.iter().all(|target| target.indices.is_empty()) {
        Command::Store(
            targets.into_iter().map(|target| target.name).collect(),
            expression,
        )
    } else {
        Command::StoreTargets(targets, expression)
    }
}

fn parse_source(source: &str, form_method: bool, database: bool) -> Result<Program, Error> {
    let lines = lex(source, form_method)?;
    let mut class = false;
    let mut routine_names = HashSet::new();
    // A DBC can supply function names at execution time.
    if database {
        routine_names.insert(String::new());
    }
    if form_method {
        routine_names.insert(FORM_EXPRESSION_ROUTINES.into());
    }
    for line in &lines {
        match line.as_slice() {
            [token] if let Token::Standard(source) = &token.value => {
                let (verb, tail) = command_head(source);
                if verb.eq_ignore_ascii_case("DECLARE")
                    && let Ok(name) = declared_name(tail)
                {
                    routine_names.insert(name);
                }
                if verb.eq_ignore_ascii_case("SET")
                    && command_head(tail).0.eq_ignore_ascii_case("PROCEDURE")
                {
                    routine_names.insert(String::new());
                }
            }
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
                if matches!((&verb.value, &name.value), (Token::Word(verb), Token::Word(name)) if verb == "OPEN" && matches!(name.as_str(), "DATA" | "DATABASE"))
                {
                    routine_names.insert(String::new());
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
        let local = self.at_word("LPARAMETERS") || self.at_word("LPARAMETER");
        if !local && !self.at_word("PARAMETERS") && !self.at_word("PARAMETER") {
            return Ok((Vec::new(), true));
        }
        let mut cursor = Cursor::new(&self.lines[self.next], self.routine_names);
        if cursor.starts_call_statement(false) {
            return Ok((Vec::new(), true));
        }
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
            let visibility = cursor.class_visibility();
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
            let member_start = cursor.next;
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
                cursor.next = member_start;
                if visibility
                    && tokens
                        .get(member_start + 1)
                        .is_none_or(|token| matches!(token.value, Token::Comma))
                {
                    cursor.names(false)?;
                } else {
                    properties.push(cursor.property()?);
                }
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
        if class_method {
            cursor.class_visibility();
        }
        let terminator = if cursor.take_word("PROCEDURE") {
            "ENDPROC"
        } else if cursor.take_word("FUNCTION") {
            "ENDFUNC"
        } else {
            return Err(cursor.error("expected PROCEDURE or FUNCTION after routine body"));
        };
        let mut name = cursor.variable(false)?;
        while class_method && matches!(cursor.peek(), Some(Token::Dot)) {
            cursor.next += 1;
            name.push('.');
            name.push_str(&cursor.variable(false)?);
        }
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
            || self.at_word("LPARAMETER")
            || self.at_word("PARAMETERS")
            || self.at_word("PARAMETER")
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
                        | "ENDSCAN"
                        | "ENDWITH"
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
                _ if matches!(cursor.peek(), Some(Token::TextBlock(_))) => {
                    let Some(Token::TextBlock(source)) = cursor.peek() else {
                        unreachable!()
                    };
                    let (header, body) = source.split_once('\n').expect("TEXT header");
                    let options = commands::parse_text_header(header)
                        .map_err(|message| cursor.error(message))?;
                    cursor.next += 1;
                    Command::Text(options, body.to_owned())
                }
                _ if matches!(cursor.peek(), Some(Token::Standard(_))) => {
                    self.standard_command(&mut cursor, depth)?
                }
                Some("WITH") if !cursor.starts_assignment() => {
                    cursor.next += 1;
                    let expression = cursor.expression(0)?;
                    cursor.finish()?;
                    self.check_depth(&cursor, depth)?;
                    let body = self.block(depth + 1, in_loop)?;
                    self.end_block("ENDWITH", line)?;
                    Command::With(expression, body)
                }
                _ if cursor.starts_call_statement(false) => {
                    Command::Evaluate(cursor.expression(0)?)
                }
                Some("DIMENSION" | "DECLARE" | "LOCAL" | "PRIVATE" | "PUBLIC" | "EXTERNAL")
                    if !cursor.starts_assignment()
                        && (matches!(keyword, Some("DIMENSION" | "DECLARE"))
                            || matches!(tokens.get(1).map(|token| &token.value), Some(Token::Word(word)) if word == "ARRAY")) =>
                {
                    let scope = match keyword {
                        Some("LOCAL") => ArrayScope::Local,
                        Some("PRIVATE") => ArrayScope::Private,
                        Some("PUBLIC") => ArrayScope::Public,
                        _ => ArrayScope::Existing,
                    };
                    cursor.next += 1;
                    cursor.take_word("ARRAY");
                    let targets = cursor.targets()?;
                    if keyword == Some("EXTERNAL") {
                        // An external declaration leaves the runtime binding untouched.
                        Command::Dimension(scope, Vec::new())
                    } else {
                        if matches!(scope, ArrayScope::Existing)
                            && targets.iter().any(|target| {
                                target
                                    .member()
                                    .map_or(&target.indices[..], |(_, _, indices)| indices)
                                    .is_empty()
                            })
                        {
                            return Err(cursor.error("array declaration requires dimensions"));
                        }
                        Command::Dimension(scope, targets)
                    }
                }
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
                    cursor.require("EVENTS")?;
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
                    store_command(cursor.targets()?, expr)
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
                _ => cursor.simple_command()?,
            };
            cursor.finish()?;
            block.push(Located {
                line,
                value: command,
            });
        }
        Ok(block)
    }

    fn check_depth(&self, cursor: &Cursor<'_>, depth: usize) -> Result<(), Error> {
        if depth == MAX_NESTING {
            Err(cursor.error("block nesting limit exceeded"))
        } else {
            Ok(())
        }
    }

    fn standard_command(
        &mut self,
        cursor: &mut Cursor<'_>,
        depth: usize,
    ) -> Result<Command, Error> {
        let Some(Token::Standard(source)) = cursor.peek() else {
            unreachable!()
        };
        let line = cursor.line();
        cursor.next += 1;
        let (verb, tail) = command_head(source);
        if verb.eq_ignore_ascii_case("SCAN") {
            self.check_depth(cursor, depth)?;
            let scope = commands::parse_scope_with(tail, |count| {
                parse_expression(count, self.routine_names)
                    .map_err(|error| error.message().to_owned())?;
                Ok(1)
            })
            .map_err(|message| Error::new(line, message))?;
            for filter in [&scope.filters.for_expr, &scope.filters.while_expr]
                .into_iter()
                .flatten()
            {
                parse_expression(filter, self.routine_names)
                    .map_err(|error| Error::new(line, error.message()))?;
            }
            let body = self.block(depth + 1, true)?;
            self.end_block("ENDSCAN", line)?;
            return Ok(Command::Scan(tail.to_owned(), body));
        }
        let command =
            parse_standard_command(source).map_err(|message| Error::new(line, message))?;
        Ok(Command::Standard(Box::new(StandardStatement {
            source: source.clone(),
            command,
        })))
    }

    fn for_loop(&mut self, cursor: &mut Cursor<'_>, depth: usize) -> Result<Command, Error> {
        let line = cursor.line();
        if depth == MAX_NESTING {
            return Err(cursor.error("block nesting limit exceeded"));
        }
        cursor.next += 1;
        if cursor.take_word("EACH") {
            let name = cursor.variable(true)?;
            cursor.require("IN")?;
            let collection = cursor.expression(0)?;
            cursor.finish()?;
            let body = self.block(depth + 1, true)?;
            self.end_block("ENDFOR", line)?;
            return Ok(Command::ForEach(name, collection, body));
        }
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

    fn require(&mut self, word: &str) -> Result<(), Error> {
        if !self.take_word(word) {
            return Err(self.error(format!("expected {word}")));
        }
        Ok(())
    }

    fn take_symbol(&mut self, operator: Op) -> bool {
        let matches = matches!(self.peek(), Some(Token::Symbol(op)) if *op == operator);
        self.next += usize::from(matches);
        matches
    }

    fn starts_assignment(&self) -> bool {
        let target = self.next + usize::from(matches!(self.peek(), Some(Token::MemoryPrefix)));
        let tail = self.tokens.get(target + 1..).unwrap_or_default();
        let mut tokens = tail.iter();
        if matches!(
            tail.first().map(|token| &token.value),
            Some(Token::LeftParen | Token::LeftBracket)
        ) {
            let mut depth = 0;
            for token in tokens.by_ref() {
                match token.value {
                    Token::LeftParen | Token::LeftBracket => depth += 1,
                    Token::RightParen | Token::RightBracket => {
                        depth -= 1;
                        if depth == 0 {
                            break;
                        }
                    }
                    _ => {}
                }
            }
        }
        matches!(
            tokens.next().map(|token| &token.value),
            Some(Token::Symbol(Op::Equal))
        )
    }

    fn class_visibility(&mut self) -> bool {
        if matches!(self.word(), Some("PROTECTED" | "HIDDEN")) && !self.starts_assignment() {
            self.next += 1;
            true
        } else {
            false
        }
    }

    fn starts_call_statement(&self, allow_external: bool) -> bool {
        let Some(name) = self.word() else {
            return false;
        };
        match self.tokens.get(self.next + 1).map(|token| &token.value) {
            Some(Token::Scope) => true,
            Some(Token::LeftParen) => {
                // SELECT (alias) and ERROR (value) also have command forms.
                let command_operand = matches!(name, "SELECT" | "ERROR")
                    && !matches!(
                        self.tokens.get(self.next + 2).map(|token| &token.value),
                        Some(Token::RightParen)
                    );
                !command_operand
                    && (Function::named(name).is_some()
                        || standard_functions::arity(name).is_some()
                        || name == "CAST"
                        || self.routines.contains(name)
                        || allow_external && self.routines.contains(""))
                    && !self.starts_assignment()
            }
            _ => false,
        }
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

    fn indices(&mut self) -> Result<Vec<Expr>, Error> {
        let bracket = match self.peek() {
            Some(Token::LeftBracket) => true,
            Some(Token::LeftParen) => false,
            _ => return Ok(Vec::new()),
        };
        self.next += 1;
        let indices = self.expressions()?;
        if indices.len() > 2 {
            return Err(self.error("arrays support at most two subscripts"));
        }
        if bracket {
            if !matches!(self.peek(), Some(Token::RightBracket)) {
                return Err(self.error("expected closing bracket"));
            }
            self.next += 1;
        } else {
            self.close_paren()?;
        }
        Ok(indices)
    }

    fn target(&mut self) -> Result<Target, Error> {
        if self.starts_member() {
            return match self.member_path()?.kind {
                ExprKind::Property(receiver, name) => {
                    Ok(Target::for_member(*receiver, name, Vec::new()))
                }
                ExprKind::MemberCall(receiver, name, args) => {
                    self.member_target(*receiver, name, args)
                }
                _ => Err(self.error("expected an object property")),
            };
        }
        let name = self.variable(true)?;
        Ok(Target {
            name,
            indices: self.indices()?,
        })
    }

    fn targets(&mut self) -> Result<Vec<Target>, Error> {
        let mut targets = vec![self.target()?];
        while self.comma() {
            targets.push(self.target()?);
        }
        Ok(targets)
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
            let expression = self.call_argument()?;
            arguments.push(match expression.kind {
                ExprKind::MemoryVariable(name) if name.starts_with('@') => {
                    Argument::Reference(name[1..].to_owned(), expression.line)
                }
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

    fn session_command(&mut self) -> Result<StandardCommand, Error> {
        let verb = self.variable(false)?;
        Ok(match verb.as_str() {
            "PRIVATE" => StandardCommand::Private(NameSelection::Names(self.names(true)?)),
            "PUBLIC" => StandardCommand::Public(self.names(true)?),
            "CLEAR" => {
                let target = if self.peek().is_some() {
                    self.variable(false)?
                } else {
                    "SCREEN".into()
                };
                if !matches!(
                    target.as_str(),
                    "ALL"
                        | "MEMORY"
                        | "WINDOWS"
                        | "SCREEN"
                        | "TYPEAHEAD"
                        | "DLLS"
                        | "POPUPS"
                        | "MENUS"
                ) {
                    return Err(self.error("unsupported CLEAR target"));
                }
                StandardCommand::Session(SessionCommand::Clear(target))
            }
            "CLOSE" | "CLOS" => {
                let target = self.variable(false)?;
                let canonical = [
                    "ALL",
                    "DATABASES",
                    "TABLES",
                    "INDEXES",
                    "ALTERNATE",
                    "FORMAT",
                    "PROCEDURE",
                ]
                .into_iter()
                .find(|name| *name == target || target.len() >= 4 && name.starts_with(&target))
                .ok_or_else(|| self.error("unsupported CLOSE target"))?;
                let all = matches!(canonical, "DATABASES" | "TABLES") && self.take_word("ALL");
                StandardCommand::Session(SessionCommand::Close(canonical.into(), all))
            }
            "RELEASE" => {
                let target = self.word().unwrap_or_default();
                let operand = self.tokens.get(self.next + 1).map(|token| &token.value);
                if let Some(class) = super::release_library_class(target)
                    && operand.is_some_and(|token| !matches!(token, Token::Comma))
                {
                    self.next += 1;
                    let mut paths = Vec::new();
                    loop {
                        paths.push(if matches!(self.peek(), Some(Token::LeftParen)) {
                            self.open_paren()?;
                            let path = self.expression(0)?;
                            self.close_paren()?;
                            path
                        } else {
                            Expr {
                                line: self.line(),
                                kind: ExprKind::Literal(Value::Character(self.filename()?.into())),
                            }
                        });
                        if !self.comma() {
                            break;
                        }
                    }
                    StandardCommand::ReleaseLibraries { class, paths }
                } else if matches!(target, "WINDOWS" | "THISFORM" | "THISFORMSET")
                    && !matches!(operand, Some(Token::Comma))
                {
                    let target = self.variable(false)?;
                    if self.peek().is_some() {
                        self.filename()?;
                    }
                    StandardCommand::Session(SessionCommand::Release(target))
                } else {
                    StandardCommand::ReleaseVariables(NameSelection::Names(self.names(true)?))
                }
            }
            "PUSH" | "POP" => {
                let push = verb == "PUSH";
                let command = if self.take_word("KEY") {
                    SessionCommand::Key {
                        push,
                        modifier: self.take_word(if push { "CLEAR" } else { "ALL" }),
                    }
                } else {
                    self.require("MENU")?;
                    SessionCommand::Menu {
                        push,
                        name: self.filename()?,
                    }
                };
                StandardCommand::Session(command)
            }
            _ => unreachable!("registered session command"),
        })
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
                let target = self.target()?;
                self.take_symbol(Op::Equal);
                store_command(vec![target], self.expression(0)?)
            }
            Some(Token::Symbol(Op::Equal)) => {
                self.next += 1;
                Command::Evaluate(self.expression(0)?)
            }
            _ => self.simple_command()?,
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

    fn simple_command(&mut self) -> Result<Command, Error> {
        let keyword = self.word();
        let line = self.line();
        Ok(match keyword {
            Some("SET") => self.setting()?,
            Some("BEGIN" | "END") if !self.starts_assignment() => {
                self.next += 1;
                self.require("TRANSACTION")?;
                Command::Transaction(if keyword == Some("BEGIN") {
                    Transaction::Begin
                } else {
                    Transaction::End
                })
            }
            Some("ROLLBACK") if !self.starts_assignment() => {
                self.next += 1;
                Command::Transaction(Transaction::Rollback)
            }
            Some("OPEN") if !self.starts_assignment() => {
                self.next += 1;
                if !self.take_word("DATA") {
                    self.require("DATABASE")?;
                }
                let path = self.database_path()?;
                while matches!(
                    self.word(),
                    Some("SHARED" | "EXCLUSIVE" | "NOUPDATE" | "VALIDATE" | "RECOVER")
                ) {
                    self.next += 1;
                }
                Command::OpenDatabase(path)
            }
            Some("REPORT") if !self.starts_assignment() => {
                self.next += 1;
                self.require("FORM")?;
                let name = self.filename()?;
                let output = if self.take_word("TO") {
                    self.require("FILE")?;
                    Some(self.filename()?)
                } else {
                    None
                };
                let preview = output.is_none() && self.take_word("PREVIEW");
                Command::Report(name, output, preview)
            }
            Some("INSERT" | "UPDATE" | "ALTER") if !self.starts_assignment() => self.mutation()?,
            Some("DELETE") if matches!(self.tokens.get(1).map(|token| &token.value), Some(Token::Word(word)) if word == "FROM") => {
                self.mutation()?
            }
            Some("CREATE") if !self.starts_assignment() => self.create_data()?,
            Some("APPEND") if !self.starts_assignment() => {
                self.next += 1;
                if !self.take_word("BLANK") {
                    return Err(self.error("expected APPEND BLANK"));
                }
                Command::AppendBlank
            }
            Some("REPL" | "REPLA" | "REPLAC" | "REPLACE") if !self.starts_assignment() => {
                self.replace_fields()?
            }
            Some("DELETE" | "RECALL") if !self.starts_assignment() => {
                self.next += 1;
                Command::Mark(keyword == Some("DELETE"), self.for_condition()?)
            }
            Some("PACK") if !self.starts_assignment() => {
                self.next += 1;
                Command::Pack
            }
            Some("INDEX") if !self.starts_assignment() => self.index_command()?,
            Some("SEEK") if !self.starts_assignment() => {
                self.next += 1;
                Command::Seek(self.expression(0)?)
            }
            Some("COUNT") if !self.starts_assignment() => {
                self.next += 1;
                if !self.take_word("TO") {
                    return Err(self.error("expected TO after COUNT"));
                }
                Command::Count(self.variable(true)?)
            }
            Some("GO" | "GOTO") if !self.starts_assignment() => {
                self.next += 1;
                if self.take_word("TOP") {
                    Command::GoTop
                } else if self.take_word("BOTTOM") {
                    Command::GoBottom
                } else {
                    Command::GoRecord(self.expression(0)?)
                }
            }
            Some("SKIP") if !self.starts_assignment() => {
                self.next += 1;
                let offset = if self.peek().is_some() {
                    Some(self.expression(0)?)
                } else {
                    None
                };
                Command::Skip(offset)
            }
            Some("USE") if !self.starts_assignment() => {
                let StandardCommand::Use {
                    path,
                    area,
                    alias,
                    options,
                } = self.use_command()?
                else {
                    unreachable!("USE command");
                };
                if options.again || options.order.is_some() {
                    return Err(self.error("USE with AGAIN or ORDER requires a standalone command"));
                }
                let area = match area {
                    Some(UseArea::Fixed(area)) => Some(area),
                    Some(UseArea::Expression(_)) => {
                        return Err(
                            self.error("USE IN with an expression requires a standalone command")
                        );
                    }
                    None => None,
                };
                Command::Use {
                    path,
                    area,
                    alias,
                    noupdate: options.noupdate,
                }
            }

            Some("SELECT") if !self.starts_assignment() => {
                self.next += 1;
                if matches!(self.peek(), Some(Token::LeftParen)) {
                    Command::SelectAlias(self.expression(0)?)
                } else {
                    Command::SelectArea(self.area()?)
                }
            }
            _ if self.starts_call_statement(true) => Command::Evaluate(self.expression(0)?),
            _ if self.starts_member() => self.member_statement()?,
            _ => match self.peek() {
                Some(Token::Dynamic(source)) => {
                    self.next += 1;
                    Command::Dynamic(source.clone())
                }
                Some(Token::Sql(source)) => {
                    let (query, _) = parse_sql_command(source).map_err(|err| self.error(err))?;
                    if !matches!(
                        query.options().destination,
                        Some(
                            crate::sql::Destination::Cursor(_) | crate::sql::Destination::Array(_)
                        )
                    ) {
                        return Err(self.error("expected SQL INTO CURSOR or INTO ARRAY"));
                    }
                    self.next += 1;
                    Command::Sql(source.clone())
                }
                Some(Token::Symbol(Op::Equal)) => {
                    self.next += 1;
                    Command::Evaluate(self.expression(0)?)
                }
                Some(Token::Print(newline)) => {
                    let newline = *newline;
                    self.next += 1;
                    let items = if self.peek().is_some() {
                        self.expressions()?
                    } else {
                        Vec::new()
                    };
                    Command::Print(newline, items)
                }
                Some(Token::Word(_) | Token::MemoryPrefix) => {
                    let target = self.target()?;
                    if !self.take_symbol(Op::Equal) {
                        return Err(Error::new(
                            line,
                            format!("unsupported statement beginning with {}", target.name),
                        ));
                    }
                    store_command(vec![target], self.expression(0)?)
                }
                _ => return Err(self.error("unsupported statement")),
            },
        })
    }

    fn setting(&mut self) -> Result<Command, Error> {
        self.next += 1;
        if self.take_word("ENGINEBEHAVIOR") {
            use crate::data_session::EngineBehavior::{V70, V80, V90};
            let behavior = match self.integer()? {
                70 => V70,
                80 => V80,
                90 => V90,
                _ => return Err(self.error("expected SET ENGINEBEHAVIOR 70, 80 or 90")),
            };
            return Ok(Command::EngineBehavior(behavior));
        }
        if self.take_word("DATABASE") {
            self.require("TO")?;
            let name = self.peek().is_some().then(|| self.filename()).transpose()?;
            return Ok(Command::SetDatabase(name));
        }
        if self.take_word("ORDER") {
            if !self.take_word("TO") {
                return Err(self.error("expected SET ORDER TO"));
            }
            let name = match self.peek() {
                None => None,
                Some(Token::Value(Value::Number(0.0))) => {
                    self.next += 1;
                    None
                }
                _ => {
                    self.take_word("TAG");
                    Some(self.filename()?)
                }
            };
            return Ok(Command::SetOrder(name));
        }
        let setting = self
            .word()
            .filter(|word| matches!(*word, "EXACT" | "DELETED" | "MULTILOCKS"))
            .ok_or_else(|| self.error("expected a supported SET setting"))?;
        self.next += 1;
        let on = match self.word() {
            Some("ON") => true,
            Some("OFF") => false,
            _ => return Err(self.error(format!("expected ON or OFF after SET {setting}"))),
        };
        self.next += 1;
        Ok(match setting {
            "EXACT" => Command::Exact(on),
            "DELETED" => Command::Deleted(on),
            _ => Command::MultiLocks(on),
        })
    }

    fn integer(&mut self) -> Result<u8, Error> {
        match self.peek() {
            Some(Token::Value(Value::Number(number)))
                if (0.0..=255.0).contains(number) && number.fract() == 0.0 =>
            {
                self.next += 1;
                Ok(*number as u8)
            }
            _ => Err(self.error("expected a whole number from 0 to 255")),
        }
    }

    fn filename(&mut self) -> Result<String, Error> {
        match self.peek() {
            Some(Token::Word(name)) => {
                self.next += 1;
                Ok(name.clone())
            }
            Some(Token::Path(name) | Token::Text(name)) => {
                self.next += 1;
                Ok((*name).to_owned())
            }
            _ => Err(self.error("expected a file or tag name")),
        }
    }

    fn open_paren(&mut self) -> Result<(), Error> {
        if !matches!(self.peek(), Some(Token::LeftParen)) {
            return Err(self.error("expected opening parenthesis"));
        }
        self.next += 1;
        Ok(())
    }

    fn mutation(&mut self) -> Result<Command, Error> {
        let verb = self.word().expect("SQL mutation verb");
        self.next += 1;
        match verb {
            "INSERT" => self.require("INTO")?,
            "DELETE" => self.require("FROM")?,
            "ALTER" => self.require("TABLE")?,
            _ => {}
        }
        let table = self.filename()?;
        let mutation = match verb {
            "INSERT" => {
                let columns = if matches!(self.peek(), Some(Token::LeftParen)) {
                    self.next += 1;
                    let columns = self.names(false)?;
                    self.close_paren()?;
                    columns
                } else {
                    Vec::new()
                };
                self.require("VALUES")?;
                self.open_paren()?;
                let values = self.expressions()?;
                self.close_paren()?;
                Mutation::Insert(columns, values)
            }
            "UPDATE" => {
                self.require("SET")?;
                let mut fields = Vec::new();
                loop {
                    let name = self.variable(false)?;
                    if !self.take_symbol(Op::Equal) {
                        return Err(self.error("expected = after column name"));
                    }
                    fields.push((name, self.expression(0)?));
                    if !self.comma() {
                        break;
                    }
                }
                Mutation::Update(
                    fields,
                    self.take_word("WHERE")
                        .then(|| self.expression(0))
                        .transpose()?,
                )
            }
            "DELETE" => Mutation::Delete(
                self.take_word("WHERE")
                    .then(|| self.expression(0))
                    .transpose()?,
            ),
            _ => {
                self.require("ADD")?;
                self.take_word("COLUMN");
                Mutation::AddColumn(self.field_definition()?)
            }
        };
        Ok(Command::Mutation(table, mutation))
    }

    fn create_data(&mut self) -> Result<Command, Error> {
        let line = self.line();
        self.next += 1;
        if self.take_word("DATABASE") {
            return Ok(Command::CreateDatabase(self.filename()?));
        }
        self.require("TABLE")?;
        let name = self.filename()?;
        let path = Expr {
            line,
            kind: ExprKind::Literal(Value::Character(name.into())),
        };
        self.open_paren()?;
        let mut fields = Vec::new();
        loop {
            fields.push(self.field_definition()?);
            if !self.comma() {
                break;
            }
        }
        self.close_paren()?;
        Ok(Command::CreateTable(path, fields))
    }

    fn field_definition(&mut self) -> Result<FieldDefinition, Error> {
        let name = self.variable(false)?;
        let (kind, mut width) = match self.word() {
            Some("C" | "V" | "Q") => (b'C', 0),
            Some("N" | "F") => (b'N', 0),
            Some("B") => (b'B', 8),
            Some("L") => (b'L', 1),
            Some("D") => (b'D', 8),
            Some("T") => (b'T', 8),
            Some("M" | "G" | "W") => (b'M', 4),
            Some("I") => (b'I', 4),
            Some("Y") => (b'Y', 8),
            _ => return Err(self.error("expected a supported field type")),
        };
        let float = self.word() == Some("F");
        self.next += 1;
        let mut decimals = 0;
        if kind == b'B' && matches!(self.peek(), Some(Token::LeftParen)) {
            self.next += 1;
            decimals = self.integer()?;
            if decimals > 19 {
                return Err(self.error("double scale must be between 0 and 19"));
            }
            self.close_paren()?;
        } else if float && !matches!(self.peek(), Some(Token::LeftParen)) {
            width = 10;
        } else if width == 0 || matches!(self.peek(), Some(Token::LeftParen)) {
            self.open_paren()?;
            let requested = self.integer()?;
            if kind == b'N' && self.comma() {
                decimals = self.integer()?;
            }
            if !(1..=if kind == b'C' { 254 } else { 20 }).contains(&requested)
                || width != 0 && width != requested
            {
                return Err(self.error("field width is outside the DBF profile"));
            }
            width = requested;
            self.close_paren()?;
        }
        Ok(FieldDefinition {
            name,
            kind,
            width,
            decimals,
        })
    }

    fn replace_fields(&mut self) -> Result<Command, Error> {
        self.next += 1;
        let all = self.take_word("ALL");
        let mut fields = Vec::new();
        loop {
            let name = self.variable(false)?;
            if !self.take_word("WITH") {
                return Err(self.error("expected WITH after field name"));
            }
            fields.push((name, self.expression(0)?));
            if !self.comma() {
                break;
            }
        }
        let condition = self.for_condition()?;
        let condition = if all && condition.is_none() {
            Some(Expr {
                line: self.line(),
                kind: ExprKind::Literal(Value::Logical(true)),
            })
        } else {
            condition
        };
        Ok(Command::Replace(fields, condition))
    }

    fn for_condition(&mut self) -> Result<Option<Expr>, Error> {
        self.take_word("FOR")
            .then(|| self.expression(0))
            .transpose()
    }

    fn index_command(&mut self) -> Result<Command, Error> {
        self.next += 1;
        if !self.take_word("ON") {
            return Err(self.error("expected INDEX ON"));
        }
        let start = self.next;
        let expr = self.expression(0)?;
        let source = self.tokens[start..self.next]
            .iter()
            .map(|token| token.value.spelling())
            .collect::<Vec<_>>()
            .join("");
        let target = if self.take_word("TAG") {
            IndexTarget::Tag(self.variable(false)?)
        } else if self.take_word("TO") {
            IndexTarget::File(self.filename()?)
        } else {
            return Err(self.error("expected INDEX ON expression TO file or TAG name"));
        };
        Ok(Command::Index(expr, source, target))
    }

    fn database_path(&mut self) -> Result<Expr, Error> {
        if matches!(self.peek(), Some(Token::Path(_))) {
            let line = self.line();
            return Ok(Expr {
                line,
                kind: ExprKind::Literal(Value::Character(self.filename()?.into())),
            });
        }
        self.expression(0)
    }

    fn append_general(&mut self) -> Result<StandardCommand, Error> {
        self.require("APPEND")?;
        self.require("GENERAL")?;
        self.variable(false)?;
        if self.take_word("FROM") {
            self.database_path()?;
        }
        if self.take_word("CLASS") {
            self.filename()?;
        }
        if self.take_word("DATA") {
            self.expression(0)?;
        }
        self.take_word("LINK");
        Ok(StandardCommand::AppendGeneral)
    }

    fn modify_database(&mut self) -> Result<StandardCommand, Error> {
        self.require("MODIFY")?;
        self.require("DATABASE")?;
        let path = if self.peek().is_some() && !matches!(self.word(), Some("NOWAIT" | "NOEDIT")) {
            Some(self.database_path()?)
        } else {
            None
        };
        while matches!(self.word(), Some("NOWAIT" | "NOEDIT")) {
            self.next += 1;
        }
        Ok(StandardCommand::ModifyDatabase(path))
    }

    fn use_command(&mut self) -> Result<StandardCommand, Error> {
        let line = self.line();
        self.next += 1;
        let path = match self.peek() {
            Some(Token::Path(path)) => {
                self.next += 1;
                Some(Expr {
                    line,
                    kind: ExprKind::Literal(Value::Character(Arc::from(*path))),
                })
            }
            Some(Token::LeftParen | Token::Text(_) | Token::MemoryPrefix | Token::Macro(_)) => {
                Some(self.expression(0)?)
            }
            Some(Token::Word(_)) if !matches!(self.word(), Some("IN")) => Some(self.expression(0)?),
            _ => None,
        };
        let mut area = None;
        let mut alias = None;
        let mut noupdate = false;
        let mut again = false;
        let mut access = false;
        let mut nodata = false;
        let mut order = None;
        while self.peek().is_some() {
            match self.word() {
                Some("IN") if area.is_none() => {
                    self.next += 1;
                    let expression = matches!(
                        self.peek(),
                        Some(
                            Token::LeftParen
                                | Token::Text(_)
                                | Token::MemoryPrefix
                                | Token::Macro(_)
                                | Token::Symbol(_)
                        )
                    ) || self.tokens.get(self.next + 1).is_some_and(|token| {
                        matches!(
                            token.value,
                            Token::Symbol(_) | Token::LeftParen | Token::LeftBracket | Token::Dot
                        )
                    });
                    area = Some(if expression {
                        UseArea::Expression(self.expression(0)?)
                    } else {
                        UseArea::Fixed(self.area()?)
                    });
                }
                Some("ALIAS") if path.is_some() && alias.is_none() => {
                    self.next += 1;
                    alias = Some(self.variable(false)?);
                }
                Some("NODATA") if path.is_some() && !nodata => {
                    // NODATA applies to views, while this command opens physical tables.
                    self.next += 1;
                    nodata = true;
                }
                Some("NOUPDATE") if path.is_some() && !noupdate => {
                    self.next += 1;
                    noupdate = true;
                }
                Some("AGAIN") if path.is_some() && !again => {
                    self.next += 1;
                    again = true;
                }
                Some("SHARED" | "EXCLUSIVE") if path.is_some() && !access => {
                    access = true;
                    self.next += 1;
                }
                Some("ORDER") if path.is_some() && order.is_none() => {
                    self.next += 1;
                    let tag = self.take_word("TAG");
                    let name =
                        if !tag && matches!(self.peek(), Some(Token::Value(Value::Number(0.0)))) {
                            self.next += 1;
                            None
                        } else {
                            Some(self.filename()?)
                        };
                    let file = self.take_word("OF").then(|| self.filename()).transpose()?;
                    let descending = self.take_word("DESCENDING");
                    if !descending {
                        self.take_word("ASCENDING");
                    }
                    order = Some(UseOrder {
                        name,
                        file,
                        descending,
                    });
                }
                _ => return Err(self.error("expected a USE clause")),
            }
        }
        Ok(StandardCommand::Use {
            path,
            area,
            alias,
            options: UseOptions {
                noupdate,
                again,
                order,
            },
        })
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
        if matches!(self.peek(), Some(Token::Dot)) {
            return true;
        }
        let position = self.next + usize::from(matches!(self.peek(), Some(Token::MemoryPrefix)));
        matches!(
            self.tokens.get(position).map(|token| &token.value),
            Some(Token::Word(_))
        ) && matches!(
            self.tokens.get(position + 1).map(|token| &token.value),
            Some(Token::Dot)
        )
    }

    fn member_path(&mut self) -> Result<Expr, Error> {
        let line = self.line();
        let qualified = matches!(self.peek(), Some(Token::MemoryPrefix));
        let kind = if matches!(self.peek(), Some(Token::Dot)) {
            ExprKind::WithReceiver
        } else {
            let root = self.variable(true)?;
            if qualified {
                ExprKind::MemoryVariable(root)
            } else {
                ExprKind::Variable(root)
            }
        };
        self.members(Expr { line, kind })
    }

    fn member_target(
        &self,
        receiver: Expr,
        name: String,
        args: Vec<Expr>,
    ) -> Result<Target, Error> {
        if !(1..=2).contains(&args.len()) {
            return Err(self.error("array assignment requires one or two subscripts"));
        }
        let name = name
            .strip_prefix(MEMBER_INDEX_PREFIX)
            .map_or(name.as_str(), |name| name);
        Ok(Target::for_member(receiver, name.to_owned(), args))
    }

    fn member_statement(&mut self) -> Result<Command, Error> {
        match self.member_path()?.kind {
            ExprKind::Property(object, name) if self.take_symbol(Op::Equal) => {
                Ok(Command::SetProperty(*object, name, self.expression(0)?))
            }
            ExprKind::Property(object, name) => Ok(Command::CallMember(*object, name, Vec::new())),
            ExprKind::MemberCall(object, name, args) if self.take_symbol(Op::Equal) => {
                let target = self.member_target(*object, name, args)?;
                Ok(Command::StoreTargets(vec![target], self.expression(0)?))
            }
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
            let kind = match self.peek() {
                Some(Token::LeftParen) => {
                    ExprKind::MemberCall(Box::new(left), name, self.call_arguments()?)
                }
                Some(Token::LeftBracket) => ExprKind::MemberCall(
                    Box::new(left),
                    format!("{MEMBER_INDEX_PREFIX}{name}"),
                    self.indices()?,
                ),
                _ => ExprKind::Property(Box::new(left), name),
            };
            left = Expr { line, kind };
        }
        Ok(left)
    }

    fn call_argument(&mut self) -> Result<Expr, Error> {
        if !matches!(self.peek(), Some(Token::At)) {
            return self.expression(0);
        }
        let line = self.line();
        self.next += 1;
        Ok(Expr {
            line,
            kind: ExprKind::MemoryVariable(format!("@{}", self.variable(true)?)),
        })
    }

    fn call_arguments(&mut self) -> Result<Vec<Expr>, Error> {
        self.open_paren()?;
        let mut arguments = Vec::new();
        if !matches!(self.peek(), Some(Token::RightParen)) {
            loop {
                let argument = if matches!(self.peek(), Some(Token::Comma | Token::RightParen)) {
                    Expr {
                        line: self.line(),
                        kind: ExprKind::Literal(Value::Logical(false)),
                    }
                } else {
                    self.call_argument()?
                };
                arguments.push(argument);
                if !self.comma() {
                    break;
                }
            }
        }
        self.close_paren()?;
        Ok(arguments)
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
            Some(Token::Dot) => ExprKind::WithReceiver,
            Some(Token::Macro(name)) => {
                self.next += 1;
                ExprKind::Macro(name.to_ascii_uppercase())
            }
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
                if matches!(
                    expr.kind,
                    ExprKind::Variable(_) | ExprKind::MemoryVariable(_)
                ) {
                    ExprKind::Grouped(Box::new(expr))
                } else {
                    expr.kind
                }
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
                if !qualified && matches!(self.peek(), Some(Token::Scope)) {
                    self.next += 1;
                    let method = self.variable(false)?;
                    let args = if matches!(self.peek(), Some(Token::LeftParen)) {
                        self.call_arguments()?
                    } else {
                        Vec::new()
                    };
                    if args.len() > MAX_PARAMETERS {
                        return Err(Error::new(line, "method argument limit exceeded"));
                    }
                    // Prefix the member selector to preserve the v1 expression format.
                    ExprKind::MemberCall(
                        Box::new(Expr {
                            line,
                            kind: ExprKind::Variable(name),
                        }),
                        format!("::{method}"),
                        args,
                    )
                } else if !qualified
                    && name == "CAST"
                    && matches!(self.peek(), Some(Token::LeftParen))
                {
                    self.next += 1;
                    let value = self.expression(0)?;
                    self.require("AS")?;
                    let target = self.cast_type()?;
                    self.close_paren()?;
                    ExprKind::Cast(Box::new(value), target)
                } else if matches!(self.peek(), Some(Token::LeftBracket))
                    || qualified && matches!(self.peek(), Some(Token::LeftParen))
                {
                    ExprKind::ArrayIndex(name, self.indices()?)
                } else if !qualified && matches!(self.peek(), Some(Token::LeftParen)) {
                    let args = self.call_arguments()?;
                    if let Some((function, arity)) = Function::named(&name)
                        && !(matches!(
                            function,
                            Function::Alltrim | Function::Ltrim | Function::Rtrim
                        ) && args.len() > 1)
                    {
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
                    } else if let Some((min, max)) = standard_functions::arity(&name) {
                        if !(min..=max).contains(&args.len()) {
                            return Err(Error::new(
                                line,
                                format!("invalid argument count for {name}"),
                            ));
                        }
                        ExprKind::Builtin(name, args)
                    } else if (1..=2).contains(&args.len())
                        || self.routines.contains(&name)
                        || self.routines.contains("")
                        || self.routines.contains(FORM_EXPRESSION_ROUTINES)
                    {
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

    fn cast_type(&mut self) -> Result<CastType, Error> {
        let name = self.variable(false)?;
        let mut width = None;
        let mut decimals = 0;
        if matches!(self.peek(), Some(Token::LeftParen)) {
            self.next += 1;
            width = Some(self.integer()?);
            if self.comma() {
                decimals = self.integer()?;
            }
            self.close_paren()?;
        }
        Ok(match name.as_str() {
            "C" | "CHARACTER" if decimals == 0 => CastType::Character { width },
            "N" | "NUMERIC" => CastType::Numeric { width, decimals },
            "I" | "INTEGER" if width.is_none() => CastType::Integer,
            "L" | "LOGICAL" if width.is_none() => CastType::Logical,
            "Y" | "CURRENCY" if width.is_none() => CastType::Currency,
            "D" | "DATE" if width.is_none() => CastType::Date,
            "Q" | "VARBINARY" | "BLOB" if width.is_none() => CastType::Blob,
            _ => return Err(self.error("unsupported CAST type")),
        })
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
