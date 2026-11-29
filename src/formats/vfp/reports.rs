//! Bounded readers and starter records for Visual FoxPro report definitions.
//!
//! The [FRX Cursor Foundation Class] describes the 1/10,000-inch report unit.
//! [Understanding and Extending Report Structure] describes the native record types.
//! The layout tests use independently authored FRX/FRT pairs.
//!
//! [FRX Cursor Foundation Class]: https://www.vfphelp.com/vfp9/_5wn12phe1.htm
//! [Understanding and Extending Report Structure]: https://www.vfphelp.com/vfp9/_5wn12p5pt.htm

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use super::artifact::{number, text};
use crate::dbf::{self, Editor, Record, Table};
use crate::text::encode_windows_1252;

const MAX_OBJECTS: usize = 4096;
const MAX_TEXT_BYTES: usize = 4 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum BandKind {
    Title,
    PageHeader,
    ColumnHeader,
    GroupHeader,
    Detail,
    GroupFooter,
    ColumnFooter,
    PageFooter,
    Summary,
}

impl BandKind {
    pub fn name(self) -> &'static str {
        match self {
            Self::Title => "title",
            Self::PageHeader => "pageHeader",
            Self::ColumnHeader => "columnHeader",
            Self::GroupHeader => "groupHeader",
            Self::Detail => "detail",
            Self::GroupFooter => "groupFooter",
            Self::ColumnFooter => "columnFooter",
            Self::PageFooter => "pageFooter",
            Self::Summary => "summary",
        }
    }

    pub fn named(name: &str) -> Option<Self> {
        BANDS.into_iter().find(|band| band.name() == name)
    }

    fn from_code(code: f64) -> Option<Self> {
        if code.fract() == 0.0 && (0.0..BANDS.len() as f64).contains(&code) {
            BANDS.get(code as usize).copied()
        } else {
            None
        }
    }
}

const BANDS: [BandKind; 9] = [
    BandKind::Title,
    BandKind::PageHeader,
    BandKind::ColumnHeader,
    BandKind::GroupHeader,
    BandKind::Detail,
    BandKind::GroupFooter,
    BandKind::ColumnFooter,
    BandKind::PageFooter,
    BandKind::Summary,
];

#[derive(Clone, Debug)]
pub struct Report {
    pub bands: Vec<Band>,
    pub inch_units: bool,
    pub cursors: Vec<ReportCursor>,
    pub variables: Vec<ReportVariable>,
    /// Print conditions keyed by the source row of each layout object.
    pub print_when: BTreeMap<usize, String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReportVariable {
    pub name: String,
    pub value_expr: String,
    pub initial_expr: String,
    pub total_type: u8,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReportCursor {
    pub alias: String,
    pub source: String,
}

impl ReportCursor {
    /// A portable DBF name derived from the stored cursor source.
    pub fn table_name(&self) -> Option<String> {
        let source = self.source.replace('\\', "/");
        let file = source.rsplit('/').next()?;
        if file.is_empty() || matches!(file, "." | "..") || source.contains(['\0', '!']) {
            return None;
        }
        // An absolute path from the authoring computer can only supply a file name.
        let relative = if source.starts_with('/') || source.contains(':') {
            file
        } else {
            &source
        };
        match Path::new(file).extension() {
            None => Some(format!("{relative}.dbf")),
            Some(extension) if extension.eq_ignore_ascii_case("dbf") => Some(relative.to_owned()),
            _ => None,
        }
    }
}

/// Try the cursor path relative to the report, then conventional data folders.
/// Paths are relative to the workspace and must be resolved within it.
pub fn table_candidates(directory: &Path, source: &str) -> impl Iterator<Item = PathBuf> {
    let file = source.rsplit('/').next().unwrap_or(source);
    let sibling = directory.parent().unwrap_or(directory);
    [
        directory.join(source),
        directory.join(file),
        directory.join("data").join(file),
        directory.join("Data").join(file),
        sibling.join("data").join(file),
        sibling.join("Data").join(file),
        PathBuf::from(source),
        Path::new("data").join(file),
        Path::new("Data").join(file),
    ]
    .into_iter()
}

#[derive(Clone, Debug)]
pub struct Band {
    pub kind: BandKind,
    pub height: f64,
    pub objects: Vec<ReportObject>,
    pub group_expression: String,
}

#[derive(Clone, Debug)]
pub struct ReportObject {
    pub expression: String,
    pub label: bool,
    pub line: bool,
    pub row: usize,
    pub vertical: f64,
    pub horizontal: f64,
    pub height: f64,
    pub width: f64,
}

pub fn parse(bytes: &[u8], memo: &[u8]) -> Result<Report, String> {
    let table = Table::parse(bytes).map_err(|err| err.to_string())?;
    if table.record_count > MAX_OBJECTS {
        return Err("Report object limit exceeded.".into());
    }
    let mut bands = Vec::<(f64, Band)>::new();
    let mut objects = Vec::new();
    let mut cursors = Vec::new();
    let mut variables = Vec::new();
    let mut print_when = BTreeMap::new();
    let has_total_type = table
        .fields
        .iter()
        .any(|field| field.name.eq_ignore_ascii_case("TOTALTYPE"));
    let mut remaining_text = MAX_TEXT_BYTES;
    let mut next_band_top: f64 = 0.0;
    let mut total_band_height = 0.0;
    let mut page_width: f64 = 0.0;
    for (index, row) in table.records().enumerate().filter(|(_, row)| !row.deleted) {
        let kind = number(&table, &row, "OBJTYPE")?;
        if kind == 18.0 {
            let name = report_text(&table, &row, memo, "NAME", &mut remaining_text)?;
            if !name.trim().is_empty() {
                let total_type = if has_total_type {
                    number(&table, &row, "TOTALTYPE")? as u8
                } else {
                    0
                };
                variables.push(ReportVariable {
                    name: name.trim().to_owned(),
                    value_expr: report_text(&table, &row, memo, "EXPR", &mut remaining_text)?,
                    initial_expr: report_text(&table, &row, memo, "TAG", &mut remaining_text)?,
                    total_type,
                });
            }
            continue;
        }
        let platform = text(&table, &row, memo, "PLATFORM")?;
        if !platform.is_empty()
            && !platform.eq_ignore_ascii_case("WINDOWS")
            && !platform.eq_ignore_ascii_case("ALL")
        {
            continue;
        }
        if kind == 1.0 {
            if table
                .fields
                .iter()
                .any(|field| field.name.eq_ignore_ascii_case("WIDTH"))
            {
                page_width = page_width.max(number(&table, &row, "WIDTH")?);
            }
            continue;
        }
        if kind == 26.0 {
            if let Some(cursor) = report_cursor(&table, &row, memo, &mut remaining_text)? {
                cursors.push(cursor);
            }
            continue;
        }
        if !matches!(kind, 5.0 | 6.0 | 8.0 | 9.0) {
            continue;
        }
        let vertical = number(&table, &row, "VPOS")?;
        let height = number(&table, &row, "HEIGHT")?.max(0.0);
        if kind == 9.0 {
            let code = number(&table, &row, "OBJCODE")?;
            let top = vertical.max(next_band_top);
            next_band_top = top + height;
            let Some(kind) = BandKind::from_code(code) else {
                continue;
            };
            total_band_height += height;
            let group_expression = if kind == BandKind::GroupHeader {
                report_text(&table, &row, memo, "EXPR", &mut remaining_text)?
            } else {
                String::new()
            };
            bands.push((
                top,
                Band {
                    kind,
                    height,
                    objects: Vec::new(),
                    group_expression,
                },
            ));
        } else {
            let mut expression = report_text(&table, &row, memo, "EXPR", &mut remaining_text)?;
            if kind == 5.0 && expression.is_empty() {
                expression = report_text(&table, &row, memo, "NAME", &mut remaining_text)?;
            }
            let condition = report_text(&table, &row, memo, "SUPEXPR", &mut remaining_text)?;
            if !condition.trim().is_empty() {
                print_when.insert(index, condition);
            }
            objects.push(ReportObject {
                expression,
                label: kind == 5.0,
                line: kind == 6.0,
                row: index,
                vertical,
                horizontal: number(&table, &row, "HPOS")?,
                height,
                width: number(&table, &row, "WIDTH")?,
            });
        }
    }
    if bands.is_empty() {
        return Err("Report has no supported bands.".into());
    }
    for mut object in objects {
        if let Some((top, band)) = bands
            .iter_mut()
            .rev()
            .find(|(top, band)| object.vertical >= *top && object.vertical < *top + band.height)
        {
            object.vertical -= *top;
            band.objects.push(object);
        }
    }
    Ok(Report {
        bands: bands.into_iter().map(|(_, band)| band).collect(),
        inch_units: total_band_height > 8_000.0 || next_band_top > 8_000.0 || page_width > 10_000.0,
        cursors,
        variables,
        print_when,
    })
}

fn report_text(
    table: &Table<'_>,
    row: &Record<'_>,
    memo: &[u8],
    field: &str,
    remaining: &mut usize,
) -> Result<String, String> {
    let value = text(table, row, memo, field)?;
    if value.len() > 64 * 1024 {
        return Err("Report expression size limit exceeded.".into());
    }
    *remaining = remaining
        .checked_sub(value.len())
        .ok_or("Report text limit exceeded.")?;
    Ok(value)
}

fn report_cursor(
    table: &Table<'_>,
    row: &Record<'_>,
    memo: &[u8],
    remaining: &mut usize,
) -> Result<Option<ReportCursor>, String> {
    let mut alias = None;
    let mut source = None;
    let mut name = None;
    for field in ["EXPR", "TAG", "NAME"] {
        let properties = report_text(table, row, memo, field, remaining)?;
        for line in properties.lines() {
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let value = cursor_literal(value);
            match key.trim().to_ascii_lowercase().as_str() {
                "alias" => alias = Some(value.to_owned()),
                "cursorsource" => source = Some(value.to_owned()),
                "name" => name = Some(value.to_owned()),
                _ => {}
            }
        }
        let value = cursor_literal(&properties);
        if !value.contains(['=', '\r', '\n']) {
            if field == "NAME" && !value.is_empty() {
                let class = value.to_ascii_lowercase();
                if matches!(class.as_str(), "relation" | "cursoradapter") {
                    return Ok(None);
                }
                if class != "cursor" {
                    name.get_or_insert_with(|| value.to_owned());
                }
            }
            if value.to_ascii_lowercase().ends_with(".dbf") {
                source.get_or_insert_with(|| value.to_owned());
            }
        }
    }
    let Some(source) = source.filter(|source| !source.is_empty()) else {
        return Ok(None);
    };
    let file = source.rsplit(['/', '\\']).next().unwrap_or_default();
    let stem = file.rsplit_once('.').map_or(file, |(stem, _)| stem);
    let alias = alias
        .or(name)
        .filter(|alias| super::forms::method_identifier(alias))
        .or_else(|| super::forms::method_identifier(stem).then(|| stem.to_owned()));
    Ok(alias.map(|alias| ReportCursor { alias, source }))
}

fn cursor_literal(value: &str) -> &str {
    let value = value.trim();
    [('"', '"'), ('\'', '\''), ('[', ']')]
        .into_iter()
        .find_map(|(start, end)| value.strip_prefix(start)?.strip_suffix(end))
        .unwrap_or(value)
}

/// Search stored expressions without interpreting the report layout.
pub fn expressions(bytes: &[u8], memo: &[u8]) -> Result<Vec<(usize, String)>, String> {
    let table = Table::parse(bytes).map_err(|error| error.to_string())?;
    if table.record_count > MAX_OBJECTS {
        return Err("Report object limit exceeded.".into());
    }
    let mut expressions = Vec::new();
    let mut remaining = MAX_TEXT_BYTES;
    for (index, row) in table.records().enumerate().filter(|(_, row)| !row.deleted) {
        let mut expression = text(&table, &row, memo, "EXPR")?;
        if expression.is_empty() && number(&table, &row, "OBJTYPE")? == 5.0 {
            expression = text(&table, &row, memo, "NAME")?;
        }
        if !expression.is_empty() {
            remaining = remaining
                .checked_sub(expression.len())
                .ok_or("Report text limit exceeded.")?;
            expressions.push((index, expression));
        }
    }
    Ok(expressions)
}

/// Replace the editable Windows layout while retaining other report records.
pub fn update(
    bytes: &[u8],
    memo: &[u8],
    items: &[(BandKind, ReportObject)],
) -> Result<(Vec<u8>, Vec<u8>), String> {
    if items.len() > MAX_OBJECTS - BANDS.len() {
        return Err("Report object limit exceeded.".into());
    }
    let original = parse(bytes, memo)?;
    let mut found = [false; BANDS.len()];
    for band in &original.bands {
        let slot = &mut found[band.kind as usize];
        if std::mem::replace(slot, true) {
            return Err("The report designer cannot edit repeated bands.".into());
        }
    }
    let table = Table::parse(bytes).map_err(|err| err.to_string())?;
    let mut editor = Editor::new(bytes.to_vec())?;
    for (index, row) in table.records().enumerate().filter(|(_, row)| !row.deleted) {
        let platform = text(&table, &row, memo, "PLATFORM")?;
        if !platform.is_empty()
            && !platform.eq_ignore_ascii_case("WINDOWS")
            && !platform.eq_ignore_ascii_case("ALL")
        {
            continue;
        }
        let kind = number(&table, &row, "OBJTYPE")?;
        if matches!(kind, 5.0 | 6.0 | 8.0)
            || kind == 9.0 && BandKind::from_code(number(&table, &row, "OBJCODE")?).is_some()
        {
            editor.mark(index, true)?;
        }
    }
    editor.pack();
    let mut memo = memo.to_vec();
    let mut top = 0.0;
    for (code, band) in BANDS.into_iter().enumerate() {
        let saved_band = original.bands.iter().find(|item| item.kind == band);
        let band_items = items.iter().filter(|(kind, _)| *kind == band);
        let mut height = saved_band.map(|item| item.height);
        for (_, item) in band_items.clone() {
            for coordinate in [item.horizontal, item.vertical, item.width, item.height] {
                if !coordinate.is_finite() || coordinate < 0.0 {
                    return Err("Invalid report item dimensions.".into());
                }
            }
            let end = item.vertical + item.height.max(1.0);
            height = Some(height.unwrap_or(200.0).max(end));
        }
        let Some(height) = height else { continue };
        let row = editor.append_blank()?;
        editor.set(row, "PLATFORM", b"WINDOWS", false)?;
        for (field, value) in [
            ("OBJTYPE", 9.0),
            ("OBJCODE", code as f64),
            ("VPOS", top),
            ("HEIGHT", height),
        ] {
            set_number(&mut editor, row, field, value)?;
        }
        if let Some(band) = saved_band.filter(|band| !band.group_expression.is_empty()) {
            let expression = encode_windows_1252(&band.group_expression)
                .ok_or("Report expressions require Windows-1252.")?;
            let pointer = dbf::append_memo(&mut memo, &expression)?;
            editor.set(row, "EXPR", &pointer, false)?;
        }
        for (_, item) in band_items {
            let row = editor.append_blank()?;
            editor.set(row, "PLATFORM", b"WINDOWS", false)?;
            let kind = if item.line {
                6.0
            } else if item.label {
                5.0
            } else {
                8.0
            };
            for (field, value) in [
                ("OBJTYPE", kind),
                ("OBJCODE", 0.0),
                ("VPOS", top + item.vertical),
                ("HPOS", item.horizontal),
                ("WIDTH", item.width),
                ("HEIGHT", item.height),
            ] {
                set_number(&mut editor, row, field, value)?;
            }
            if !item.expression.is_empty() {
                let expr = encode_windows_1252(&item.expression)
                    .ok_or("Report expressions require Windows-1252.")?;
                let pointer = dbf::append_memo(&mut memo, &expr)?;
                editor.set(row, "EXPR", &pointer, false)?;
            }
        }
        top += height;
    }
    Ok((editor.finish(), memo))
}

fn set_number(editor: &mut Editor, row: usize, field: &str, value: f64) -> Result<(), String> {
    let definition = editor.field(field)?;
    if definition.kind == b'I' {
        if !(i32::MIN as f64..=i32::MAX as f64).contains(&value) {
            return Err("Report coordinate exceeds the field range.".into());
        }
        return editor.set(row, field, &(value.round() as i32).to_le_bytes(), false);
    }
    let decimals = usize::from(definition.decimals);
    editor.set(row, field, format!("{value:.decimals$}").as_bytes(), true)
}

pub fn starter() -> Result<(Vec<u8>, Vec<u8>), String> {
    let (table, memo) = dbf::create(&[
        ("PLATFORM", b'C', 8, 0),
        ("UNIQUEID", b'C', 10, 0),
        ("OBJTYPE", b'N', 2, 0),
        ("OBJCODE", b'N', 3, 0),
        ("EXPR", b'M', 4, 0),
        ("VPOS", b'N', 9, 0),
        ("HPOS", b'N', 9, 0),
        ("HEIGHT", b'N', 9, 0),
        ("WIDTH", b'N', 9, 0),
    ])?;
    let mut memo = memo.ok_or("Missing report memo file.")?;
    let mut editor = Editor::new(table)?;
    for (kind, code, vertical, height) in [
        ("1", "53", "0", "0"),
        ("9", "1", "0", "200"),
        ("9", "4", "200", "200"),
        ("5", "0", "0", "200"),
    ] {
        let row = editor.append_blank()?;
        editor.set(row, "PLATFORM", b"WINDOWS", false)?;
        for (name, value) in [
            ("OBJTYPE", kind),
            ("OBJCODE", code),
            ("VPOS", vertical),
            ("HEIGHT", height),
        ] {
            editor.set(row, name, value.as_bytes(), true)?;
        }
        if kind == "5" {
            editor.set(row, "WIDTH", b"2000", true)?;
            let pointer = dbf::append_memo(&mut memo, b"\"Report\"")?;
            editor.set(row, "EXPR", &pointer, false)?;
        }
    }
    Ok((editor.finish(), memo))
}

#[cfg(test)]
mod tests {
    use super::*;

    // Independently authored FRX/FRT rows for the VFP 9.0 SP2 layout profile.
    fn fixture() -> (Editor, Vec<u8>) {
        let (table, memo) = dbf::create(&[
            ("PLATFORM", b'C', 8, 0),
            ("OBJTYPE", b'N', 2, 0),
            ("OBJCODE", b'N', 3, 0),
            ("EXPR", b'M', 4, 0),
            ("TAG", b'M', 4, 0),
            ("NAME", b'M', 4, 0),
            ("SUPEXPR", b'M', 4, 0),
            ("TOTALTYPE", b'N', 1, 0),
            ("VPOS", b'N', 12, 3),
            ("HPOS", b'N', 12, 3),
            ("HEIGHT", b'N', 12, 3),
            ("WIDTH", b'N', 12, 3),
        ])
        .unwrap();
        (Editor::new(table).unwrap(), memo.unwrap())
    }

    fn record(editor: &mut Editor, kind: f64, code: f64, top: f64, height: f64) -> usize {
        let row = editor.append_blank().unwrap();
        editor.set(row, "PLATFORM", b"WINDOWS", false).unwrap();
        for (field, value) in [
            ("OBJTYPE", kind),
            ("OBJCODE", code),
            ("VPOS", top),
            ("HEIGHT", height),
        ] {
            set_number(editor, row, field, value).unwrap();
        }
        row
    }

    fn write_text(editor: &mut Editor, memo: &mut Vec<u8>, row: usize, field: &str, value: &[u8]) {
        let pointer = dbf::append_memo(memo, value).unwrap();
        editor.set(row, field, &pointer, false).unwrap();
    }

    #[test]
    fn parses_inch_scaled_column_groups_and_repeated_detail_bands() {
        use BandKind::*;
        let (mut editor, mut memo) = fixture();
        let header = record(&mut editor, 1.0, 53.0, 0.0, 0.0);
        set_number(&mut editor, header, "WIDTH", 85_000.0).unwrap();
        for (code, height) in [
            (1.0, 15_000.0),
            (2.0, 2_500.0),
            (3.0, 2_500.0),
            (3.0, 2_500.0),
            (4.0, 20_000.0),
            (4.0, 2_500.0),
            (5.0, 2_500.0),
            (5.0, 2_500.0),
            (6.0, 2_500.0),
            (7.0, 10_000.0),
        ] {
            let row = record(&mut editor, 9.0, code, 0.0, height);
            if code == 3.0 {
                write_text(&mut editor, &mut memo, row, "EXPR", b"ALLTRIM(region)");
            }
        }
        let row = record(&mut editor, 8.0, 0.0, 25_000.0, 2_500.0);
        write_text(&mut editor, &mut memo, row, "EXPR", b"company");
        let report = parse(&editor.finish(), &memo).unwrap();
        assert!(report.inch_units);
        assert_eq!(
            report
                .bands
                .iter()
                .map(|band| band.kind)
                .collect::<Vec<_>>(),
            [
                PageHeader,
                ColumnHeader,
                GroupHeader,
                GroupHeader,
                Detail,
                Detail,
                GroupFooter,
                GroupFooter,
                ColumnFooter,
                PageFooter,
            ]
        );
        assert_eq!(report.bands[2].group_expression, "ALLTRIM(region)");
        assert_eq!(report.bands[4].height, 20_000.0);
        let object = &report.bands[4].objects[0];
        assert_eq!(object.row, row);
        assert_eq!(object.vertical, 2_500.0);
        assert_eq!(object.expression, "company");
    }

    #[test]
    fn detects_page_width_without_changing_starter_units() {
        let (table, memo) = starter().unwrap();
        assert!(!parse(&table, &memo).unwrap().inch_units);
        let mut editor = Editor::new(table).unwrap();
        set_number(&mut editor, 0, "WIDTH", 85_000.0).unwrap();
        assert!(parse(&editor.finish(), &memo).unwrap().inch_units);
    }

    #[test]
    fn reads_report_variables_in_record_order_and_object_print_conditions() {
        let (mut editor, mut memo) = fixture();
        record(&mut editor, 9.0, 4.0, 0.0, 200.0);
        let object = record(&mut editor, 8.0, 0.0, 0.0, 200.0);
        write_text(
            &mut editor,
            &mut memo,
            object,
            "EXPR",
            b"LEFTC(notes, nWrapCharPos)",
        );
        write_text(&mut editor, &mut memo, object, "SUPEXPR", b"nMemoLen > 0");
        for (name, value, initial, total_type, deleted) in [
            ("nMemoLen", "LENC(notes)", "0", 0, false),
            ("removed", "1", "0", 0, true),
            (" ", "1", "0", 0, false),
            (
                "nWrapCharPos",
                "MIN(nMemoLen, AT_C(' ', notes))",
                "",
                0,
                false,
            ),
            ("nTotal", "nMemoLen", "10", 2, false),
        ] {
            let row = record(&mut editor, 18.0, 0.0, 0.0, 0.0);
            for (field, value) in [("NAME", name), ("EXPR", value), ("TAG", initial)] {
                write_text(&mut editor, &mut memo, row, field, value.as_bytes());
            }
            set_number(&mut editor, row, "TOTALTYPE", f64::from(total_type)).unwrap();
            editor.mark(row, deleted).unwrap();
        }
        let report = parse(&editor.finish(), &memo).unwrap();
        assert_eq!(
            report.print_when,
            BTreeMap::from([(object, "nMemoLen > 0".into())])
        );
        assert_eq!(
            report.variables,
            [
                ReportVariable {
                    name: "nMemoLen".into(),
                    value_expr: "LENC(notes)".into(),
                    initial_expr: "0".into(),
                    total_type: 0,
                },
                ReportVariable {
                    name: "nWrapCharPos".into(),
                    value_expr: "MIN(nMemoLen, AT_C(' ', notes))".into(),
                    initial_expr: String::new(),
                    total_type: 0,
                },
                ReportVariable {
                    name: "nTotal".into(),
                    value_expr: "nMemoLen".into(),
                    initial_expr: "10".into(),
                    total_type: 2,
                },
            ]
        );
    }

    #[test]
    fn reads_cursor_properties_across_memos_and_ignores_relation_records() {
        let (mut editor, mut memo) = fixture();
        record(&mut editor, 9.0, 4.0, 0.0, 200.0);
        record(&mut editor, 25.0, 0.0, 0.0, 0.0);
        let row = record(&mut editor, 26.0, 0.0, 0.0, 0.0);
        write_text(
            &mut editor,
            &mut memo,
            row,
            "EXPR",
            b"  ALIAS = 'Customers'\r\n",
        );
        write_text(
            &mut editor,
            &mut memo,
            row,
            "TAG",
            b"CursorSource = [..\\Data\\companies.dbf]",
        );
        write_text(&mut editor, &mut memo, row, "NAME", b"Cursor");
        let row = record(&mut editor, 26.0, 0.0, 0.0, 0.0);
        write_text(
            &mut editor,
            &mut memo,
            row,
            "EXPR",
            b"CursorSource = 'stock'",
        );
        write_text(&mut editor, &mut memo, row, "NAME", b"Cursor");
        let relation = record(&mut editor, 26.0, 0.0, 0.0, 0.0);
        write_text(&mut editor, &mut memo, relation, "NAME", b"Relation");
        write_text(
            &mut editor,
            &mut memo,
            relation,
            "EXPR",
            b"CursorSource = 'ignored'",
        );
        let deleted = record(&mut editor, 26.0, 0.0, 0.0, 0.0);
        write_text(
            &mut editor,
            &mut memo,
            deleted,
            "EXPR",
            b"CursorSource = 'deleted'",
        );
        editor.mark(deleted, true).unwrap();

        let report = parse(&editor.finish(), &memo).unwrap();
        assert_eq!(report.cursors.len(), 2);
        assert_eq!(report.cursors[0].alias, "Customers");
        assert_eq!(
            report.cursors[0].table_name().as_deref(),
            Some("../Data/companies.dbf")
        );
        assert_eq!(report.cursors[1].alias, "stock");
        assert_eq!(report.cursors[1].table_name().as_deref(), Some("stock.dbf"));
    }
}
