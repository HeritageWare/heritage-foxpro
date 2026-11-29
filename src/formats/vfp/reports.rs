//! Bounded readers and starter records for Visual FoxPro report definitions.

use super::artifact::{number, text};
use crate::dbf::{self, Editor, Table};
use crate::text::encode_windows_1252;

const MAX_OBJECTS: usize = 4096;
const MAX_TEXT_BYTES: usize = 4 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum BandKind {
    Title,
    PageHeader,
    Detail,
    PageFooter,
    Summary,
}

impl BandKind {
    pub fn name(self) -> &'static str {
        match self {
            Self::Title => "title",
            Self::PageHeader => "pageHeader",
            Self::Detail => "detail",
            Self::PageFooter => "pageFooter",
            Self::Summary => "summary",
        }
    }

    pub fn named(name: &str) -> Option<Self> {
        BANDS.into_iter().find(|band| band.name() == name)
    }
}

const BANDS: [BandKind; 5] = [
    BandKind::Title,
    BandKind::PageHeader,
    BandKind::Detail,
    BandKind::PageFooter,
    BandKind::Summary,
];

#[derive(Clone, Debug)]
pub struct Report {
    pub bands: Vec<Band>,
}

#[derive(Clone, Debug)]
pub struct Band {
    pub kind: BandKind,
    pub height: f64,
    pub objects: Vec<ReportObject>,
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
    let mut remaining_text = MAX_TEXT_BYTES;
    let mut next_band_top: f64 = 0.0;
    for (index, row) in table.records().enumerate().filter(|(_, row)| !row.deleted) {
        let platform = text(&table, &row, memo, "PLATFORM")?;
        if !platform.is_empty()
            && !platform.eq_ignore_ascii_case("WINDOWS")
            && !platform.eq_ignore_ascii_case("ALL")
        {
            continue;
        }
        let kind = number(&table, &row, "OBJTYPE")?;
        if !matches!(kind, 5.0 | 6.0 | 8.0 | 9.0) {
            continue;
        }
        let vertical = number(&table, &row, "VPOS")?;
        let height = number(&table, &row, "HEIGHT")?.max(0.0);
        if kind == 9.0 {
            let code = number(&table, &row, "OBJCODE")?;
            let top = vertical.max(next_band_top);
            next_band_top = top + height;
            let kind = match code {
                0.0 => BandKind::Title,
                1.0 => BandKind::PageHeader,
                4.0 => BandKind::Detail,
                7.0 => BandKind::PageFooter,
                8.0 => BandKind::Summary,
                _ => continue,
            };
            bands.push((
                top,
                Band {
                    kind,
                    height,
                    objects: Vec::new(),
                },
            ));
        } else {
            let mut expression = text(&table, &row, memo, "EXPR")?;
            if kind == 5.0 && expression.is_empty() {
                expression = text(&table, &row, memo, "NAME")?;
            }
            if expression.len() > 64 * 1024 {
                return Err("Report expression size limit exceeded.".into());
            }
            remaining_text = remaining_text
                .checked_sub(expression.len())
                .ok_or("Report text limit exceeded.")?;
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
    })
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
            || kind == 9.0
                && matches!(
                    number(&table, &row, "OBJCODE")?,
                    0.0 | 1.0 | 4.0 | 7.0 | 8.0
                )
        {
            editor.mark(index, true)?;
        }
    }
    editor.pack();
    let mut memo = memo.to_vec();
    let mut top = 0.0;
    for (band, code) in BANDS.into_iter().zip([0.0, 1.0, 4.0, 7.0, 8.0]) {
        let saved_height = original
            .bands
            .iter()
            .find(|item| item.kind == band)
            .map(|item| item.height);
        let band_items = items.iter().filter(|(kind, _)| *kind == band);
        let mut height = saved_height;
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
            ("OBJCODE", code),
            ("VPOS", top),
            ("HEIGHT", height),
        ] {
            set_number(&mut editor, row, field, value)?;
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
