//! Restricted event statements in Visual FoxPro 9.0 SP2 SCX METHODS memos.
//! The parser's implementation coverage comes from synthetic inputs.

const MAX_SOURCE_BYTES: usize = 4 * 1024 * 1024;
const MAX_INSTRUCTIONS: usize = 4_096;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Instruction {
    AddItem(String),
    ListIndex(usize),
    /// Ask the host to copy a restricted literal from the current control.
    /// The target name retains its spelling from the memo.
    CopyLiteralValue {
        control: String,
    },
}

/// Compile one named procedure from a METHODS memo.
///
/// Other procedure bodies are skipped. An empty handler returns an empty
/// instruction list, and a missing handler returns `None`.
pub fn handler(source: &str, event: &str) -> Result<Option<Vec<Instruction>>, String> {
    body(source, event)?
        .map(|lines| {
            lines
                .into_iter()
                .map(|(number, line)| {
                    statement(line).map_err(|error| format!("METHODS line {number}: {error}"))
                })
                .collect()
        })
        .transpose()
}

pub fn body<'a>(source: &'a str, event: &str) -> Result<Option<Vec<(usize, &'a str)>>, String> {
    Ok(method(source, event)?.map(|method| method.lines))
}

pub struct Method<'a> {
    pub declaration: usize,
    pub lines: Vec<(usize, &'a str)>,
}

pub fn method<'a>(source: &'a str, event: &str) -> Result<Option<Method<'a>>, String> {
    if source.len() > MAX_SOURCE_BYTES {
        return Err(format!("METHODS exceeds the {MAX_SOURCE_BYTES}-byte limit"));
    }
    let mut event_name = event;
    if take_identifier(&mut event_name) != Some(event) {
        return Err("event name must be an ASCII identifier".into());
    }

    let mut active = None;
    let mut instructions = None;
    // Memo text may use CRLF, LF, or CR line endings.
    let lines = source
        .split('\n')
        .flat_map(|line| line.strip_suffix('\r').unwrap_or(line).split('\r'));
    for (index, line) in lines.enumerate() {
        let line_number = index + 1;
        let line = line.trim_ascii();
        let (first, rest) = line
            .split_once(|ch: char| ch.is_ascii_whitespace())
            .unwrap_or((line, ""));
        if line.is_empty()
            || line.starts_with('*')
            || line.starts_with("&&")
            || first.eq_ignore_ascii_case("NOTE")
        {
            continue;
        }

        let error = |reason: &str| format!("METHODS line {line_number}: {reason}");
        if first.eq_ignore_ascii_case("PROCEDURE") {
            if active.is_some() {
                return Err(error("expected ENDPROC before the next PROCEDURE"));
            }
            let mut rest = rest.trim_ascii_start();
            let name = take_identifier(&mut rest)
                .filter(|_| rest.is_empty())
                .ok_or_else(|| error("expected PROCEDURE followed by a single identifier"))?;
            let selected = name.eq_ignore_ascii_case(event);
            if selected && instructions.is_some() {
                return Err(error("duplicate event handler"));
            }
            active = Some((line_number, selected.then(Vec::new)));
        } else if first.eq_ignore_ascii_case("ENDPROC") {
            match active.take() {
                Some((declaration, body)) if rest.is_empty() => {
                    if let Some(lines) = body {
                        instructions = Some(Method { declaration, lines });
                    }
                }
                _ => return Err(error("expected a standalone ENDPROC inside a procedure")),
            }
        } else if let Some((_, body)) = &mut active {
            if let Some(instructions) = body {
                if instructions.len() == MAX_INSTRUCTIONS {
                    return Err(error("event handler exceeds the instruction limit"));
                }
                instructions.push((line_number, line));
            }
        } else {
            return Err(error("expected a PROCEDURE declaration"));
        }
    }
    if let Some((line_number, _)) = active {
        return Err(format!(
            "METHODS line {line_number}: PROCEDURE is missing ENDPROC"
        ));
    }
    Ok(instructions)
}

fn statement(mut rest: &str) -> Result<Instruction, &'static str> {
    const UNSUPPORTED: &str = "unsupported event statement";
    let object = take_identifier(&mut rest).ok_or(UNSUPPORTED)?;
    take_symbol(&mut rest, '.').ok_or(UNSUPPORTED)?;
    let member = take_identifier(&mut rest).ok_or(UNSUPPORTED)?;

    if object.eq_ignore_ascii_case("THIS") {
        if member.eq_ignore_ascii_case("AddItem") {
            const EXPECTED: &str = "expected THIS.AddItem with one quoted or bracketed literal";
            take_symbol(&mut rest, '(').ok_or(EXPECTED)?;
            let close = match rest.as_bytes().first() {
                Some(b'\'') => '\'',
                Some(b'"') => '"',
                Some(b'[') => ']',
                _ => return Err(EXPECTED),
            };
            let (value, suffix) = rest[1..]
                .split_once(close)
                .ok_or("unterminated AddItem literal")?;
            rest = suffix.trim_ascii_start();
            take_symbol(&mut rest, ')')
                .filter(|_| rest.is_empty())
                .ok_or(EXPECTED)?;
            return Ok(Instruction::AddItem(value.to_owned()));
        }
        if member.eq_ignore_ascii_case("ListIndex") {
            const EXPECTED: &str = "expected THIS.ListIndex = a positive decimal integer";
            take_symbol(&mut rest, '=').ok_or(EXPECTED)?;
            if rest.is_empty() || !rest.bytes().all(|byte| byte.is_ascii_digit()) {
                return Err(EXPECTED);
            }
            let index = rest
                .parse::<usize>()
                .map_err(|_| "ListIndex is out of range")?;
            if index == 0 {
                return Err(EXPECTED);
            }
            return Ok(Instruction::ListIndex(index));
        }
    }

    if object.eq_ignore_ascii_case("THISFORM") {
        const EXPECTED: &str = "expected THISFORM.<control>.Value = EVAL(THIS.Value)";
        take_symbol(&mut rest, '.').ok_or(EXPECTED)?;
        take_keyword(&mut rest, "Value").ok_or(EXPECTED)?;
        take_symbol(&mut rest, '=').ok_or(EXPECTED)?;
        take_keyword(&mut rest, "EVAL").ok_or(EXPECTED)?;
        take_symbol(&mut rest, '(').ok_or(EXPECTED)?;
        take_keyword(&mut rest, "THIS").ok_or(EXPECTED)?;
        take_symbol(&mut rest, '.').ok_or(EXPECTED)?;
        take_keyword(&mut rest, "Value").ok_or(EXPECTED)?;
        take_symbol(&mut rest, ')')
            .filter(|_| rest.is_empty())
            .ok_or(EXPECTED)?;
        return Ok(Instruction::CopyLiteralValue {
            control: member.to_owned(),
        });
    }
    Err(UNSUPPORTED)
}

fn take_identifier<'a>(rest: &mut &'a str) -> Option<&'a str> {
    let first = *rest.as_bytes().first()?;
    if !(first.is_ascii_alphabetic() || first == b'_') {
        return None;
    }
    let end = rest
        .bytes()
        .position(|byte| !(byte.is_ascii_alphanumeric() || byte == b'_'))
        .unwrap_or(rest.len());
    let (name, suffix) = rest.split_at(end);
    *rest = suffix.trim_ascii_start();
    Some(name)
}

fn take_keyword(rest: &mut &str, keyword: &str) -> Option<()> {
    take_identifier(rest)
        .is_some_and(|word| word.eq_ignore_ascii_case(keyword))
        .then_some(())
}

fn take_symbol(rest: &mut &str, symbol: char) -> Option<()> {
    *rest = rest.strip_prefix(symbol)?.trim_ascii_start();
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compiles_only_the_selected_procedure() {
        let source = concat!(
            "PROCEDURE Init\r\n",
            "    UnsupportedCall()\r\n",
            "ENDPROC\r\n",
            "  pRoCeDuRe InTeRaCtIvEcHaNgE\r",
            "    * Comment\r",
            "    && Comment\n",
            "    NOTE Comment\n",
            "\n",
            "    ThIs . AddItem ( 'a\"b' )\r\n",
            "    THIS.AddItem(\"café\")\r\n",
            "    THIS.AddItem([d'\")&&])\r\n",
            "    THIS.AddItem([])\r\n",
            "    THIS.ListIndex = 02\r\n",
            "    thisFORM._Target2.value = EvAl( this . Value )\r\n",
            "  eNdPrOc",
        );
        assert_eq!(
            handler(source, "InteractiveChange"),
            Ok(Some(vec![
                Instruction::AddItem("a\"b".into()),
                Instruction::AddItem("café".into()),
                Instruction::AddItem("d'\")&&".into()),
                Instruction::AddItem(String::new()),
                Instruction::ListIndex(2),
                Instruction::CopyLiteralValue {
                    control: "_Target2".into()
                },
            ])),
        );
        assert_eq!(handler(source, "Click"), Ok(None));
        assert_eq!(
            handler("PROCEDURE Click\nENDPROC", "Click"),
            Ok(Some(vec![]))
        );
    }

    #[test]
    fn rejects_unsupported_statements_in_the_selected_handler() {
        for line in [
            "UnsupportedCall()",
            "THIS.AddItem('a' + 'b')",
            "THIS.AddItem('a', 2)",
            "THIS.AddItem([unterminated)",
            "THIS.AddItem('a') && inline comment",
            "THIS.ListIndex = 0",
            "THIS.ListIndex = -1",
            "THIS.ListIndex = 1 + 2",
            "THISFORM.Target.Value = EVAL(THIS.Value + 'x')",
            "THISFORM.Target.Value = EVAL(THIS.Value) trailing",
            "THISFORM.é.Value = EVAL(THIS.Value)",
        ] {
            let error =
                handler(&format!("PROCEDURE Click\r\n{line}\r\nENDPROC"), "Click").unwrap_err();
            assert!(error.starts_with("METHODS line 2: "), "{line}: {error}");
        }
    }

    #[test]
    fn requires_balanced_procedures_and_unique_selected_handler() {
        for (source, expected) in [
            ("ENDPROC", "standalone ENDPROC"),
            ("PROCEDURE Click", "missing ENDPROC"),
            (
                "PROCEDURE Init\nPROCEDURE Click\nENDPROC",
                "before the next PROCEDURE",
            ),
            ("PROCEDURE Click extra\nENDPROC", "single identifier"),
            (
                "PROCEDURE Click\nENDPROC\nPROCEDURE CLICK\nENDPROC",
                "duplicate",
            ),
        ] {
            let error = handler(source, "Click").unwrap_err();
            assert!(error.contains(expected), "{source}: {error}");
        }
    }

    #[test]
    fn enforces_source_instruction_and_index_bounds() {
        let oversized = " ".repeat(MAX_SOURCE_BYTES + 1);
        assert!(
            handler(&oversized, "Click")
                .unwrap_err()
                .contains("byte limit")
        );

        let body = "THIS.ListIndex = 1\n".repeat(MAX_INSTRUCTIONS + 1);
        let error = handler(&format!("PROCEDURE Click\n{body}ENDPROC"), "Click").unwrap_err();
        assert!(error.contains("instruction limit"));

        let error = handler(
            &format!("PROCEDURE Click\nTHIS.ListIndex = {}0\nENDPROC", usize::MAX),
            "Click",
        )
        .unwrap_err();
        assert!(error.contains("out of range"));
    }
}
