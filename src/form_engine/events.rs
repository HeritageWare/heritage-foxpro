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
    pub fn compile(self, include_file: &str, formset: bool) -> Result<FormMethod, String> {
        let mut script = String::new();
        if !include_file.is_empty()
            && !self
                .lines
                .iter()
                .any(|(_, text)| includes(text, include_file))
        {
            if include_file.contains('"') || include_file.chars().any(char::is_control) {
                return Err("invalid form include file name".into());
            }
            script.push_str(&format!("#INCLUDE \"{include_file}\"\n"));
        }
        if formset {
            // The shared PRG executor resolves both keywords to the primary form.
            script.push_str("#DEFINE THISFORMSET THISFORM.Parent\n");
        }
        let mut line = self.declaration + 1;
        let mut text_block = false;
        for (number, text) in self.lines {
            let (code, _) = text.split_once("&&").unwrap_or((text, ""));
            let code = code.trim_ascii_end();
            let mut words = code.split_ascii_whitespace();
            let verb = words.next().unwrap_or("");
            let text = if text_block {
                text_block = !code.eq_ignore_ascii_case("ENDTEXT");
                text
            } else if formset
                && verb.eq_ignore_ascii_case("RELEASE")
                && words
                    .next()
                    .is_some_and(|word| word.eq_ignore_ascii_case("THISFORMSET"))
                && words.next().is_none()
            {
                "RELEASE THISFORM"
            } else {
                text_block = verb.eq_ignore_ascii_case("TEXT")
                    && !words.next().is_some_and(|word| word.starts_with('='));
                text
            };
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

fn includes(line: &str, include_file: &str) -> bool {
    let Some(directive) = line.trim_ascii_start().strip_prefix('#') else {
        return false;
    };
    let Some((command, args)) = directive.trim_ascii_start().split_once(char::is_whitespace) else {
        return false;
    };
    if !command.eq_ignore_ascii_case("include") {
        return false;
    }
    let args = args.trim_ascii_start();
    let path = match args.as_bytes().first() {
        Some(b'"' | b'\'') => args[1..].split_once(char::from(args.as_bytes()[0])),
        Some(b'[') => args[1..].split_once(']'),
        _ => Some(args.split_once("&&").unwrap_or((args, ""))),
    };
    path.is_some_and(|(path, _)| {
        path.trim_ascii_end()
            .replace('\\', "/")
            .eq_ignore_ascii_case(&include_file.replace('\\', "/"))
    })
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
        assert!(selected.compile("", false).is_ok());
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
