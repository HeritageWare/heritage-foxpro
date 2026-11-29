//! Scoped structure and menu designer edits using staged VFP files.

use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};

use heritage_foxpro::data_session::DataSession;
use heritage_foxpro::{dbf, menus, text::encode_windows_1252};

use super::paths::{MAX_DBF_BYTES, read_input, scoped_path};
use super::publication::{StagedFile, lock_for_write};

const MAX_MENU_FILE: usize = 32 * 1024 * 1024;

pub(crate) fn structure(path: &Path) -> Result<Vec<dbf::ColumnSpec>, Box<dyn Error>> {
    let bytes = read_input(path, MAX_DBF_BYTES)?;
    Ok(dbf::Table::parse(&bytes)?
        .fields
        .iter()
        .map(dbf::ColumnSpec::from)
        .collect())
}

pub(crate) fn save_structure(
    path: &Path,
    relative: &str,
    columns: &[dbf::ColumnSpec],
    data: &DataSession,
) -> Result<Vec<dbf::ColumnSpec>, Box<dyn Error>> {
    if columns
        .iter()
        .any(|column| !matches!(column.kind, b'C' | b'N' | b'L' | b'D' | b'M' | b'I' | b'Y'))
    {
        return Err("Expected field type C, N, L, D, M, I or Y.".into());
    }
    data.rewrite_structure(path, relative, columns)?;
    structure(path)
}

pub(crate) fn open_menu(root: &Path, path: &Path) -> Result<Vec<menus::Item>, Box<dyn Error>> {
    let bytes = read_input(path, MAX_MENU_FILE)?;
    if bytes.is_empty() {
        return Ok(menus::starter_items());
    }
    let memo = existing_sibling(root, path, "mnt")?
        .map(|file| read_input(&file, MAX_MENU_FILE))
        .transpose()?
        .unwrap_or_default();
    let items = menus::parse(&bytes, &memo)?;
    Ok(if items.is_empty() {
        menus::starter_items()
    } else {
        items
    })
}

pub(crate) fn save_menu(
    root: &Path,
    path: &Path,
    items: &[menus::Item],
) -> Result<(PathBuf, String), Box<dyn Error>> {
    let text = menus::generate(items)?;
    let mpr_bytes = encode_windows_1252(&text).ok_or("Menu source requires Windows-1252.")?;
    let directory = path.parent().ok_or("Missing menu directory.")?;
    let _lock = lock_for_write(directory, ".heritage-foxpro-designer.lock")?;
    if scoped_path(path, Some(root))? != path || !path.symlink_metadata()?.is_file() {
        return Err("Menu file moved before saving.".into());
    }
    let prior_table = read_input(path, MAX_MENU_FILE)?;
    let memo = existing_sibling(root, path, "mnt")?;
    let prior_memo = memo
        .as_ref()
        .map(|file| read_input(file, MAX_MENU_FILE))
        .transpose()?;
    let (table, updated_memo) = if prior_table.is_empty() {
        let (table, memo) = menus::starter()?;
        menus::update(&table, &memo, items)?
    } else {
        menus::update(
            &prior_table,
            prior_memo.as_deref().unwrap_or_default(),
            items,
        )?
    };
    if updated_memo.len() > MAX_MENU_FILE {
        return Err("Menu memo size limit exceeded.".into());
    }
    let target = existing_sibling(root, path, "mpr")?.unwrap_or_else(|| path.with_extension("mpr"));
    let mpr_stage = stage(&target, &mpr_bytes)?;
    let table_stage = stage(path, &table)?;
    let table_backup = stage(path, &prior_table)?;
    let memo_path = memo.unwrap_or_else(|| path.with_extension("mnt"));
    let memo_changed = updated_memo != prior_memo.as_deref().unwrap_or_default();
    let memo_stage = memo_changed
        .then(|| stage(&memo_path, &updated_memo))
        .transpose()?;
    let memo_backup = if memo_changed {
        prior_memo
            .as_ref()
            .map(|bytes| stage(&memo_path, bytes))
            .transpose()?
    } else {
        None
    };

    if let Some(staged) = &memo_stage {
        install(staged, &memo_path, prior_memo.is_some())?;
    }
    let mut table_installed = false;
    let result = (|| {
        fs::rename(&table_stage.0, path)?;
        table_installed = true;
        install(&mpr_stage, &target, target.exists())
    })();
    if let Err(error) = result {
        if table_installed {
            fs::rename(&table_backup.0, path)?;
        }
        if memo_stage.is_some() {
            if let Some(backup) = memo_backup {
                fs::rename(&backup.0, &memo_path)?;
            } else {
                fs::remove_file(&memo_path)?;
            }
        }
        return Err(error.into());
    }
    Ok((target, text))
}

fn existing_sibling(
    root: &Path,
    path: &Path,
    extension: &str,
) -> Result<Option<PathBuf>, Box<dyn Error>> {
    let target = path.with_extension(extension);
    let name = target.file_name().ok_or("Missing designer file name.")?;
    let directory = target.parent().ok_or("Missing designer directory.")?;
    let mut found = None;
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        if entry
            .file_name()
            .to_string_lossy()
            .eq_ignore_ascii_case(&name.to_string_lossy())
        {
            if found.is_some() || !entry.file_type()?.is_file() {
                return Err("Expected a single regular designer file.".into());
            }
            found = Some(scoped_path(&entry.path(), Some(root))?);
        }
    }
    Ok(found)
}

fn stage(path: &Path, bytes: &[u8]) -> std::io::Result<StagedFile> {
    let parent = path
        .parent()
        .ok_or_else(|| std::io::Error::other("Missing designer directory."))?;
    let permissions = match path.symlink_metadata() {
        Ok(meta) if meta.is_file() => Some(meta.permissions()),
        Ok(_) => return Err(std::io::Error::other("Expected a regular designer file.")),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
        Err(err) => return Err(err),
    };
    StagedFile::write(parent, bytes, permissions)
}

fn install(staged: &StagedFile, target: &Path, exists: bool) -> std::io::Result<()> {
    if exists {
        fs::rename(&staged.0, target)
    } else {
        fs::hard_link(&staged.0, target)
    }
}

pub(crate) fn open_query(path: &Path) -> Result<String, Box<dyn Error>> {
    Ok(super::source_editor::decode_source(&read_input(
        path,
        super::program::MAX_PRG_BYTES,
    )?)?)
}

pub(crate) fn save_query(root: &Path, path: &Path, source: &str) -> Result<(), Box<dyn Error>> {
    let directory = path.parent().ok_or("Missing query directory.")?;
    let _lock = lock_for_write(directory, ".heritage-foxpro-designer.lock")?;
    if scoped_path(path, Some(root))? != path || !path.symlink_metadata()?.is_file() {
        return Err("Query file moved before saving.".into());
    }
    let old = read_input(path, super::program::MAX_PRG_BYTES)?;
    let bytes = if old.starts_with(b"\xef\xbb\xbf") {
        [b"\xef\xbb\xbf".as_slice(), source.as_bytes()].concat()
    } else {
        encode_windows_1252(source).ok_or("Query source requires Windows-1252.")?
    };
    install(&stage(path, &bytes)?, path, true)?;
    Ok(())
}

pub(crate) fn query_statement(source: &str) -> String {
    let mut statement = String::with_capacity(source.len());
    for line in source.split(['\r', '\n']) {
        let line = line.trim();
        let first = line.split_ascii_whitespace().next().unwrap_or_default();
        if line.starts_with('*') || first.eq_ignore_ascii_case("NOTE") {
            continue;
        }
        let end = query_comment(line);
        let code = line[..end].trim_end();
        if !code.is_empty() {
            if !statement.is_empty() {
                statement.push(' ');
            }
            statement.push_str(code.strip_suffix(';').unwrap_or(code).trim_end());
        }
    }
    statement
}

fn query_comment(line: &str) -> usize {
    let mut bytes = line.bytes().enumerate().peekable();
    let mut quote = None;
    while let Some((index, byte)) = bytes.next() {
        match (quote, byte) {
            (Some(active), byte) if active == byte => {
                if bytes.peek().is_some_and(|(_, next)| *next == active) {
                    bytes.next();
                } else {
                    quote = None;
                }
            }
            (None, b'\'' | b'"') => quote = Some(byte),
            (None, b'[') => quote = Some(b']'),
            (None, b'&' | b'-') if bytes.peek().is_some_and(|(_, next)| *next == byte) => {
                return index;
            }
            _ => {}
        }
    }
    line.len()
}

#[derive(Default)]
pub(crate) struct QueryLayout<'a> {
    pub(crate) tables: Vec<&'a str>,
    pub(crate) fields: Vec<&'a str>,
    pub(crate) filter: &'a str,
    pub(crate) order_by: &'a str,
    pub(crate) distinct: bool,
    pub(crate) into: &'a str,
}

pub(crate) fn query_layout(source: &str) -> QueryLayout<'_> {
    let tokens = query_tokens(source);
    let Some(select) = tokens
        .iter()
        .position(|token| token.0.eq_ignore_ascii_case("SELECT"))
    else {
        return QueryLayout::default();
    };
    let mut after = tokens[select].2;
    let tokens = &tokens[select + 1..];
    let distinct = tokens
        .first()
        .is_some_and(|token| token.0.eq_ignore_ascii_case("DISTINCT"));
    let mut layout = QueryLayout {
        distinct,
        ..QueryLayout::default()
    };
    let mut clause = "SELECT";
    if distinct {
        after = tokens[0].2;
    }
    let mut table_start = after;
    let mut tables = Vec::new();
    let mut in_join_condition = false;
    let mut skip_by = false;
    for (index, &(word, start, end)) in tokens.iter().enumerate().skip(usize::from(distinct)) {
        if skip_by {
            after = end;
            skip_by = false;
            continue;
        }
        let upper = word.to_ascii_uppercase();
        let text = source[after..start].trim();
        let ordered = matches!(upper.as_str(), "ORDER" | "GROUP")
            && tokens
                .get(index + 1)
                .is_some_and(|token| token.0.eq_ignore_ascii_case("BY"));
        let next_clause = matches!(
            upper.as_str(),
            "FROM" | "WHERE" | "INTO" | "HAVING" | "UNION" | ";"
        ) || ordered;
        if clause == "FROM"
            && (next_clause
                || matches!(
                    upper.as_str(),
                    "," | "JOIN" | "ON" | "INNER" | "LEFT" | "RIGHT" | "FULL" | "CROSS"
                ))
        {
            let table = source[table_start..start].trim();
            if !in_join_condition && !table.is_empty() {
                tables.push(table);
            }
            in_join_condition = !matches!(upper.as_str(), "," | "JOIN");
            table_start = end;
        }
        if clause == "SELECT" && upper == "," {
            if !text.is_empty() {
                layout.fields.push(text);
            }
            after = end;
        }
        if next_clause {
            assign_query_clause(&mut layout, clause, text);
            clause = match upper.as_str() {
                "FROM" => "FROM",
                "WHERE" => "WHERE",
                "ORDER" => "ORDER",
                "INTO" => "INTO",
                ";" | "UNION" => {
                    layout.tables = tables;
                    return layout;
                }
                _ => "",
            };
            skip_by = ordered;
            after = end;
            table_start = end;
        }
    }
    assign_query_clause(&mut layout, clause, source[after..].trim());
    if clause == "FROM" && !in_join_condition {
        let table = source[table_start..].trim();
        if !table.is_empty() {
            tables.push(table);
        }
    }
    layout.tables = tables;
    layout
}

fn assign_query_clause<'a>(layout: &mut QueryLayout<'a>, clause: &str, text: &'a str) {
    if text.is_empty() {
        return;
    }
    match clause {
        "SELECT" => layout.fields.push(text),
        "WHERE" => layout.filter = text,
        "ORDER" => layout.order_by = text,
        "INTO" => layout.into = text,
        _ => {}
    }
}

// Clause separators are recognized only outside quoted strings and nested expressions.
fn query_tokens(source: &str) -> Vec<(&str, usize, usize)> {
    let bytes = source.as_bytes();
    let mut tokens = Vec::new();
    let mut index = 0;
    let mut depth = 0usize;
    while let Some(&byte) = bytes.get(index) {
        let start = index;
        index += 1;
        match byte {
            b'\'' | b'"' | b'[' => {
                let closing = if byte == b'[' { b']' } else { byte };
                while let Some(&byte) = bytes.get(index) {
                    index += 1;
                    if byte == closing {
                        if bytes.get(index) == Some(&closing) {
                            index += 1;
                        } else {
                            break;
                        }
                    }
                }
            }
            b'(' => depth += 1,
            b')' => depth = depth.saturating_sub(1),
            b'&' if bytes.get(index) == Some(&b'&') => {
                index += source[index..]
                    .find(['\r', '\n'])
                    .unwrap_or(bytes.len() - index);
            }
            b';' if source[index..]
                .trim_start_matches([' ', '\t'])
                .starts_with(['\r', '\n']) => {}
            b',' | b';' if depth == 0 => tokens.push((&source[start..index], start, index)),
            b if b.is_ascii_alphabetic() || b == b'_' => {
                while bytes
                    .get(index)
                    .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_')
                {
                    index += 1;
                }
                if depth == 0
                    && bytes.get(index) != Some(&b'.')
                    && start
                        .checked_sub(1)
                        .is_none_or(|previous| bytes[previous] != b'.')
                {
                    tokens.push((&source[start..index], start, index));
                }
            }
            _ => {}
        }
    }
    tokens
}

pub(crate) fn open_report(
    root: &Path,
    path: &Path,
) -> Result<heritage_foxpro::reports::Report, Box<dyn Error>> {
    let table = read_input(path, MAX_MENU_FILE)?;
    let memo = existing_sibling(root, path, "frt")?
        .map(|file| read_input(&file, MAX_MENU_FILE))
        .transpose()?
        .unwrap_or_default();
    Ok(heritage_foxpro::reports::parse(&table, &memo)?)
}

pub(crate) fn save_report(
    root: &Path,
    path: &Path,
    items: &[(
        heritage_foxpro::reports::BandKind,
        heritage_foxpro::reports::ReportObject,
    )],
) -> Result<heritage_foxpro::reports::Report, Box<dyn Error>> {
    use heritage_foxpro::reports;

    let directory = path.parent().ok_or("Missing report directory.")?;
    let _lock = lock_for_write(directory, ".heritage-foxpro-designer.lock")?;
    if scoped_path(path, Some(root))? != path || !path.symlink_metadata()?.is_file() {
        return Err("Report file moved before saving.".into());
    }
    let prior_table = read_input(path, MAX_MENU_FILE)?;
    let existing_memo = existing_sibling(root, path, "frt")?;
    let prior_memo = existing_memo
        .as_ref()
        .map(|file| read_input(file, MAX_MENU_FILE))
        .transpose()?;
    let memo_path = existing_memo.unwrap_or_else(|| path.with_extension("frt"));
    let default_memo = dbf::create(&[("EXPR", b'M', 4, 0)])?
        .1
        .ok_or("Missing report memo format.")?;
    let (table, memo) = reports::update(
        &prior_table,
        prior_memo.as_deref().unwrap_or(&default_memo),
        items,
    )?;
    if table.len() > MAX_MENU_FILE || memo.len() > MAX_MENU_FILE {
        return Err("Report exceeds the file size limit.".into());
    }
    let report = reports::parse(&table, &memo)?;
    let table_stage = stage(path, &table)?;
    let memo_stage = stage(&memo_path, &memo)?;
    let backup = prior_memo
        .as_ref()
        .map(|bytes| stage(&memo_path, bytes))
        .transpose()?;
    install(&memo_stage, &memo_path, prior_memo.is_some())?;
    if let Err(error) = install(&table_stage, path, true) {
        if let Some(backup) = &backup {
            install(backup, &memo_path, true)?;
        } else {
            fs::remove_file(&memo_path)?;
        }
        return Err(error.into());
    }
    Ok(report)
}

pub(crate) fn read_object_methods(
    root: &Path,
    path: &Path,
    kind: &str,
) -> Result<Vec<(usize, heritage_foxpro::forms::Object)>, Box<dyn Error>> {
    let table = read_input(path, MAX_MENU_FILE)?;
    let extension = if kind == "scx" { "sct" } else { "vct" };
    let memo = existing_sibling(root, path, extension)?.ok_or("Missing designer memo file.")?;
    let memo = read_input(&memo, MAX_MENU_FILE)?;
    Ok(heritage_foxpro::forms::indexed_objects(
        &table, &memo, true,
    )?)
}

pub(crate) fn charge_asset(root: &Path, primary: &Path, kind: &str, remaining: &mut u64) -> bool {
    let extension = match kind {
        "scx" => Some("sct"),
        "vcx" => Some("vct"),
        "frx" => Some("frt"),
        "mnx" => Some("mnt"),
        "prg" | "qpr" => None,
        _ => return false,
    };
    let Some(mut bytes) = primary
        .metadata()
        .ok()
        .filter(|info| info.is_file())
        .map(|info| info.len())
    else {
        return false;
    };
    if let Some(extension) = extension {
        let Ok(sidecar) = existing_sibling(root, primary, extension) else {
            return false;
        };
        if let Some(sidecar) = sidecar {
            let Ok(info) = sidecar.metadata() else {
                return false;
            };
            bytes = bytes.saturating_add(info.len());
        }
    }
    let Some(left) = remaining.checked_sub(bytes.max(1024)) else {
        return false;
    };
    *remaining = left;
    true
}

type MenuReference = (usize, String, String);

pub(crate) fn menu_references(
    root: &Path,
    path: &Path,
) -> Result<Vec<MenuReference>, Box<dyn Error>> {
    let table = read_input(path, MAX_MENU_FILE)?;
    let memo = existing_sibling(root, path, "mnt")?
        .map(|file| read_input(&file, MAX_MENU_FILE))
        .transpose()?
        .unwrap_or_default();
    Ok(menus::references(&table, &memo)?)
}

pub(crate) fn report_references(
    root: &Path,
    path: &Path,
) -> Result<Vec<(usize, String)>, Box<dyn Error>> {
    let table = read_input(path, MAX_MENU_FILE)?;
    let memo = existing_sibling(root, path, "frt")?
        .map(|file| read_input(&file, MAX_MENU_FILE))
        .transpose()?
        .unwrap_or_default();
    Ok(heritage_foxpro::reports::expressions(&table, &memo)?)
}
