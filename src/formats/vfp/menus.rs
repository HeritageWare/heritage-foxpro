//! Read and update the flat menu-pad profile of VFP MNX/MNT files.

use crate::dbf::{self, Editor, Table};
use crate::text::encode_windows_1252;

use super::artifact::text;

const MAX_ITEMS: usize = 256;
const MAX_VALUE: usize = 4096;

#[derive(Clone, Debug)]
pub struct Item {
    pub prompt: String,
    pub result_kind: String,
    pub command: String,
    pub shortcut: String,
}

pub fn starter_items() -> Vec<Item> {
    vec![Item {
        prompt: "File".into(),
        result_kind: "Command".into(),
        command: "QUIT".into(),
        shortcut: String::new(),
    }]
}

pub fn parse(bytes: &[u8], memo: &[u8]) -> Result<Vec<Item>, String> {
    let table = Table::parse(bytes).map_err(|err| err.to_string())?;
    let mut items = Vec::new();
    for (_, row, prompt) in item_rows(&table, memo)? {
        let mut command = text(&table, &row, memo, "COMMAND")?;
        let mut result_kind = "Command";
        if command.is_empty() {
            command = text(&table, &row, memo, "PROCEDURE")?;
            if !command.is_empty() {
                result_kind = "Procedure";
            } else {
                command = text(&table, &row, memo, "RESNAME")?;
                result_kind = if command.is_empty() {
                    "None"
                } else {
                    "Submenu"
                };
            }
        }
        let mut shortcut = text(&table, &row, memo, "KEYNAME")?;
        if shortcut.is_empty() {
            shortcut = text(&table, &row, memo, "KEYLABEL")?;
        }
        if command.len() > MAX_VALUE || shortcut.len() > 32 {
            return Err("Menu action or shortcut exceeds the size limit.".into());
        }
        items.push(Item {
            prompt,
            result_kind: result_kind.into(),
            command,
            shortcut,
        });
    }
    Ok(items)
}

/// Read saved search text together with its physical memo field location.
pub fn references(bytes: &[u8], memo: &[u8]) -> Result<Vec<(usize, String, String)>, String> {
    let table = Table::parse(bytes).map_err(|error| error.to_string())?;
    if table.record_count > 8192 {
        return Err("Menu record limit exceeded.".into());
    }
    let mut output = Vec::new();
    let mut remaining = 4 * 1024 * 1024usize;
    for (index, row) in table.records().enumerate().filter(|(_, row)| !row.deleted) {
        for field in ["PROMPT", "COMMAND", "PROCEDURE"] {
            let value = text(&table, &row, memo, field)?;
            if value.is_empty() {
                continue;
            }
            remaining = remaining
                .checked_sub(value.len())
                .ok_or("Menu text limit exceeded.")?;
            output.push((index, field.to_owned(), value));
        }
    }
    Ok(output)
}

fn item_rows<'a>(
    table: &'a Table<'_>,
    memo: &[u8],
) -> Result<Vec<(usize, crate::dbf::Record<'a>, String)>, String> {
    let mut items = Vec::new();
    if table.record_count > 8192 {
        return Err("Menu record limit exceeded.".into());
    }
    for (index, row) in table.records().enumerate().filter(|(_, row)| !row.deleted) {
        let platform = text(table, &row, memo, "PLATFORM")?;
        if !platform.is_empty()
            && !platform.eq_ignore_ascii_case("WINDOWS")
            && !platform.eq_ignore_ascii_case("ALL")
        {
            continue;
        }
        let prompt = text(table, &row, memo, "PROMPT")?;
        if prompt.trim().is_empty() {
            continue;
        }
        if items.len() == MAX_ITEMS || prompt.len() > MAX_VALUE {
            return Err("Menu item limit exceeded.".into());
        }
        items.push((index, row, prompt));
    }
    Ok(items)
}

pub fn starter() -> Result<(Vec<u8>, Vec<u8>), String> {
    let mut columns = vec![
        ("PLATFORM", b'C', 8, 0),
        ("UNIQUEID", b'C', 10, 0),
        ("TIMESTAMP", b'N', 10, 0),
        ("OBJTYPE", b'N', 2, 0),
        ("OBJCODE", b'N', 3, 0),
        ("ITEMNUM", b'N', 5, 0),
        ("NUMITEMS", b'N', 5, 0),
    ];
    columns.extend(
        [
            "NAME",
            "PROMPT",
            "COMMAND",
            "PROCEDURE",
            "RESNAME",
            "KEYNAME",
            "KEYLABEL",
            "MESSAGE",
            "SKIPFOR",
            "SETUP",
            "CLEANUP",
            "LEVELNAME",
            "COMMENT",
            "SYSRES",
        ]
        .map(|name| (name, b'M', 4, 0)),
    );
    let (table, memo) = dbf::create(&columns)?;
    let mut editor = Editor::new(table)?;
    let row = editor.append_blank()?;
    editor.set(row, "PLATFORM", b"WINDOWS", false)?;
    editor.set(row, "OBJTYPE", b"1", true)?;
    editor.set(row, "OBJCODE", b"22", true)?;
    update(
        &editor.finish(),
        &memo.ok_or("Missing menu memo file.")?,
        &starter_items(),
    )
}

pub fn update(bytes: &[u8], memo: &[u8], items: &[Item]) -> Result<(Vec<u8>, Vec<u8>), String> {
    validate(items)?;
    let table = Table::parse(bytes).map_err(|err| err.to_string())?;
    if !matches!(table.code_page_mark, 0 | 3) || table.table_flags & 1 != 0 {
        return Err("Menu editing requires a Windows-1252 menu without a structural index.".into());
    }
    let mut editor = Editor::new(bytes.to_vec())?;
    editor.field("PROMPT")?;
    let rows = item_rows(&table, memo)?;
    let mut memo = memo.to_vec();
    for (index, item) in items.iter().enumerate() {
        let row = if let Some((row, ..)) = rows.get(index) {
            *row
        } else {
            let row = editor.append_blank()?;
            for (name, value, right) in [
                ("PLATFORM", "WINDOWS".to_owned(), false),
                ("OBJTYPE", "2".to_owned(), true),
                ("OBJCODE", "0".to_owned(), true),
                ("ITEMNUM", (index + 1).to_string(), true),
                ("UNIQUEID", format!("PAD{:07}", index + 1), false),
            ] {
                if editor.field(name).is_ok() {
                    editor.set(row, name, value.as_bytes(), right)?;
                }
            }
            row
        };
        let result = item.result_kind.as_str();
        let command = |kind| {
            if result == kind {
                item.command.as_str()
            } else {
                ""
            }
        };
        for (name, value) in [
            ("PROMPT", item.prompt.as_str()),
            ("COMMAND", command("Command")),
            ("PROCEDURE", command("Procedure")),
            ("RESNAME", command("Submenu")),
            ("KEYNAME", item.shortcut.as_str()),
            ("KEYLABEL", item.shortcut.as_str()),
        ] {
            if let Ok(field) = editor.field(name) {
                let value = encode_windows_1252(value).ok_or("Menu text requires Windows-1252.")?;
                if field.kind == b'M' {
                    let pointer = if value.is_empty() {
                        [0; 4]
                    } else {
                        dbf::append_memo(&mut memo, &value)?
                    };
                    editor.set(row, name, &pointer, false)?;
                } else if field.kind == b'C' {
                    editor.set(row, name, &value, false)?;
                } else {
                    return Err(format!("Invalid menu field {name}."));
                }
            } else if !value.is_empty()
                && name != "KEYLABEL"
                && (name != "KEYNAME" || editor.field("KEYLABEL").is_err())
            {
                return Err(format!("Menu does not contain the {name} field."));
            }
        }
    }
    for (row, ..) in rows.into_iter().skip(items.len()) {
        editor.mark(row, true)?;
    }
    Ok((editor.finish(), memo))
}

pub fn generate(items: &[Item]) -> Result<String, String> {
    use std::fmt::Write as _;
    validate(items)?;
    let mut source = String::from("DEFINE MENU _MSYSMENU BAR\r\n");
    let mut procedures = String::new();
    for (index, item) in items.iter().enumerate() {
        let pad = format!("HWPad{}", index + 1);
        let prompt = item.prompt.replace('"', "\"\"");
        write!(source, "DEFINE PAD {pad} OF _MSYSMENU PROMPT \"{prompt}\"").expect("string write");
        if !item.shortcut.is_empty() {
            let key = item.shortcut.to_ascii_uppercase();
            write!(source, " KEY {key}, \"{}\"", item.shortcut).expect("string write");
        }
        source.push_str("\r\n");
        let command = &item.command;
        match item.result_kind.as_str() {
            "Command" if !command.is_empty() => {
                write!(source, "ON SELECTION PAD {pad} OF _MSYSMENU {command}\r\n")
                    .expect("string write");
            }
            "Procedure" if !command.is_empty() => {
                write!(
                    source,
                    "ON SELECTION PAD {pad} OF _MSYSMENU DO {pad}Action\r\n"
                )
                .expect("string write");
                write!(
                    procedures,
                    "\r\nPROCEDURE {pad}Action\r\n{command}\r\nENDPROC\r\n"
                )
                .expect("string write");
            }
            "Submenu" if !command.is_empty() => {
                write!(source, "DEFINE POPUP {command} MARGIN RELATIVE\r\nON PAD {pad} OF _MSYSMENU ACTIVATE POPUP {command}\r\n").expect("string write");
            }
            _ => {}
        }
    }
    source.push_str("ACTIVATE MENU _MSYSMENU NOWAIT\r\n");
    source.push_str(&procedures);
    Ok(source)
}

fn validate(items: &[Item]) -> Result<(), String> {
    if items.len() > MAX_ITEMS {
        return Err("Menu item limit exceeded.".into());
    }
    for item in items {
        let single_line =
            |value: &str| value.len() <= MAX_VALUE && !value.chars().any(char::is_control);
        if item.prompt.trim().is_empty()
            || !single_line(&item.prompt)
            || !single_line(&item.command)
            || item.shortcut.len() > 32
            || !item
                .shortcut
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'-'))
            || !matches!(
                item.result_kind.as_str(),
                "Command" | "Procedure" | "Submenu" | "None"
            )
            || item.result_kind == "Submenu"
                && !item.command.is_empty()
                && !super::forms::method_identifier(&item.command)
        {
            return Err("Invalid menu item.".into());
        }
    }
    Ok(())
}
