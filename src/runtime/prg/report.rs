//! Report rendering using the PRG evaluator and a stable work-area image.

use std::collections::BTreeMap;
use std::fs;
use std::sync::Arc;

use crate::data_session::storage;
use crate::publication::StagedFile;
use crate::reports::{self, BandKind, Report};

use super::data_commands::{ScanRow, routine_names};
use super::syntax::{self, Expr, Value};
use super::{CommandSession, Error, Runtime};

const PAGE_HEIGHT: usize = 55;
const PAGE_WIDTH: usize = 180;
const MAX_PAGES: usize = 512;
const MAX_OUTPUT: usize = 8 * 1024 * 1024;

#[derive(Debug)]
pub struct ReportPreview {
    pub pages: Vec<String>,
    pub html: String,
}

/// Render a parsed report in the selected work area.
pub fn render_report(
    report: &Report,
    data: crate::data_session::DataSession,
) -> Result<ReportPreview, Error> {
    let mut session = CommandSession::with_data_session(data);
    let program = syntax::parse("")?;
    session.with_runtime(
        "",
        &program,
        None,
        None,
        &mut std::io::sink(),
        None,
        |runtime| runtime.render_report(report, 1),
    )
}

impl Runtime<'_, '_, '_> {
    pub(super) fn report_form(
        &mut self,
        name: &str,
        output: Option<&str>,
        preview: bool,
        line: usize,
    ) -> Result<(), Error> {
        if self.scan.is_some() {
            return Err(Error::new(line, "a record expression cannot run a report"));
        }
        let error = |message| Error::new(line, message);
        let path = self
            .data_path(name, "frx", false, line)?
            .ok_or_else(|| error("REPORT FORM requires a scoped data directory".into()))?;
        let table = storage::read(&path).map_err(error)?;
        let memo = storage::sibling(&path.with_extension("frt"))
            .map_err(error)?
            .map(|file| storage::read(&file))
            .transpose()
            .map_err(error)?;
        let report = reports::parse(&table, memo.as_deref().unwrap_or_default()).map_err(error)?;
        let rendered = self.render_report(&report, line)?;
        if preview {
            return self.write(&rendered.html, line);
        }
        let text = rendered.pages.join("\x0c\r\n");
        if let Some(name) = output {
            let target = self
                .data_path(name, "txt", true, line)?
                .ok_or_else(|| error("REPORT TO FILE requires a scoped output directory".into()))?;
            let directory = target
                .parent()
                .ok_or_else(|| error("missing report output directory".into()))?;
            let staged = StagedFile::write(directory, text.as_bytes(), None)
                .map_err(|err| error(err.to_string()))?;
            fs::rename(&staged.0, target).map_err(|err| error(err.to_string()))
        } else {
            self.write(&text, line)
        }
    }

    fn render_report(&mut self, report: &Report, line: usize) -> Result<ReportPreview, Error> {
        let (area, image, hide_deleted) = {
            let data = self.data.lock();
            (
                data.active,
                data.areas.get(&data.active).cloned().map(Arc::new),
                data.deleted,
            )
        };
        let routines = routine_names(self);
        let mut bands = BTreeMap::<BandKind, PreparedBand>::new();
        for band in &report.bands {
            let mut objects = Vec::new();
            for object in &band.objects {
                let expression = if object.line {
                    PreparedExpression::Label("-".repeat(units(object.width, 100.0, PAGE_WIDTH)))
                } else if object.label {
                    let trimmed = object.expression.trim();
                    let literal = trimmed
                        .strip_prefix('"')
                        .and_then(|text| text.strip_suffix('"'))
                        .or_else(|| {
                            trimmed
                                .strip_prefix('\'')
                                .and_then(|text| text.strip_suffix('\''))
                        })
                        .unwrap_or(trimmed);
                    PreparedExpression::Label(literal.to_owned())
                } else if object.expression.trim().is_empty() {
                    continue;
                } else {
                    let expression = syntax::parse_expression(object.expression.trim(), &routines)
                        .map_err(|err| Error::new(line, err.message()))?;
                    if !super::debugger::read_only(&expression) {
                        return Err(Error::new(line, "report expressions must be read-only"));
                    }
                    PreparedExpression::Value(expression)
                };
                objects.push(PreparedObject {
                    row: units(object.vertical, 200.0, PAGE_HEIGHT),
                    column: units(object.horizontal, 100.0, PAGE_WIDTH),
                    width: units(object.width, 100.0, PAGE_WIDTH),
                    expression,
                });
            }
            let height = units(band.height, 200.0, PAGE_HEIGHT).max(1);
            if bands
                .insert(band.kind, PreparedBand { height, objects })
                .is_some()
            {
                return Err(Error::new(line, "multiple bands of the same type"));
            }
        }
        let mut layout = Layout {
            pages: Vec::new(),
            lines: Vec::new(),
            bytes: 0,
        };
        let footer = bands.get(&BandKind::PageFooter);
        let header = bands.get(&BandKind::PageHeader);
        let detail = bands.get(&BandKind::Detail);
        let limit = PAGE_HEIGHT.saturating_sub(footer.map_or(0, |band| band.height));
        if header.map_or(0, |band| band.height) + detail.map_or(0, |band| band.height) > limit {
            return Err(Error::new(
                line,
                "report detail and page bands exceed the page height",
            ));
        }
        let mut rows = (0..image.as_ref().map_or(1, |area| area.table.record_count))
            .filter(|&row| {
                !hide_deleted
                    || image
                        .as_ref()
                        .is_none_or(|area| !area.table.deleted_at(row))
            })
            .peekable();
        let first = rows.peek().copied().unwrap_or(0);
        let mut render = |kind: BandKind, row, layout: &mut Layout| {
            let Some(band) = bands.get(&kind) else {
                return Ok(());
            };
            let scan = image.as_ref().map(|image| ScanRow {
                area,
                position: row,
                image: Arc::clone(image),
            });
            let previous = std::mem::replace(&mut self.scan, scan);
            let result = self.render_band(band, layout, line);
            self.scan = previous;
            result
        };
        render(BandKind::Title, first, &mut layout)?;
        render(BandKind::PageHeader, first, &mut layout)?;
        let mut last = first;
        for row in rows {
            if layout.lines.len() + detail.map_or(0, |band| band.height) > limit {
                render(BandKind::PageFooter, last, &mut layout)?;
                layout.finish(line)?;
                render(BandKind::PageHeader, row, &mut layout)?;
            }
            render(BandKind::Detail, row, &mut layout)?;
            last = row;
        }
        if layout.lines.len() + bands.get(&BandKind::Summary).map_or(0, |band| band.height) > limit
        {
            render(BandKind::PageFooter, last, &mut layout)?;
            layout.finish(line)?;
            render(BandKind::PageHeader, last, &mut layout)?;
        }
        render(BandKind::Summary, last, &mut layout)?;
        render(BandKind::PageFooter, last, &mut layout)?;
        layout.finish(line)?;
        let mut html = String::from("<div class=\"report-preview\">");
        for page in &layout.pages {
            html.push_str("<section class=\"report-page\"><pre>");
            for ch in page.chars() {
                match ch {
                    '&' => html.push_str("&amp;"),
                    '<' => html.push_str("&lt;"),
                    '>' => html.push_str("&gt;"),
                    '"' => html.push_str("&quot;"),
                    _ => html.push(ch),
                }
            }
            html.push_str("</pre></section>");
            if html.len() > MAX_OUTPUT {
                return Err(Error::new(line, "report HTML output limit exceeded"));
            }
        }
        html.push_str("</div>");
        Ok(ReportPreview {
            pages: layout.pages,
            html,
        })
    }

    fn render_band(
        &mut self,
        band: &PreparedBand,
        layout: &mut Layout,
        line: usize,
    ) -> Result<(), Error> {
        self.step(line)?;
        let mut lines = vec![Vec::<char>::new(); band.height];
        for object in &band.objects {
            let Some(row) = lines.get_mut(object.row) else {
                continue;
            };
            let value = match &object.expression {
                PreparedExpression::Label(text) => text.clone(),
                PreparedExpression::Value(expression) => display_value(&self.eval(expression)?),
            };
            let width = if object.width == 0 {
                PAGE_WIDTH
            } else {
                object.width
            };
            for (offset, character) in value
                .chars()
                .take(width.min(PAGE_WIDTH.saturating_sub(object.column)))
                .enumerate()
            {
                let column = object.column + offset;
                if row.len() <= column {
                    row.resize(column + 1, ' ');
                }
                row[column] = if character.is_control() {
                    ' '
                } else {
                    character
                };
            }
        }
        layout
            .lines
            .extend(lines.into_iter().map(|row| row.into_iter().collect()));
        Ok(())
    }
}

pub(super) fn display_value(value: &Value) -> String {
    match value {
        Value::Character(text) => text.to_string(),
        Value::Number(number) => number.to_string(),
        Value::Date(date) => String::from_utf8_lossy(date).into_owned(),
        Value::DateTime(time) if time.date.is_blank() => String::new(),
        Value::DateTime(time) => format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
            time.date.year,
            time.date.month,
            time.date.day,
            time.seconds / 3600,
            time.seconds / 60 % 60,
            time.seconds % 60
        ),
        Value::Currency(value) => format!("{:.4}", *value as f64 / 10_000.0),
        Value::Binary(value) => value.iter().map(|byte| format!("{byte:02X}")).collect(),
        Value::Array(_) => "(Array)".into(),
        Value::Logical(true) => ".T.".into(),
        Value::Logical(false) => ".F.".into(),
        Value::Null => ".NULL.".into(),
        Value::Exception(_) | Value::Object(_) | Value::FormObject(..) => "(Object)".into(),
    }
}

fn units(value: f64, divisor: f64, limit: usize) -> usize {
    (value / divisor).floor().clamp(0.0, limit as f64) as usize
}

struct PreparedBand {
    height: usize,
    objects: Vec<PreparedObject>,
}

struct PreparedObject {
    row: usize,
    column: usize,
    width: usize,
    expression: PreparedExpression,
}

enum PreparedExpression {
    Label(String),
    Value(Expr),
}

struct Layout {
    pages: Vec<String>,
    lines: Vec<String>,
    bytes: usize,
}

impl Layout {
    fn finish(&mut self, line: usize) -> Result<(), Error> {
        while self.lines.last().is_some_and(String::is_empty) {
            self.lines.pop();
        }
        let mut page = self.lines.join("\r\n");
        page.push_str("\r\n");
        self.lines.clear();
        self.bytes += page.len();
        if self.pages.len() == MAX_PAGES || self.bytes > MAX_OUTPUT {
            return Err(Error::new(line, "report output limit exceeded"));
        }
        self.pages.push(page);
        Ok(())
    }
}
