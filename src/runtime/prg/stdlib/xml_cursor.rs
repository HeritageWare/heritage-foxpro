//! In-memory cursor interchange and SQL helpers for the Visual FoxPro 9.0 SP2 target.
//!
//! Evidence is specification-derived from [CURSORTOXML], [XMLTOCURSOR],
//! [CREATE CURSOR], [SELECT], [ENGINEBEHAVIOR], [CAST], and the [Hacker's Guide],
//! with independently authored fixtures. This interface uses UTF-8 Rust strings.
//! Its formatting flag 1 means indent, and format 3 emits raw elements. In VFPX
//! Help, flag 1 means compact output and format 3 means generic attributes.
//! Inline schema is requested with the schema selector "1". Schema-free import
//! infers scalar types. An inline or supplied schema resolves ambiguous text
//! and retains declared types, column order, and fields absent from the data.
//!
//! [CURSORTOXML]: https://www.vfphelp.com/help/_5wn12pq2w.htm
//! [XMLTOCURSOR]: https://www.vfphelp.com/help/_5wn12ptto.htm
//! [CREATE CURSOR]: https://www.vfphelp.com/help/_5wn12pd29.htm
//! [SELECT]: https://www.vfphelp.com/help/_5wn12pep5.htm
//! [ENGINEBEHAVIOR]: https://www.vfphelp.com/help/_5wn12pf3i.htm
//! [CAST]: https://www.vfphelp.com/help/_5wn12pptd.htm
//! [Hacker's Guide]: https://hackfox.github.io/section4/

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::fmt::{self, Write};

pub use super::math_date::{VfpDate, VfpDateTime};

pub const MAX_XML_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_XML_DEPTH: usize = 32;
const MAX_XML_ITEMS: usize = 200_000;
const MAX_XML_NAME_BYTES: usize = 256;
const MAX_CELLS: usize = 1_000_000;
const MAX_COLUMNS: usize = 255;
const XSD: &str = "http://www.w3.org/2001/XMLSchema";
const XSI: &str = "http://www.w3.org/2001/XMLSchema-instance";
const XML: &str = "http://www.w3.org/XML/1998/namespace";
const XMLNS: &str = "http://www.w3.org/2000/xmlns/";
const CURSOR_NS: &str = "urn:heritageware:foxpro:cursor";

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CursorError {
    Syntax(&'static str),
    Xml(&'static str),
    Limit(&'static str),
    Schema(String),
    Value(String),
    Record(usize),
}

impl fmt::Display for CursorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Syntax(message) => write!(f, "cursor syntax: {message}"),
            Self::Xml(message) => write!(f, "XML: {message}"),
            Self::Limit(message) => write!(f, "cursor limit: {message}"),
            Self::Schema(message) => write!(f, "cursor schema: {message}"),
            Self::Value(message) => write!(f, "cursor value: {message}"),
            Self::Record(number) => write!(f, "invalid record number {number}"),
        }
    }
}

impl std::error::Error for CursorError {}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CursorType {
    Character,
    Varchar,
    Numeric,
    Integer,
    Float,
    Double,
    Currency,
    Logical,
    Date,
    DateTime,
    Memo,
    /// An inferred field for which every observed value is NULL.
    Null,
}

impl CursorType {
    fn parse(name: &str) -> Option<Self> {
        Some(match name.to_ascii_uppercase().as_str() {
            "C" | "CHAR" | "CHARACTER" | "Q" | "VARBINARY" => Self::Character,
            "V" | "VARCHAR" => Self::Varchar,
            "N" | "NUM" | "NUMERIC" => Self::Numeric,
            "I" | "INT" | "INTEGER" => Self::Integer,
            "F" | "FLOAT" => Self::Float,
            "B" | "DOUBLE" => Self::Double,
            "Y" | "CURRENCY" => Self::Currency,
            "L" | "LOGICAL" => Self::Logical,
            "D" | "DATE" => Self::Date,
            "T" | "DATETIME" => Self::DateTime,
            "M" | "MEMO" | "G" | "GENERAL" | "W" | "BLOB" => Self::Memo,
            _ => return None,
        })
    }

    const fn code(self) -> &'static str {
        match self {
            Self::Character => "C",
            Self::Varchar => "V",
            Self::Numeric => "N",
            Self::Integer => "I",
            Self::Float => "F",
            Self::Double => "B",
            Self::Currency => "Y",
            Self::Logical => "L",
            Self::Date => "D",
            Self::DateTime => "T",
            Self::Memo => "M",
            Self::Null => "X",
        }
    }

    const fn default_width(self) -> usize {
        match self {
            Self::Character | Self::Varchar | Self::Numeric | Self::Float => 10,
            Self::Integer | Self::Memo => 4,
            Self::Double | Self::Currency | Self::Date | Self::DateTime => 8,
            Self::Logical => 1,
            Self::Null => 0,
        }
    }

    const fn is_numeric(self) -> bool {
        matches!(
            self,
            Self::Numeric | Self::Float | Self::Integer | Self::Double | Self::Currency
        )
    }

    fn blank(self) -> CursorCell {
        match self {
            Self::Character => CursorCell::Character(String::new()),
            Self::Varchar => CursorCell::Varchar(String::new()),
            Self::Numeric => CursorCell::Numeric(0.0),
            Self::Integer => CursorCell::Integer(0),
            Self::Float => CursorCell::Float(0.0),
            Self::Double => CursorCell::Double(0.0),
            Self::Currency => CursorCell::Currency(0),
            Self::Logical => CursorCell::Logical(false),
            Self::Date => CursorCell::Date(VfpDate::BLANK),
            Self::DateTime => CursorCell::DateTime(VfpDateTime::BLANK),
            Self::Memo => CursorCell::Memo(String::new()),
            Self::Null => CursorCell::Null,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum CursorCell {
    Character(String),
    Varchar(String),
    Numeric(f64),
    Integer(i32),
    Float(f64),
    Double(f64),
    /// Signed ten-thousandths.
    Currency(i64),
    Logical(bool),
    Date(VfpDate),
    DateTime(VfpDateTime),
    Memo(String),
    Null,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AutoIncrement {
    pub next_value: i32,
    pub step: u8,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CursorColumn {
    pub name: String,
    pub data_type: CursorType,
    pub width: usize,
    pub scale: u8,
    pub nullable: bool,
    pub no_cp_trans: bool,
    pub auto_increment: Option<AutoIncrement>,
}

impl CursorColumn {
    pub fn new(name: impl Into<String>, data_type: CursorType) -> Self {
        Self {
            name: name.into(),
            data_type,
            width: data_type.default_width(),
            scale: if data_type == CursorType::Currency {
                4
            } else {
                0
            },
            nullable: data_type == CursorType::Null,
            no_cp_trans: false,
            auto_increment: None,
        }
    }

    fn validate(&self) -> Result<(), CursorError> {
        let kind = self.data_type;
        let dimensions = match kind {
            CursorType::Character | CursorType::Varchar => {
                (1..=254).contains(&self.width) && self.scale == 0
            }
            CursorType::Numeric | CursorType::Float => {
                (1..=20).contains(&self.width)
                    && (self.scale == 0 || usize::from(self.scale) + 1 < self.width)
            }
            CursorType::Double => self.width == 8 && self.scale <= 19,
            CursorType::Currency => self.width == 8 && self.scale == 4,
            _ => self.width == kind.default_width() && self.scale == 0,
        };
        let valid_auto = self.auto_increment.is_none_or(|auto| {
            kind == CursorType::Integer
                && !self.nullable
                && auto.step > 0
                && auto.next_value != i32::MIN
        });
        if !identifier(&self.name)
            || !dimensions
            || !valid_auto
            || (kind == CursorType::Null && !self.nullable)
            || (self.no_cp_trans
                && !matches!(
                    kind,
                    CursorType::Character | CursorType::Varchar | CursorType::Memo
                ))
        {
            return Err(CursorError::Schema(format!("invalid field {}", self.name)));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct CursorData {
    pub columns: Vec<CursorColumn>,
    pub rows: Vec<Vec<CursorCell>>,
}

fn identifier(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_XML_NAME_BYTES
        && name.bytes().enumerate().all(|(index, byte)| {
            byte == b'_' || byte.is_ascii_alphabetic() || (index > 0 && byte.is_ascii_digit())
        })
}

fn validate_columns(columns: &[CursorColumn]) -> Result<(), CursorError> {
    if columns.len() > MAX_COLUMNS {
        return Err(CursorError::Limit("too many columns"));
    }
    let mut seen = HashSet::new();
    for column in columns {
        column.validate()?;
        if !seen.insert(column.name.to_ascii_lowercase()) {
            return Err(CursorError::Schema(format!(
                "duplicate field {}",
                column.name
            )));
        }
    }
    Ok(())
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CursorSpec {
    pub alias: String,
    pub columns: Vec<CursorColumn>,
    pub from_array: Option<String>,
}

impl CursorSpec {
    /// Build a cursor from the field list or descriptors resolved by the host
    /// from the named AFIELDS-style array. A positive step enables AUTOINC.
    pub fn build(
        self,
        array_columns: Option<Vec<CursorColumn>>,
    ) -> Result<CursorTable, CursorError> {
        let columns = match (&self.from_array, array_columns) {
            (Some(_), Some(columns)) if self.columns.is_empty() => columns,
            (None, None) => self.columns,
            _ => {
                return Err(CursorError::Schema(
                    "invalid FROM ARRAY field source".into(),
                ));
            }
        };
        if !identifier(&self.alias) || columns.is_empty() {
            return Err(CursorError::Schema(
                "a cursor requires an alias and fields".into(),
            ));
        }
        validate_columns(&columns)?;
        let next_values = columns
            .iter()
            .map(|column| column.auto_increment.map(|auto| i64::from(auto.next_value)))
            .collect();
        Ok(CursorTable {
            alias: self.alias,
            columns,
            records: Vec::new(),
            next_values,
        })
    }

    /// Resolve the named array from rows in AFIELDS order. The first four
    /// entries describe name, type, width, and scale. Entries 5 and 6 carry
    /// nullability and NOCPTRANS. Entries 17 and 18 describe AUTOINC.
    pub fn build_from_array(self, fields: &[Vec<CursorCell>]) -> Result<CursorTable, CursorError> {
        if self.from_array.is_none() {
            return Err(CursorError::Schema("expected a FROM ARRAY cursor".into()));
        }
        if fields.len() > MAX_COLUMNS {
            return Err(CursorError::Limit("too many columns"));
        }
        let columns = fields
            .iter()
            .map(|row| array_column(row))
            .collect::<Result<Vec<_>, _>>()?;
        self.build(Some(columns))
    }
}

fn array_column(row: &[CursorCell]) -> Result<CursorColumn, CursorError> {
    let fail = || CursorError::Schema("invalid FROM ARRAY field descriptor".into());
    let [name, kind, _, _, ..] = row else {
        return Err(fail());
    };
    let name = text_cell(name).ok_or_else(fail)?.trim();
    let kind = CursorType::parse(text_cell(kind).ok_or_else(fail)?.trim()).ok_or_else(fail)?;
    let integer = |index| {
        let number = number_cell(row.get(index)?).filter(|value| value.fract() == 0.0)?;
        (number >= f64::from(i32::MIN) && number <= f64::from(i32::MAX)).then_some(number as i32)
    };
    let flag = |index| match row.get(index) {
        Some(CursorCell::Logical(value)) => Ok(*value),
        None => Ok(false),
        _ => Err(fail()),
    };
    let mut column = CursorColumn::new(name, kind);
    if matches!(
        kind,
        CursorType::Character | CursorType::Varchar | CursorType::Numeric | CursorType::Float
    ) {
        column.width = usize::try_from(integer(2).ok_or_else(fail)?).map_err(|_| fail())?;
    }
    if matches!(
        kind,
        CursorType::Numeric | CursorType::Float | CursorType::Double
    ) {
        column.scale = u8::try_from(integer(3).ok_or_else(fail)?).map_err(|_| fail())?;
    }
    column.nullable = flag(4)?;
    column.no_cp_trans = flag(5)?;
    if row.len() >= 18 {
        let step = u8::try_from(integer(17).ok_or_else(fail)?).map_err(|_| fail())?;
        if step > 0 {
            column.auto_increment = Some(AutoIncrement {
                next_value: integer(16).ok_or_else(fail)?,
                step,
            });
        }
    }
    Ok(column)
}

#[derive(Clone, Debug)]
struct Record {
    cells: Vec<CursorCell>,
    deleted: bool,
}

#[derive(Clone, Debug)]
pub struct CursorTable {
    alias: String,
    columns: Vec<CursorColumn>,
    records: Vec<Record>,
    next_values: Vec<Option<i64>>,
}

impl CursorTable {
    pub fn alias(&self) -> &str {
        &self.alias
    }

    pub fn columns(&self) -> &[CursorColumn] {
        &self.columns
    }

    /// Insert cells in schema order. Generated fields may be omitted or set to
    /// NULL as placeholders. Returns the one-based physical record number.
    pub fn insert(&mut self, cells: Vec<CursorCell>) -> Result<usize, CursorError> {
        let writable = self
            .next_values
            .iter()
            .filter(|next| next.is_none())
            .count();
        let all_fields = cells.len() == self.columns.len();
        if !all_fields && cells.len() != writable {
            return Err(CursorError::Value("row width differs from schema".into()));
        }
        let mut values = cells.into_iter();
        let mut record = Vec::with_capacity(self.columns.len());
        for (column, next) in self.columns.iter().zip(&self.next_values) {
            let cell = if all_fields || next.is_none() {
                values.next().expect("validated row width")
            } else {
                CursorCell::Null
            };
            let value =
                if let Some(next) = next {
                    if cell != CursorCell::Null {
                        return Err(CursorError::Value(format!("{} is generated", column.name)));
                    }
                    CursorCell::Integer(i32::try_from(*next).map_err(|_| {
                        CursorError::Value(format!("{} AUTOINC overflow", column.name))
                    })?)
                } else {
                    cast_cell(cell, column)?
                };
            record.push(value);
        }
        for (column, next) in self.columns.iter().zip(&mut self.next_values) {
            if let (Some(auto), Some(next)) = (column.auto_increment, next) {
                *next += i64::from(auto.step);
            }
        }
        self.records.push(Record {
            cells: record,
            deleted: false,
        });
        Ok(self.records.len())
    }

    pub fn append_blank(&mut self) -> Result<usize, CursorError> {
        let cells = self
            .columns
            .iter()
            .filter(|column| column.auto_increment.is_none())
            .map(|column| column.data_type.blank())
            .collect();
        self.insert(cells)
    }

    pub fn delete(&mut self, record_number: usize) -> Result<(), CursorError> {
        self.set_deleted(record_number, true)
    }

    pub fn recall(&mut self, record_number: usize) -> Result<(), CursorError> {
        self.set_deleted(record_number, false)
    }

    fn set_deleted(&mut self, number: usize, deleted: bool) -> Result<(), CursorError> {
        let record = number
            .checked_sub(1)
            .and_then(|index| self.records.get_mut(index))
            .ok_or(CursorError::Record(number))?;
        record.deleted = deleted;
        Ok(())
    }

    pub fn rows(&self, include_deleted: bool) -> impl Iterator<Item = &[CursorCell]> {
        self.records
            .iter()
            .filter(move |row| include_deleted || !row.deleted)
            .map(|row| row.cells.as_slice())
    }

    pub fn query(
        &self,
        include_deleted: bool,
        mut matches: impl FnMut(&[CursorCell]) -> bool,
    ) -> CursorData {
        CursorData {
            columns: self.columns.clone(),
            rows: self
                .rows(include_deleted)
                .filter(|row| matches(row))
                .map(<[CursorCell]>::to_vec)
                .collect(),
        }
    }
}

struct SqlTokens<'a> {
    rest: &'a str,
}

impl<'a> SqlTokens<'a> {
    fn new(rest: &'a str) -> Self {
        Self { rest }
    }

    fn next(&mut self) -> Option<&'a str> {
        self.rest = self
            .rest
            .trim_start_matches(|ch: char| ch.is_ascii_whitespace());
        let first = self.rest.as_bytes().first()?;
        let end = if matches!(first, b'(' | b')' | b',') {
            1
        } else {
            self.rest
                .find(|ch: char| ch.is_ascii_whitespace() || matches!(ch, '(' | ')' | ','))
                .unwrap_or(self.rest.len())
        };
        let (token, rest) = self.rest.split_at(end);
        self.rest = rest;
        Some(token)
    }

    fn eat(&mut self, expected: &str) -> bool {
        let original = self.rest;
        if self
            .next()
            .is_some_and(|token| token.eq_ignore_ascii_case(expected))
        {
            true
        } else {
            self.rest = original;
            false
        }
    }

    fn require(&mut self, expected: &'static str) -> Result<(), CursorError> {
        self.eat(expected)
            .then_some(())
            .ok_or(CursorError::Syntax(expected))
    }

    fn name(&mut self) -> Result<&'a str, CursorError> {
        self.next()
            .filter(|name| identifier(name))
            .ok_or(CursorError::Syntax("expected identifier"))
    }

    fn number<T: std::str::FromStr>(&mut self) -> Result<T, CursorError> {
        self.next()
            .and_then(|word| word.parse().ok())
            .ok_or(CursorError::Syntax("expected integer"))
    }

    fn field_type(&mut self, name: &str, cast: bool) -> Result<CursorColumn, CursorError> {
        let kind = self
            .next()
            .and_then(CursorType::parse)
            .ok_or(CursorError::Syntax("unsupported field type"))?;
        let mut column = CursorColumn::new(name, kind);
        if cast && kind == CursorType::Double {
            column.scale = 2;
        }
        if self.eat("(") {
            let first: usize = self.number()?;
            let second = self.eat(",").then(|| self.number::<u8>()).transpose()?;
            self.require(")")?;
            match kind {
                CursorType::Character | CursorType::Varchar => column.width = first,
                CursorType::Numeric | CursorType::Float => {
                    column.width = first;
                    column.scale = second.unwrap_or(0);
                }
                CursorType::Double => {
                    column.scale = match second {
                        Some(scale) => scale,
                        None => u8::try_from(first)
                            .map_err(|_| CursorError::Syntax("invalid Double scale"))?,
                    };
                }
                _ => {}
            }
        } else if !cast
            && matches!(
                kind,
                CursorType::Character | CursorType::Varchar | CursorType::Numeric
            )
        {
            return Err(CursorError::Syntax("expected field width"));
        }
        Ok(column)
    }

    fn finish(&mut self) -> Result<(), CursorError> {
        if self.next().is_some() {
            return Err(CursorError::Syntax("unexpected trailing tokens"));
        }
        Ok(())
    }
}

/// Parse a literal CREATE CURSOR command using SET NULL OFF as the default.
pub fn parse_create_cursor(source: &str) -> Result<CursorSpec, CursorError> {
    parse_create_cursor_with_nulls(source, false)
}

/// Parse a literal CREATE CURSOR command with the caller's SET NULL setting.
pub fn parse_create_cursor_with_nulls(
    source: &str,
    default_nullable: bool,
) -> Result<CursorSpec, CursorError> {
    if source.len() > MAX_XML_BYTES {
        return Err(CursorError::Limit("CREATE CURSOR input too large"));
    }
    let mut tokens = SqlTokens::new(source);
    tokens.require("CREATE")?;
    tokens.require("CURSOR")?;
    let alias = tokens.name()?.to_owned();
    let mut spec = CursorSpec {
        alias,
        columns: Vec::new(),
        from_array: None,
    };
    if tokens.eat("FROM") {
        tokens.require("ARRAY")?;
        spec.from_array = Some(tokens.name()?.to_owned());
    } else {
        tokens.require("(")?;
        loop {
            let name = tokens.name()?;
            let mut column = tokens.field_type(name, false)?;
            let mut nullable = None;
            loop {
                if nullable.is_none() && tokens.eat("NULL") {
                    nullable = Some(true);
                } else if nullable.is_none() && tokens.eat("NOT") {
                    tokens.require("NULL")?;
                    nullable = Some(false);
                } else if !column.no_cp_trans && tokens.eat("NOCPTRANS") {
                    column.no_cp_trans = true;
                } else if column.auto_increment.is_none() && tokens.eat("AUTOINC") {
                    let next_value = if tokens.eat("NEXTVALUE") {
                        tokens.number()?
                    } else {
                        1
                    };
                    let step = if tokens.eat("STEP") {
                        tokens.number()?
                    } else {
                        1
                    };
                    column.auto_increment = Some(AutoIncrement { next_value, step });
                } else {
                    break;
                }
            }
            column.nullable =
                nullable.unwrap_or(default_nullable && column.auto_increment.is_none());
            spec.columns.push(column);
            if spec.columns.len() > MAX_COLUMNS {
                return Err(CursorError::Limit("too many columns"));
            }
            if !tokens.eat(",") {
                break;
            }
        }
        tokens.require(")")?;
        validate_columns(&spec.columns)?;
    }
    tokens.finish()?;
    Ok(spec)
}

fn parse_date(text: &str) -> Option<VfpDate> {
    let [y1, y2, y3, y4, b'-', m1, m2, b'-', d1, d2] = *text.as_bytes() else {
        return None;
    };
    VfpDate::from_prg_bytes([y1, y2, y3, y4, m1, m2, d1, d2])
}

fn parse_date_time(text: &str) -> Option<VfpDateTime> {
    let (date, time) = text.split_once(['T', ' '])?;
    let date = parse_date(date)?;
    let (clock, fraction) = time.split_once('.').unwrap_or((time, ""));
    if time.contains('.') && (fraction.is_empty() || !fraction.bytes().all(|b| b.is_ascii_digit()))
    {
        return None;
    }
    let [h1, h2, b':', m1, m2, b':', s1, s2] = *clock.as_bytes() else {
        return None;
    };
    let [hours, minutes, seconds] =
        [[h1, h2], [m1, m2], [s1, s2]].map(|part| str::from_utf8(&part).ok()?.parse::<u32>().ok());
    let (hours, minutes, seconds) = (hours?, minutes?, seconds?);
    if !clock
        .bytes()
        .all(|byte| byte.is_ascii_digit() || byte == b':')
        || hours >= 24
        || minutes >= 60
        || seconds >= 60
    {
        return None;
    }
    VfpDateTime::new(date, hours * 3600 + minutes * 60 + seconds)
}

fn date_text(date: VfpDate) -> String {
    format!("{:04}-{:02}-{:02}", date.year, date.month, date.day)
}

fn date_time_text(time: VfpDateTime) -> String {
    format!(
        "{}T{:02}:{:02}:{:02}",
        date_text(time.date),
        time.seconds / 3600,
        time.seconds / 60 % 60,
        time.seconds % 60,
    )
}

pub(in crate::runtime::prg) fn currency_text(units: i64) -> String {
    decimal_text(i128::from(units), 4)
}

fn decimal_text(units: i128, scale: u8) -> String {
    if scale == 0 {
        return units.to_string();
    }
    let prefix = if units < 0 { "-" } else { "" };
    let units = units.unsigned_abs();
    let factor = 10_u128.pow(u32::from(scale));
    let scale = usize::from(scale);
    format!("{prefix}{}.{:0scale$}", units / factor, units % factor)
}

fn decimal_units(text: &str, scale: u8) -> Option<i128> {
    let negative = text.starts_with('-');
    let digits = text.strip_prefix(['-', '+']).unwrap_or(text);
    let (whole, fraction) = digits.split_once('.').unwrap_or((digits, ""));
    if (whole.is_empty() && fraction.is_empty())
        || !whole
            .bytes()
            .chain(fraction.bytes())
            .all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let whole = if whole.is_empty() {
        0
    } else {
        whole.parse::<i128>().ok()?
    };
    let factor = 10_i128.pow(u32::from(scale));
    let mut units = whole.checked_mul(factor)?;
    let mut place = factor / 10;
    for digit in fraction.bytes().take(usize::from(scale)) {
        units = units.checked_add(i128::from(digit - b'0') * place)?;
        place /= 10;
    }
    if fraction
        .as_bytes()
        .get(usize::from(scale))
        .is_some_and(|&digit| digit >= b'5')
    {
        units = units.checked_add(1)?;
    }
    Some(if negative { -units } else { units })
}

fn text_cell(cell: &CursorCell) -> Option<&str> {
    match cell {
        CursorCell::Character(value) | CursorCell::Varchar(value) | CursorCell::Memo(value) => {
            Some(value)
        }
        _ => None,
    }
}

fn number_cell(cell: &CursorCell) -> Option<f64> {
    match cell {
        CursorCell::Numeric(value) | CursorCell::Float(value) | CursorCell::Double(value) => {
            Some(*value)
        }
        CursorCell::Integer(value) => Some(f64::from(*value)),
        CursorCell::Currency(units) => Some(*units as f64 / 10_000.0),
        CursorCell::Logical(value) => Some(f64::from(u8::from(*value))),
        _ => text_cell(cell)?.trim().parse().ok(),
    }
    .filter(|value| value.is_finite())
}

fn logical_text(text: &str) -> Option<bool> {
    match text.trim() {
        "1" => Some(true),
        "0" => Some(false),
        other if other.eq_ignore_ascii_case("true") || other.eq_ignore_ascii_case(".t.") => {
            Some(true)
        }
        other if other.eq_ignore_ascii_case("false") || other.eq_ignore_ascii_case(".f.") => {
            Some(false)
        }
        _ => None,
    }
}

fn display_cell(cell: &CursorCell) -> Option<Cow<'_, str>> {
    Some(match cell {
        CursorCell::Null => return None,
        CursorCell::Character(text) | CursorCell::Varchar(text) | CursorCell::Memo(text) => {
            Cow::Borrowed(text)
        }
        CursorCell::Numeric(value) | CursorCell::Float(value) | CursorCell::Double(value)
            if value.is_finite() =>
        {
            value.to_string().into()
        }
        CursorCell::Integer(value) => value.to_string().into(),
        CursorCell::Currency(units) => currency_text(*units).into(),
        CursorCell::Logical(value) => Cow::Borrowed(if *value { "true" } else { "false" }),
        CursorCell::Date(date) if date.is_blank() => Cow::Borrowed(""),
        CursorCell::Date(date) if date.to_julian_day().is_some() => date_text(*date).into(),
        CursorCell::DateTime(time) if *time == VfpDateTime::BLANK => Cow::Borrowed(""),
        CursorCell::DateTime(time) if VfpDateTime::new(time.date, time.seconds).is_some() => {
            date_time_text(*time).into()
        }
        _ => return None,
    })
}

fn fit_text(text: &str, width: usize, pad: bool) -> String {
    let mut chars = text.char_indices();
    let end = chars.nth(width).map_or(text.len(), |(index, _)| index);
    let mut fitted = text[..end].to_owned();
    if pad && end == text.len() {
        fitted.extend(std::iter::repeat_n(
            ' ',
            width.saturating_sub(text.chars().count()),
        ));
    }
    fitted
}

fn cell_decimal_units(cell: &CursorCell, scale: u8) -> Option<i128> {
    match cell {
        CursorCell::Logical(value) => Some(i128::from(*value) * 10_i128.pow(u32::from(scale))),
        CursorCell::Date(_) | CursorCell::DateTime(_) | CursorCell::Null => None,
        _ => {
            let text = display_cell(cell)?;
            if text.contains(['e', 'E']) {
                decimal_units(&number_cell(cell)?.to_string(), scale)
            } else {
                decimal_units(text.trim(), scale)
            }
        }
    }
}

fn decimal_cast(cell: &CursorCell, width: usize, scale: u8) -> Option<f64> {
    let units = cell_decimal_units(cell, scale)?;
    let text = decimal_text(units, scale);
    if text.len() > width {
        return None;
    }
    text.parse().ok()
}

fn cast_cell(cell: CursorCell, target: &CursorColumn) -> Result<CursorCell, CursorError> {
    let fail = || {
        CursorError::Value(format!(
            "cannot convert to {} for {}",
            target.data_type.code(),
            target.name
        ))
    };
    if cell == CursorCell::Null {
        return if target.nullable {
            Ok(cell)
        } else {
            Err(fail())
        };
    }
    let as_text = || match cell {
        CursorCell::Logical(value) => Ok(Cow::Borrowed(if value { "T" } else { "F" })),
        _ => display_cell(&cell).ok_or_else(fail),
    };
    let as_number = || number_cell(&cell).ok_or_else(fail);
    let converted = match target.data_type {
        CursorType::Character => CursorCell::Character(fit_text(&as_text()?, target.width, true)),
        CursorType::Varchar => CursorCell::Varchar(fit_text(&as_text()?, target.width, false)),
        CursorType::Memo => CursorCell::Memo(as_text()?.into_owned()),
        CursorType::Numeric | CursorType::Float => {
            let number = decimal_cast(&cell, target.width, target.scale).ok_or_else(fail)?;
            if target.data_type == CursorType::Float {
                CursorCell::Float(number)
            } else {
                CursorCell::Numeric(number)
            }
        }
        CursorType::Integer => {
            let number = as_number()?.round();
            if number < f64::from(i32::MIN) || number > f64::from(i32::MAX) {
                return Err(fail());
            }
            CursorCell::Integer(number as i32)
        }
        CursorType::Double => CursorCell::Double(as_number()?),
        CursorType::Currency => {
            let units = match &cell {
                CursorCell::Currency(units) => *units,
                _ => i64::try_from(cell_decimal_units(&cell, 4).ok_or_else(fail)?)
                    .map_err(|_| fail())?,
            };
            CursorCell::Currency(units)
        }
        CursorType::Logical => CursorCell::Logical(if let Some(text) = text_cell(&cell) {
            logical_text(text).ok_or_else(fail)?
        } else {
            as_number()? != 0.0
        }),
        CursorType::Date => {
            let date = match cell {
                CursorCell::Date(date) => date,
                CursorCell::DateTime(time) => {
                    VfpDateTime::new(time.date, time.seconds)
                        .ok_or_else(fail)?
                        .date
                }
                _ => {
                    let text = text_cell(&cell).ok_or_else(fail)?.trim();
                    if text.is_empty() {
                        VfpDate::BLANK
                    } else {
                        parse_date(text)
                            .or_else(|| parse_date_time(text).map(|time| time.date))
                            .ok_or_else(fail)?
                    }
                }
            };
            date.to_julian_day().ok_or_else(fail)?;
            CursorCell::Date(date)
        }
        CursorType::DateTime => {
            let time = match cell {
                CursorCell::DateTime(time) => time,
                CursorCell::Date(date) => VfpDateTime { date, seconds: 0 },
                _ => {
                    let text = text_cell(&cell).ok_or_else(fail)?.trim();
                    if text.is_empty() {
                        VfpDateTime::BLANK
                    } else {
                        parse_date_time(text)
                            .or_else(|| {
                                Some(VfpDateTime {
                                    date: parse_date(text)?,
                                    seconds: 0,
                                })
                            })
                            .ok_or_else(fail)?
                    }
                }
            };
            VfpDateTime::new(time.date, time.seconds).ok_or_else(fail)?;
            CursorCell::DateTime(time)
        }
        CursorType::Null => return Err(fail()),
    };
    Ok(converted)
}

/// Apply CAST's type clause. Double's default display scale is SET DECIMALS 2.
/// Date strings use ISO representation and text widths count Unicode characters.
pub fn sql_cast(cell: CursorCell, target_type: &str) -> Result<CursorCell, CursorError> {
    let mut tokens = SqlTokens::new(target_type);
    let mut target = tokens.field_type("CAST", true)?;
    target.nullable = if tokens.eat("NOT") {
        tokens.require("NULL")?;
        false
    } else {
        tokens.eat("NULL");
        true
    };
    tokens.finish()?;
    target.validate()?;
    cast_cell(cell, &target)
}

#[derive(Eq, PartialEq, Hash)]
enum DistinctKey<'a> {
    Text(&'a str),
    Number(String),
    Logical(bool),
    Date(i32, u8, u8),
    DateTime(i32, u8, u8, u32),
    Null,
}

fn distinct_key(cell: &CursorCell) -> Result<DistinctKey<'_>, CursorError> {
    Ok(match cell {
        CursorCell::Character(text) | CursorCell::Varchar(text) => {
            DistinctKey::Text(text.trim_end_matches(' '))
        }
        CursorCell::Memo(_) => {
            return Err(CursorError::Schema("DISTINCT does not support Memo".into()));
        }
        CursorCell::Logical(value) => DistinctKey::Logical(*value),
        CursorCell::Date(date) => DistinctKey::Date(date.year, date.month, date.day),
        CursorCell::DateTime(time) => {
            DistinctKey::DateTime(time.date.year, time.date.month, time.date.day, time.seconds)
        }
        CursorCell::Null => DistinctKey::Null,
        CursorCell::Currency(units) => {
            let value = currency_text(*units);
            DistinctKey::Number(value.trim_end_matches('0').trim_end_matches('.').to_owned())
        }
        CursorCell::Numeric(value) | CursorCell::Float(value) | CursorCell::Double(value)
            if *value == 0.0 =>
        {
            DistinctKey::Number("0".into())
        }
        _ => DistinctKey::Number(
            display_cell(cell)
                .ok_or_else(|| CursorError::Value("non-finite DISTINCT value".into()))?
                .into_owned(),
        ),
    })
}

/// Deduplicate rows in input order with machine collation and DBF space padding.
pub fn apply_distinct(rows: Vec<Vec<CursorCell>>) -> Result<Vec<Vec<CursorCell>>, CursorError> {
    let keep = {
        let mut seen = HashSet::with_capacity(rows.len());
        rows.iter()
            .map(|row| {
                let key = row
                    .iter()
                    .map(distinct_key)
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(seen.insert(key))
            })
            .collect::<Result<Vec<_>, CursorError>>()?
    };
    Ok(rows
        .into_iter()
        .zip(keep)
        .filter_map(|(row, keep)| keep.then_some(row))
        .collect())
}

fn union_column(left: &CursorColumn, right: &CursorColumn) -> Result<CursorColumn, CursorError> {
    use CursorType as T;
    let kind = match (left.data_type, right.data_type) {
        (a, b) if a == b => a,
        (T::Null, b) => b,
        (a, T::Null) => a,
        (T::Character, T::Varchar) | (T::Varchar, T::Character) => T::Varchar,
        (T::Integer, T::Currency) | (T::Currency, T::Integer) => T::Currency,
        (a, b) if a.is_numeric() && b.is_numeric() => T::Double,
        _ => {
            return Err(CursorError::Schema(format!(
                "UNION type mismatch for {}",
                left.name
            )));
        }
    };
    let mut output = CursorColumn::new(&left.name, kind);
    output.nullable = left.nullable || right.nullable;
    output.no_cp_trans = left.no_cp_trans && right.no_cp_trans;
    let width = left.width.max(right.width);
    let scale = left.scale.max(right.scale);
    match kind {
        T::Character | T::Varchar => output.width = width,
        T::Double => output.scale = scale,
        T::Numeric | T::Float => {
            let whole_width = [left, right]
                .iter()
                .map(|column| {
                    column
                        .width
                        .saturating_sub(usize::from(column.scale) + usize::from(column.scale != 0))
                })
                .max()
                .unwrap_or(0);
            let width = whole_width + usize::from(scale) + usize::from(scale != 0);
            if width > 20 {
                output.data_type = T::Double;
                output.width = 8;
            } else {
                output.width = width;
            }
            output.scale = scale;
        }
        _ => {}
    }
    Ok(output)
}

/// Combine equal-width projections by position, retaining the first projection's
/// field names. Numeric fields and compatible text fields are widened as needed.
pub fn apply_union(
    left: CursorData,
    right: CursorData,
    all: bool,
) -> Result<CursorData, CursorError> {
    validate_columns(&left.columns)?;
    validate_columns(&right.columns)?;
    if left.columns.len() != right.columns.len() {
        return Err(CursorError::Schema("UNION column counts differ".into()));
    }
    let columns = left
        .columns
        .iter()
        .zip(&right.columns)
        .map(|(left, right)| union_column(left, right))
        .collect::<Result<Vec<_>, _>>()?;
    if !all
        && columns
            .iter()
            .any(|column| column.data_type == CursorType::Memo)
    {
        return Err(CursorError::Schema(
            "UNION without ALL does not support Memo".into(),
        ));
    }
    let rows = left
        .rows
        .into_iter()
        .chain(right.rows)
        .map(|row| {
            if row.len() != columns.len() {
                return Err(CursorError::Value(
                    "UNION row width differs from schema".into(),
                ));
            }
            row.into_iter()
                .zip(&columns)
                .map(|(cell, column)| cast_cell(cell, column))
                .collect()
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(CursorData {
        columns,
        rows: if all { rows } else { apply_distinct(rows)? },
    })
}

/// Slice rows already ordered by the caller. VFP 9's default ENGINEBEHAVIOR 90
/// stops at the computed count even when the ordering keys tie. Percent rounds
/// up to an entire row. This helper accepts percentages to two decimal places,
/// clamps oversized counts to the input length, and gives zero rows for
/// nonpositive or non-finite counts.
pub fn apply_top<T>(mut rows: Vec<T>, count: f64, percent: bool) -> Vec<T> {
    let limit = if !count.is_finite() || count <= 0.0 {
        0
    } else if percent {
        let hundredths = (count.min(100.0) * 100.0).round() as u128;
        (rows.len() as u128 * hundredths).div_ceil(10_000) as usize
    } else {
        count as usize
    };
    rows.truncate(limit);
    rows
}

/// Match a whole string with SQL percent and underscore wildcards. Underscore
/// consumes one Unicode scalar, and optional case folding is locale independent.
pub fn sql_like(text: &str, pattern: &str, case_insensitive: bool) -> bool {
    fn next_char(input: &str) -> Option<(char, &str)> {
        let ch = input.chars().next()?;
        Some((ch, &input[ch.len_utf8()..]))
    }

    let (mut text, mut pattern) = (text, pattern);
    let mut fallback = None;
    while let Some((ch, tail)) = next_char(text) {
        match next_char(pattern) {
            Some(('%', rest)) => {
                pattern = rest.trim_start_matches('%');
                if pattern.is_empty() {
                    return true;
                }
                fallback = Some((text, pattern));
            }
            Some((expected, rest))
                if expected == '_'
                    || ch == expected
                    || (case_insensitive && ch.to_lowercase().eq(expected.to_lowercase())) =>
            {
                text = tail;
                pattern = rest;
            }
            _ => {
                let Some((retry, suffix)) = fallback else {
                    return false;
                };
                let Some((_, retry)) = next_char(retry) else {
                    return false;
                };
                fallback = Some((retry, suffix));
                text = retry;
                pattern = suffix;
            }
        }
    }
    pattern.bytes().all(|byte| byte == b'%')
}

pub const XML_INDENT: u32 = 1;
pub const XML_PAIRED_EMPTY: u32 = 2;
pub const XML_PRESERVE_SPACE: u32 = 4;
pub const XML_MEMO_CDATA: u32 = 8;
pub const XML_UTF8_DECLARATION: u32 = 48;

/// The schema location `Some("1")` selects inline XSD. Another nonempty value
/// writes an external schema reference. The caller owns any external schema.
#[derive(Clone, Copy, Debug)]
pub struct XmlOptions<'a> {
    pub output_format: u8,
    pub flags: u32,
    pub schema_location: Option<&'a str>,
}

impl Default for XmlOptions<'_> {
    fn default() -> Self {
        Self {
            output_format: 1,
            flags: 0,
            schema_location: None,
        }
    }
}

struct XmlWriter {
    output: String,
    indent: bool,
}

impl XmlWriter {
    fn line(&mut self, depth: usize) {
        if self.indent {
            self.output.push('\n');
            for _ in 0..depth {
                self.output.push_str("  ");
            }
        }
    }

    fn check_size(&self) -> Result<(), CursorError> {
        if self.output.len() > MAX_XML_BYTES {
            return Err(CursorError::Limit("XML output too large"));
        }
        Ok(())
    }

    fn escape(&mut self, text: &str) -> Result<(), CursorError> {
        for ch in text.chars() {
            match ch {
                '&' => self.output.push_str("&amp;"),
                '<' => self.output.push_str("&lt;"),
                '>' => self.output.push_str("&gt;"),
                '"' => self.output.push_str("&quot;"),
                '\'' => self.output.push_str("&apos;"),
                '\r' => self.output.push_str("&#13;"),
                '\n' => self.output.push_str("&#10;"),
                '\t' => self.output.push_str("&#9;"),
                ch if xml_character(ch) => self.output.push(ch),
                _ => return Err(CursorError::Xml("invalid XML character")),
            }
            self.check_size()?;
        }
        Ok(())
    }

    fn cdata(&mut self, text: &str) -> Result<(), CursorError> {
        if text.len() > MAX_XML_BYTES.saturating_sub(self.output.len()) {
            return Err(CursorError::Limit("XML output too large"));
        }
        if !text.chars().all(xml_character) {
            return Err(CursorError::Xml("invalid XML character"));
        }
        self.output.push_str("<![CDATA[");
        for (index, part) in text.split_inclusive('>').enumerate() {
            if index != 0 {
                self.check_size()?;
            }
            // Carriage returns are subject to XML line-end normalization in CDATA.
            let (content, suffix) = part
                .strip_suffix("]]>")
                .map_or((part, ""), |part| (part, "]]]]><![CDATA[>"));
            for (index, line) in content.split('\r').enumerate() {
                if index != 0 {
                    self.output.push_str("]]>&#13;<![CDATA[");
                }
                self.output.push_str(line);
                self.check_size()?;
            }
            self.output.push_str(suffix);
        }
        self.output.push_str("]]>");
        self.check_size()
    }
}

fn xml_cell<'a>(
    cell: &'a CursorCell,
    column: &CursorColumn,
    preserve: bool,
) -> Result<Option<Cow<'a, str>>, CursorError> {
    use CursorCell as C;
    use CursorType as T;
    let invalid = || CursorError::Value(format!("invalid XML value for {}", column.name));
    let text = match (column.data_type, cell) {
        (_, C::Null) if column.nullable => return Ok(None),
        (T::Character, C::Character(text)) | (T::Varchar, C::Varchar(text)) => {
            if text.chars().nth(column.width).is_some() {
                return Err(invalid());
            }
            Cow::Borrowed(if preserve {
                text.as_str()
            } else {
                text.trim_end_matches(' ')
            })
        }
        (T::Double, C::Double(value)) if value.is_finite() => {
            // Render at least the declared scale and retain any additional digits
            // necessary to read the same binary double back.
            let scale = usize::from(column.scale);
            let fixed = format!("{value:.scale$}");
            if fixed.parse::<f64>().ok() == Some(*value) {
                fixed.into()
            } else {
                value.to_string().into()
            }
        }
        (T::Numeric, C::Numeric(value)) | (T::Float, C::Float(value)) if value.is_finite() => {
            let scale = usize::from(column.scale);
            let fixed = format!("{value:.scale$}");
            if fixed.len() > column.width || fixed.parse::<f64>().ok() != Some(*value) {
                return Err(invalid());
            }
            fixed.into()
        }
        (T::Integer, C::Integer(_))
        | (T::Currency, C::Currency(_))
        | (T::Logical, C::Logical(_))
        | (T::Date, C::Date(_))
        | (T::DateTime, C::DateTime(_))
        | (T::Memo, C::Memo(_)) => display_cell(cell).ok_or_else(invalid)?,
        _ => return Err(invalid()),
    };
    Ok(Some(text))
}

fn xsd_type(kind: CursorType) -> &'static str {
    match kind {
        CursorType::Numeric | CursorType::Float | CursorType::Currency => "decimal",
        CursorType::Integer => "int",
        CursorType::Double => "double",
        CursorType::Logical => "boolean",
        CursorType::Date => "date",
        CursorType::DateTime => "dateTime",
        _ => "string",
    }
}

fn write_schema(
    writer: &mut XmlWriter,
    row_name: &str,
    columns: &[CursorColumn],
    attributes: bool,
) {
    writer.line(1);
    let out = &mut writer.output;
    write!(
        out,
        "<xs:schema xmlns:xs=\"{XSD}\" xmlns:vfp=\"{CURSOR_NS}\">"
    )
    .unwrap();
    write!(out, "<xs:element name=\"VFPData\"><xs:complexType><xs:sequence><xs:element name=\"{row_name}\" minOccurs=\"0\" maxOccurs=\"unbounded\"><xs:complexType>").unwrap();
    if !attributes {
        out.push_str("<xs:sequence>");
    }
    for column in columns {
        let tag = if attributes { "attribute" } else { "element" };
        write!(out, "<xs:{tag} name=\"{}\" type=\"xs:{}\" vfp:kind=\"{}\" vfp:width=\"{}\" vfp:scale=\"{}\"", column.name, xsd_type(column.data_type), column.data_type.code(), column.width, column.scale).unwrap();
        if column.no_cp_trans {
            out.push_str(" vfp:noCpTrans=\"true\"");
        }
        if let Some(auto) = column.auto_increment {
            write!(
                out,
                " vfp:nextValue=\"{}\" vfp:step=\"{}\"",
                auto.next_value, auto.step
            )
            .unwrap();
        }
        if attributes && !column.nullable {
            out.push_str(" use=\"required\"");
        }
        if !attributes && column.nullable {
            out.push_str(" nillable=\"true\" minOccurs=\"0\"");
        }
        out.push_str("/>");
    }
    if !attributes {
        out.push_str("</xs:sequence>");
    }
    out.push_str(
        "</xs:complexType></xs:element></xs:sequence></xs:complexType></xs:element></xs:schema>",
    );
}

/// Export a cursor as VFPData XML. Formats 1 and 2 carry an XML declaration.
/// Format 3 uses generic `row` elements and omits the declaration unless an
/// explicit UTF-8 declaration is requested. Attribute NULLs are
/// omitted. Element NULLs carry xsi:nil, keeping them distinct from empty text.
pub fn cursor_to_xml(
    row_name: &str,
    columns: &[CursorColumn],
    rows: &[Vec<CursorCell>],
    options: XmlOptions<'_>,
) -> Result<String, CursorError> {
    validate_columns(columns)?;
    if !matches!(options.output_format, 1..=3) {
        return Err(CursorError::Value("invalid XML output format".into()));
    }
    let row_name = if options.output_format == 3 {
        "row"
    } else {
        row_name
    };
    if !identifier(row_name) {
        return Err(CursorError::Schema("invalid XML row name".into()));
    }
    check_grid(rows.len(), columns.len())?;
    let attributes = options.output_format == 2;
    if attributes && columns.iter().any(|column| column.name == "xmlns") {
        return Err(CursorError::Schema(
            "xmlns is reserved in attribute XML".into(),
        ));
    }
    let preserve = options.flags & XML_PRESERVE_SPACE != 0;
    let paired_empty = options.flags & XML_PAIRED_EMPTY != 0;
    let with_cdata = options.flags & XML_MEMO_CDATA != 0 && !attributes;
    let utf8 = options.flags & 32 != 0;
    let inline = options.schema_location == Some("1");
    let location = options
        .schema_location
        .filter(|value| !value.is_empty() && !inline);
    let mut writer = XmlWriter {
        output: String::new(),
        indent: options.flags & XML_INDENT != 0,
    };
    if options.output_format != 3 || utf8 {
        writer.output.push_str("<?xml version=\"1.0\"");
        if utf8 {
            writer.output.push_str(" encoding=\"UTF-8\"");
        }
        writer.output.push_str("?>");
        writer.line(0);
    }
    writer.output.push_str("<VFPData");
    let xsi = location.is_some() || (!attributes && columns.iter().any(|column| column.nullable));
    if xsi {
        write!(writer.output, " xmlns:xsi=\"{XSI}\"").unwrap();
    }
    if let Some(location) = location {
        writer.output.push_str(" xsi:noNamespaceSchemaLocation=\"");
        writer.escape(location)?;
        writer.output.push('"');
    }
    writer.output.push('>');
    if inline {
        write_schema(&mut writer, row_name, columns, attributes);
    }
    let mut items = 1 + usize::from(xsi) + usize::from(location.is_some());
    if inline {
        // Schema declarations and their attributes, through the row complexType.
        items += 12 + usize::from(!attributes);
        for column in columns {
            items += 6
                + usize::from(column.no_cp_trans)
                + 2 * usize::from(column.auto_increment.is_some())
                + if attributes {
                    usize::from(!column.nullable)
                } else {
                    2 * usize::from(column.nullable)
                };
        }
    }
    for row in rows {
        if row.len() != columns.len() {
            return Err(CursorError::Value(
                "XML row width differs from schema".into(),
            ));
        }
        writer.line(1);
        items += 1;
        write!(writer.output, "<{row_name}").unwrap();
        if !attributes {
            writer.output.push('>');
        }
        for (column, cell) in columns.iter().zip(row) {
            let text = xml_cell(cell, column, preserve)?;
            let name = &column.name;
            if attributes {
                if let Some(text) = text {
                    items += 1;
                    write!(writer.output, " {name}=\"").unwrap();
                    writer.escape(&text)?;
                    writer.output.push('"');
                }
            } else {
                items += 1 + usize::from(text.is_none());
                writer.line(2);
                write!(writer.output, "<{name}").unwrap();
                if text.is_none() {
                    writer.output.push_str(" xsi:nil=\"true\"");
                }
                match text {
                    Some(text) if !text.is_empty() => {
                        writer.output.push('>');
                        if with_cdata && column.data_type == CursorType::Memo {
                            writer.cdata(&text)?;
                        } else {
                            writer.escape(&text)?;
                        }
                        write!(writer.output, "</{name}>").unwrap();
                    }
                    _ if paired_empty => write!(writer.output, "></{name}>").unwrap(),
                    _ => writer.output.push_str("/>"),
                }
            }
            writer.check_size()?;
        }
        if items > MAX_XML_ITEMS {
            return Err(CursorError::Limit("too many XML elements or attributes"));
        }
        if attributes {
            writer.output.push_str("/>");
        } else {
            writer.line(1);
            write!(writer.output, "</{row_name}>").unwrap();
        }
        writer.check_size()?;
    }
    writer.line(0);
    writer.output.push_str("</VFPData>");
    writer.check_size()?;
    Ok(writer.output)
}

fn check_grid(rows: usize, columns: usize) -> Result<(), CursorError> {
    if rows > MAX_XML_ITEMS || rows.saturating_mul(columns) > MAX_CELLS {
        return Err(CursorError::Limit("too many cursor cells"));
    }
    Ok(())
}

fn xml_character(ch: char) -> bool {
    matches!(ch, '\t' | '\n' | '\r' | '\u{20}'..='\u{d7ff}' | '\u{e000}'..='\u{fffd}' | '\u{10000}'..='\u{10ffff}')
}

fn name_start(ch: char) -> bool {
    matches!(ch, 'A'..='Z' | 'a'..='z' | '_' | ':' | '\u{c0}'..='\u{d6}' | '\u{d8}'..='\u{f6}'
        | '\u{f8}'..='\u{2ff}' | '\u{370}'..='\u{37d}' | '\u{37f}'..='\u{1fff}' | '\u{200c}'..='\u{200d}'
        | '\u{2070}'..='\u{218f}' | '\u{2c00}'..='\u{2fef}' | '\u{3001}'..='\u{d7ff}'
        | '\u{f900}'..='\u{fdcf}' | '\u{fdf0}'..='\u{fffd}' | '\u{10000}'..='\u{effff}')
}

fn name_char(ch: char) -> bool {
    name_start(ch)
        || matches!(ch, '-' | '.' | '0'..='9' | '\u{b7}' | '\u{300}'..='\u{36f}' | '\u{203f}'..='\u{2040}')
}

fn xml_space(ch: char) -> bool {
    matches!(ch, ' ' | '\n' | '\r' | '\t')
}

fn only_space(text: &str) -> bool {
    text.chars().all(xml_space)
}

fn normalize_xml(raw: &str, attribute: bool) -> Cow<'_, str> {
    if !raw.contains('\r') && !(attribute && raw.contains(['\t', '\n'])) {
        return Cow::Borrowed(raw);
    }
    let mut normalized = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        let ch = if ch == '\r' {
            chars.next_if_eq(&'\n');
            '\n'
        } else {
            ch
        };
        normalized.push(if attribute && matches!(ch, '\n' | '\t') {
            ' '
        } else {
            ch
        });
    }
    Cow::Owned(normalized)
}

fn decode_xml(raw: &str, attribute: bool) -> Result<Cow<'_, str>, CursorError> {
    let mut parts = raw.split('&');
    let first = parts.next().unwrap_or("");
    let Some(mut part) = parts.next() else {
        return Ok(normalize_xml(first, attribute));
    };
    let mut text = normalize_xml(first, attribute).into_owned();
    loop {
        let (entity, tail) = part
            .split_once(';')
            .ok_or(CursorError::Xml("unterminated entity"))?;
        let ch = match entity {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ => entity.strip_prefix('#').and_then(|number| {
                let (digits, radix) = number
                    .strip_prefix('x')
                    .map_or((number, 10), |digits| (digits, 16));
                if digits.is_empty()
                    || digits.len() > 32
                    || !digits.chars().all(|ch| ch.is_digit(radix))
                {
                    return None;
                }
                char::from_u32(u32::from_str_radix(digits, radix).ok()?)
            }),
        }
        .filter(|&ch| xml_character(ch))
        .ok_or(CursorError::Xml("invalid or unknown entity"))?;
        text.push(ch);
        text.push_str(&normalize_xml(tail, attribute));
        let Some(next) = parts.next() else { break };
        part = next;
    }
    Ok(text.into())
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Namespace {
    Unqualified,
    Schema,
    Instance,
    Cursor,
    Other,
}

fn namespace(uri: &str) -> Namespace {
    match uri {
        "" => Namespace::Unqualified,
        XSD => Namespace::Schema,
        XSI => Namespace::Instance,
        CURSOR_NS => Namespace::Cursor,
        _ => Namespace::Other,
    }
}

struct XmlAttribute<'a> {
    name: &'a str,
    namespace: Namespace,
    text: Cow<'a, str>,
}

struct XmlElement<'a> {
    name: &'a str,
    namespace: Namespace,
    attributes: Vec<XmlAttribute<'a>>,
    children: Vec<XmlElement<'a>>,
    text: String,
}

impl<'a> XmlElement<'a> {
    fn attr(&self, namespace: Namespace, name: &str) -> Option<&str> {
        self.attributes
            .iter()
            .find(|attr| attr.namespace == namespace && attr.name == name)
            .map(|attr| attr.text.as_ref())
    }

    fn xsd_children(&self, name: &'static str) -> impl Iterator<Item = &XmlElement<'a>> {
        self.children
            .iter()
            .filter(move |child| child.namespace == Namespace::Schema && child.name == name)
    }
}

struct XmlParser<'a> {
    rest: &'a str,
    /// A combined element and attribute budget.
    items: usize,
    namespaces: Vec<(&'a str, Cow<'a, str>)>,
}

impl<'a> XmlParser<'a> {
    fn parse(input: &'a str) -> Result<XmlElement<'a>, CursorError> {
        if input.len() > MAX_XML_BYTES {
            return Err(CursorError::Limit("XML input too large"));
        }
        if !input.chars().all(xml_character) {
            return Err(CursorError::Xml("invalid XML character"));
        }
        let mut parser = Self {
            rest: input.strip_prefix('\u{feff}').unwrap_or(input),
            items: 0,
            namespaces: vec![("xml", Cow::Borrowed(XML))],
        };
        if parser
            .rest
            .strip_prefix("<?xml")
            .and_then(|tail| tail.chars().next())
            .is_some_and(xml_space)
        {
            parser.declaration()?;
        }
        parser.misc()?;
        let root = parser.element(1)?;
        parser.misc()?;
        if !parser.rest.is_empty() {
            return Err(CursorError::Xml("content after root element"));
        }
        Ok(root)
    }

    fn space(&mut self) -> bool {
        let before = self.rest.len();
        self.rest = self.rest.trim_start_matches(xml_space);
        self.rest.len() < before
    }

    fn eat(&mut self, literal: &str) -> bool {
        if let Some(tail) = self.rest.strip_prefix(literal) {
            self.rest = tail;
            true
        } else {
            false
        }
    }

    fn require(&mut self, literal: &str) -> Result<(), CursorError> {
        self.eat(literal)
            .then_some(())
            .ok_or(CursorError::Xml("unexpected markup"))
    }

    fn until(&mut self, delimiter: &str) -> Result<&'a str, CursorError> {
        let (value, rest) = self
            .rest
            .split_once(delimiter)
            .ok_or(CursorError::Xml("unterminated markup"))?;
        self.rest = rest;
        Ok(value)
    }

    fn name(&mut self) -> Result<&'a str, CursorError> {
        let mut chars = self.rest.char_indices();
        if !chars.next().is_some_and(|(_, ch)| name_start(ch)) {
            return Err(CursorError::Xml("expected XML name"));
        }
        let end = chars
            .find(|&(_, ch)| !name_char(ch))
            .map_or(self.rest.len(), |(end, _)| end);
        let (name, rest) = self.rest.split_at(end);
        if name.len() > MAX_XML_NAME_BYTES {
            return Err(CursorError::Limit("XML name too long"));
        }
        self.rest = rest;
        Ok(name)
    }

    fn quoted(&mut self) -> Result<&'a str, CursorError> {
        let delimiter = match self.rest.as_bytes().first() {
            Some(b'"') => "\"",
            Some(b'\'') => "'",
            _ => return Err(CursorError::Xml("expected quoted attribute")),
        };
        self.rest = &self.rest[1..];
        self.until(delimiter)
    }

    fn attribute_value(&mut self) -> Result<&'a str, CursorError> {
        self.space();
        self.require("=")?;
        self.space();
        self.quoted()
    }

    fn declaration(&mut self) -> Result<(), CursorError> {
        self.require("<?xml")?;
        self.space();
        self.require("version")?;
        if self.attribute_value()? != "1.0" {
            return Err(CursorError::Xml("unsupported XML version"));
        }
        let mut separated = self.space();
        if separated && self.eat("encoding") {
            let mut encoding = self.attribute_value()?.bytes();
            if !encoding
                .next()
                .is_some_and(|first| first.is_ascii_alphabetic())
                || !encoding
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
            {
                return Err(CursorError::Xml("invalid XML encoding name"));
            }
            separated = self.space();
        }
        if separated && self.eat("standalone") {
            if !matches!(self.attribute_value()?, "yes" | "no") {
                return Err(CursorError::Xml("invalid standalone declaration"));
            }
            self.space();
        }
        self.require("?>")
    }

    fn comment(&mut self) -> Result<(), CursorError> {
        let comment = self.until("-->")?;
        if comment.contains("--") || comment.ends_with('-') {
            return Err(CursorError::Xml("invalid comment"));
        }
        Ok(())
    }

    fn instruction(&mut self) -> Result<(), CursorError> {
        let target = self.name()?;
        if target.eq_ignore_ascii_case("xml") {
            return Err(CursorError::Xml("misplaced XML declaration"));
        }
        if !self.eat("?>") {
            if !self.space() {
                return Err(CursorError::Xml("invalid processing instruction"));
            }
            self.until("?>")?;
        }
        Ok(())
    }

    fn misc(&mut self) -> Result<(), CursorError> {
        loop {
            self.space();
            if self.eat("<!--") {
                self.comment()?;
            } else if self.eat("<?") {
                self.instruction()?;
            } else {
                return Ok(());
            }
        }
    }

    fn charge(&mut self) -> Result<(), CursorError> {
        self.items += 1;
        if self.items > MAX_XML_ITEMS {
            return Err(CursorError::Limit("too many XML elements or attributes"));
        }
        Ok(())
    }

    fn resolve(&self, qname: &'a str, attribute: bool) -> Result<(&'a str, &str), CursorError> {
        let (prefix, local) = if let Some((prefix, local)) = qname.split_once(':') {
            if prefix.is_empty()
                || local.contains(':')
                || !local.chars().next().is_some_and(name_start)
            {
                return Err(CursorError::Xml("invalid qualified name"));
            }
            (prefix, local)
        } else {
            if attribute {
                return Ok((qname, ""));
            }
            ("", qname)
        };
        match self
            .namespaces
            .iter()
            .rev()
            .find(|(bound, _)| *bound == prefix)
        {
            Some((_, uri)) => Ok((local, uri)),
            None if prefix.is_empty() => Ok((local, "")),
            None => Err(CursorError::Xml("undeclared namespace prefix")),
        }
    }

    fn element(&mut self, depth: usize) -> Result<XmlElement<'a>, CursorError> {
        if depth > MAX_XML_DEPTH {
            return Err(CursorError::Limit("XML nesting too deep"));
        }
        self.charge()?;
        self.require("<")?;
        let qualified_name = self.name()?;
        let parent_scope = self.namespaces.len();
        let mut attributes = Vec::new();
        let mut seen_names = HashSet::new();
        let closed = loop {
            let separated = self.space();
            if self.eat("/>") {
                break true;
            }
            if self.eat(">") {
                break false;
            }
            if !separated {
                return Err(CursorError::Xml("missing attribute separator"));
            }
            self.charge()?;
            let name = self.name()?;
            if !seen_names.insert(name) {
                return Err(CursorError::Xml("duplicate attribute"));
            }
            let raw = self.attribute_value()?;
            if raw.contains('<') {
                return Err(CursorError::Xml("unescaped attribute text"));
            }
            let text = decode_xml(raw, true)?;
            if name == "xmlns" {
                self.bind_namespace("", text)?;
            } else if let Some(prefix) = name.strip_prefix("xmlns:") {
                if prefix.contains(':') || !prefix.chars().next().is_some_and(name_start) {
                    return Err(CursorError::Xml("invalid namespace prefix"));
                }
                self.bind_namespace(prefix, text)?;
            } else {
                attributes.push((name, text));
            }
        };
        let (name, uri) = self.resolve(qualified_name, false)?;
        let mut element = XmlElement {
            name,
            namespace: namespace(uri),
            attributes: Vec::with_capacity(attributes.len()),
            children: Vec::new(),
            text: String::new(),
        };
        let mut seen_expanded = HashSet::new();
        for (name, text) in attributes {
            let (name, uri) = self.resolve(name, true)?;
            if !seen_expanded.insert((uri, name)) {
                return Err(CursorError::Xml("duplicate expanded attribute"));
            }
            element.attributes.push(XmlAttribute {
                name,
                namespace: namespace(uri),
                text,
            });
        }
        if !closed {
            self.content(&mut element, qualified_name, depth)?;
        }
        self.namespaces.truncate(parent_scope);
        Ok(element)
    }

    fn bind_namespace(&mut self, prefix: &'a str, uri: Cow<'a, str>) -> Result<(), CursorError> {
        if prefix == "xmlns"
            || uri == XMLNS
            || (prefix == "xml") != (uri == XML)
            || (!prefix.is_empty() && uri.is_empty())
        {
            return Err(CursorError::Xml("invalid namespace binding"));
        }
        // Namespace aliases in cursor XML fit within the same size as XML names.
        // Bounding active bindings keeps repeated prefix lookups inexpensive.
        if self.namespaces.len() >= MAX_XML_NAME_BYTES || uri.len() > 1024 {
            return Err(CursorError::Limit("XML namespace limit exceeded"));
        }
        self.namespaces.push((prefix, uri));
        Ok(())
    }

    fn content(
        &mut self,
        node: &mut XmlElement<'a>,
        qualified_name: &str,
        depth: usize,
    ) -> Result<(), CursorError> {
        loop {
            if self.eat("</") {
                if self.name()? != qualified_name {
                    return Err(CursorError::Xml("mismatched closing tag"));
                }
                self.space();
                return self.require(">");
            }
            if self.eat("<!--") {
                self.comment()?;
            } else if self.eat("<![CDATA[") {
                node.text
                    .push_str(&normalize_xml(self.until("]]>")?, false));
            } else if self.eat("<?") {
                self.instruction()?;
            } else if self.rest.starts_with('<') {
                node.children.push(self.element(depth + 1)?);
            } else {
                let end = self
                    .rest
                    .find('<')
                    .ok_or(CursorError::Xml("missing closing tag"))?;
                let (raw, rest) = self.rest.split_at(end);
                if raw.contains("]]>") {
                    return Err(CursorError::Xml("unescaped CDATA terminator"));
                }
                node.text.push_str(&decode_xml(raw, false)?);
                self.rest = rest;
            }
        }
    }
}

struct InlineSchema<'a> {
    row_name: &'a str,
    columns: Vec<CursorColumn>,
}

fn xsd_group<'a, 's>(node: &'s XmlElement<'a>) -> Option<&'s XmlElement<'a>> {
    node.children.iter().find(|child| {
        child.namespace == Namespace::Schema && matches!(child.name, "choice" | "sequence" | "all")
    })
}

fn inline_schema<'a, 's>(schema: &'s XmlElement<'a>) -> Result<InlineSchema<'s>, CursorError> {
    let fail = || CursorError::Schema("unsupported inline VFPData XSD structure".into());
    let root = schema
        .xsd_children("element")
        .find(|element| {
            element
                .attr(Namespace::Unqualified, "name")
                .is_some_and(|name| name.eq_ignore_ascii_case("VFPData"))
        })
        .ok_or_else(fail)?;
    let dataset = root.xsd_children("complexType").next().ok_or_else(fail)?;
    let row = xsd_group(dataset)
        .and_then(|group| group.xsd_children("element").next())
        .ok_or_else(fail)?;
    let row_name = row
        .attr(Namespace::Unqualified, "name")
        .filter(|name| identifier(name))
        .ok_or_else(fail)?;
    let row_type = row.xsd_children("complexType").next().ok_or_else(fail)?;
    let mut fields = xsd_group(row_type)
        .into_iter()
        .flat_map(|group| group.xsd_children("element"))
        .chain(row_type.xsd_children("attribute"));
    let columns = fields
        .by_ref()
        .take(MAX_COLUMNS + 1)
        .map(xsd_field)
        .collect::<Result<Vec<_>, _>>()?;
    validate_columns(&columns)?;
    Ok(InlineSchema { row_name, columns })
}

fn xsd_field(field: &XmlElement<'_>) -> Result<CursorColumn, CursorError> {
    let plain = |name| field.attr(Namespace::Unqualified, name);
    let meta = |name| field.attr(Namespace::Cursor, name);
    let fail = || CursorError::Schema(format!("invalid XSD field {}", plain("name").unwrap_or("")));
    let name = plain("name").ok_or_else(fail)?;
    let restriction = field
        .xsd_children("simpleType")
        .next()
        .and_then(|simple| simple.xsd_children("restriction").next());
    let base = plain("type")
        .or_else(|| restriction.and_then(|element| element.attr(Namespace::Unqualified, "base")))
        .unwrap_or("string")
        .rsplit(':')
        .next()
        .unwrap_or("");
    let facet = |name| {
        restriction
            .and_then(|element| element.xsd_children(name).next())
            .and_then(|element| element.attr(Namespace::Unqualified, "value"))
    };
    let kind = if let Some(code) = meta("kind") {
        if code == "X" {
            CursorType::Null
        } else {
            CursorType::parse(code).ok_or_else(fail)?
        }
    } else {
        match base {
            "string" | "normalizedString" | "token" => CursorType::Character,
            "boolean" => CursorType::Logical,
            "byte" | "short" | "unsignedByte" | "unsignedShort" | "int" => CursorType::Integer,
            "decimal" if facet("fractionDigits").is_none() => CursorType::Double,
            "decimal" | "integer" => CursorType::Numeric,
            "float" | "double" | "long" | "unsignedInt" => CursorType::Double,
            "date" => CursorType::Date,
            "dateTime" => CursorType::DateTime,
            _ => return Err(fail()),
        }
    };
    let mut column = CursorColumn::new(name, kind);
    let scale = meta("scale").or_else(|| facet("fractionDigits"));
    if let Some(scale) = scale {
        column.scale = scale.parse().map_err(|_| fail())?;
    }
    if let Some(width) = meta("width") {
        column.width = width.parse().map_err(|_| fail())?;
    } else {
        match kind {
            CursorType::Character => {
                let width = facet("maxLength")
                    .map(str::parse::<usize>)
                    .transpose()
                    .map_err(|_| fail())?
                    .unwrap_or(254);
                if width > 254 {
                    column.data_type = CursorType::Memo;
                    column.width = CursorType::Memo.default_width();
                } else {
                    column.width = width.max(1);
                }
            }
            CursorType::Numeric => {
                column.width = facet("totalDigits")
                    .map(str::parse::<usize>)
                    .transpose()
                    .map_err(|_| fail())?
                    .map_or(20, |digits| {
                        digits
                            .saturating_add(1 + usize::from(column.scale > 0))
                            .min(20)
                    });
                if usize::from(column.scale) + 1 >= column.width {
                    column.data_type = CursorType::Double;
                    column.width = 8;
                }
            }
            _ => {}
        }
    }
    column.nullable = if field.name == "attribute" {
        plain("use") != Some("required")
    } else {
        matches!(plain("nillable"), Some("true" | "1")) || plain("minOccurs") == Some("0")
    };
    column.no_cp_trans = meta("noCpTrans") == Some("true");
    if let (Some(next), Some(step)) = (meta("nextValue"), meta("step")) {
        column.auto_increment = Some(AutoIncrement {
            next_value: next.parse().map_err(|_| fail())?,
            step: step.parse().map_err(|_| fail())?,
        });
    }
    Ok(column)
}

type XmlRow<'a> = Vec<(&'a str, Option<&'a str>)>;

fn xml_row<'a>(node: &'a XmlElement<'_>) -> Result<XmlRow<'a>, CursorError> {
    if !only_space(&node.text) {
        return Err(CursorError::Xml("unexpected row text"));
    }
    let mut fields = Vec::new();
    let mut names = HashSet::new();
    let mut add = |name: &'a str, value| {
        if !identifier(name) {
            return Err(CursorError::Schema(format!("invalid XML field {name}")));
        }
        if !names.insert(name.to_ascii_lowercase()) {
            return Err(CursorError::Schema(format!("duplicate XML field {name}")));
        }
        fields.push((name, value));
        Ok(())
    };
    for attr in node
        .attributes
        .iter()
        .filter(|attr| attr.namespace == Namespace::Unqualified)
    {
        add(attr.name, Some(attr.text.as_ref()))?;
    }
    if !fields_are_elements(node) {
        return Err(CursorError::Xml("nested XML field content"));
    }
    for child in &node.children {
        let value = match child.attr(Namespace::Instance, "nil") {
            Some("true" | "1") if child.text.is_empty() => None,
            Some("false" | "0") | None => Some(child.text.as_str()),
            _ => return Err(CursorError::Xml("invalid xsi:nil field")),
        };
        add(child.name, value)?;
    }
    Ok(fields)
}

fn fields_are_elements(node: &XmlElement<'_>) -> bool {
    node.children.iter().all(|child| {
        child.children.is_empty()
            && matches!(child.namespace, Namespace::Unqualified | Namespace::Other)
    })
}

fn inferred_kind(text: &str) -> CursorType {
    let trimmed = text.trim();
    if trimmed.len() > 1 && logical_text(trimmed).is_some() {
        CursorType::Logical
    } else if parse_date(trimmed).is_some() {
        CursorType::Date
    } else if parse_date_time(trimmed).is_some() {
        CursorType::DateTime
    } else if trimmed.parse::<f64>().is_ok_and(f64::is_finite) {
        CursorType::Numeric
    } else {
        CursorType::Character
    }
}

struct InferredColumn {
    name: String,
    kind: CursorType,
    text_width: usize,
    numeric_whole: usize,
    numeric_scale: usize,
    present: usize,
}

impl InferredColumn {
    fn observe(&mut self, text: &str) {
        self.present += 1;
        self.text_width = self.text_width.max(text.chars().count());
        let kind = inferred_kind(text);
        if self.kind == CursorType::Null {
            self.kind = kind;
        } else if self.kind != kind {
            self.kind = CursorType::Character;
        }
        if kind == CursorType::Numeric {
            let canonical = text
                .trim()
                .parse::<f64>()
                .expect("inferred finite number")
                .to_string();
            let (whole, fraction) = canonical.split_once('.').unwrap_or((&canonical, ""));
            self.numeric_whole = self.numeric_whole.max(whole.len());
            self.numeric_scale = self.numeric_scale.max(fraction.len());
        }
    }

    fn finish(self, row_count: usize) -> CursorColumn {
        let numeric_width =
            self.numeric_whole + self.numeric_scale + usize::from(self.numeric_scale > 0);
        let kind = match self.kind {
            CursorType::Character if self.text_width > 254 => CursorType::Memo,
            CursorType::Numeric if numeric_width > 20 => CursorType::Double,
            kind => kind,
        };
        let mut column = CursorColumn::new(self.name, kind);
        column.nullable = self.present < row_count;
        match kind {
            CursorType::Character => column.width = self.text_width.max(1),
            CursorType::Numeric => {
                column.width = numeric_width;
                column.scale = self.numeric_scale as u8;
            }
            _ => {}
        }
        column
    }
}

fn infer_columns(rows: &[XmlRow<'_>]) -> Result<Vec<CursorColumn>, CursorError> {
    let mut positions = HashMap::new();
    let mut columns = Vec::<InferredColumn>::new();
    for row in rows {
        for &(name, value) in row {
            let pos = *positions
                .entry(name.to_ascii_lowercase())
                .or_insert(columns.len());
            if pos == columns.len() {
                if pos == MAX_COLUMNS {
                    return Err(CursorError::Limit("too many columns"));
                }
                columns.push(InferredColumn {
                    name: name.to_owned(),
                    kind: CursorType::Null,
                    text_width: 0,
                    numeric_whole: 0,
                    numeric_scale: 0,
                    present: 0,
                });
            }
            if let Some(text) = value {
                columns[pos].observe(text);
            }
        }
    }
    Ok(columns
        .into_iter()
        .map(|column| column.finish(rows.len()))
        .collect())
}

fn import_cell(value: Option<&str>, column: &CursorColumn) -> Result<CursorCell, CursorError> {
    let Some(value) = value else {
        return cast_cell(CursorCell::Null, column);
    };
    let text = |width| fit_text(value, width, false);
    match column.data_type {
        CursorType::Character => Ok(CursorCell::Character(text(column.width))),
        CursorType::Varchar => Ok(CursorCell::Varchar(text(column.width))),
        CursorType::Memo => Ok(CursorCell::Memo(value.to_owned())),
        kind if kind.is_numeric()
            && (value.trim().is_empty() || value.bytes().all(|byte| byte == b'*')) =>
        {
            Ok(kind.blank())
        }
        CursorType::Date | CursorType::DateTime if value.eq_ignore_ascii_case("EMPTY") => {
            Ok(column.data_type.blank())
        }
        _ => cast_cell(CursorCell::Character(value.to_owned()), column),
    }
}

/// Import element- or attribute-centric VFPData. A supplied target schema takes
/// precedence over inline XSD. Unmatched source fields are ignored for a target
/// schema. Missing fields become NULL or their type's blank value as allowed.
/// The caller decodes the input to a Rust string, including legacy VFP code pages.
/// DTDs and external entities are rejected, and schema locations are references
/// only. Document size, nesting, token count, and the output grid are bounded.
pub fn xml_to_cursor(
    input: &str,
    target: Option<&[CursorColumn]>,
) -> Result<CursorData, CursorError> {
    let root = XmlParser::parse(input)?;
    if !root.name.eq_ignore_ascii_case("VFPData")
        || !matches!(root.namespace, Namespace::Unqualified | Namespace::Other)
        || !only_space(&root.text)
    {
        return Err(CursorError::Xml("expected VFPData root"));
    }
    let mut schema = None;
    let mut row_nodes = Vec::new();
    for child in &root.children {
        if child.namespace == Namespace::Schema && child.name == "schema" {
            if schema.replace(child).is_some() {
                return Err(CursorError::Schema("multiple inline schemas".into()));
            }
        } else if matches!(child.namespace, Namespace::Unqualified | Namespace::Other) {
            row_nodes.push(child);
        } else {
            return Err(CursorError::Xml("unexpected VFPData child"));
        }
    }
    let schema = if target.is_none() {
        schema.map(inline_schema).transpose()?
    } else {
        None
    };
    if let Some(name) = schema
        .as_ref()
        .map(|schema| schema.row_name)
        .or_else(|| row_nodes.first().map(|row| row.name))
        && (!identifier(name)
            || row_nodes
                .iter()
                .any(|row| !row.name.eq_ignore_ascii_case(name)))
    {
        return Err(CursorError::Xml("inconsistent row name"));
    }
    let parsed_rows = row_nodes
        .into_iter()
        .map(xml_row)
        .collect::<Result<Vec<_>, _>>()?;
    let infer = target.is_none() && schema.is_none();
    let columns = match (target, schema) {
        (Some(target), _) => {
            validate_columns(target)?;
            target.to_vec()
        }
        (_, Some(schema)) => schema.columns,
        _ => infer_columns(&parsed_rows)?,
    };
    validate_columns(&columns)?;
    check_grid(parsed_rows.len(), columns.len())?;
    let indices: HashMap<_, _> = columns
        .iter()
        .enumerate()
        .map(|(index, column)| (column.name.to_ascii_lowercase(), index))
        .collect();
    let defaults: Vec<_> = columns
        .iter()
        .map(|column| {
            if column.nullable {
                CursorCell::Null
            } else {
                column.data_type.blank()
            }
        })
        .collect();
    let rows = parsed_rows
        .into_iter()
        .map(|source| {
            let mut row = defaults.clone();
            for (name, value) in source {
                if let Some(&index) = indices.get(&name.to_ascii_lowercase()) {
                    let column = &columns[index];
                    // Inferred numerics are already finite. Keep their binary value
                    // instead of rounding a second time through the declared scale.
                    row[index] = match value {
                        Some(value) if infer && column.data_type == CursorType::Numeric => {
                            CursorCell::Numeric(value.trim().parse().map_err(|_| {
                                CursorError::Value("invalid inferred number".into())
                            })?)
                        }
                        _ => import_cell(value, column)?,
                    };
                }
            }
            Ok(row)
        })
        .collect::<Result<Vec<_>, CursorError>>()?;
    Ok(CursorData { columns, rows })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn character(text: &str) -> CursorCell {
        CursorCell::Character(text.into())
    }

    fn spec(fields: &str) -> CursorSpec {
        parse_create_cursor(&format!("CREATE CURSOR people ({fields})")).unwrap()
    }

    fn xml(format: u8, flags: u32, fields: &str, row: Vec<CursorCell>) -> String {
        cursor_to_xml(
            "people",
            &spec(fields).columns,
            &[row],
            XmlOptions {
                output_format: format,
                flags,
                ..XmlOptions::default()
            },
        )
        .unwrap()
    }

    fn data(input: &str) -> CursorData {
        xml_to_cursor(input, None).unwrap()
    }

    fn date() -> VfpDate {
        VfpDate::new(2024, 2, 29).unwrap()
    }

    #[test]
    fn default_element_xml() {
        assert_eq!(
            xml(
                1,
                0,
                "id I, name C(20)",
                vec![CursorCell::Integer(1), character("Ada")]
            ),
            r#"<?xml version="1.0"?><VFPData><people><id>1</id><name>Ada</name></people></VFPData>"#
        );
    }

    #[test]
    fn attribute_xml() {
        assert!(xml(2, 0, "id I", vec![CursorCell::Integer(1)]).contains(r#"<people id="1"/>"#));
    }

    #[test]
    fn raw_element_xml() {
        assert_eq!(
            xml(3, 0, "id I", vec![CursorCell::Integer(1)]),
            "<VFPData><row><id>1</id></row></VFPData>"
        );
    }

    #[test]
    fn raw_xml_explicit_utf8() {
        assert!(
            xml(3, XML_UTF8_DECLARATION, "c C(4)", vec![character("é")])
                .starts_with(r#"<?xml version="1.0" encoding="UTF-8"?>"#)
        );
    }

    #[test]
    fn indented_xml() {
        assert!(
            xml(1, XML_INDENT, "name C(10)", vec![character("Ada")])
                .contains("\n<VFPData>\n  <people>\n    <name>Ada</name>\n  </people>\n</VFPData>")
        );
    }

    #[test]
    fn paired_empty_tags() {
        let body = xml(
            1,
            XML_PAIRED_EMPTY,
            "a C(4), b D NULL",
            vec![character(""), CursorCell::Null],
        );
        assert!(body.contains(r#"<a></a><b xsi:nil="true"></b>"#));
    }

    #[test]
    fn attribute_blank_and_null_remain_distinct() {
        let body = xml(
            2,
            XML_PAIRED_EMPTY,
            "a C(4), b C(4) NULL",
            vec![character(""), CursorCell::Null],
        );
        assert!(body.contains(r#"<people a=""/>"#));
    }

    #[test]
    fn trim_character_padding() {
        assert!(xml(1, 0, "c C(10)", vec![character("  ñ  ")]).contains("<c>  ñ</c>"));
    }

    #[test]
    fn preserve_character_padding() {
        assert!(
            xml(1, XML_PRESERVE_SPACE, "c C(10)", vec![character("  ñ  ")])
                .contains("<c>  ñ  </c>")
        );
    }

    #[test]
    fn entity_escape_in_both_formats() {
        for format in [1, 2] {
            let body = xml(format, 0, "c C(20)", vec![character("&<>\"'\r\t\n")]);
            assert!(body.contains("&amp;&lt;&gt;&quot;&apos;&#13;&#9;&#10;"));
            assert_eq!(data(&body).rows, vec![vec![character("&<>\"'\r\t\n")]]);
        }
    }

    #[test]
    fn memo_cdata_with_terminator_and_line_ends() {
        let body = xml(
            1,
            XML_MEMO_CDATA,
            "m M",
            vec![CursorCell::Memo("memo]]>\r\n<&".into())],
        );
        assert!(body.contains("<![CDATA[memo]]]]><![CDATA[>]]>&#13;<![CDATA[\n<&]]>"));
        assert_eq!(
            xml_to_cursor(&body, Some(&spec("m M").columns))
                .unwrap()
                .rows,
            vec![vec![CursorCell::Memo("memo]]>\r\n<&".into())]]
        );
    }

    #[test]
    fn memo_attribute_uses_escaped_text() {
        let body = xml(
            2,
            XML_MEMO_CDATA,
            "m M",
            vec![CursorCell::Memo("x<&   ".into())],
        );
        assert!(body.contains(r#"m="x&lt;&amp;   ""#));
    }

    #[test]
    fn datetime_and_date_serialization() {
        assert!(
            xml(
                1,
                0,
                "d D, t T",
                vec![
                    CursorCell::Date(date()),
                    CursorCell::DateTime(VfpDateTime::new(date(), 3 * 3600 + 4 * 60 + 5).unwrap()),
                ]
            )
            .contains("<d>2024-02-29</d><t>2024-02-29T03:04:05</t>")
        );
    }

    #[test]
    fn currency_is_exact_at_signed_bounds() {
        let body = xml(
            1,
            0,
            "a Y, b Y",
            vec![
                CursorCell::Currency(i64::MIN),
                CursorCell::Currency(i64::MAX),
            ],
        );
        assert!(body.contains("<a>-922337203685477.5808</a><b>922337203685477.5807</b>"));
        assert_eq!(
            xml_to_cursor(&body, Some(&spec("a Y, b Y").columns))
                .unwrap()
                .rows,
            vec![vec![
                CursorCell::Currency(i64::MIN),
                CursorCell::Currency(i64::MAX)
            ]]
        );
    }

    #[test]
    fn double_declared_scale() {
        assert!(xml(1, 0, "b B(4)", vec![CursorCell::Double(1.25)]).contains("<b>1.2500</b>"));
    }

    #[test]
    fn external_schema_reference_is_escaped_and_never_loaded() {
        let body = cursor_to_xml(
            "row",
            &[],
            &[],
            XmlOptions {
                schema_location: Some("https://example.invalid/a?b=1&c=2"),
                ..XmlOptions::default()
            },
        )
        .unwrap();
        assert!(
            body.contains(
                r#"xsi:noNamespaceSchemaLocation="https://example.invalid/a?b=1&amp;c=2""#
            )
        );
        assert!(data(&body).columns.is_empty());
    }

    #[test]
    fn xml_export_rejects_invalid_character() {
        assert!(matches!(
            cursor_to_xml(
                "row",
                &spec("c C(6)").columns,
                &[vec![character("a\0b")]],
                XmlOptions::default()
            ),
            Err(CursorError::Xml(_))
        ));
    }

    #[test]
    fn xml_export_rejects_mismatched_row() {
        assert!(matches!(
            cursor_to_xml(
                "row",
                &spec("id I").columns,
                &[vec![]],
                XmlOptions::default()
            ),
            Err(CursorError::Value(_))
        ));
    }

    #[test]
    fn xml_export_rejects_invalid_format() {
        assert!(matches!(
            cursor_to_xml(
                "row",
                &[],
                &[],
                XmlOptions {
                    output_format: 4,
                    ..XmlOptions::default()
                }
            ),
            Err(CursorError::Value(_))
        ));
    }

    fn assert_round_trip(format: u8) {
        let fields = "id I AUTOINC NEXTVALUE -1 STEP 2, c C(10) NOCPTRANS, v V(6), \
                      n N(10,2), f F(10,3), b B(4), y Y, l L, d D, t T, m M, gone C(4) NULL";
        let mut table = spec(fields).build(None).unwrap();
        let cells = vec![
            character("123"),
            CursorCell::Varchar("true".into()),
            CursorCell::Numeric(12.5),
            CursorCell::Float(-0.123),
            CursorCell::Double(1.23456789),
            CursorCell::Currency(1201),
            CursorCell::Logical(true),
            CursorCell::Date(VfpDate::BLANK),
            CursorCell::DateTime(VfpDateTime::new(date(), 12).unwrap()),
            CursorCell::Memo("  <memo> & text  ".into()),
            CursorCell::Null,
        ];
        table.insert(cells).unwrap();
        let expected = table.query(false, |_| true);
        let flags = XML_INDENT | XML_UTF8_DECLARATION | XML_PRESERVE_SPACE | XML_MEMO_CDATA;
        let output = cursor_to_xml(
            "people",
            &expected.columns,
            &expected.rows,
            XmlOptions {
                output_format: format,
                flags,
                schema_location: Some("1"),
            },
        )
        .unwrap();
        assert_eq!(data(&output), expected);
        assert_eq!(
            xml_to_cursor(&output, Some(&expected.columns)).unwrap(),
            expected
        );
    }

    #[test]
    fn round_trip_element_schema_and_cells() {
        assert_round_trip(1);
    }

    #[test]
    fn round_trip_attribute_schema_and_cells() {
        assert_round_trip(2);
    }

    #[test]
    fn round_trip_raw_schema_and_cells() {
        assert_round_trip(3);
    }

    #[test]
    fn empty_cursor_keeps_inline_schema() {
        let fields = spec("id I, remaining N(12,4) NULL").columns;
        let output = cursor_to_xml(
            "people",
            &fields,
            &[],
            XmlOptions {
                schema_location: Some("1"),
                ..XmlOptions::default()
            },
        )
        .unwrap();
        assert_eq!(
            data(&output),
            CursorData {
                columns: fields,
                rows: vec![]
            }
        );
    }

    #[test]
    fn infer_element_types_and_case_insensitive_names() {
        let inferred = data(
            r#"
            <VFPData xmlns:n="http://www.w3.org/2001/XMLSchema-instance">
              <row><s>x</s><n>1.25</n><b>true</b><d>2024-02-29</d><t>2024-02-29T00:00:25</t><z n:nil="true"/></row>
              <row><S>y</S><N>-7</N><b>.F.</b><d>2025-01-01</d><t>2025-01-01T00:00:00</t><z n:nil="1"/></row>
            </VFPData>
        "#,
        );
        assert_eq!(
            inferred
                .columns
                .iter()
                .map(|col| col.data_type)
                .collect::<Vec<_>>(),
            vec![
                CursorType::Character,
                CursorType::Numeric,
                CursorType::Logical,
                CursorType::Date,
                CursorType::DateTime,
                CursorType::Null
            ]
        );
        assert_eq!(
            inferred.rows[0],
            vec![
                character("x"),
                CursorCell::Numeric(1.25),
                CursorCell::Logical(true),
                CursorCell::Date(date()),
                CursorCell::DateTime(VfpDateTime::new(date(), 25).unwrap()),
                CursorCell::Null
            ]
        );
    }

    #[test]
    fn infer_attribute_missing_cell_and_mixed_types() {
        let inferred =
            data(r#"<VFPData><row x="1" y="hello"/><row x="true"/><row y="world"/></VFPData>"#);
        assert_eq!(inferred.columns[0].data_type, CursorType::Character);
        assert!(inferred.columns.iter().all(|col| col.nullable));
        assert_eq!(
            inferred.rows,
            vec![
                vec![character("1"), character("hello")],
                vec![character("true"), CursorCell::Null],
                vec![CursorCell::Null, character("world")],
            ]
        );
    }

    #[test]
    fn infer_wider_values_as_double_and_memo() {
        let chars = "x".repeat(300);
        let body = format!(r#"<VFPData><row n="1e40" m="{chars}"/></VFPData>"#);
        let result = data(&body);
        assert_eq!(
            result.rows,
            vec![vec![CursorCell::Double(1e40), CursorCell::Memo(chars)]]
        );
    }

    #[test]
    fn import_target_order_types_and_missing_fields() {
        let target = spec("qty I, code C(3), note M NULL, missing L").columns;
        let imported = xml_to_cursor(
            r#"<VFPData><row Code="001X" ignored="abc" QTY="19"/></VFPData>"#,
            Some(&target),
        )
        .unwrap();
        assert_eq!(imported.columns, target);
        assert_eq!(
            imported.rows,
            vec![vec![
                CursorCell::Integer(19),
                character("001"),
                CursorCell::Null,
                CursorCell::Logical(false),
            ]]
        );
    }

    #[test]
    fn target_schema_takes_precedence_over_inline_schema() {
        let target = spec("v C(8)").columns;
        let body = cursor_to_xml(
            "row",
            &spec("v I").columns,
            &[vec![CursorCell::Integer(17)]],
            XmlOptions {
                schema_location: Some("1"),
                ..XmlOptions::default()
            },
        )
        .unwrap();
        assert_eq!(
            xml_to_cursor(&body, Some(&target)).unwrap().rows,
            vec![vec![character("17")]]
        );
    }

    #[test]
    fn typed_blank_date_datetime_and_numeric_overflow() {
        let target = spec("d D, t T, n N(6,2), i I").columns;
        let imported = xml_to_cursor(
            "<VFPData><row><d/><t>EMPTY</t><n>*****</n><i/></row></VFPData>",
            Some(&target),
        )
        .unwrap();
        assert_eq!(
            imported.rows,
            vec![vec![
                CursorCell::Date(VfpDate::BLANK),
                CursorCell::DateTime(VfpDateTime::BLANK),
                CursorCell::Numeric(0.0),
                CursorCell::Integer(0),
            ]]
        );
    }

    #[test]
    fn legacy_declaration_and_default_namespace() {
        let result = data(
            r#"<?xml version="1.0" encoding="Windows-1252"?>
            <VfpData xmlns="urn:example"><row><s>café</s></row></VfpData>"#,
        );
        assert_eq!(result.rows, vec![vec![character("café")]]);
    }

    #[test]
    fn standard_inline_xsd_facets() {
        let result = data(
            r#"
          <VFPData xmlns:x="http://www.w3.org/2001/XMLSchema">
           <x:schema><x:element name="VFPData"><x:complexType><x:choice>
            <x:element name="row"><x:complexType><x:sequence>
             <x:element name="a"><x:simpleType><x:restriction base="x:string">
               <x:maxLength value="9"/>
             </x:restriction></x:simpleType></x:element>
             <x:element name="b" type="x:decimal"/>
            </x:sequence></x:complexType></x:element>
           </x:choice></x:complexType></x:element></x:schema>
           <row><a>001</a><b>0.5</b></row>
          </VFPData>
        "#,
        );
        assert_eq!(result.columns[0].width, 9);
        assert_eq!(
            result.rows,
            vec![vec![character("001"), CursorCell::Double(0.5)]]
        );
    }

    #[test]
    fn numeric_entities_cdata_and_comments() {
        let result = data(
            "\u{feff}<?xml version='1.0' standalone='yes'?><?test a?>\
            <!--before--><VFPData><row><x>&#65;&#x1F600;<![CDATA[<x>]]><!-- inside -->z</x>\
            </row></VFPData><!--after-->",
        );
        assert_eq!(result.rows, vec![vec![character("A😀<x>z")]]);
    }

    #[test]
    fn xml_normalizes_literal_line_ends_with_attribute_rules() {
        let result = data("<VFPData><row a='x\r\ny\tz'><b>x\r\ny\rz</b></row></VFPData>");
        assert_eq!(
            result.rows,
            vec![vec![character("x y z"), character("x\ny\nz")]]
        );
    }

    macro_rules! rejects_xml {
        ($($name:ident: $input:literal),+ $(,)?) => {$(
            #[test]
            fn $name() {
                assert!(xml_to_cursor($input, None).is_err());
            }
        )+};
    }

    rejects_xml! {
        reject_mismatched_tags: "<VFPData><row><a>x</b></row></VFPData>",
        reject_truncated_xml: "<VFPData><row>",
        reject_trailing_root: "<VFPData/><VFPData/>",
        reject_doctype: "<!DOCTYPE VFPData [<!ENTITY x SYSTEM 'x'>]><VFPData/>",
        reject_unknown_entity: "<VFPData><row><a>&unknown;</a></row></VFPData>",
        reject_surrogate_entity: "<VFPData><row><a>&#xD800;</a></row></VFPData>",
        reject_unterminated_entity: "<VFPData><row><a>&amp</a></row></VFPData>",
        reject_numeric_entity_with_sign: "<VFPData><row><a>&#+65;</a></row></VFPData>",
        reject_repeated_attribute: "<VFPData><row a='1' a='2'/></VFPData>",
        reject_expanded_duplicate: "<VFPData xmlns:a='urn:x' xmlns:b='urn:x'><row a:x='1' b:x='2'/></VFPData>",
        reject_unescaped_attribute: "<VFPData><row a='<'/></VFPData>",
        reject_unquoted_attribute: "<VFPData><row a=1/></VFPData>",
        reject_missing_attribute_separator: "<VFPData><row a='1'b='2'/></VFPData>",
        reject_malformed_comment: "<!-- a--b --><VFPData/>",
        reject_misplaced_declaration: "<!-- a --><?xml version='1.0'?><VFPData/>",
        reject_unknown_namespace_prefix: "<VFPData><n:row/></VFPData>",
        reject_unescaped_cdata_terminator: "<VFPData><row><a>]]></a></row></VFPData>",
        reject_nested_field: "<VFPData><row><a><b>1</b></a></row></VFPData>",
        reject_nil_with_text: "<VFPData xmlns:x='http://www.w3.org/2001/XMLSchema-instance'><row><a x:nil='true'>data</a></row></VFPData>",
        reject_inconsistent_row_alias: "<VFPData><row/><other/></VFPData>",
        reject_duplicate_xml_cursor_field: "<VFPData><row><a>one</a><A>two</A></row></VFPData>",
    }

    #[test]
    fn reject_oversized_xml() {
        assert_eq!(
            xml_to_cursor(&"x".repeat(MAX_XML_BYTES + 1), None),
            Err(CursorError::Limit("XML input too large"))
        );
    }

    #[test]
    fn reject_deep_xml() {
        let nested = "<r>".repeat(MAX_XML_DEPTH) + &"</r>".repeat(MAX_XML_DEPTH);
        let body = format!("<VFPData>{nested}</VFPData>");
        assert_eq!(
            xml_to_cursor(&body, None),
            Err(CursorError::Limit("XML nesting too deep"))
        );
    }

    #[test]
    fn reject_excess_xml_tokens() {
        let body = format!("<VFPData>{}</VFPData>", "<r/>".repeat(MAX_XML_ITEMS));
        assert_eq!(
            xml_to_cursor(&body, None),
            Err(CursorError::Limit("too many XML elements or attributes"))
        );
    }

    #[test]
    fn reject_sparse_grid_amplification() {
        let columns = (0..MAX_COLUMNS)
            .map(|index| CursorColumn::new(format!("c{index}"), CursorType::Character))
            .collect::<Vec<_>>();
        let body = format!(
            "<VFPData>{}</VFPData>",
            "<r/>".repeat(MAX_CELLS / MAX_COLUMNS + 1)
        );
        assert_eq!(
            xml_to_cursor(&body, Some(&columns)),
            Err(CursorError::Limit("too many cursor cells"))
        );
    }

    #[test]
    fn parse_create_cursor_types_and_properties() {
        let spec = spec(
            "a C(20) NOCPTRANS, b I, c N(10,2) NULL, d D, e T, f L, g M, h Y, i B(4), j F(7,3), k V(12) NOT NULL",
        );
        let expected = [
            (CursorType::Character, 20, 0),
            (CursorType::Integer, 4, 0),
            (CursorType::Numeric, 10, 2),
            (CursorType::Date, 8, 0),
            (CursorType::DateTime, 8, 0),
            (CursorType::Logical, 1, 0),
            (CursorType::Memo, 4, 0),
            (CursorType::Currency, 8, 4),
            (CursorType::Double, 8, 4),
            (CursorType::Float, 7, 3),
            (CursorType::Varchar, 12, 0),
        ];
        for (column, (kind, width, scale)) in spec.columns.iter().zip(expected) {
            assert_eq!(
                (column.data_type, column.width, column.scale),
                (kind, width, scale)
            );
        }
        assert!(spec.columns[0].no_cp_trans);
        assert!(spec.columns[2].nullable);
        assert!(!spec.columns[10].nullable);
    }

    #[test]
    fn create_cursor_case_and_default_null_setting() {
        let spec = parse_create_cursor_with_nulls(
            "create\nCURSOR _List (c CHAR(4), i integer NOT NULL, id I AUTOINC)",
            true,
        )
        .unwrap();
        assert_eq!(spec.alias, "_List");
        assert_eq!(
            spec.columns
                .iter()
                .map(|column| column.nullable)
                .collect::<Vec<_>>(),
            vec![true, false, false]
        );
    }

    #[test]
    fn create_cursor_from_array_descriptors() {
        let spec = parse_create_cursor("CREATE CURSOR items FROM ARRAY schema").unwrap();
        assert_eq!(spec.from_array.as_deref(), Some("schema"));
        assert!(spec.clone().build(None).is_err());
        let mut id = vec![
            character("id"),
            character("I"),
            CursorCell::Integer(4),
            CursorCell::Integer(0),
            CursorCell::Logical(false),
            CursorCell::Logical(false),
        ];
        id.resize(16, character(""));
        id.extend([CursorCell::Integer(7), CursorCell::Integer(3)]);
        let mut table = spec
            .build_from_array(&[
                id,
                vec![
                    character("m"),
                    character("M"),
                    CursorCell::Integer(4),
                    CursorCell::Integer(0),
                ],
            ])
            .unwrap();
        assert_eq!(table.alias(), "items");
        table.insert(vec![CursorCell::Memo("memo".into())]).unwrap();
        assert_eq!(
            table.rows(false).next().unwrap(),
            &[CursorCell::Integer(7), CursorCell::Memo("memo".into())]
        );
    }

    macro_rules! rejects_cursor {
        ($($name:ident: $input:literal),+ $(,)?) => {$(
            #[test]
            fn $name() {
                assert!(parse_create_cursor($input).is_err());
            }
        )+};
    }

    rejects_cursor! {
        create_rejects_duplicate_names: "CREATE CURSOR t (Id I, id I)",
        create_rejects_invalid_width: "CREATE CURSOR t (c C(255))",
        create_rejects_invalid_scale: "CREATE CURSOR t (n N(3,2))",
        create_rejects_no_cp_trans_on_date: "CREATE CURSOR t (d D NOCPTRANS)",
        create_rejects_autoinc_on_noninteger: "CREATE CURSOR t (n N(10) AUTOINC)",
        create_rejects_nullable_autoinc: "CREATE CURSOR t (n I NULL AUTOINC)",
        create_rejects_out_of_range_step: "CREATE CURSOR t (n I AUTOINC NEXTVALUE 1 STEP 256)",
        create_rejects_empty_field_list: "CREATE CURSOR t ()",
        create_rejects_trailing_tokens: "CREATE CURSOR t (n I) garbage",
    }

    #[test]
    fn auto_increment_is_transactional_when_insert_fails() {
        let mut table = spec("id I AUTOINC NEXTVALUE -10 STEP 2, d D")
            .build(None)
            .unwrap();
        assert!(table.insert(vec![character("invalid")]).is_err());
        assert_eq!(table.append_blank(), Ok(1));
        assert_eq!(
            table.insert(vec![CursorCell::Null, CursorCell::Date(date())]),
            Ok(2)
        );
        assert_eq!(
            table
                .rows(false)
                .map(|row| row[0].clone())
                .collect::<Vec<_>>(),
            vec![CursorCell::Integer(-10), CursorCell::Integer(-8)]
        );
    }

    #[test]
    fn auto_increment_checks_overflow_without_appending() {
        let mut table = spec("id I AUTOINC NEXTVALUE 2147483647 STEP 1")
            .build(None)
            .unwrap();
        table.append_blank().unwrap();
        assert!(table.append_blank().is_err());
        assert_eq!(table.rows(true).count(), 1);
    }

    #[test]
    fn delete_and_recall_keep_physical_record_numbers() {
        let mut table = spec("id I").build(None).unwrap();
        for i in 1..=3 {
            assert_eq!(table.insert(vec![CursorCell::Integer(i)]), Ok(i as usize));
        }
        assert_eq!(table.delete(0), Err(CursorError::Record(0)));
        table.delete(2).unwrap();
        assert_eq!(table.rows(false).count(), 2);
        assert_eq!(table.rows(true).count(), 3);
        table.recall(2).unwrap();
        assert_eq!(
            table
                .query(false, |row| row[0] != CursorCell::Integer(1))
                .rows,
            vec![vec![CursorCell::Integer(2)], vec![CursorCell::Integer(3)]]
        );
    }

    #[test]
    fn distinct_collapses_padding_numeric_zero_and_null() {
        let first = vec![character("a "), CursorCell::Double(-0.0), CursorCell::Null];
        let different = vec![character("A"), CursorCell::Currency(0), CursorCell::Null];
        assert_eq!(
            apply_distinct(vec![
                first.clone(),
                vec![character("a"), CursorCell::Integer(0), CursorCell::Null],
                different.clone(),
                first.clone()
            ])
            .unwrap(),
            vec![first, different]
        );
    }

    #[test]
    fn distinct_retains_first_occurrence() {
        let rows = [3, 2, 3, 1, 2].map(|value| vec![CursorCell::Integer(value)]);
        assert_eq!(
            apply_distinct(rows.to_vec()).unwrap(),
            [3, 2, 1].map(|value| vec![CursorCell::Integer(value)])
        );
    }

    #[test]
    fn distinct_keeps_large_currency_values_separate() {
        let rows = [i64::MAX, i64::MAX - 1].map(|value| vec![CursorCell::Currency(value)]);
        assert_eq!(apply_distinct(rows.to_vec()).unwrap(), rows);
    }

    #[test]
    fn distinct_rejects_memo() {
        assert!(matches!(
            apply_distinct(vec![vec![CursorCell::Memo("m".into())]]),
            Err(CursorError::Schema(_))
        ));
    }

    fn relation(fields: &str, cells: Vec<CursorCell>) -> CursorData {
        CursorData {
            columns: spec(fields).columns,
            rows: cells.into_iter().map(|value| vec![value]).collect(),
        }
    }

    #[test]
    fn union_applies_distinct_after_implicit_conversion() {
        let left = relation("id I", vec![CursorCell::Integer(2), CursorCell::Integer(3)]);
        let right = relation(
            "money Y",
            vec![CursorCell::Currency(20_000), CursorCell::Currency(40_000)],
        );
        let output = apply_union(left, right, false).unwrap();
        assert_eq!(output.columns[0].name, "id");
        assert_eq!(output.columns[0].data_type, CursorType::Currency);
        assert_eq!(
            output.rows,
            [20_000, 30_000, 40_000].map(|value| vec![CursorCell::Currency(value)])
        );
    }

    #[test]
    fn union_all_keeps_duplicates() {
        let left = relation("id I", vec![CursorCell::Integer(2)]);
        let result = apply_union(left.clone(), left, true).unwrap();
        assert_eq!(result.rows, vec![vec![CursorCell::Integer(2)]; 2]);
    }

    #[test]
    fn union_widens_text_and_carries_nullability() {
        let first = relation("s C(3)", vec![character("abc")]);
        let second = relation(
            "t V(8) NULL",
            vec![CursorCell::Varchar("abc".into()), CursorCell::Null],
        );
        let result = apply_union(first, second, false).unwrap();
        assert_eq!(result.columns[0].width, 8);
        assert!(result.columns[0].nullable);
        assert_eq!(
            result.rows,
            vec![
                vec![CursorCell::Varchar("abc".into())],
                vec![CursorCell::Null]
            ]
        );
    }

    #[test]
    fn union_rejects_incompatible_types_with_empty_inputs() {
        let first = relation("x D", vec![]);
        let second = relation("x L", vec![]);
        assert!(matches!(
            apply_union(first, second, true),
            Err(CursorError::Schema(_))
        ));
    }

    #[test]
    fn union_rejects_incompatible_column_count() {
        let first = relation("x I", vec![]);
        let second = relation("x I, y I", vec![]);
        assert!(matches!(
            apply_union(first, second, true),
            Err(CursorError::Schema(_))
        ));
    }

    #[test]
    fn top_stops_at_ordinal_even_with_ties() {
        assert_eq!(apply_top(vec![9, 9, 9, 8], 2.0, false), vec![9, 9]);
    }

    #[test]
    fn top_percent_rounds_up() {
        assert_eq!(apply_top(vec![1, 2, 3, 4, 5], 21.0, true), vec![1, 2]);
        assert_eq!(apply_top((0..25).collect::<Vec<_>>(), 28.0, true).len(), 7);
    }

    #[test]
    fn top_zero_and_oversized_counts() {
        assert!(apply_top(vec![1], f64::NAN, true).is_empty());
        assert!(apply_top(vec![1], 0.0, false).is_empty());
        assert_eq!(apply_top(vec![1, 2], 25.0, false), vec![1, 2]);
    }

    macro_rules! like_cases {
        ($($name:ident: ($text:literal, $pattern:literal, $ignore_case:literal, $expected:literal)),+ $(,)?) => {$(
            #[test]
            fn $name() {
                assert_eq!(sql_like($text, $pattern, $ignore_case), $expected);
            }
        )+};
    }

    like_cases! {
        like_empty_text: ("", "%", false, true),
        like_underscore_needs_character: ("", "_", false, false),
        like_single_unicode_scalar: ("🌿", "_", false, true),
        like_case_insensitive: ("Éclair", "écl___", true, true),
        like_case_sensitive: ("Éclair", "é%", false, false),
        like_percent_backtracks: ("abaabb", "%a_b", false, true),
        like_multiple_percents: ("ab", "%%a%%%%b%%", false, true),
        like_anchors_both_ends: ("abx", "a_b", false, false),
        like_literal_regex_characters: ("a.[a]", "a.[a]", false, true),
        like_can_match_a_newline: ("a\nb", "a_b", false, true),
    }

    #[test]
    fn cast_fixed_and_variable_text() {
        assert_eq!(sql_cast(character("é"), "CHAR(3)"), Ok(character("é  ")));
        assert_eq!(
            sql_cast(character("abc"), "V(2)"),
            Ok(CursorCell::Varchar("ab".into()))
        );
    }

    #[test]
    fn cast_numeric_rounds_to_scale() {
        assert_eq!(
            sql_cast(character("-9.125"), "numeric(7,2)"),
            Ok(CursorCell::Numeric(-9.13))
        );
        assert_eq!(
            sql_cast(CursorCell::Integer(4), "float(7,3)"),
            Ok(CursorCell::Float(4.0))
        );
        assert_eq!(
            sql_cast(character("1.23456"), "B(4)"),
            Ok(CursorCell::Double(1.23456))
        );
        assert_eq!(
            sql_cast(character("1.005"), "N(5,2)"),
            Ok(CursorCell::Numeric(1.01))
        );
    }

    #[test]
    fn cast_integer_range_and_rounding() {
        assert_eq!(
            sql_cast(character("-3.99"), "I"),
            Ok(CursorCell::Integer(-4))
        );
        assert!(sql_cast(character("2147483648"), "I").is_err());
    }

    #[test]
    fn cast_currency_is_fixed_point() {
        assert_eq!(
            sql_cast(character("-123.45675"), "Y"),
            Ok(CursorCell::Currency(-1_234_568))
        );
        assert!(sql_cast(character("922337203685477.5808"), "Y").is_err());
    }

    #[test]
    fn cast_date_to_datetime_and_back() {
        let time = VfpDateTime::new(date(), 45_000).unwrap();
        assert_eq!(
            sql_cast(CursorCell::DateTime(time), "D"),
            Ok(CursorCell::Date(date()))
        );
        assert_eq!(
            sql_cast(CursorCell::Date(date()), "T"),
            Ok(CursorCell::DateTime(VfpDateTime::new(date(), 0).unwrap()))
        );
    }

    #[test]
    fn cast_rejects_invalid_calendar_and_clock_components() {
        assert!(sql_cast(character("2023-02-29"), "D").is_err());
        assert!(sql_cast(character("2024-02-29T24:00:00"), "T").is_err());
    }

    #[test]
    fn cast_logical_uses_typed_conversion() {
        assert_eq!(
            sql_cast(character(".f."), "L"),
            Ok(CursorCell::Logical(false))
        );
        assert_eq!(
            sql_cast(CursorCell::Integer(-2), "L"),
            Ok(CursorCell::Logical(true))
        );
        assert!(sql_cast(character("maybe"), "L").is_err());
        assert_eq!(
            sql_cast(CursorCell::Logical(true), "C(1)"),
            Ok(character("T"))
        );
    }

    #[test]
    fn cast_memo_and_null() {
        assert_eq!(
            sql_cast(character("  memo  "), "M"),
            Ok(CursorCell::Memo("  memo  ".into()))
        );
        assert_eq!(sql_cast(CursorCell::Null, "D"), Ok(CursorCell::Null));
        assert!(sql_cast(CursorCell::Null, "D NOT NULL").is_err());
    }

    #[test]
    fn cast_rejects_width_overflow_and_nonfinite_values() {
        assert!(sql_cast(character("99.99"), "N(4,2)").is_err());
        assert!(sql_cast(CursorCell::Double(f64::NAN), "N(20)").is_err());
    }
}
