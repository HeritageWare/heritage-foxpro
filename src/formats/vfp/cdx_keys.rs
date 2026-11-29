//! Key and page primitives for Visual FoxPro 9.0 SP2 compound indexes.
//!
//! The evidence for the order model is the published VFP 9.0 SP2 Help
//! (INDEX, SET COLLATE, SET EXACT, SET NEAR, SEEK, INDEXSEEK and KEYMATCH).
//! The page layout follows the published xBase CDX format description and the
//! compatible Harbour DBFCDX layout. Tests use independently constructed data.
//! The Western collation weights are an in-memory model of documented sorting
//! rules. Native VFP collation bytes and undocumented secondary weight orders
//! require reference measurements.
//!
//! <https://github.com/VFPX/HelpFile>
//! <https://www.clicketyclick.dk/databases/xbase/format/cdx.html>
//! <https://github.com/harbour/core/blob/master/include/hbrddcdx.h>

#![allow(dead_code, reason = "Standalone module pending runtime integration")]

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

pub const CDX_PAGE_SIZE: usize = 512;
pub const CDX_MAX_KEY_LENGTH: usize = 240;
pub const CDX_NO_PAGE: u32 = u32::MAX;
pub const CDX_UNIQUE: u8 = 0x01;
pub const CDX_FOR_CLAUSE: u8 = 0x08;
pub const CDX_COMPACT: u8 = 0x20;
pub const CDX_COMPOUND: u8 = 0x40;
pub const CDX_STRUCTURAL: u8 = 0x80;
/// Alternate descending bit accepted in the separate sort-order field.
pub const CDX_DESCENDING: u16 = 0x08;

const DESCENDING_SORT_ORDER: u16 = 1;
const SIGN_64: u64 = 1 << 63;
const SIGN_32: u32 = 1 << 31;
const DAY_MILLIS: u32 = 86_400_000;
const MAX_JULIAN_DAY: u32 = 5_373_484; // 9999-12-31
const NODE_HEADER: usize = 12;
const LEAF_HEADER: usize = 24;

pub type Result<T> = std::result::Result<T, CdxError>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CdxError {
    InvalidKey(&'static str),
    InvalidTag(&'static str),
    InvalidPage(&'static str),
    TagNotFound,
    NoOrder,
    BinaryOrder,
    DuplicateKey { tag: String },
}

impl CdxError {
    pub fn vfp_error_number(&self) -> Option<u16> {
        matches!(self, Self::DuplicateKey { .. }).then_some(1884)
    }
}

impl fmt::Display for CdxError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidKey(reason) => write!(formatter, "invalid CDX key: {reason}"),
            Self::InvalidTag(reason) => write!(formatter, "invalid CDX tag: {reason}"),
            Self::InvalidPage(reason) => write!(formatter, "invalid CDX page: {reason}"),
            Self::TagNotFound => formatter.write_str("CDX tag not found"),
            Self::NoOrder => formatter.write_str("no controlling CDX tag"),
            Self::BinaryOrder => {
                formatter.write_str("binary CDX tags do not support order or seek")
            }
            Self::DuplicateKey { tag } => {
                write!(formatter, "Uniqueness of index {tag} is violated")
            }
        }
    }
}

impl std::error::Error for CdxError {}

/// Encodes N, F and B values in IEEE-754 total order, preserving signed zero.
pub fn encode_numeric(value: f64) -> [u8; 8] {
    let bits = value.to_bits();
    let ordered = if bits & SIGN_64 == 0 {
        bits ^ SIGN_64
    } else {
        !bits
    };
    ordered.to_be_bytes()
}

pub fn decode_numeric(key: [u8; 8]) -> f64 {
    let ordered = u64::from_be_bytes(key);
    f64::from_bits(if ordered & SIGN_64 == 0 {
        !ordered
    } else {
        ordered ^ SIGN_64
    })
}

pub fn encode_integer(value: i32) -> [u8; 4] {
    (value.cast_unsigned() ^ SIGN_32).to_be_bytes()
}

pub fn decode_integer(key: [u8; 4]) -> i32 {
    (u32::from_be_bytes(key) ^ SIGN_32).cast_signed()
}

/// Encodes a currency value in units of one ten-thousandth.
pub fn encode_currency(scaled: i64) -> [u8; 8] {
    (scaled.cast_unsigned() ^ SIGN_64).to_be_bytes()
}

pub fn decode_currency(key: [u8; 8]) -> i64 {
    (u64::from_be_bytes(key) ^ SIGN_64).cast_signed()
}

/// A Julian day of zero represents an empty date.
pub fn encode_date(julian_day: u32) -> Result<[u8; 8]> {
    if julian_day > MAX_JULIAN_DAY {
        return Err(CdxError::InvalidKey("Julian day out of range"));
    }
    Ok(encode_numeric(f64::from(julian_day)))
}

pub fn decode_date(key: [u8; 8]) -> Result<u32> {
    let date = decode_numeric(key);
    if !(0.0..=f64::from(MAX_JULIAN_DAY)).contains(&date) || date.fract() != 0.0 {
        return Err(CdxError::InvalidKey("invalid Julian day"));
    }
    Ok(date as u32)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CdxDateTime {
    pub julian_day: u32,
    pub milliseconds: u32,
}

pub fn encode_datetime(value: CdxDateTime) -> Result<[u8; 8]> {
    if value.julian_day > MAX_JULIAN_DAY
        || value.milliseconds >= DAY_MILLIS
        || (value.julian_day == 0 && value.milliseconds != 0)
    {
        return Err(CdxError::InvalidKey("invalid date and time"));
    }
    let fraction = f64::from(value.milliseconds) / f64::from(DAY_MILLIS);
    Ok(encode_numeric(f64::from(value.julian_day) + fraction))
}

pub fn decode_datetime(key: [u8; 8]) -> Result<CdxDateTime> {
    let timestamp = decode_numeric(key);
    if timestamp == 0.0 {
        return Ok(CdxDateTime::default());
    }
    if !(1.0..f64::from(MAX_JULIAN_DAY + 1)).contains(&timestamp) {
        return Err(CdxError::InvalidKey("date and time out of range"));
    }
    let milliseconds = (timestamp.fract() * f64::from(DAY_MILLIS)).round() as u32;
    if milliseconds >= DAY_MILLIS {
        return Err(CdxError::InvalidKey("time out of range"));
    }
    Ok(CdxDateTime {
        julian_day: timestamp.trunc() as u32,
        milliseconds,
    })
}

pub fn encode_logical(value: bool) -> [u8; 1] {
    [if value { b'T' } else { b'F' }]
}

pub fn decode_logical(key: [u8; 1]) -> Result<bool> {
    match key[0] {
        b'F' => Ok(false),
        b'T' => Ok(true),
        _ => Err(CdxError::InvalidKey("expected F or T")),
    }
}

/// Fixed-width keys reverse order under inversion. Inverting again restores them.
pub fn invert_descending(key: &mut [u8]) {
    key.iter_mut().for_each(|byte| *byte = !*byte);
}

/// Concatenates already encoded, fixed-width components, each of known width.
pub fn concatenate_keys(parts: &[&[u8]]) -> Result<Vec<u8>> {
    let mut length = 0;
    for part in parts {
        if part.is_empty() || part.len() > CDX_MAX_KEY_LENGTH - length {
            return Err(CdxError::InvalidKey("invalid compound component length"));
        }
        length += part.len();
    }
    check_key_length(length)?;
    let mut key = Vec::with_capacity(length);
    for part in parts {
        key.extend_from_slice(part);
    }
    Ok(key)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Collation {
    #[default]
    Machine,
    General,
    Spanish,
    Nordan,
}

impl Collation {
    pub fn name(self) -> &'static str {
        match self {
            Self::Machine => "MACHINE",
            Self::General => "GENERAL",
            Self::Spanish => "SPANISH",
            Self::Nordan => "NORDAN",
        }
    }

    fn key_width(self, width: u16) -> usize {
        usize::from(width) * if self == Self::Machine { 1 } else { 2 }
    }

    fn weights(self, mut input: &[u8]) -> (Vec<u8>, Vec<u8>) {
        if self == Self::Machine {
            return (input.to_vec(), Vec::new());
        }
        let mut primary = Vec::with_capacity(input.len());
        let mut secondary = Vec::with_capacity(input.len());
        while let [byte, tail @ ..] = input {
            let (letter, accent) = western_weight(*byte);
            let next = tail.first().map(u8::to_ascii_uppercase);
            let special = match (self, letter, accent, next) {
                (Self::Spanish, b'C', 0, Some(b'H')) | (Self::Spanish, b'L', 0, Some(b'L')) => {
                    input = &tail[1..];
                    primary.push(primary_weight(letter) + 1);
                    secondary.push(0);
                    continue;
                }
                (Self::Spanish, b'N', 4, _) => Some(primary_weight(b'N') + 1),
                (Self::Nordan, b'A', 7, _) => Some(primary_weight(b'Z') + 1),
                (Self::Nordan, b'O', 8, _) => Some(primary_weight(b'Z') + 2),
                (Self::Nordan, b'A', 6, _) => Some(primary_weight(b'Z') + 3),
                _ => None,
            };
            primary.push(special.unwrap_or_else(|| primary_weight(letter)));
            secondary.push(if special.is_some() { 0 } else { accent });
            input = tail;
        }
        (primary, secondary)
    }
}

impl std::str::FromStr for Collation {
    type Err = CdxError;

    fn from_str(name: &str) -> Result<Self> {
        [Self::Machine, Self::General, Self::Spanish, Self::Nordan]
            .into_iter()
            .find(|sequence| sequence.name().eq_ignore_ascii_case(name))
            .ok_or(CdxError::InvalidTag("unknown collation"))
    }
}

// CP1252 Western letter weights. ASCII case and its accented counterparts
// share weights. The second plane distinguishes accent variants after all
// primary positions have been compared.
fn western_weight(byte: u8) -> (u8, u8) {
    match byte {
        0xc0 | 0xe0 => (b'A', 1),
        0xc1 | 0xe1 => (b'A', 2),
        0xc2 | 0xe2 => (b'A', 3),
        0xc3 | 0xe3 => (b'A', 4),
        0xc4 | 0xe4 => (b'A', 5),
        0xc5 | 0xe5 => (b'A', 6),
        0xc6 | 0xe6 => (b'A', 7),
        0xc7 | 0xe7 => (b'C', 9),
        0xc8 | 0xe8 => (b'E', 1),
        0xc9 | 0xe9 => (b'E', 2),
        0xca | 0xea => (b'E', 3),
        0xcb | 0xeb => (b'E', 5),
        0xcc | 0xec => (b'I', 1),
        0xcd | 0xed => (b'I', 2),
        0xce | 0xee => (b'I', 3),
        0xcf | 0xef => (b'I', 5),
        0xd0 | 0xf0 => (b'D', 8),
        0xd1 | 0xf1 => (b'N', 4),
        0xd2 | 0xf2 => (b'O', 1),
        0xd3 | 0xf3 => (b'O', 2),
        0xd4 | 0xf4 => (b'O', 3),
        0xd5 | 0xf5 => (b'O', 4),
        0xd6 | 0xf6 => (b'O', 5),
        0xd8 | 0xf8 => (b'O', 8),
        0x8c | 0x9c => (b'O', 7),
        0xd9 | 0xf9 => (b'U', 1),
        0xda | 0xfa => (b'U', 2),
        0xdb | 0xfb => (b'U', 3),
        0xdc | 0xfc => (b'U', 5),
        0xdd | 0xfd => (b'Y', 2),
        0x9f | 0xff => (b'Y', 5),
        0xde | 0xfe => (b'T', 8),
        0xdf => (b'S', 7),
        0x8a | 0x9a => (b'S', 10),
        0x8e | 0x9e => (b'Z', 10),
        _ => (byte.to_ascii_uppercase(), 0),
    }
}

fn primary_weight(letter: u8) -> u8 {
    match letter {
        b'A'..=b'Z' => b'A' + 2 * (letter - b'A'),
        b'['..=b'`' => 119 + (letter - b'['),
        b'{'..=0x7f => 125 + (letter - b'{'),
        0x80..=0xfd => letter + 2,
        _ => letter,
    }
}

/// Encodes a fixed-width C or V key in the tag's collation. The input is
/// code-page bytes (Windows-1252 for the weighted sequences).
pub fn encode_character(input: &[u8], width: u16, collation: Collation) -> Result<Vec<u8>> {
    check_key_length(collation.key_width(width))?;
    character_key(input, width, collation)
}

fn character_key(input: &[u8], width: u16, collation: Collation) -> Result<Vec<u8>> {
    let input = trim_spaces(input);
    if input.len() > usize::from(width) {
        return Err(CdxError::InvalidKey("character value exceeds tag width"));
    }
    let (mut primary, mut secondary) = collation.weights(input);
    primary.resize(usize::from(width), b' ');
    if collation != Collation::Machine {
        secondary.resize(usize::from(width), 0);
        primary.extend(secondary);
    }
    Ok(primary)
}

/// Decodes a padded MACHINE character key, discarding its right padding.
pub fn decode_machine_character(key: &[u8]) -> &[u8] {
    trim_spaces(key)
}

fn trim_spaces(bytes: &[u8]) -> &[u8] {
    let length = bytes
        .iter()
        .rposition(|&byte| byte != b' ')
        .map_or(0, |i| i + 1);
    &bytes[..length]
}

fn check_key_length(length: usize) -> Result<()> {
    if (1..=CDX_MAX_KEY_LENGTH).contains(&length) {
        Ok(())
    } else {
        Err(CdxError::InvalidKey("key length must be 1 through 240"))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CdxKeyType {
    Numeric,
    Integer,
    Currency,
    Date,
    DateTime,
    Logical,
    Character(u16),
    Compound(Vec<CdxKeyType>),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum CdxKey<'a> {
    Numeric(f64),
    Integer(i32),
    Currency(i64),
    Date(u32),
    DateTime(CdxDateTime),
    Logical(bool),
    Character(&'a [u8]),
    Compound(&'a [Self]),
}

impl CdxKeyType {
    pub fn width(&self, collation: Collation) -> Result<usize> {
        let width = match self {
            Self::Numeric | Self::Currency | Self::Date | Self::DateTime => 8,
            Self::Integer => 4,
            Self::Logical => 1,
            Self::Character(width) => collation.key_width(*width),
            Self::Compound(parts) => {
                let mut width = 0;
                for part in parts {
                    if matches!(part, Self::Compound(_)) {
                        return Err(CdxError::InvalidKey("nested compound key"));
                    }
                    width += part.width(collation)?;
                    check_key_length(width)?;
                }
                width
            }
        };
        check_key_length(width)?;
        Ok(width)
    }

    pub fn encode(&self, value: CdxKey<'_>, collation: Collation) -> Result<Vec<u8>> {
        let mut bytes = Vec::with_capacity(self.width(collation)?);
        self.append(value, collation, &mut bytes)?;
        Ok(bytes)
    }

    fn append(&self, value: CdxKey<'_>, collation: Collation, bytes: &mut Vec<u8>) -> Result<()> {
        match (self, value) {
            (Self::Numeric, CdxKey::Numeric(value)) if value.is_finite() => {
                // Signed zeros compare equal as VFP numeric values.
                bytes.extend_from_slice(&encode_numeric(if value == 0.0 { 0.0 } else { value }));
            }
            (Self::Integer, CdxKey::Integer(value)) => {
                bytes.extend_from_slice(&encode_integer(value))
            }
            (Self::Currency, CdxKey::Currency(value)) => {
                bytes.extend_from_slice(&encode_currency(value));
            }
            (Self::Date, CdxKey::Date(value)) => bytes.extend_from_slice(&encode_date(value)?),
            (Self::DateTime, CdxKey::DateTime(value)) => {
                bytes.extend_from_slice(&encode_datetime(value)?);
            }
            (Self::Logical, CdxKey::Logical(value)) => {
                bytes.extend_from_slice(&encode_logical(value))
            }
            (Self::Character(width), CdxKey::Character(input)) => {
                bytes.extend(character_key(input, *width, collation)?);
            }
            (Self::Compound(parts), CdxKey::Compound(values)) if parts.len() == values.len() => {
                for (part, &value) in parts.iter().zip(values) {
                    part.append(value, collation, bytes)?;
                }
            }
            _ => return Err(CdxError::InvalidKey("value does not match tag key type")),
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TagKind {
    #[default]
    Regular,
    Candidate,
    Primary,
    Unique,
    Binary,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CdxTagSpec {
    pub name: String,
    pub key_expression: String,
    pub key_type: CdxKeyType,
    pub kind: TagKind,
    pub descending: bool,
    pub for_expression: Option<String>,
    pub collation: Collation,
}

impl CdxTagSpec {
    pub fn new(
        name: impl Into<String>,
        expression: impl Into<String>,
        key_type: CdxKeyType,
    ) -> Self {
        Self {
            name: name.into(),
            key_expression: expression.into(),
            key_type,
            kind: TagKind::Regular,
            descending: false,
            for_expression: None,
            collation: Collation::Machine,
        }
    }

    fn validate(&self) -> Result<()> {
        let mut name = self.name.bytes();
        if self.name.len() > 10
            || !name
                .next()
                .is_some_and(|byte| byte.is_ascii_alphabetic() || byte == b'_')
            || !name.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        {
            return Err(CdxError::InvalidTag("invalid tag name"));
        }
        if self.key_expression.trim().is_empty()
            || self.key_expression.contains('\0')
            || self
                .for_expression
                .as_ref()
                .is_some_and(|expression| expression.trim().is_empty() || expression.contains('\0'))
        {
            return Err(CdxError::InvalidTag("invalid tag expression"));
        }
        if self.kind == TagKind::Binary
            && (self.key_type != CdxKeyType::Logical
                || self.descending
                || self.for_expression.is_some())
        {
            return Err(CdxError::InvalidTag(
                "binary tags require an unfiltered logical key",
            ));
        }
        if self.kind == TagKind::Primary && self.for_expression.is_some() {
            return Err(CdxError::InvalidTag("primary tags index every record"));
        }
        self.key_type.width(self.collation)?;
        Ok(())
    }

    /// Encodes a key for use in the tag's in-memory order.
    pub fn encode(&self, value: CdxKey<'_>) -> Result<Vec<u8>> {
        let mut key = self.key_type.encode(value, self.collation)?;
        if self.descending {
            invert_descending(&mut key);
        }
        Ok(key)
    }

    fn search_key(&self, value: CdxKey<'_>, exact: bool) -> Result<SearchKey> {
        let mut key = SearchKey::default();
        match (&self.key_type, value, exact) {
            (CdxKeyType::Compound(parts), CdxKey::Compound(values), false)
                if !values.is_empty() && values.len() <= parts.len() =>
            {
                for (i, (part, &value)) in parts.iter().zip(values).enumerate() {
                    if i + 1 == parts.len() {
                        key.append_prefix(part, value, self.collation)?;
                    } else {
                        part.append(value, self.collation, &mut key.bound)?;
                    }
                }
            }
            (key_type, value, false) => key.append_prefix(key_type, value, self.collation)?,
            (key_type, value, true) => key_type.append(value, self.collation, &mut key.bound)?,
        }
        if self.descending {
            invert_descending(&mut key.bound);
            if let Some((_, secondary)) = &mut key.secondary {
                invert_descending(secondary);
            }
        }
        Ok(key)
    }
}

#[derive(Default)]
struct SearchKey {
    bound: Vec<u8>,
    secondary: Option<(usize, Vec<u8>)>,
}

impl SearchKey {
    fn append_prefix(
        &mut self,
        key_type: &CdxKeyType,
        value: CdxKey<'_>,
        collation: Collation,
    ) -> Result<()> {
        if let (CdxKeyType::Character(width), CdxKey::Character(input)) = (key_type, value) {
            if input.len() > usize::from(*width) {
                return Err(CdxError::InvalidKey("character search exceeds tag width"));
            }
            let (primary, secondary) = collation.weights(input);
            if !secondary.is_empty() {
                self.secondary = Some((self.bound.len() + usize::from(*width), secondary));
            }
            self.bound.extend(primary);
        } else {
            key_type.append(value, collation, &mut self.bound)?;
        }
        Ok(())
    }

    fn compare_secondary(&self, encoded: &[u8]) -> Ordering {
        self.secondary
            .as_ref()
            .map_or(Ordering::Equal, |(offset, weight)| {
                encoded[*offset..*offset + weight.len()].cmp(weight)
            })
    }
}

#[derive(Debug)]
struct CdxTag {
    spec: CdxTagSpec,
    records: BTreeMap<u32, Vec<u8>>,
    order: BTreeMap<Vec<u8>, BTreeSet<u32>>,
}

impl CdxTag {
    fn new(spec: CdxTagSpec) -> Self {
        Self {
            spec,
            records: BTreeMap::new(),
            order: BTreeMap::new(),
        }
    }

    fn prepare(&self, record: u32, value: Option<CdxKey<'_>>) -> Result<Option<Vec<u8>>> {
        let Some(value) = value else {
            if self.spec.for_expression.is_some() {
                return Ok(None);
            }
            return Err(CdxError::InvalidKey("unfiltered tags require a key"));
        };
        let key = self.spec.encode(value)?;
        if matches!(self.spec.kind, TagKind::Candidate | TagKind::Primary)
            && self
                .order
                .get(&key)
                .is_some_and(|records| !records.contains(&record))
        {
            return Err(CdxError::DuplicateKey {
                tag: self.spec.name.clone(),
            });
        }
        Ok(Some(key))
    }

    fn update(&mut self, record: u32, key: Option<Vec<u8>>) {
        if self.records.get(&record) == key.as_ref() {
            return;
        }
        if let Some(previous) = self.records.remove(&record)
            && let Some(records) = self.order.get_mut(&previous)
        {
            records.remove(&record);
            if records.is_empty() {
                self.order.remove(&previous);
            }
        }
        if let Some(key) = key {
            self.records.insert(record, key.clone());
            let records = self.order.entry(key).or_default();
            if self.spec.kind != TagKind::Unique || records.is_empty() {
                records.insert(record);
            }
        }
    }

    fn seek(&self, key: CdxKey<'_>, exact: bool, near: bool) -> Result<SeekResult> {
        if self.spec.kind == TagKind::Binary {
            return Err(CdxError::BinaryOrder);
        }
        let search = self.spec.search_key(key, exact)?;
        let entries = self.order.range::<[u8], _>((
            std::ops::Bound::Included(search.bound.as_slice()),
            std::ops::Bound::Unbounded,
        ));
        let mut nearby = None;
        for (encoded, records) in entries {
            let record = records.first().copied();
            if !encoded.starts_with(&search.bound) {
                nearby = nearby.or(record);
                break;
            }
            match search.compare_secondary(encoded) {
                Ordering::Equal => {
                    return Ok(SeekResult {
                        found: true,
                        record,
                        nearby: record,
                    });
                }
                Ordering::Greater => nearby = nearby.or(record),
                Ordering::Less => {}
            }
        }
        Ok(SeekResult {
            found: false,
            record: if near { nearby } else { None },
            nearby,
        })
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SeekResult {
    pub found: bool,
    /// Record at the resulting position. None represents EOF.
    pub record: Option<u32>,
    /// First indexed record following an unsuccessful search in tag order.
    pub nearby: Option<u32>,
}

impl SeekResult {
    pub fn eof(self) -> bool {
        self.record.is_none()
    }
}

/// Compound index tags for one work area, in tag creation order.
///
/// Callers evaluate index and FOR expressions. All record and tag numbers are
/// one-based. Tag number zero clears the controlling order in `set_order`.
#[derive(Debug, Default)]
pub struct CdxIndexSet {
    tags: Vec<CdxTag>,
    controlling: usize,
    position: SeekResult,
    exact: bool,
    near: bool,
}

impl CdxIndexSet {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add_tag(&mut self, mut spec: CdxTagSpec) -> Result<usize> {
        spec.validate()?;
        if self.tagno(&spec.name) != 0 {
            return Err(CdxError::InvalidTag("duplicate tag name"));
        }
        if spec.kind == TagKind::Primary
            && self
                .tags
                .iter()
                .any(|tag| tag.spec.kind == TagKind::Primary)
        {
            return Err(CdxError::InvalidTag("only one primary tag is allowed"));
        }
        spec.name.make_ascii_uppercase();
        let primary = spec.kind == TagKind::Primary;
        self.tags.push(CdxTag::new(spec));
        if primary && self.controlling == 0 {
            self.controlling = self.tags.len();
        }
        Ok(self.tags.len())
    }

    pub fn set_order(&mut self, number: usize) -> Result<()> {
        if number != 0 && self.tag_at(number)?.spec.kind == TagKind::Binary {
            return Err(CdxError::BinaryOrder);
        }
        self.controlling = number;
        Ok(())
    }

    pub fn set_exact(&mut self, enabled: bool) {
        self.exact = enabled;
    }

    pub fn set_near(&mut self, enabled: bool) {
        self.near = enabled;
    }

    /// Updates the record across all tags atomically after validating every key.
    /// Supply None for a record excluded by a tag's FOR expression.
    pub fn set_record(&mut self, record: u32, keys: &[Option<CdxKey<'_>>]) -> Result<()> {
        check_record(record)?;
        if keys.len() != self.tags.len() {
            return Err(CdxError::InvalidKey("expected one key per tag"));
        }
        let prepared = self
            .tags
            .iter()
            .zip(keys)
            .map(|(tag, &key)| tag.prepare(record, key))
            .collect::<Result<Vec<_>>>()?;
        for (tag, key) in self.tags.iter_mut().zip(prepared) {
            tag.update(record, key);
        }
        Ok(())
    }

    /// Updates a single tag, for example when populating a newly added tag.
    pub fn set_tag_record(
        &mut self,
        number: usize,
        record: u32,
        key: Option<CdxKey<'_>>,
    ) -> Result<()> {
        check_record(record)?;
        let tag = self.tag_at_mut(number)?;
        let prepared = tag.prepare(record, key)?;
        tag.update(record, prepared);
        Ok(())
    }

    pub fn remove_record(&mut self, record: u32) {
        for tag in &mut self.tags {
            tag.update(record, None);
        }
    }

    /// Rebuilds UNIQUE representatives in physical record order.
    pub fn reindex(&mut self, number: usize) -> Result<()> {
        let tag = self.tag_at_mut(number)?;
        if tag.spec.kind == TagKind::Unique {
            tag.order.clear();
            for (&record, key) in &tag.records {
                tag.order
                    .entry(key.clone())
                    .or_insert_with(|| BTreeSet::from([record]));
            }
        }
        Ok(())
    }

    pub fn ordered_records(&self, number: usize) -> Result<impl Iterator<Item = u32> + '_> {
        let tag = self.tag_at(number)?;
        if tag.spec.kind == TagKind::Binary {
            return Err(CdxError::BinaryOrder);
        }
        Ok(tag.order.values().flatten().copied())
    }

    pub fn binary_records(
        &self,
        number: usize,
        value: bool,
    ) -> Result<impl Iterator<Item = u32> + '_> {
        let tag = self.tag_at(number)?;
        if tag.spec.kind != TagKind::Binary {
            return Err(CdxError::InvalidTag("expected a binary tag"));
        }
        Ok(tag
            .order
            .get(encode_logical(value).as_slice())
            .into_iter()
            .flatten()
            .copied())
    }

    pub fn seek(&mut self, key: CdxKey<'_>, number: Option<usize>) -> Result<SeekResult> {
        self.position = self.search_tag(number)?.seek(key, self.exact, self.near)?;
        Ok(self.position)
    }

    pub fn indexseek(
        &mut self,
        key: CdxKey<'_>,
        move_pointer: bool,
        number: Option<usize>,
    ) -> Result<bool> {
        let result = self.search_tag(number)?.seek(key, self.exact, self.near)?;
        if move_pointer {
            self.position = result;
        }
        Ok(result.found)
    }

    /// Checks a complete key without changing the exposed record position.
    pub fn keymatch(&self, key: CdxKey<'_>, number: Option<usize>) -> Result<bool> {
        Ok(self.search_tag(number)?.seek(key, true, false)?.found)
    }

    pub fn position(&self) -> SeekResult {
        self.position
    }

    pub fn tag_spec(&self, number: usize) -> Option<&CdxTagSpec> {
        self.tag_at(number).ok().map(|tag| &tag.spec)
    }

    pub fn tag(&self, number: usize) -> &str {
        self.tag_spec(number).map_or("", |spec| &spec.name)
    }

    pub fn tagcount(&self) -> usize {
        self.tags.len()
    }

    pub fn tagno(&self, name: &str) -> usize {
        self.tags
            .iter()
            .position(|tag| tag.spec.name.eq_ignore_ascii_case(name))
            .map_or(0, |index| index + 1)
    }

    pub fn order(&self) -> &str {
        self.tag(self.controlling)
    }

    pub fn sys21(&self) -> String {
        self.controlling.to_string()
    }

    pub fn key(&self, number: usize) -> &str {
        self.metadata(number)
            .map_or("", |spec| &spec.key_expression)
    }

    pub fn for_expression(&self, number: usize) -> &str {
        self.metadata(number)
            .and_then(|spec| spec.for_expression.as_deref())
            .unwrap_or("")
    }

    pub fn descending(&self, number: usize) -> bool {
        self.metadata(number).is_some_and(|spec| spec.descending)
    }

    pub fn unique(&self, number: usize) -> bool {
        self.is_kind(number, TagKind::Unique)
    }

    pub fn candidate(&self, number: usize) -> bool {
        self.is_kind(number, TagKind::Candidate)
    }

    pub fn primary(&self, number: usize) -> bool {
        self.is_kind(number, TagKind::Primary)
    }

    fn metadata(&self, number: usize) -> Option<&CdxTagSpec> {
        self.tag_spec(if number == 0 {
            self.controlling
        } else {
            number
        })
    }

    fn is_kind(&self, number: usize, kind: TagKind) -> bool {
        self.metadata(number).is_some_and(|spec| spec.kind == kind)
    }

    fn search_tag(&self, number: Option<usize>) -> Result<&CdxTag> {
        match number {
            Some(number) => self.tag_at(number),
            None if self.controlling == 0 => Err(CdxError::NoOrder),
            None => self.tag_at(self.controlling),
        }
    }

    fn tag_at(&self, number: usize) -> Result<&CdxTag> {
        number
            .checked_sub(1)
            .and_then(|index| self.tags.get(index))
            .ok_or(CdxError::TagNotFound)
    }

    fn tag_at_mut(&mut self, number: usize) -> Result<&mut CdxTag> {
        number
            .checked_sub(1)
            .and_then(|index| self.tags.get_mut(index))
            .ok_or(CdxError::TagNotFound)
    }
}

fn check_record(record: u32) -> Result<()> {
    if record == 0 {
        Err(CdxError::InvalidKey("record numbers are one-based"))
    } else {
        Ok(())
    }
}

/// Offset and byte length within the separate 512-byte expression pool.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CdxExpressionSlot {
    pub offset: u16,
    pub length: u16,
}

impl CdxExpressionSlot {
    fn range(self) -> Result<std::ops::Range<usize>> {
        let start = usize::from(self.offset);
        let end = start + usize::from(self.length);
        if end > CDX_PAGE_SIZE {
            return Err(CdxError::InvalidPage("expression extends beyond its page"));
        }
        Ok(start..end)
    }

    fn read(self, pool: &[u8]) -> Result<&[u8]> {
        let bytes = &pool[self.range()?];
        if bytes.is_empty() {
            return Ok(bytes);
        }
        bytes
            .strip_suffix(&[0])
            .filter(|value| !value.contains(&0))
            .ok_or(CdxError::InvalidPage("invalid expression terminator"))
    }
}

/// First 512 bytes of a compact CDX header. A complete tag header includes
/// the expression pool on the following page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CdxHeader {
    pub root_node: u32,
    pub free_node: u32,
    pub update_counter: u32,
    pub key_length: u16,
    pub options: u8,
    pub signature: u8,
    pub sort_order: u16,
    pub for_slot: CdxExpressionSlot,
    pub key_slot: CdxExpressionSlot,
    reserved: [u8; 486],
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CdxExpressions<'a> {
    pub key: &'a [u8],
    pub filter: &'a [u8],
}

impl CdxHeader {
    pub fn new(root_node: u32, key_length: u16, options: u8) -> Self {
        Self {
            root_node,
            free_node: CDX_NO_PAGE,
            update_counter: 0,
            key_length,
            options,
            signature: 1,
            sort_order: 0,
            for_slot: CdxExpressionSlot::default(),
            key_slot: CdxExpressionSlot::default(),
            reserved: [0; 486],
        }
    }

    pub fn descending(&self) -> bool {
        self.sort_order & (DESCENDING_SORT_ORDER | CDX_DESCENDING) != 0
    }

    pub fn set_descending(&mut self, enabled: bool) {
        self.sort_order &= !(DESCENDING_SORT_ORDER | CDX_DESCENDING);
        if enabled {
            self.sort_order |= DESCENDING_SORT_ORDER;
        }
    }

    pub fn encode(&self) -> Result<[u8; CDX_PAGE_SIZE]> {
        check_key_length(usize::from(self.key_length))?;
        self.for_slot.range()?;
        self.key_slot.range()?;

        let mut bytes = [0; CDX_PAGE_SIZE];
        put_u32(&mut bytes, 0, self.root_node);
        put_u32(&mut bytes, 4, self.free_node);
        put_u32(&mut bytes, 8, self.update_counter);
        put_u16(&mut bytes, 12, self.key_length);
        bytes[14] = self.options;
        bytes[15] = self.signature;
        bytes[16..502].copy_from_slice(&self.reserved);
        put_u16(&mut bytes, 502, self.sort_order);
        put_u16(&mut bytes, 504, self.for_slot.offset);
        put_u16(&mut bytes, 506, self.for_slot.length);
        put_u16(&mut bytes, 508, self.key_slot.offset);
        put_u16(&mut bytes, 510, self.key_slot.length);
        Ok(bytes)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self> {
        check_page_size(bytes)?;
        let header = Self {
            root_node: read_u32(bytes, 0),
            free_node: read_u32(bytes, 4),
            update_counter: read_u32(bytes, 8),
            key_length: read_u16(bytes, 12),
            options: bytes[14],
            signature: bytes[15],
            sort_order: read_u16(bytes, 502),
            for_slot: CdxExpressionSlot {
                offset: read_u16(bytes, 504),
                length: read_u16(bytes, 506),
            },
            key_slot: CdxExpressionSlot {
                offset: read_u16(bytes, 508),
                length: read_u16(bytes, 510),
            },
            reserved: read_bytes(bytes, 16),
        };
        check_key_length(usize::from(header.key_length))?;
        header.for_slot.range()?;
        header.key_slot.range()?;
        Ok(header)
    }

    pub fn encode_tag(&self, expressions: CdxExpressions<'_>) -> Result<[u8; CDX_PAGE_SIZE * 2]> {
        let key = expressions.key;
        let filter = expressions.filter;
        if key.len() > CDX_PAGE_SIZE - 2
            || filter.len() > CDX_PAGE_SIZE - 2 - key.len()
            || key.contains(&0)
            || filter.contains(&0)
        {
            return Err(CdxError::InvalidPage("invalid tag expressions"));
        }
        let mut header = self.clone();
        header.key_slot = CdxExpressionSlot {
            offset: 0,
            length: (key.len() + 1) as u16,
        };
        header.for_slot = CdxExpressionSlot {
            offset: header.key_slot.length,
            length: (filter.len() + 1) as u16,
        };
        header.options &= !CDX_FOR_CLAUSE;
        if !filter.is_empty() {
            header.options |= CDX_FOR_CLAUSE;
        }
        let mut bytes = [0; CDX_PAGE_SIZE * 2];
        let (metadata, pool) = bytes.split_at_mut(CDX_PAGE_SIZE);
        metadata.copy_from_slice(&header.encode()?);
        pool[..key.len()].copy_from_slice(key);
        pool[key.len() + 1..key.len() + 1 + filter.len()].copy_from_slice(filter);
        Ok(bytes)
    }

    pub fn decode_tag(bytes: &[u8]) -> Result<(Self, CdxExpressions<'_>)> {
        if bytes.len() != CDX_PAGE_SIZE * 2 {
            return Err(CdxError::InvalidPage("expected a 1024-byte tag header"));
        }
        let (metadata, pool) = bytes.split_at(CDX_PAGE_SIZE);
        let header = Self::decode(metadata)?;
        let expressions = CdxExpressions {
            key: header.key_slot.read(pool)?,
            filter: header.for_slot.read(pool)?,
        };
        Ok((header, expressions))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CdxNodeLinks {
    pub root: bool,
    pub left: u32,
    pub right: u32,
}

impl Default for CdxNodeLinks {
    fn default() -> Self {
        Self {
            root: false,
            left: CDX_NO_PAGE,
            right: CDX_NO_PAGE,
        }
    }
}

impl CdxNodeLinks {
    fn encode(self, bytes: &mut [u8], leaf: bool, count: usize) {
        put_u16(bytes, 0, u16::from(self.root) | (u16::from(leaf) << 1));
        put_u16(bytes, 2, count as u16);
        put_u32(bytes, 4, self.left);
        put_u32(bytes, 8, self.right);
    }

    fn decode(bytes: &[u8], leaf: bool) -> Result<(Self, usize)> {
        check_page_size(bytes)?;
        let attributes = read_u16(bytes, 0);
        if attributes & !1 != u16::from(leaf) << 1 {
            return Err(CdxError::InvalidPage("unexpected node attributes"));
        }
        Ok((
            Self {
                root: attributes & 1 != 0,
                left: read_u32(bytes, 4),
                right: read_u32(bytes, 8),
            },
            usize::from(read_u16(bytes, 2)),
        ))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CdxLeafEntry {
    pub key: Vec<u8>,
    pub record: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CdxLeafPage {
    pub links: CdxNodeLinks,
    pub entries: Vec<CdxLeafEntry>,
}

impl CdxLeafPage {
    /// Serializes byte keys in the supplied physical page order. The trailing
    /// byte is ordinarily a space for character keys or zero for other keys.
    pub fn encode(&self, key_length: usize, trailing_byte: u8) -> Result<[u8; CDX_PAGE_SIZE]> {
        check_key_length(key_length)?;
        let max_record = self
            .entries
            .iter()
            .map(|entry| entry.record)
            .max()
            .unwrap_or(0);
        let layout = LeafLayout::new(key_length, max_record);
        let count = self.entries.len();
        let descriptors_end = layout.descriptors_end(count)?;
        let mut bytes = [0; CDX_PAGE_SIZE];
        self.links.encode(&mut bytes, true, count);
        layout.write(&mut bytes);

        let mut previous: &[u8] = &[];
        let mut key_start = CDX_PAGE_SIZE;
        for (i, entry) in self.entries.iter().enumerate() {
            check_entry(&entry.key, key_length, entry.record)?;
            let full = &entry.key;
            let end = full
                .iter()
                .rposition(|&byte| byte != trailing_byte)
                .map_or(0, |i| i + 1);
            let duplicate = previous
                .iter()
                .zip(&full[..end])
                .take_while(|(a, b)| a == b)
                .count();
            let payload = &full[duplicate..end];
            let key_end = key_start;
            key_start = key_end
                .checked_sub(payload.len())
                .filter(|&start| start >= descriptors_end)
                .ok_or(CdxError::InvalidPage("leaf keys do not fit"))?;
            bytes[key_start..key_end].copy_from_slice(payload);
            let descriptor = layout.pack(entry.record, duplicate, key_length - end);
            let at = LEAF_HEADER + i * layout.stride;
            bytes[at..at + layout.stride]
                .copy_from_slice(&descriptor.to_le_bytes()[..layout.stride]);
            previous = full;
        }
        put_u16(&mut bytes, 12, (key_start - descriptors_end) as u16);
        Ok(bytes)
    }

    pub fn decode(bytes: &[u8], key_length: usize, trailing_byte: u8) -> Result<Self> {
        check_key_length(key_length)?;
        let (links, count) = CdxNodeLinks::decode(bytes, true)?;
        let layout = LeafLayout::read(bytes)?;
        let descriptors_end = layout.descriptors_end(count)?;
        let mut entries: Vec<CdxLeafEntry> = Vec::with_capacity(count);
        let mut key_start = CDX_PAGE_SIZE;
        for descriptor in bytes[LEAF_HEADER..descriptors_end].chunks_exact(layout.stride) {
            let (record, duplicate, trailing) = layout.unpack(descriptor);
            let payload_len = key_length
                .checked_sub(duplicate + trailing)
                .ok_or(CdxError::InvalidPage("invalid leaf key compression counts"))?;
            let key_end = key_start;
            key_start = key_end
                .checked_sub(payload_len)
                .filter(|&start| start >= descriptors_end)
                .ok_or(CdxError::InvalidPage("leaf key overlaps descriptors"))?;
            let mut key = vec![trailing_byte; key_length];
            if duplicate != 0 {
                let previous = entries.last().ok_or(CdxError::InvalidPage(
                    "first leaf key has a duplicate prefix",
                ))?;
                key[..duplicate].copy_from_slice(&previous.key[..duplicate]);
            }
            key[duplicate..duplicate + payload_len].copy_from_slice(&bytes[key_start..key_end]);
            check_record(record)?;
            entries.push(CdxLeafEntry { key, record });
        }
        if key_start - descriptors_end != usize::from(read_u16(bytes, 12)) {
            return Err(CdxError::InvalidPage("incorrect leaf free space"));
        }
        Ok(Self { links, entries })
    }
}

#[derive(Clone, Copy)]
struct LeafLayout {
    stride: usize,
    record_bits: u8,
    duplicate_bits: u8,
    trailing_bits: u8,
}

impl LeafLayout {
    fn new(key_length: usize, max_record: u32) -> Self {
        let count_bits = (key_length.ilog2() + 1) as u8;
        let record_bits = (u32::BITS - max_record.leading_zeros()) as u8;
        let stride = usize::from((record_bits + 2 * count_bits).div_ceil(8).max(3));
        Self {
            stride,
            record_bits: (stride * 8) as u8 - 2 * count_bits,
            duplicate_bits: count_bits,
            trailing_bits: count_bits,
        }
    }

    fn descriptors_end(self, count: usize) -> Result<usize> {
        if count > (CDX_PAGE_SIZE - LEAF_HEADER) / self.stride {
            return Err(CdxError::InvalidPage("too many leaf descriptors"));
        }
        Ok(LEAF_HEADER + count * self.stride)
    }

    fn read(bytes: &[u8]) -> Result<Self> {
        let layout = Self {
            stride: usize::from(bytes[23]),
            record_bits: bytes[20],
            duplicate_bits: bytes[21],
            trailing_bits: bytes[22],
        };
        if !(1..=6).contains(&layout.stride)
            || layout.record_bits == 0
            || layout.duplicate_bits > 8
            || layout.trailing_bits > 8
            || usize::from(layout.record_bits)
                + usize::from(layout.duplicate_bits)
                + usize::from(layout.trailing_bits)
                > layout.stride * 8
            || u64::from(read_u32(bytes, 14)) != layout.record_mask()
            || u64::from(bytes[18]) != bit_mask(layout.duplicate_bits)
            || u64::from(bytes[19]) != bit_mask(layout.trailing_bits)
        {
            return Err(CdxError::InvalidPage("invalid leaf bit fields"));
        }
        Ok(layout)
    }

    fn write(self, bytes: &mut [u8]) {
        put_u32(bytes, 14, self.record_mask() as u32);
        bytes[18] = bit_mask(self.duplicate_bits) as u8;
        bytes[19] = bit_mask(self.trailing_bits) as u8;
        bytes[20..24].copy_from_slice(&[
            self.record_bits,
            self.duplicate_bits,
            self.trailing_bits,
            self.stride as u8,
        ]);
    }

    fn record_mask(self) -> u64 {
        bit_mask(self.record_bits.min(32))
    }

    fn counter_shift(self) -> usize {
        self.stride * 8 - usize::from(self.duplicate_bits) - usize::from(self.trailing_bits)
    }

    fn pack(self, record: u32, duplicate: usize, trailing: usize) -> u64 {
        let counts = ((trailing as u64) << self.duplicate_bits) | duplicate as u64;
        u64::from(record) | (counts << self.counter_shift())
    }

    fn unpack(self, descriptor: &[u8]) -> (u32, usize, usize) {
        let mut raw = [0; 8];
        raw[..self.stride].copy_from_slice(descriptor);
        let packed = u64::from_le_bytes(raw);
        let counts = packed >> self.counter_shift();
        (
            (packed & self.record_mask()) as u32,
            (counts & bit_mask(self.duplicate_bits)) as usize,
            ((counts >> self.duplicate_bits) & bit_mask(self.trailing_bits)) as usize,
        )
    }
}

fn bit_mask(bits: u8) -> u64 {
    (1_u64 << bits) - 1
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CdxInteriorEntry {
    pub key: Vec<u8>,
    pub record: u32,
    pub child: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CdxInteriorPage {
    pub links: CdxNodeLinks,
    pub entries: Vec<CdxInteriorEntry>,
}

impl CdxInteriorPage {
    pub fn encode(&self, key_length: usize) -> Result<[u8; CDX_PAGE_SIZE]> {
        let end = interior_end(self.entries.len(), key_length)?;
        let mut bytes = [0; CDX_PAGE_SIZE];
        self.links.encode(&mut bytes, false, self.entries.len());
        for (slot, entry) in bytes[NODE_HEADER..end]
            .chunks_exact_mut(key_length + 8)
            .zip(&self.entries)
        {
            check_entry(&entry.key, key_length, entry.record)?;
            slot[..key_length].copy_from_slice(&entry.key);
            slot[key_length..key_length + 4].copy_from_slice(&entry.record.to_be_bytes());
            slot[key_length + 4..].copy_from_slice(&entry.child.to_be_bytes());
        }
        Ok(bytes)
    }

    pub fn decode(bytes: &[u8], key_length: usize) -> Result<Self> {
        let (links, count) = CdxNodeLinks::decode(bytes, false)?;
        let end = interior_end(count, key_length)?;
        let mut entries = Vec::with_capacity(count);
        for slot in bytes[NODE_HEADER..end].chunks_exact(key_length + 8) {
            let record = u32::from_be_bytes(read_bytes(slot, key_length));
            check_record(record)?;
            entries.push(CdxInteriorEntry {
                key: slot[..key_length].to_vec(),
                record,
                child: u32::from_be_bytes(read_bytes(slot, key_length + 4)),
            });
        }
        Ok(Self { links, entries })
    }
}

fn interior_end(count: usize, key_length: usize) -> Result<usize> {
    check_key_length(key_length)?;
    let stride = key_length + 8;
    if count > (CDX_PAGE_SIZE - NODE_HEADER) / stride {
        return Err(CdxError::InvalidPage("too many interior entries"));
    }
    Ok(NODE_HEADER + count * stride)
}

fn check_entry(key: &[u8], key_length: usize, record: u32) -> Result<()> {
    if key.len() != key_length {
        return Err(CdxError::InvalidKey("key does not match page key length"));
    }
    check_record(record)
}

fn check_page_size(bytes: &[u8]) -> Result<()> {
    if bytes.len() != CDX_PAGE_SIZE {
        return Err(CdxError::InvalidPage("expected a 512-byte page"));
    }
    Ok(())
}

fn read_bytes<const N: usize>(bytes: &[u8], at: usize) -> [u8; N] {
    bytes[at..at + N]
        .try_into()
        .expect("validated CDX field range")
}

fn read_u16(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes(read_bytes(bytes, at))
}

fn read_u32(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(read_bytes(bytes, at))
}

fn put_u16(bytes: &mut [u8], at: usize, value: u16) {
    bytes[at..at + 2].copy_from_slice(&value.to_le_bytes());
}

fn put_u32(bytes: &mut [u8], at: usize, value: u32) {
    bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_orders<T: Ord + fmt::Debug>(keys: impl IntoIterator<Item = T>) {
        let keys: Vec<_> = keys.into_iter().collect();
        assert!(keys.windows(2).all(|pair| pair[0] < pair[1]), "{keys:?}");
    }

    fn assert_collates(collation: Collation, values: &[&[u8]]) {
        assert_orders(
            values
                .iter()
                .map(|value| encode_character(value, 12, collation).unwrap()),
        );
    }

    #[test]
    fn numeric_known_bytes() {
        assert_eq!(
            encode_numeric(-1.0),
            [0x40, 0x0f, 255, 255, 255, 255, 255, 255]
        );
        assert_eq!(encode_numeric(1.0), [0xbf, 0xf0, 0, 0, 0, 0, 0, 0]);
    }

    #[test]
    fn numeric_signed_zeros() {
        let negative = encode_numeric(-0.0);
        let positive = encode_numeric(0.0);
        assert_eq!(negative, [0x7f, 255, 255, 255, 255, 255, 255, 255]);
        assert_eq!(positive, [0x80, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(decode_numeric(negative).to_bits(), (-0.0_f64).to_bits());
        assert!(negative < positive);
    }

    #[test]
    fn numeric_negative_order() {
        assert_orders([-f64::MAX, -115.0, -1.25, -1.0, -0.125].map(encode_numeric));
    }

    #[test]
    fn numeric_positive_order() {
        assert_orders([0.0, f64::from_bits(1), 0.125, 1.0, 1.25, f64::MAX].map(encode_numeric));
    }

    #[test]
    fn numeric_cross_sign_order() {
        assert_orders([-f64::from_bits(1), -0.0, 0.0, f64::from_bits(1)].map(encode_numeric));
    }

    #[test]
    fn numeric_preserves_bit_patterns() {
        for bits in [
            0,
            1,
            SIGN_64,
            u64::MAX,
            f64::INFINITY.to_bits(),
            f64::NAN.to_bits(),
            0x1234_5678_90ab_cdef,
        ] {
            assert_eq!(
                decode_numeric(encode_numeric(f64::from_bits(bits))).to_bits(),
                bits
            );
        }
    }

    #[test]
    fn numeric_tag_rejects_nonfinite() {
        for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert!(
                CdxKeyType::Numeric
                    .encode(CdxKey::Numeric(value), Collation::Machine)
                    .is_err()
            );
        }
    }

    #[test]
    fn integer_known_bytes() {
        assert_eq!(encode_integer(i32::MIN), [0; 4]);
        assert_eq!(encode_integer(-1), [127, 255, 255, 255]);
        assert_eq!(encode_integer(0), [128, 0, 0, 0]);
        assert_eq!(encode_integer(i32::MAX), [255; 4]);
    }

    #[test]
    fn integer_order_and_round_trip() {
        let values = [i32::MIN, -5, -1, 0, 1, 256, i32::MAX];
        assert_orders(values.map(encode_integer));
        assert_eq!(
            values.map(|value| decode_integer(encode_integer(value))),
            values
        );
    }

    #[test]
    fn currency_order_and_round_trip() {
        let values = [i64::MIN, -100_001, -100_000, -1, 0, 1, 10_000, i64::MAX];
        assert_orders(values.map(encode_currency));
        assert_eq!(
            values.map(|value| decode_currency(encode_currency(value))),
            values
        );
    }

    #[test]
    fn currency_known_bytes() {
        assert_eq!(
            encode_currency(-10_000),
            [127, 255, 255, 255, 255, 255, 0xd8, 0xf0]
        );
        assert_eq!(encode_currency(10_000), [128, 0, 0, 0, 0, 0, 0x27, 0x10]);
    }

    #[test]
    fn dates_sort_with_empty_first() {
        let days = [0, 1_721_426, 2_451_545, 2_451_546, MAX_JULIAN_DAY];
        assert_orders(days.map(|day| encode_date(day).unwrap()));
        for day in days {
            assert_eq!(decode_date(encode_date(day).unwrap()), Ok(day));
        }
    }

    #[test]
    fn dates_use_julian_double() {
        assert_eq!(
            encode_date(2_451_545),
            Ok([0xc1, 0x42, 0xb4, 0x2c, 0x80, 0, 0, 0])
        );
        assert_eq!(encode_date(0), Ok(encode_numeric(0.0)));
    }

    #[test]
    fn date_rejects_invalid_julian_day() {
        assert!(encode_date(MAX_JULIAN_DAY + 1).is_err());
        for value in [0.25, -1.0, f64::NAN, f64::INFINITY] {
            assert!(decode_date(encode_numeric(value)).is_err());
        }
    }

    fn timestamp(julian_day: u32, milliseconds: u32) -> CdxDateTime {
        CdxDateTime {
            julian_day,
            milliseconds,
        }
    }

    #[test]
    fn datetimes_order_with_empty_first() {
        assert_orders(
            [
                timestamp(0, 0),
                timestamp(2_451_545, 0),
                timestamp(2_451_545, 1),
                timestamp(2_451_545, DAY_MILLIS - 1),
                timestamp(2_451_546, 0),
            ]
            .map(|value| encode_datetime(value).unwrap()),
        );
    }

    #[test]
    fn datetime_round_trips_fractional_milliseconds_at_range_edges() {
        for day in [1, 2_451_545, MAX_JULIAN_DAY] {
            for millis in [0, 1, 12_345, DAY_MILLIS / 2, DAY_MILLIS - 1] {
                let value = timestamp(day, millis);
                assert_eq!(decode_datetime(encode_datetime(value).unwrap()), Ok(value));
            }
        }
    }

    #[test]
    fn datetime_midnight_and_midday() {
        let day = 2_451_545;
        assert_eq!(encode_datetime(timestamp(day, 0)), encode_date(day));
        assert_eq!(
            encode_datetime(timestamp(day, DAY_MILLIS / 2)),
            Ok(encode_numeric(f64::from(day) + 0.5))
        );
        assert_eq!(
            decode_datetime(encode_datetime(timestamp(0, 0)).unwrap()),
            Ok(timestamp(0, 0))
        );
    }

    #[test]
    fn datetime_rejects_invalid_components() {
        for value in [
            timestamp(0, 1),
            timestamp(MAX_JULIAN_DAY + 1, 0),
            timestamp(2, DAY_MILLIS),
        ] {
            assert!(encode_datetime(value).is_err());
        }
        for value in [-1.0, 0.5, 1.999_999_999_99, f64::NAN] {
            assert!(decode_datetime(encode_numeric(value)).is_err());
        }
    }

    #[test]
    fn logical_known_bytes() {
        assert_eq!(encode_logical(false), *b"F");
        assert_eq!(encode_logical(true), *b"T");
        assert_orders([false, true].map(encode_logical));
    }

    #[test]
    fn logical_decode_rejects_nonkeys() {
        assert_eq!(decode_logical(*b"F"), Ok(false));
        assert_eq!(decode_logical(*b"T"), Ok(true));
        assert!(decode_logical(*b"Y").is_err());
    }

    #[test]
    fn machine_uses_code_page_bytes() {
        assert_collates(Collation::Machine, &[b"A", b"Z", b"a", b"z", b"\xc1"]);
        let input = b"\x00z\x80\xe1\xff";
        let key = encode_character(input, 8, Collation::Machine).unwrap();
        assert_eq!(key, b"\x00z\x80\xe1\xff   ");
        assert_eq!(decode_machine_character(&key), input);
    }

    #[test]
    fn general_case_insensitive() {
        for (a, b) in [
            (b"ALICE".as_slice(), b"Alice".as_slice()),
            (b"\xc9", b"\xe9"),
            (b"\x8a", b"\x9a"),
        ] {
            assert_eq!(
                encode_character(a, 5, Collation::General),
                encode_character(b, 5, Collation::General)
            );
        }
        assert_ne!(
            encode_character(b"ALICE", 5, Collation::Machine),
            encode_character(b"Alice", 5, Collation::Machine)
        );
    }

    #[test]
    fn general_folds_accents_at_primary_level() {
        assert_collates(
            Collation::General,
            &[b"Ab", b"\xc0b", b"\xe9e", b"Ef", b"F"],
        );
    }

    #[test]
    fn general_secondary_weights_break_primary_ties() {
        assert_collates(
            Collation::General,
            &[b"cafe", b"caf\xe8", b"caf\xe9", b"caf\xea", b"caf\xeb"],
        );
    }

    #[test]
    fn general_weights_all_windows_1252_bytes() {
        let mut weights = BTreeMap::<Vec<u8>, Vec<u8>>::new();
        for byte in 0..=255 {
            weights
                .entry(encode_character(&[byte], 1, Collation::General).unwrap())
                .or_default()
                .push(byte);
        }
        assert_eq!(weights.values().map(Vec::len).sum::<usize>(), 256);
        assert!(weights.values().all(|bytes| bytes.len() <= 2));
    }

    #[test]
    fn spanish_ch_is_one_letter_after_c() {
        assert_collates(
            Collation::Spanish,
            &[b"CA", b"Cruce", b"Czar", b"CH", b"Chico", b"D"],
        );
        assert_collates(Collation::General, &[b"CA", b"CH", b"Cruce", b"D"]);
    }

    #[test]
    fn spanish_ll_is_one_letter_after_l() {
        assert_collates(
            Collation::Spanish,
            &[b"Lima", b"Luz", b"LL", b"Llave", b"M"],
        );
    }

    #[test]
    fn spanish_enye_is_a_separate_letter() {
        assert_collates(
            Collation::Spanish,
            &[b"Nada", b"Nube", b"\xd1", b"\xf1u", b"O"],
        );
        assert_collates(Collation::General, &[b"\xf1u", b"Nube", b"O"]);
    }

    #[test]
    fn nordan_special_letters_follow_z() {
        assert_collates(Collation::Nordan, &[b"Z", b"\xc6", b"\xd8", b"\xc5"]);
        assert_eq!(
            encode_character(b"\xc5", 1, Collation::Nordan),
            encode_character(b"\xe5", 1, Collation::Nordan)
        );
    }

    #[test]
    fn character_width_limits_include_secondary_plane() {
        assert_eq!(
            encode_character(b"a", 240, Collation::Machine)
                .unwrap()
                .len(),
            240
        );
        assert_eq!(
            encode_character(b"a", 120, Collation::General)
                .unwrap()
                .len(),
            240
        );
        assert!(encode_character(b"a", 121, Collation::General).is_err());
        assert!(encode_character(b"a", 0, Collation::Machine).is_err());
        assert!(encode_character(b"AB", 1, Collation::Machine).is_err());
    }

    #[test]
    fn trailing_padding_is_spaces_only() {
        assert_eq!(
            encode_character(b"A  ", 1, Collation::Machine).unwrap(),
            b"A"
        );
        assert_eq!(decode_machine_character(b"A\t  "), b"A\t");
        assert_eq!(
            encode_character(b"", 2, Collation::General).unwrap(),
            [32, 32, 0, 0]
        );
    }

    #[test]
    fn collation_names_round_trip() {
        for collation in [
            Collation::Machine,
            Collation::General,
            Collation::Spanish,
            Collation::Nordan,
        ] {
            assert_eq!(collation.name().to_ascii_lowercase().parse(), Ok(collation));
        }
        assert!("OTHER".parse::<Collation>().is_err());
    }

    #[test]
    fn descending_is_involution_and_reverses_fixed_keys() {
        let mut left = encode_numeric(-2.0);
        let mut right = encode_numeric(15.0);
        assert!(left < right);
        invert_descending(&mut left);
        invert_descending(&mut right);
        assert!(right < left);
        invert_descending(&mut left);
        assert_eq!(left, encode_numeric(-2.0));
    }

    #[test]
    fn descending_inversion_is_bytewise() {
        let mut key = [0x00, 0x20, 0x7f, 0x80, 0xff];
        invert_descending(&mut key);
        assert_eq!(key, [0xff, 0xdf, 0x80, 0x7f, 0x00]);
    }

    #[test]
    fn concatenation_keeps_fixed_component_boundaries() {
        let year = encode_integer(-17);
        let word = encode_character(b"a", 2, Collation::Machine).unwrap();
        let key = concatenate_keys(&[&year, &word, b"T"]).unwrap();
        assert_eq!(&key[..4], &year);
        assert_eq!(&key[4..], b"a T");
    }

    #[test]
    fn concatenation_rejects_empty_and_overlong_components() {
        assert!(concatenate_keys(&[]).is_err());
        assert!(concatenate_keys(&[b""]).is_err());
        assert!(concatenate_keys(&[&[0; 240], b"F"]).is_err());
    }

    #[test]
    fn typed_compound_sorts_each_component_in_order() {
        let typ = CdxKeyType::Compound(vec![CdxKeyType::Integer, CdxKeyType::Character(3)]);
        let encode = |id, name| {
            typ.encode(
                CdxKey::Compound(&[CdxKey::Integer(id), CdxKey::Character(name)]),
                Collation::General,
            )
            .unwrap()
        };
        assert_orders([
            encode(-1, b"Z"),
            encode(0, b"A"),
            encode(0, b"B"),
            encode(1, b"A"),
        ]);
        assert_eq!(typ.width(Collation::General), Ok(10));
    }

    #[test]
    fn compound_validates_schema_and_values() {
        for typ in [
            CdxKeyType::Compound(vec![]),
            CdxKeyType::Compound(vec![CdxKeyType::Compound(vec![CdxKeyType::Date])]),
            CdxKeyType::Compound(vec![CdxKeyType::Character(240), CdxKeyType::Date]),
        ] {
            assert!(typ.width(Collation::Machine).is_err());
        }
        let typ = CdxKeyType::Compound(vec![CdxKeyType::Date, CdxKeyType::Integer]);
        assert!(
            typ.encode(CdxKey::Compound(&[CdxKey::Date(0)]), Collation::Machine)
                .is_err()
        );
        assert!(
            typ.encode(
                CdxKey::Compound(&[CdxKey::Date(0), CdxKey::Logical(false)]),
                Collation::Machine
            )
            .is_err()
        );
    }

    fn names(descending: bool, collation: Collation) -> CdxIndexSet {
        let mut set = CdxIndexSet::new();
        let mut spec = CdxTagSpec::new("names", "LASTNAME", CdxKeyType::Character(8));
        spec.descending = descending;
        spec.collation = collation;
        set.add_tag(spec).unwrap();
        for (record, name) in [
            (3, b"Baker".as_slice()),
            (1, b"Adams"),
            (4, b"Ford"),
            (2, b"Bain"),
        ] {
            set.set_record(record, &[Some(CdxKey::Character(name))])
                .unwrap();
        }
        set.set_order(1).unwrap();
        set
    }

    #[test]
    fn metadata_counts_and_numbers_tags_in_creation_order() {
        let mut set = names(false, Collation::Machine);
        set.add_tag(CdxTagSpec::new("age", "AGE", CdxKeyType::Integer))
            .unwrap();
        assert_eq!(set.tagcount(), 2);
        assert_eq!(set.tag(1), "NAMES");
        assert_eq!(set.tag(2), "AGE");
        assert_eq!(set.tag(3), "");
        assert_eq!(set.tagno("nAmeS"), 1);
        assert_eq!(set.tagno("missing"), 0);
    }

    #[test]
    fn metadata_reads_order_and_sys21() {
        let mut set = names(false, Collation::Machine);
        assert_eq!(set.order(), "NAMES");
        assert_eq!(set.sys21(), "1");
        set.set_order(0).unwrap();
        assert_eq!(set.order(), "");
        assert_eq!(set.sys21(), "0");
        assert_eq!(
            set.seek(CdxKey::Character(b"Adams"), None),
            Err(CdxError::NoOrder)
        );
    }

    #[test]
    fn metadata_exposes_expression_filter_direction_and_collation() {
        let mut set = CdxIndexSet::new();
        let mut spec = CdxTagSpec::new("name", "UPPER(NAME)", CdxKeyType::Character(8));
        spec.descending = true;
        spec.collation = Collation::General;
        spec.for_expression = Some("ACTIVE".into());
        set.add_tag(spec.clone()).unwrap();
        set.set_order(1).unwrap();
        assert_eq!(set.key(1), spec.key_expression);
        assert_eq!(set.key(0), spec.key_expression);
        assert_eq!(set.for_expression(1), "ACTIVE");
        assert!(set.descending(0));
        assert_eq!(set.tag_spec(1).unwrap().collation, Collation::General);
        assert_eq!(set.for_expression(2), "");
    }

    #[test]
    fn duplicate_tag_names_and_invalid_names_are_rejected() {
        let mut set = names(false, Collation::Machine);
        for name in ["NAMES", "", "two words", "012", "ELEVENCHARS"] {
            assert!(
                set.add_tag(CdxTagSpec::new(name, "X", CdxKeyType::Integer))
                    .is_err(),
                "{name}"
            );
        }
        assert_eq!(set.tagcount(), 1);
    }

    #[test]
    fn exact_match_honors_padding() {
        let mut set = names(false, Collation::Machine);
        set.set_exact(true);
        assert_eq!(
            set.seek(CdxKey::Character(b"Baker   "), None)
                .unwrap()
                .record,
            Some(3)
        );
        assert!(!set.seek(CdxKey::Character(b"Bak"), None).unwrap().found);
    }

    #[test]
    fn partial_seek_finds_first_match() {
        let mut set = names(false, Collation::Machine);
        assert_eq!(
            set.seek(CdxKey::Character(b"Ba"), None).unwrap().record,
            Some(2)
        );
    }

    #[test]
    fn descending_partial_seek_finds_first_in_descending_order() {
        let mut set = names(true, Collation::Machine);
        assert_eq!(
            set.seek(CdxKey::Character(b"Ba"), None).unwrap().record,
            Some(3)
        );
        assert_eq!(
            set.ordered_records(1).unwrap().collect::<Vec<_>>(),
            [4, 3, 2, 1]
        );
    }

    #[test]
    fn descending_full_seek_finds_key() {
        let mut set = names(true, Collation::Machine);
        set.set_exact(true);
        assert_eq!(
            set.seek(CdxKey::Character(b"Baker"), None).unwrap().record,
            Some(3)
        );
    }

    #[test]
    fn near_ascending_moves_to_first_greater_key() {
        let mut set = names(false, Collation::Machine);
        set.set_near(true);
        assert_eq!(
            set.seek(CdxKey::Character(b"Blair"), None),
            Ok(SeekResult {
                found: false,
                record: Some(4),
                nearby: Some(4),
            })
        );
    }

    #[test]
    fn near_descending_moves_to_first_lower_key() {
        let mut set = names(true, Collation::Machine);
        set.set_near(true);
        assert_eq!(
            set.seek(CdxKey::Character(b"Blair"), None),
            Ok(SeekResult {
                found: false,
                record: Some(3),
                nearby: Some(3),
            })
        );
    }

    #[test]
    fn near_off_exposes_nearby_with_eof_position() {
        let mut set = names(false, Collation::Machine);
        let result = set.seek(CdxKey::Character(b"Blair"), None).unwrap();
        assert!(!result.found);
        assert!(result.eof());
        assert_eq!(result.nearby, Some(4));
    }

    #[test]
    fn near_beyond_last_key_stays_at_eof() {
        let mut set = names(false, Collation::Machine);
        set.set_near(true);
        assert_eq!(
            set.seek(CdxKey::Character(b"Zulu"), None),
            Ok(SeekResult::default())
        );
    }

    #[test]
    fn empty_index_has_no_nearest_record() {
        let mut set = CdxIndexSet::new();
        set.add_tag(CdxTagSpec::new("ID", "ID", CdxKeyType::Integer))
            .unwrap();
        set.set_order(1).unwrap();
        set.set_near(true);
        assert_eq!(
            set.seek(CdxKey::Integer(1), None),
            Ok(SeekResult::default())
        );
    }

    #[test]
    fn empty_partial_search_matches_first_key() {
        let mut set = names(false, Collation::General);
        assert_eq!(
            set.seek(CdxKey::Character(b""), None).unwrap().record,
            Some(1)
        );
        set.set_exact(true);
        assert!(!set.seek(CdxKey::Character(b""), None).unwrap().found);
    }

    #[test]
    fn general_seek_is_case_insensitive() {
        let mut set = names(false, Collation::General);
        assert_eq!(
            set.seek(CdxKey::Character(b"bAk"), None).unwrap().record,
            Some(3)
        );
        set.set_exact(true);
        assert_eq!(
            set.seek(CdxKey::Character(b"bAkEr"), None).unwrap().record,
            Some(3)
        );
    }

    #[test]
    fn general_partial_seek_checks_secondary_prefix_within_primary_range() {
        for descending in [false, true] {
            let mut set = names(descending, Collation::General);
            set.set_record(5, &[Some(CdxKey::Character(b"\xc1d\xe1"))])
                .unwrap();
            set.set_record(6, &[Some(CdxKey::Character(b"Adb"))])
                .unwrap();
            assert_eq!(
                set.seek(CdxKey::Character(b"\xe1d"), None).unwrap().record,
                Some(5)
            );
        }
    }

    #[test]
    fn general_near_seek_considers_secondary_weights() {
        for descending in [false, true] {
            let mut set = names(descending, Collation::General);
            let (stored, search) = if descending {
                (b"Eve", b"\xC9ve")
            } else {
                (b"\xC9ve", b"Eve")
            };
            set.set_record(5, &[Some(CdxKey::Character(stored))])
                .unwrap();
            set.set_near(true);
            let result = set.seek(CdxKey::Character(search), None).unwrap();
            assert!(!result.found);
            assert_eq!(result.record, Some(5));
        }
    }

    #[test]
    fn compound_seek_supports_complete_leading_components() {
        let mut set = CdxIndexSet::new();
        let key_type = CdxKeyType::Compound(vec![CdxKeyType::Integer, CdxKeyType::Character(5)]);
        set.add_tag(CdxTagSpec::new("k", "ID+NAME", key_type))
            .unwrap();
        set.set_order(1).unwrap();
        for (record, id, name) in [(1, 1, b"Joy".as_slice()), (2, 2, b"Kai"), (3, 2, b"Ken")] {
            let parts = [CdxKey::Integer(id), CdxKey::Character(name)];
            set.set_record(record, &[Some(CdxKey::Compound(&parts))])
                .unwrap();
        }
        assert_eq!(
            set.seek(CdxKey::Compound(&[CdxKey::Integer(2)]), None)
                .unwrap()
                .record,
            Some(2)
        );
        assert_eq!(
            set.seek(
                CdxKey::Compound(&[CdxKey::Integer(2), CdxKey::Character(b"Ke")]),
                None
            )
            .unwrap()
            .record,
            Some(3)
        );
        set.set_exact(true);
        assert!(
            set.seek(CdxKey::Compound(&[CdxKey::Integer(2)]), None)
                .is_err()
        );
    }

    #[test]
    fn indexseek_without_move_preserves_pointer_even_on_miss() {
        let mut set = names(false, Collation::Machine);
        let initial = set.seek(CdxKey::Character(b"Adams"), None).unwrap();
        assert_eq!(
            set.indexseek(CdxKey::Character(b"Bak"), false, None),
            Ok(true)
        );
        assert_eq!(
            set.indexseek(CdxKey::Character(b"ZZ"), false, None),
            Ok(false)
        );
        assert_eq!(set.position(), initial);
    }

    #[test]
    fn indexseek_can_move_on_match_and_near_miss() {
        let mut set = names(false, Collation::Machine);
        assert_eq!(
            set.indexseek(CdxKey::Character(b"Bak"), true, None),
            Ok(true)
        );
        assert_eq!(set.position().record, Some(3));
        set.set_near(true);
        assert_eq!(
            set.indexseek(CdxKey::Character(b"C"), true, None),
            Ok(false)
        );
        assert_eq!(set.position().record, Some(4));
    }

    #[test]
    fn keymatch_checks_complete_key_and_preserves_pointer() {
        let mut set = names(false, Collation::Machine);
        let initial = set.seek(CdxKey::Character(b"Adams"), None).unwrap();
        assert_eq!(set.keymatch(CdxKey::Character(b"Baker"), None), Ok(true));
        assert_eq!(set.keymatch(CdxKey::Character(b"Bak"), None), Ok(false));
        assert_eq!(set.position(), initial);
    }

    #[test]
    fn seek_on_explicit_tag_preserves_controlling_order() {
        let mut set = names(false, Collation::Machine);
        set.add_tag(CdxTagSpec::new("id", "ID", CdxKeyType::Integer))
            .unwrap();
        set.set_tag_record(2, 5, Some(CdxKey::Integer(100)))
            .unwrap();
        assert_eq!(
            set.seek(CdxKey::Integer(100), Some(2)).unwrap().record,
            Some(5)
        );
        assert_eq!(set.order(), "NAMES");
    }

    fn integer_tag(set: &mut CdxIndexSet, name: &str, kind: TagKind) -> usize {
        let mut spec = CdxTagSpec::new(name, "X", CdxKeyType::Integer);
        spec.kind = kind;
        set.add_tag(spec).unwrap()
    }

    #[test]
    fn regular_tag_allows_duplicates_in_record_number_order() {
        let mut set = CdxIndexSet::new();
        let number = integer_tag(&mut set, "reg", TagKind::Regular);
        for record in [8, 1, 5] {
            set.set_record(record, &[Some(CdxKey::Integer(2))]).unwrap();
        }
        assert_eq!(
            set.ordered_records(number).unwrap().collect::<Vec<_>>(),
            [1, 5, 8]
        );
        assert_eq!(
            set.seek(CdxKey::Integer(2), Some(number)).unwrap().record,
            Some(1)
        );
    }

    #[test]
    fn candidate_rejects_duplicates_with_vfp_error() {
        let mut set = CdxIndexSet::new();
        let number = integer_tag(&mut set, "stock", TagKind::Candidate);
        set.set_record(1, &[Some(CdxKey::Integer(2))]).unwrap();
        let error = set.set_record(2, &[Some(CdxKey::Integer(2))]).unwrap_err();
        assert_eq!(error.vfp_error_number(), Some(1884));
        assert_eq!(error.to_string(), "Uniqueness of index STOCK is violated");
        assert!(set.candidate(number));
        assert!(!set.unique(number));
        assert_eq!(
            set.ordered_records(number).unwrap().collect::<Vec<_>>(),
            [1]
        );
    }

    #[test]
    fn primary_rejects_duplicates_and_defaults_to_order() {
        let mut set = CdxIndexSet::new();
        let number = integer_tag(&mut set, "pkey", TagKind::Primary);
        set.set_record(1, &[Some(CdxKey::Integer(7))]).unwrap();
        set.set_record(1, &[Some(CdxKey::Integer(7))]).unwrap();
        assert_eq!(
            set.set_record(2, &[Some(CdxKey::Integer(7))])
                .unwrap_err()
                .vfp_error_number(),
            Some(1884)
        );
        assert!(set.primary(number));
        assert!(!set.candidate(number));
        assert_eq!(set.order(), "PKEY");
    }

    #[test]
    fn only_one_primary_tag_is_allowed() {
        let mut set = CdxIndexSet::new();
        integer_tag(&mut set, "pkey", TagKind::Primary);
        let mut other = CdxTagSpec::new("pkey2", "Y", CdxKeyType::Integer);
        other.kind = TagKind::Primary;
        assert!(set.add_tag(other).is_err());
        assert_eq!(set.tagcount(), 1);
    }

    #[test]
    fn numeric_index_treats_signed_zeros_as_equal_values() {
        let mut set = CdxIndexSet::new();
        let mut spec = CdxTagSpec::new("zero", "X", CdxKeyType::Numeric);
        spec.kind = TagKind::Candidate;
        set.add_tag(spec).unwrap();
        set.set_record(1, &[Some(CdxKey::Numeric(-0.0))]).unwrap();
        assert_eq!(
            set.set_record(2, &[Some(CdxKey::Numeric(0.0))])
                .unwrap_err()
                .vfp_error_number(),
            Some(1884)
        );
    }

    #[test]
    fn candidate_checks_collation_equivalence() {
        let mut set = CdxIndexSet::new();
        let mut spec = CdxTagSpec::new("name", "NAME", CdxKeyType::Character(12));
        spec.kind = TagKind::Candidate;
        spec.collation = Collation::General;
        set.add_tag(spec).unwrap();
        set.set_record(1, &[Some(CdxKey::Character(b"Name"))])
            .unwrap();
        assert_eq!(
            set.set_record(2, &[Some(CdxKey::Character(b"NAME"))])
                .unwrap_err()
                .vfp_error_number(),
            Some(1884)
        );
    }

    #[test]
    fn record_update_is_atomic_across_tags() {
        let mut set = CdxIndexSet::new();
        let regular = integer_tag(&mut set, "reg", TagKind::Regular);
        let candidate = integer_tag(&mut set, "can", TagKind::Candidate);
        set.set_record(1, &[Some(CdxKey::Integer(1)), Some(CdxKey::Integer(1))])
            .unwrap();
        set.set_record(2, &[Some(CdxKey::Integer(2)), Some(CdxKey::Integer(2))])
            .unwrap();
        assert!(
            set.set_record(2, &[Some(CdxKey::Integer(3)), Some(CdxKey::Integer(1))])
                .is_err()
        );
        assert_eq!(set.keymatch(CdxKey::Integer(2), Some(regular)), Ok(true));
        assert_eq!(set.keymatch(CdxKey::Integer(3), Some(regular)), Ok(false));
        assert_eq!(set.keymatch(CdxKey::Integer(2), Some(candidate)), Ok(true));
    }

    #[test]
    fn removing_record_releases_candidate_key() {
        let mut set = CdxIndexSet::new();
        let number = integer_tag(&mut set, "can", TagKind::Candidate);
        set.set_record(1, &[Some(CdxKey::Integer(1))]).unwrap();
        set.remove_record(1);
        set.set_record(2, &[Some(CdxKey::Integer(1))]).unwrap();
        assert_eq!(
            set.ordered_records(number).unwrap().collect::<Vec<_>>(),
            [2]
        );
    }

    #[test]
    fn filtered_records_can_enter_and_leave_a_tag() {
        let mut set = CdxIndexSet::new();
        let mut spec = CdxTagSpec::new("active", "ID", CdxKeyType::Integer);
        spec.kind = TagKind::Candidate;
        spec.for_expression = Some("ACTIVE".into());
        let number = set.add_tag(spec).unwrap();
        set.set_record(1, &[Some(CdxKey::Integer(1))]).unwrap();
        set.set_record(2, &[None]).unwrap();
        set.set_record(1, &[None]).unwrap();
        set.set_record(2, &[Some(CdxKey::Integer(1))]).unwrap();
        assert_eq!(
            set.ordered_records(number).unwrap().collect::<Vec<_>>(),
            [2]
        );
    }

    #[test]
    fn record_keys_require_one_based_records_and_correct_arity() {
        let mut set = CdxIndexSet::new();
        integer_tag(&mut set, "reg", TagKind::Regular);
        assert!(set.set_record(0, &[Some(CdxKey::Integer(1))]).is_err());
        assert!(set.set_record(1, &[]).is_err());
        assert!(set.set_record(1, &[None]).is_err());
    }

    #[test]
    fn unique_tag_ignores_later_duplicate_and_does_not_promote_until_reindex() {
        let mut set = CdxIndexSet::new();
        let number = integer_tag(&mut set, "uniq", TagKind::Unique);
        set.set_record(1, &[Some(CdxKey::Integer(10))]).unwrap();
        set.set_record(2, &[Some(CdxKey::Integer(10))]).unwrap();
        assert!(set.unique(number));
        assert_eq!(
            set.ordered_records(number).unwrap().collect::<Vec<_>>(),
            [1]
        );
        set.set_record(1, &[Some(CdxKey::Integer(11))]).unwrap();
        assert_eq!(set.keymatch(CdxKey::Integer(10), Some(number)), Ok(false));
        set.reindex(number).unwrap();
        assert_eq!(
            set.ordered_records(number).unwrap().collect::<Vec<_>>(),
            [2, 1]
        );
    }

    #[test]
    fn unique_reindex_uses_first_physical_record() {
        let mut set = CdxIndexSet::new();
        let number = integer_tag(&mut set, "uniq", TagKind::Unique);
        for record in [5, 3, 8] {
            set.set_record(record, &[Some(CdxKey::Integer(1))]).unwrap();
        }
        set.reindex(number).unwrap();
        assert_eq!(
            set.ordered_records(number).unwrap().collect::<Vec<_>>(),
            [3]
        );
    }

    #[test]
    fn binary_tags_partition_logical_results() {
        let mut set = CdxIndexSet::new();
        let mut spec = CdxTagSpec::new("active", "ACTIVE", CdxKeyType::Logical);
        spec.kind = TagKind::Binary;
        let number = set.add_tag(spec).unwrap();
        for (record, value) in [(1, true), (2, false), (3, true)] {
            set.set_record(record, &[Some(CdxKey::Logical(value))])
                .unwrap();
        }
        set.set_record(3, &[Some(CdxKey::Logical(false))]).unwrap();
        assert_eq!(
            set.binary_records(number, true)
                .unwrap()
                .collect::<Vec<_>>(),
            [1]
        );
        assert_eq!(
            set.binary_records(number, false)
                .unwrap()
                .collect::<Vec<_>>(),
            [2, 3]
        );
    }

    #[test]
    fn binary_tags_cannot_control_order_or_seek() {
        let mut set = names(false, Collation::Machine);
        let mut spec = CdxTagSpec::new("active", "ACTIVE", CdxKeyType::Logical);
        spec.kind = TagKind::Binary;
        let number = set.add_tag(spec).unwrap();
        assert_eq!(set.set_order(number), Err(CdxError::BinaryOrder));
        assert!(matches!(
            set.ordered_records(number),
            Err(CdxError::BinaryOrder)
        ));
        assert_eq!(
            set.seek(CdxKey::Logical(true), Some(number)),
            Err(CdxError::BinaryOrder)
        );
        assert_eq!(set.order(), "NAMES");
    }

    #[test]
    fn binary_tags_reject_filters_descending_and_nonlogical_keys() {
        let mut set = CdxIndexSet::new();
        let mut spec = CdxTagSpec::new("binary", "ACTIVE", CdxKeyType::Logical);
        spec.kind = TagKind::Binary;
        spec.descending = true;
        assert!(set.add_tag(spec.clone()).is_err());
        spec.descending = false;
        spec.for_expression = Some("X".into());
        assert!(set.add_tag(spec.clone()).is_err());
        spec.for_expression = None;
        spec.key_type = CdxKeyType::Integer;
        assert!(set.add_tag(spec).is_err());
    }

    #[test]
    fn header_layout_matches_documented_fields() {
        let mut header = CdxHeader::new(1536, 10, CDX_COMPACT | CDX_COMPOUND | CDX_STRUCTURAL);
        header.update_counter = 0x1234_5678;
        let bytes = header.encode().unwrap();
        assert_eq!(
            &bytes[..16],
            &[
                0, 6, 0, 0, 255, 255, 255, 255, 0x78, 0x56, 0x34, 0x12, 10, 0, 0xe0, 1
            ]
        );
        assert_eq!(CdxHeader::decode(&bytes), Ok(header));
    }

    #[test]
    fn header_unique_and_filter_flags_are_independent_of_sort_order() {
        let mut header = CdxHeader::new(
            1024,
            12,
            CDX_COMPACT | CDX_COMPOUND | CDX_UNIQUE | CDX_FOR_CLAUSE,
        );
        header.set_descending(true);
        let bytes = header.encode().unwrap();
        assert_eq!(bytes[14], 0x69);
        assert_eq!(&bytes[502..504], &[1, 0]);
        assert!(CdxHeader::decode(&bytes).unwrap().descending());
        header.set_descending(false);
        assert_eq!(header.encode().unwrap()[14], 0x69);
        assert!(!header.descending());
    }

    #[test]
    fn header_preserves_raw_alternate_descending_flag() {
        let header = CdxHeader::new(1024, 160, CDX_COMPACT | CDX_COMPOUND);
        let mut bytes = header.encode().unwrap();
        bytes[502] = 8;
        bytes[494..498].copy_from_slice(b"1252");
        let parsed = CdxHeader::decode(&bytes).unwrap();
        assert!(parsed.descending());
        assert_eq!(parsed.sort_order, CDX_DESCENDING);
        assert_eq!(parsed.encode(), Ok(bytes));
    }

    #[test]
    fn header_rejects_invalid_width_and_length() {
        let header = CdxHeader::new(1024, 0, CDX_COMPOUND);
        assert!(header.encode().is_err());
        let mut bytes = CdxHeader::new(1024, 240, CDX_COMPOUND).encode().unwrap();
        bytes[12] = 241;
        assert!(CdxHeader::decode(&bytes).is_err());
        assert!(CdxHeader::decode(&bytes[..511]).is_err());
    }

    #[test]
    fn complete_tag_header_round_trips_expressions_and_filter_flag() {
        let header = CdxHeader::new(1024, 12, CDX_COMPACT | CDX_COMPOUND);
        let expressions = CdxExpressions {
            key: b"UPPER(NAME)",
            filter: b"AGE > 21",
        };
        let bytes = header.encode_tag(expressions).unwrap();
        assert_eq!(&bytes[504..512], &[12, 0, 9, 0, 0, 0, 12, 0]);
        assert_eq!(&bytes[512..533], b"UPPER(NAME)\0AGE > 21\0");
        let (decoded, decoded_expressions) = CdxHeader::decode_tag(&bytes).unwrap();
        assert_eq!(decoded_expressions, expressions);
        assert_eq!(decoded.options, CDX_COMPACT | CDX_COMPOUND | CDX_FOR_CLAUSE);
        assert_eq!(decoded.encode_tag(decoded_expressions), Ok(bytes));
    }

    #[test]
    fn tag_header_handles_unfiltered_and_full_expression_pool() {
        let header = CdxHeader::new(1024, 12, CDX_COMPOUND | CDX_FOR_CLAUSE);
        let key = [b'a'; 510];
        let expressions = CdxExpressions {
            key: &key,
            filter: b"",
        };
        let bytes = header.encode_tag(expressions).unwrap();
        let (decoded, decoded_expressions) = CdxHeader::decode_tag(&bytes).unwrap();
        assert_eq!(decoded_expressions, expressions);
        assert_eq!(decoded.options, CDX_COMPOUND);
        assert_eq!(decoded.for_slot.offset, 511);
        assert!(
            header
                .encode_tag(CdxExpressions {
                    key: &key,
                    filter: b"X"
                })
                .is_err()
        );
    }

    #[test]
    fn tag_header_rejects_out_of_bounds_and_unterminated_expressions() {
        let header = CdxHeader::new(1024, 12, CDX_COMPOUND);
        assert!(
            header
                .encode_tag(CdxExpressions {
                    key: b"a\0b",
                    filter: b""
                })
                .is_err()
        );
        let mut bytes = header
            .encode_tag(CdxExpressions {
                key: b"X",
                filter: b"",
            })
            .unwrap();
        assert!(CdxHeader::decode_tag(&bytes[..1023]).is_err());
        bytes[513] = b'X';
        assert!(CdxHeader::decode_tag(&bytes).is_err());
        bytes[508..510].copy_from_slice(&511_u16.to_le_bytes());
        assert!(CdxHeader::decode_tag(&bytes).is_err());
    }

    fn sample_leaf() -> CdxLeafPage {
        CdxLeafPage {
            links: CdxNodeLinks {
                root: true,
                left: CDX_NO_PAGE,
                right: 2048,
            },
            entries: vec![leaf(b"ALFA ", 1), leaf(b"ALTO ", 2)],
        }
    }

    fn leaf(key: &[u8], record: u32) -> CdxLeafEntry {
        CdxLeafEntry {
            key: key.to_vec(),
            record,
        }
    }

    #[test]
    fn leaf_compression_matches_independent_byte_fixture() {
        const FIXTURE_PREFIX: [u8; 30] = [
            3, 0, 2, 0, 255, 255, 255, 255, 0, 8, 0, 0, 0xdc, 1, 255, 255, 3, 0, 7, 7, 18, 3, 3, 3,
            1, 0, 0x20, 2, 0, 0x28,
        ];
        let mut bytes = [0; CDX_PAGE_SIZE];
        bytes[..30].copy_from_slice(&FIXTURE_PREFIX);
        bytes[506..].copy_from_slice(b"TOALFA");
        let page = sample_leaf();
        assert_eq!(CdxLeafPage::decode(&bytes, 5, b' '), Ok(page.clone()));
        assert_eq!(page.encode(5, b' '), Ok(bytes));
    }

    #[test]
    fn empty_root_leaf_round_trips() {
        let page = CdxLeafPage {
            links: CdxNodeLinks {
                root: true,
                ..CdxNodeLinks::default()
            },
            entries: vec![],
        };
        let bytes = page.encode(8, 0).unwrap();
        assert_eq!(read_u16(&bytes, 12), 488);
        assert_eq!(CdxLeafPage::decode(&bytes, 8, 0), Ok(page));
    }

    #[test]
    fn leaf_compresses_fully_duplicate_and_all_space_keys() {
        let page = CdxLeafPage {
            entries: vec![
                leaf(b"    ", 1),
                leaf(b"AA  ", 2),
                leaf(b"AA  ", 3),
                leaf(b"ABCD", 4),
            ],
            ..CdxLeafPage::default()
        };
        let bytes = page.encode(4, b' ').unwrap();
        assert_eq!(&bytes[507..], b"BCDAA");
        assert_eq!(CdxLeafPage::decode(&bytes, 4, b' '), Ok(page));
    }

    #[test]
    fn leaf_handles_u32_record_numbers() {
        for key_length in [1, 8, 240] {
            let page = CdxLeafPage {
                entries: vec![
                    leaf(&vec![0; key_length], 32768),
                    leaf(&vec![0; key_length], u32::MAX),
                ],
                ..CdxLeafPage::default()
            };
            let bytes = page.encode(key_length, 0).unwrap();
            assert_eq!(read_u32(&bytes, 14), u32::MAX);
            assert_eq!(CdxLeafPage::decode(&bytes, key_length, 0), Ok(page));
        }
    }

    #[test]
    fn leaf_round_trips_all_key_widths() {
        for width in 1..=CDX_MAX_KEY_LENGTH {
            let mut first = vec![b' '; width];
            for (i, byte) in first[..width.div_ceil(2)].iter_mut().enumerate() {
                *byte = b'A' + (i % 26) as u8;
            }
            let mut next = first.clone();
            next[width - 1] = b'Z';
            let page = CdxLeafPage {
                entries: vec![leaf(&first, 25), leaf(&first, 127), leaf(&next, 65_537)],
                ..CdxLeafPage::default()
            };
            let bytes = page.encode(width, b' ').unwrap();
            assert_eq!(CdxLeafPage::decode(&bytes, width, b' '), Ok(page));
        }
    }

    #[test]
    fn leaf_supports_zero_padding_and_descending_bytes() {
        let mut first = encode_numeric(12.0);
        let mut second = encode_numeric(4.0);
        for key in [&mut first, &mut second] {
            invert_descending(key);
        }
        let page = CdxLeafPage {
            entries: vec![leaf(&first, 1), leaf(&second, 2)],
            ..CdxLeafPage::default()
        };
        let bytes = page.encode(8, 0xff).unwrap();
        assert_eq!(CdxLeafPage::decode(&bytes, 8, 0xff), Ok(page));
        assert!(CDX_PAGE_SIZE - usize::from(read_u16(&bytes, 12)) < 24 + 2 * (3 + 8));
    }

    #[test]
    fn leaf_rejects_bad_descriptors_and_free_space() {
        let bytes = sample_leaf().encode(5, b' ').unwrap();
        for (offset, invalid) in [
            (0, 0),
            (2, 255),
            (12, 0),
            (20, 250),
            (23, 0),
            (24, 0),
            (26, 0x24),
            (29, 0xff),
        ] {
            let mut bad = bytes;
            bad[offset] = invalid;
            assert!(
                CdxLeafPage::decode(&bad, 5, b' ').is_err(),
                "accepted offset {offset}"
            );
        }
        assert!(CdxLeafPage::decode(&bytes[..511], 5, b' ').is_err());
    }

    #[test]
    fn leaf_rejects_payload_overlapping_descriptors() {
        let mut bytes = CdxLeafPage::default().encode(240, 0).unwrap();
        put_u16(&mut bytes, 2, 3);
        bytes[24] = 1;
        bytes[27] = 2;
        bytes[30] = 3;
        assert!(matches!(
            CdxLeafPage::decode(&bytes, 240, 0),
            Err(CdxError::InvalidPage("leaf key overlaps descriptors"))
        ));
    }

    #[test]
    fn leaf_rejects_overflow_bad_lengths_and_record_zero() {
        let mut page = CdxLeafPage {
            entries: vec![
                leaf(&[b'X'; 240], 1),
                leaf(&[b'Y'; 240], 2),
                leaf(&[b'Z'; 240], 3),
            ],
            ..CdxLeafPage::default()
        };
        assert!(page.encode(240, b' ').is_err());
        page.entries.truncate(1);
        assert!(page.encode(239, b' ').is_err());
        page.entries[0].record = 0;
        assert!(page.encode(240, b' ').is_err());
    }

    fn interior_entry(key: &[u8], record: u32, child: u32) -> CdxInteriorEntry {
        CdxInteriorEntry {
            key: key.to_vec(),
            record,
            child,
        }
    }

    #[test]
    fn interior_serializes_big_endian_records_and_child_pointers() {
        let page = CdxInteriorPage {
            links: CdxNodeLinks {
                root: true,
                left: 512,
                right: 2048,
            },
            entries: vec![
                interior_entry(b"AA", 0x1234, 0x400),
                interior_entry(b"ZZ", 0x2345, 0x1700),
            ],
        };
        let bytes = page.encode(2).unwrap();
        assert_eq!(&bytes[..12], &[1, 0, 2, 0, 0, 2, 0, 0, 0, 8, 0, 0]);
        assert_eq!(
            &bytes[12..32],
            b"AA\0\0\x12\x34\0\0\x04\0ZZ\0\0\x23\x45\0\0\x17\0"
        );
        assert_eq!(CdxInteriorPage::decode(&bytes, 2), Ok(page));
    }

    #[test]
    fn interior_rejects_wrong_kind_bad_width_and_size() {
        let bytes = sample_leaf().encode(5, b' ').unwrap();
        assert!(CdxInteriorPage::decode(&bytes, 5).is_err());
        let bytes = CdxInteriorPage::default().encode(10).unwrap();
        assert!(CdxInteriorPage::decode(&bytes, 0).is_err());
        assert!(CdxInteriorPage::decode(&bytes[..511], 10).is_err());
    }

    #[test]
    fn interior_checks_entry_capacity_for_wide_keys() {
        let mut page = CdxInteriorPage {
            entries: vec![
                interior_entry(&[1; 240], 1, 512),
                interior_entry(&[2; 240], 2, 1024),
            ],
            ..CdxInteriorPage::default()
        };
        let mut bytes = page.encode(240).unwrap();
        assert_eq!(CdxInteriorPage::decode(&bytes, 240), Ok(page.clone()));
        page.entries.push(interior_entry(&[3; 240], 3, 1536));
        assert!(page.encode(240).is_err());
        bytes[2] = 3;
        assert!(CdxInteriorPage::decode(&bytes, 240).is_err());
    }
}
