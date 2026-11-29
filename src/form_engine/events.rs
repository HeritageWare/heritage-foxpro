//! Extract named procedures and functions from Visual FoxPro 9.0 SP2 SCX METHODS memos.
//! The parser's implementation coverage comes from synthetic inputs.

use heritage_foxpro::{forms::method_identifier, prg::FormMethod};

const MAX_SOURCE_BYTES: usize = 4 * 1024 * 1024;
const MAX_INSTRUCTIONS: usize = 4_096;

#[derive(Debug)]
pub struct Method<'a> {
    pub declaration: usize,
    pub lines: Vec<(usize, &'a str)>,
}

impl Method<'_> {
    pub fn compile(self) -> Result<FormMethod, String> {
        let mut script = String::new();
        let mut line = self.declaration + 1;
        for (number, text) in self.lines {
            if script
                .len()
                .saturating_add(number - line)
                .saturating_add(text.len())
                >= 64 * 1024
            {
                return Err("form method source limit exceeded".into());
            }
            for _ in line..number {
                script.push('\n');
            }
            script.push_str(text);
            script.push('\n');
            line = number + 1;
        }
        FormMethod::compile(script).map_err(|error| error.to_string())
    }
}

pub fn method<'a>(source: &'a str, event: &str) -> Result<Option<Method<'a>>, String> {
    if source.len() > MAX_SOURCE_BYTES {
        return Err(format!("METHODS exceeds the {MAX_SOURCE_BYTES}-byte limit"));
    }
    if !method_identifier(event) {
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
        let procedure = first.eq_ignore_ascii_case("PROCEDURE");
        let function = first.eq_ignore_ascii_case("FUNCTION");
        if procedure || function {
            if let Some((_, end, _)) = active {
                return Err(error(&format!("expected {end} before the next {first}")));
            }
            let mut rest = rest.trim_ascii_start();
            let name = take_method_name(&mut rest)
                .ok_or_else(|| error("expected a method declaration followed by an identifier"))?;
            let selected = name.eq_ignore_ascii_case(event);
            if !(rest.is_empty() || rest.starts_with("&&") || !selected && rest.starts_with('(')) {
                return Err(error(
                    "expected a method declaration followed by a single identifier",
                ));
            }
            if selected && instructions.is_some() {
                return Err(error("duplicate event handler"));
            }
            let end = if procedure { "ENDPROC" } else { "ENDFUNC" };
            active = Some((line_number, end, selected.then(Vec::new)));
        } else if first.eq_ignore_ascii_case("ENDPROC") || first.eq_ignore_ascii_case("ENDFUNC") {
            match active.take() {
                Some((declaration, end, body))
                    if first.eq_ignore_ascii_case(end)
                        && (rest.is_empty() || rest.trim_ascii_start().starts_with("&&")) =>
                {
                    if let Some(lines) = body {
                        instructions = Some(Method { declaration, lines });
                    }
                }
                _ => {
                    return Err(error(&format!(
                        "expected a standalone {first} inside a matching method"
                    )));
                }
            }
        } else if let Some((_, _, body)) = &mut active {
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
    if let Some((line_number, end, _)) = active {
        return Err(format!(
            "METHODS line {line_number}: stored method is missing {end}"
        ));
    }
    Ok(instructions)
}

fn take_method_name<'a>(rest: &mut &'a str) -> Option<&'a str> {
    let first = *rest.as_bytes().first()?;
    if !(first.is_ascii_alphabetic() || first == b'_') {
        return None;
    }
    let end = rest
        .bytes()
        .position(|byte| !(byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.')))
        .unwrap_or(rest.len());
    let (name, suffix) = rest.split_at(end);
    *rest = suffix.trim_ascii_start();
    method_identifier(name).then_some(name)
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
        let selected = method(source, "InteractiveChange").unwrap().unwrap();
        assert_eq!(selected.lines.len(), 6);
        assert_eq!(selected.lines[1].1, "THIS.AddItem(\"café\")");
        assert!(selected.compile().is_ok());
        assert!(
            method("PROCEDURE Init\nENDPROC", "Click")
                .unwrap()
                .is_none()
        );
        assert!(
            method("PROCEDURE Click\nENDPROC", "Click")
                .unwrap()
                .unwrap()
                .lines
                .is_empty()
        );
    }

    #[test]
    fn rejects_unsupported_statements_in_the_selected_handler() {
        for line in [
            "UnsupportedCall()",
            "THIS.AddItem([unterminated)",
            "THISFORM.Target.Value = EVAL(THIS.Value) trailing",
            "THISFORM.é.Value = EVAL(THIS.Value)",
        ] {
            let source = format!("PROCEDURE Click\r\n{line}\r\nENDPROC");
            let selected = method(&source, "Click").unwrap().unwrap();
            assert!(
                FormMethod::compile(selected.lines[0].1.into()).is_err(),
                "{line}"
            );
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
            let error = method(source, "Click").unwrap_err();
            assert!(error.contains(expected), "{source}: {error}");
        }
    }

    #[test]
    fn enforces_source_and_instruction_bounds() {
        let oversized = " ".repeat(MAX_SOURCE_BYTES + 1);
        assert!(
            method(&oversized, "Click")
                .unwrap_err()
                .contains("byte limit")
        );

        let body = "THIS.ListIndex = 1\n".repeat(MAX_INSTRUCTIONS + 1);
        let error = method(&format!("PROCEDURE Click\n{body}ENDPROC"), "Click").unwrap_err();
        assert!(error.contains("instruction limit"));
    }
}
