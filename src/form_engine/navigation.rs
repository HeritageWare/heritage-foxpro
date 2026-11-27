//! Restricted navigation statements for Visual FoxPro 9.0 SP2 SCX METHODS.
//! Parser coverage comes from synthetic inputs.

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Statement {
    GoTop,
    GoBottom,
    GoRecord(String),
    Skip(i8),
    Call {
        parent: bool,
        method: String,
    },
    Refresh,
    RequireCurrentAlias,
    LetRecno(String),
    SetEnabled {
        child: Option<String>,
        enabled: bool,
    },
    Return,
    If(Condition, Vec<Statement>),
    IfElse(Condition, Vec<Statement>, Vec<Statement>),
    Case(Vec<(Condition, Vec<Statement>)>, Vec<Statement>),
    ReleaseForm,
    ReleaseFormSet,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Condition {
    Eof,
    Bof,
    LocalEquals(String, String),
    ParentExists,
    HasActiveForm,
    HasSkipTable,
    EnabledOnInit,
}

const MAX_LINES: usize = 1024;
const MAX_LINE_BYTES: usize = 2048;
const MAX_DEPTH: usize = 16;

enum Line {
    Statement(Statement),
    Local,
    If(Condition),
    Else,
    EndIf,
    DoCase,
    Case(Condition),
    Otherwise,
    EndCase,
}

impl Line {
    fn closes_block(&self) -> bool {
        matches!(
            self,
            Self::Else | Self::EndIf | Self::Case(_) | Self::Otherwise | Self::EndCase
        )
    }
}

/// Compile the body of one selected navigation method.
/// Identifiers in the resulting statements use lowercase ASCII.
pub fn compile(lines: &[&str]) -> Result<Vec<Statement>, String> {
    if lines.len() > MAX_LINES {
        return Err(format!("navigation method exceeds {MAX_LINES} lines"));
    }

    let mut source = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        let number = index + 1;
        if line.len() > MAX_LINE_BYTES {
            return Err(at_line(number, "navigation method line is too long"));
        }
        let lowercase = line.to_ascii_lowercase();
        let tokens = tokenize(&lowercase).map_err(|error| at_line(number, error))?;
        if !tokens.is_empty() {
            source.push((
                number,
                parse_line(&tokens).map_err(|error| at_line(number, error))?,
            ));
        }
    }

    let mut parser = Parser {
        lines: source.into_iter().peekable(),
    };
    let body = parser.block(0)?;
    if let Some((number, _)) = parser.lines.next() {
        return Err(at_line(number, "unexpected navigation block delimiter"));
    }
    Ok(body)
}

struct Parser {
    lines: std::iter::Peekable<std::vec::IntoIter<(usize, Line)>>,
}

impl Parser {
    fn block(&mut self, depth: usize) -> Result<Vec<Statement>, String> {
        let mut body = Vec::new();
        while let Some((number, line)) = self.lines.next_if(|(_, line)| !line.closes_block()) {
            match line {
                Line::Statement(statement) => body.push(statement),
                Line::Local => {}
                Line::If(condition) => {
                    check_depth(number, depth)?;
                    body.push(self.if_statement(number, depth + 1, condition)?);
                }
                Line::DoCase => {
                    check_depth(number, depth)?;
                    body.push(self.case_statement(number, depth + 1)?);
                }
                _ => return Err(at_line(number, "unexpected navigation block delimiter")),
            }
        }
        Ok(body)
    }

    fn if_statement(
        &mut self,
        number: usize,
        depth: usize,
        condition: Condition,
    ) -> Result<Statement, String> {
        let then_start = self.lines.len();
        let then_body = self.block(depth)?;
        let then_line_count = then_start - self.lines.len();
        match self.lines.next() {
            Some((_, Line::EndIf)) => Ok(Statement::If(condition, then_body)),
            Some((else_number, Line::Else)) => {
                if condition != Condition::ParentExists
                    || then_body.as_slice() != [Statement::ReleaseFormSet]
                    || then_line_count != 1
                {
                    return Err(at_line(else_number, "unsupported navigation ELSE branch"));
                }
                let else_start = self.lines.len();
                let else_body = self.block(depth)?;
                if else_body.as_slice() != [Statement::ReleaseForm]
                    || else_start - self.lines.len() != 1
                {
                    return Err(at_line(else_number, "expected THISFORM.Release after ELSE"));
                }
                match self.lines.next() {
                    Some((_, Line::EndIf)) => {
                        Ok(Statement::IfElse(condition, then_body, else_body))
                    }
                    Some((number, _)) => Err(at_line(number, "expected ENDIF")),
                    None => Err(at_line(number, "missing ENDIF")),
                }
            }
            Some((number, _)) => Err(at_line(number, "expected ELSE or ENDIF")),
            None => Err(at_line(number, "missing ENDIF")),
        }
    }

    fn case_statement(&mut self, number: usize, depth: usize) -> Result<Statement, String> {
        let mut cases = Vec::new();
        while let Some((_, Line::Case(condition))) = self
            .lines
            .next_if(|(_, line)| matches!(line, Line::Case(_)))
        {
            cases.push((condition, self.block(depth)?));
        }
        if cases.is_empty() {
            let number = self.lines.peek().map_or(number, |(number, _)| *number);
            return Err(at_line(number, "expected CASE after DO CASE"));
        }

        let otherwise = match self.lines.next() {
            Some((_, Line::EndCase)) => Vec::new(),
            Some((_, Line::Otherwise)) => {
                let body = self.block(depth)?;
                match self.lines.next() {
                    Some((_, Line::EndCase)) => body,
                    Some((number, _)) => return Err(at_line(number, "expected ENDCASE")),
                    None => return Err(at_line(number, "missing ENDCASE")),
                }
            }
            Some((number, _)) => return Err(at_line(number, "expected OTHERWISE or ENDCASE")),
            None => return Err(at_line(number, "missing ENDCASE")),
        };
        Ok(Statement::Case(cases, otherwise))
    }
}

fn check_depth(number: usize, depth: usize) -> Result<(), String> {
    if depth >= MAX_DEPTH {
        return Err(at_line(number, "navigation blocks are nested too deeply"));
    }
    Ok(())
}

fn at_line(number: usize, message: &str) -> String {
    format!("navigation method line {number}: {message}")
}

fn tokenize(line: &str) -> Result<Vec<&str>, &'static str> {
    let line = line.trim_ascii();
    let bytes = line.as_bytes();
    if bytes.first() == Some(&b'*')
        || line.strip_prefix("note").is_some_and(|rest| {
            rest.is_empty() || rest.starts_with([' ', '\t']) || rest.starts_with("&&")
        })
    {
        return Ok(Vec::new());
    }

    let mut tokens = Vec::new();
    let mut position = 0;
    while let Some(&byte) = bytes.get(position) {
        let start = position;
        position += 1;
        match byte {
            b' ' | b'\t' => continue,
            b'&' if bytes.get(position) == Some(&b'&') => break,
            b'\'' | b'"' => {
                let Some(end) = bytes[position..].iter().position(|&other| other == byte) else {
                    return Err("unterminated string");
                };
                position += end + 1;
            }
            b'.' if matches!(tokens.last().copied(), Some("=" | ","))
                && matches!(bytes.get(position..position + 2), Some([b't' | b'f', b'.'])) =>
            {
                position += 2;
            }
            b'.' | b'(' | b')' | b',' | b'=' | b'!' | b'+' | b'-' => {}
            byte if word_byte(byte) => {
                while bytes.get(position).copied().is_some_and(word_byte) {
                    position += 1;
                }
            }
            _ => return Err("unsupported character in navigation method"),
        }
        tokens.push(&line[start..position]);
    }
    Ok(tokens)
}

fn word_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

fn identifier(token: &str) -> bool {
    token
        .as_bytes()
        .first()
        .is_some_and(|&byte| byte.is_ascii_alphabetic() || byte == b'_')
}

fn quoted(token: &str, value: &str) -> bool {
    matches!(token.as_bytes(), [b'\'', .., b'\''] | [b'"', .., b'"'])
        && token.get(1..token.len() - 1) == Some(value)
}

fn parse_line(tokens: &[&str]) -> Result<Line, &'static str> {
    use Statement::*;

    let statement = match tokens {
        ["local", names @ ..] => {
            if !names.is_empty()
                && names.len() % 2 == 1
                && names.iter().step_by(2).all(|name| identifier(name))
                && names.iter().skip(1).step_by(2).all(|&comma| comma == ",")
            {
                return Ok(Line::Local);
            }
            return Err("expected a comma-separated LOCAL name list");
        }
        ["if", condition @ ..] => return Ok(Line::If(parse_if_condition(condition)?)),
        ["else"] => return Ok(Line::Else),
        ["endif"] => return Ok(Line::EndIf),
        ["do", "case"] => return Ok(Line::DoCase),
        ["case", left, "=", right] if identifier(left) && identifier(right) => {
            return Ok(Line::Case(Condition::LocalEquals(
                (*left).into(),
                (*right).into(),
            )));
        }
        ["otherwise"] => return Ok(Line::Otherwise),
        ["endcase"] => return Ok(Line::EndCase),
        ["go", "top"] => GoTop,
        ["go", "bottom"] => GoBottom,
        ["go", local] if identifier(local) => GoRecord((*local).into()),
        ["skip", "1"] | ["skip", "+", "1"] => Skip(1),
        ["skip", "-", "1"] => Skip(-1),
        [local, "=", "recno", "(", ")"] if identifier(local) => LetRecno((*local).into()),
        ["_vfp", ".", "activeform", ".", "refresh", args @ ..] if no_arguments(args) => Refresh,
        ["select", "(", "this", ".", "skiptable", ")"] => RequireCurrentAlias,
        ["this", ".", "setall", "(", property, ",", enabled, ")"]
            if quoted(property, "enabled") =>
        {
            SetEnabled {
                child: None,
                enabled: parse_enabled(enabled)?,
            }
        }
        ["this", ".", child, ".", "enabled", "=", enabled] if identifier(child) => SetEnabled {
            child: Some((*child).into()),
            enabled: parse_enabled(enabled)?,
        },
        ["this", ".", "parent", ".", method, args @ ..]
            if identifier(method) && no_arguments(args) =>
        {
            Call {
                parent: true,
                method: (*method).into(),
            }
        }
        ["this", ".", method, args @ ..]
            if *method != "setall" && identifier(method) && no_arguments(args) =>
        {
            Call {
                parent: false,
                method: (*method).into(),
            }
        }
        ["return"] => Return,
        ["thisform", ".", "release", args @ ..] if no_arguments(args) => ReleaseForm,
        ["thisformset", ".", "release", args @ ..] if no_arguments(args) => ReleaseFormSet,
        _ => return Err("unsupported navigation statement"),
    };
    Ok(Line::Statement(statement))
}

fn parse_if_condition(tokens: &[&str]) -> Result<Condition, &'static str> {
    match tokens {
        ["eof", "(", ")"] => Ok(Condition::Eof),
        ["bof", "(", ")"] => Ok(Condition::Bof),
        ["type", "(", target, ")", "=", kind] if quoted(kind, "o") => {
            if quoted(target, "_vfp.activeform") {
                Ok(Condition::HasActiveForm)
            } else if quoted(target, "thisform.parent") {
                Ok(Condition::ParentExists)
            } else {
                Err("unsupported navigation TYPE target")
            }
        }
        ["!", "empty", "(", "this", ".", "skiptable", ")"] => Ok(Condition::HasSkipTable),
        ["this", ".", "enabledisableoninit"] => Ok(Condition::EnabledOnInit),
        _ => Err("unsupported navigation IF condition"),
    }
}

fn no_arguments(tokens: &[&str]) -> bool {
    matches!(tokens, [] | ["(", ")"])
}

fn parse_enabled(token: &str) -> Result<bool, &'static str> {
    match token {
        ".t." => Ok(true),
        ".f." => Ok(false),
        _ => Err("expected .T. or .F. for Enabled"),
    }
}

#[cfg(test)]
mod tests {
    use super::{Condition::*, Statement::*, *};

    #[test]
    fn compiles_navigation_and_enabled_statements() {
        let lines = [
            "   * sample comment",
            " NOTE another comment",
            "\t&& ignored command-like content",
            " LOCAL _Before, _After",
            "   _Before = RECNO() && shape: quoted text '",
            " GO Top",
            " GO bottom",
            " GO _Before",
            " SKIP 1",
            " SKIP +1",
            " SKIP -1",
            " SELECT (This.SkipTable)",
            " THIS.Parent.UpdateButtons()",
            " THIS.UpdateButtons",
            " _VFP.ActiveForm.Refresh()",
            " THIS.SetAll(\"ENABLED\", .T.)",
            " THIS.T.Enabled = .F.",
            " RETURN",
        ];
        assert_eq!(
            compile(&lines),
            Ok(vec![
                LetRecno("_before".into()),
                GoTop,
                GoBottom,
                GoRecord("_before".into()),
                Skip(1),
                Skip(1),
                Skip(-1),
                RequireCurrentAlias,
                Call {
                    parent: true,
                    method: "updatebuttons".into()
                },
                Call {
                    parent: false,
                    method: "updatebuttons".into()
                },
                Refresh,
                SetEnabled {
                    child: None,
                    enabled: true
                },
                SetEnabled {
                    child: Some("t".into()),
                    enabled: false
                },
                Return,
            ])
        );
    }

    #[test]
    fn compiles_nested_conditions_and_cases() {
        let lines = [
            "IF !EMPTY(This.SkipTable)",
            "    IF EOF()",
            "        GO BOTTOM",
            "    ENDIF",
            "    DO CASE",
            "    CASE Start = Finish",
            "        IF BOF()",
            "            GO TOP",
            "        ENDIF",
            "    CASE Start = Previous",
            "        RETURN",
            "    OTHERWISE",
            "        IF TYPE(\"_VFP.ActiveForm\") = 'O'",
            "            _VFP.ActiveForm.Refresh",
            "        ENDIF",
            "    ENDCASE",
            "ENDIF",
            "IF THIS.EnableDisableOnInit",
            "    THIS.SetAll('Enabled', .F.)",
            "ENDIF",
        ];
        assert_eq!(
            compile(&lines),
            Ok(vec![
                If(
                    HasSkipTable,
                    vec![
                        If(Eof, vec![GoBottom]),
                        Case(
                            vec![
                                (
                                    LocalEquals("start".into(), "finish".into()),
                                    vec![If(Bof, vec![GoTop])]
                                ),
                                (LocalEquals("start".into(), "previous".into()), vec![Return]),
                            ],
                            vec![If(HasActiveForm, vec![Refresh])],
                        ),
                    ],
                ),
                If(
                    EnabledOnInit,
                    vec![SetEnabled {
                        child: None,
                        enabled: false
                    }]
                ),
            ])
        );
        assert_eq!(
            compile(&["DO CASE", "CASE a=b", "RETURN", "ENDCASE"]),
            Ok(vec![Case(
                vec![(LocalEquals("a".into(), "b".into()), vec![Return])],
                vec![]
            )])
        );
    }

    #[test]
    fn compiles_only_the_allowed_else_shape() {
        assert_eq!(
            compile(&[
                "IF TYPE('THISFORM.Parent') = \"O\"",
                "* before release",
                "THISFORMSET.Release",
                "ELSE && release the form instead",
                "THISFORM.Release()",
                "ENDIF",
            ]),
            Ok(vec![IfElse(
                ParentExists,
                vec![ReleaseFormSet],
                vec![ReleaseForm]
            )])
        );
        for lines in [
            &[
                "IF EOF()",
                "THISFORMSET.Release",
                "ELSE",
                "THISFORM.Release",
                "ENDIF",
            ][..],
            &[
                "IF TYPE('THISFORM.Parent')='O'",
                "THISFORM.Release",
                "ELSE",
                "THISFORMSET.Release",
                "ENDIF",
            ][..],
            &[
                "IF TYPE('THISFORM.Parent')='O'",
                "LOCAL temp",
                "THISFORMSET.Release",
                "ELSE",
                "THISFORM.Release",
                "ENDIF",
            ][..],
        ] {
            assert!(compile(lines).is_err(), "{lines:?}");
        }
    }

    #[test]
    fn rejects_unsupported_and_malformed_lines() {
        for line in [
            "PROCEDURE Move",
            "LOCAL a b",
            "LOCAL a,",
            "GO 3",
            "SKIP",
            "SKIP +2",
            "THIS.Parent.Update(1)",
            "THIS.Child.Update()",
            "THIS.SetAll()",
            "THIS.SetAll('Visible', .T.)",
            "THIS.Button.Enabled = .T. OR .F.",
            "THIS.Button.Enabled = . T .",
            "SELECT (Other.SkipTable)",
            "RETURN .F.",
            "RETURN; GO TOP",
            "IF EOF('different')",
            "IF TYPE('THISFORM.Parent &&') = 'O'",
            "IF TYPE('THISFORM.Parent) = 'O'",
            "CASE before == after",
            "ENDIF",
            "OTHERWISE",
        ] {
            let error = compile(&["* synthetic comment", line]).unwrap_err();
            assert!(
                error.starts_with("navigation method line 2:"),
                "{line:?}: {error}"
            );
        }
        for lines in [
            &["IF EOF()", "RETURN"][..],
            &["IF EOF()", "ENDCASE"][..],
            &["DO CASE", "ENDCASE"][..],
            &["DO CASE", "CASE a = b", "RETURN"][..],
            &[
                "DO CASE",
                "CASE a = b",
                "OTHERWISE",
                "CASE c = d",
                "ENDCASE",
            ][..],
        ] {
            assert!(compile(lines).is_err(), "{lines:?}");
        }
    }

    #[test]
    fn bounds_input_and_block_depth() {
        assert!(compile(&[""; MAX_LINES]).is_ok());
        assert!(compile(&[""; MAX_LINES + 1]).is_err());
        assert!(compile(&[&" ".repeat(MAX_LINE_BYTES + 1)]).is_err());

        let mut nested = vec!["IF EOF()"; MAX_DEPTH];
        nested.extend(["ENDIF"; MAX_DEPTH]);
        assert!(compile(&nested).is_ok());
        nested.insert(0, "IF EOF()");
        nested.push("ENDIF");
        assert!(compile(&nested).is_err());
    }
}
