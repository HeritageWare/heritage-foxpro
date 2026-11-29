//! Bounded readers and starter records for Visual FoxPro report definitions.

use super::artifact::{number, text};
use crate::dbf::{self, Editor, Table};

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
    for row in table.records().filter(|row| !row.deleted) {
        let platform = text(&table, &row, memo, "PLATFORM")?;
        if !platform.is_empty()
            && !platform.eq_ignore_ascii_case("WINDOWS")
            && !platform.eq_ignore_ascii_case("ALL")
        {
            continue;
        }
        let kind = number(&table, &row, "OBJTYPE")?;
        if !matches!(kind, 5.0 | 8.0 | 9.0) {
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
