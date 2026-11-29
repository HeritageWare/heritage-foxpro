//! Visual FoxPro 9.0 SP2 scalar, environment, and workspace file functions.
//!
//! The interfaces are specification-derived from the [VFP 9 SP2 Help] and
//! [Hacker's Guide to Visual FoxPro], with synthetic tests. SYS(2007) also uses
//! [public VFP 9 observations] for its seed behavior.
//!
//! The embedding runtime supplies a workspace root and any DBF type marker.
//! File lookups use the host's file names and path format. Portable path-based
//! file operations require a host-controlled workspace with stable root and
//! ancestor directories during each call. Writes by this module are serialized
//! within the process.
//!
//! [VFP 9 SP2 Help]: https://www.vfphelp.com/vfp9/index.htm
//! [Hacker's Guide to Visual FoxPro]: https://hackfox.github.io/section4/
//! [public VFP 9 observations]: https://github.com/FoxDevCommunity/FoxDevStudio/pull/9

use std::ffi::OsStr;
use std::fmt;
use std::fs::{self, File, Metadata};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::text::{decode_windows_1252, encode_windows_1252};

use super::super::{data_commands::date_literal, syntax::numeric_prefix};

/// Runtime byte-transfer limit for FILETOSTR and STRTOFILE.
pub const MAX_FILE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_PATH_BYTES: usize = 4096;
const MAX_DIRECTORY_ENTRIES: usize = 65_536;
const TEMP_DIRECTORY: &str = ".vfp-tmp";
const WRITE_PREFIX: &str = ".heritage-vfp-write-";
const UTF8_BOM: &[u8] = b"\xef\xbb\xbf";
const CURRENCY_SCALE: i64 = 10_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ValueType {
    Character,
    Number,
    Logical,
    Date,
    DateTime,
    Currency,
    Object,
    Blob,
    Unknown,
}

impl ValueType {
    const fn vartype(self) -> &'static str {
        match self {
            Self::Character => "C",
            Self::Number => "N",
            Self::Logical => "L",
            Self::Date => "D",
            Self::DateTime => "T",
            Self::Currency => "Y",
            Self::Object => "O",
            Self::Blob => "Q",
            Self::Unknown => "U",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlankField {
    Numeric,
    Logical,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DateTime {
    /// ASCII YYYYMMDD, as in the runtime's DBF date value.
    pub date: [u8; 8],
    pub seconds_since_midnight: u32,
}

/// A value at the standard-library boundary.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Character(String),
    Number(f64),
    Integer(i32),
    Logical(bool),
    /// ASCII YYYYMMDD. None represents the blank date.
    Date(Option<[u8; 8]>),
    DateTime(Option<DateTime>),
    /// Signed integer in units of 1/10,000, as in DBF currency fields.
    Currency(i64),
    /// Opaque reference supplied by the host.
    Object(u64),
    Blob(Vec<u8>),
    BlankField(BlankField),
    /// The optional type describes the field or expression that produced NULL.
    Null(Option<ValueType>),
    Unknown,
}

pub fn vartype(value: &Value, null_data_type: Option<bool>) -> &'static str {
    let kind = match value {
        Value::Character(_) => ValueType::Character,
        Value::Number(_) | Value::Integer(_) | Value::BlankField(BlankField::Numeric) => {
            ValueType::Number
        }
        Value::Logical(_) | Value::BlankField(BlankField::Logical) => ValueType::Logical,
        Value::Date(_) => ValueType::Date,
        Value::DateTime(_) => ValueType::DateTime,
        Value::Currency(_) => ValueType::Currency,
        Value::Object(_) => ValueType::Object,
        Value::Blob(_) => ValueType::Blob,
        Value::Null(Some(kind)) if null_data_type == Some(true) => *kind,
        Value::Null(_) => return "X",
        Value::Unknown => ValueType::Unknown,
    };
    kind.vartype()
}

pub fn empty(value: &Value) -> bool {
    match value {
        Value::Character(text) => text
            .bytes()
            .all(|byte| matches!(byte, b' ' | b'\t' | b'\r' | b'\n')),
        Value::Number(number) => *number == 0.0,
        Value::Integer(integer) => *integer == 0,
        Value::Currency(units) => *units == 0,
        Value::Logical(logical) => !logical,
        _ => isblank(value),
    }
}

pub const fn isnull(value: &Value) -> bool {
    matches!(value, Value::Null(_))
}

pub fn isblank(value: &Value) -> bool {
    match value {
        Value::Character(text) => text.bytes().all(|byte| byte == b' '),
        Value::Blob(bytes) => bytes.iter().all(|&byte| byte == 0),
        Value::Date(None) | Value::DateTime(None) | Value::BlankField(_) => true,
        _ => false,
    }
}

pub fn nvl(first: Value, second: Value) -> Value {
    if isnull(&first) { second } else { first }
}

pub fn evl(first: Value, second: Value) -> Result<Value, ExpressionError> {
    if matches!(first, Value::Object(_)) || matches!(second, Value::Object(_)) {
        return Err(ExpressionError::TypeMismatch);
    }
    Ok(if empty(&first) { second } else { first })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExpressionError {
    TypeMismatch,
    InvalidConversion,
    OutOfRange,
    InvalidArgument,
}

impl fmt::Display for ExpressionError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::TypeMismatch => "expression has the wrong data type",
            Self::InvalidConversion => "expression cannot be converted to the requested type",
            Self::OutOfRange => "expression exceeds the requested type's range",
            Self::InvalidArgument => "invalid function argument",
        })
    }
}

impl std::error::Error for ExpressionError {}

fn condition(value: &Value) -> Result<bool, ExpressionError> {
    match value {
        Value::Logical(logical) => Ok(*logical),
        Value::Null(_) | Value::BlankField(BlankField::Logical) => Ok(false),
        _ => Err(ExpressionError::TypeMismatch),
    }
}

pub fn iif(
    test: &Value,
    when_true: impl FnOnce() -> Result<Value, ExpressionError>,
    when_false: impl FnOnce() -> Result<Value, ExpressionError>,
) -> Result<Value, ExpressionError> {
    if condition(test)? {
        when_true()
    } else {
        when_false()
    }
}

pub type Expression<'a> = dyn FnMut() -> Result<Value, ExpressionError> + 'a;

/// Expressions alternate between a condition and a result. An odd final
/// expression supplies the default. Evaluation stops at the first true test.
pub fn icase(expressions: &mut [&mut Expression<'_>]) -> Result<Value, ExpressionError> {
    if !(2..=201).contains(&expressions.len()) {
        return Err(ExpressionError::InvalidArgument);
    }
    let (pairs, remainder) = expressions.as_chunks_mut::<2>();
    for [test, result] in pairs {
        if condition(&test()?)? {
            return result();
        }
    }
    match remainder {
        [otherwise] => otherwise(),
        _ => Ok(Value::Null(None)),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CastType {
    Character { width: Option<u8> },
    Numeric { width: Option<u8>, decimals: u8 },
    Integer,
    Logical,
    Currency,
    Date,
    Blob,
}

impl CastType {
    fn value_type(self) -> ValueType {
        match self {
            Self::Character { .. } => ValueType::Character,
            Self::Numeric { .. } | Self::Integer => ValueType::Number,
            Self::Logical => ValueType::Logical,
            Self::Currency => ValueType::Currency,
            Self::Date => ValueType::Date,
            Self::Blob => ValueType::Blob,
        }
    }
}

/// Scalar CAST under a Windows-1252 code page and a fixed four-digit year.
/// Date input accepts YYYY-MM-DD and MM/DD/YYYY.
pub fn cast(value: &Value, target: CastType) -> Result<Value, ExpressionError> {
    let width = match target {
        CastType::Character { width } => {
            let width = width.unwrap_or(10);
            if !(1..=254).contains(&width) {
                return Err(ExpressionError::InvalidArgument);
            }
            usize::from(width)
        }
        CastType::Numeric { width, decimals } => {
            let width = width.unwrap_or(10);
            if !(1..=20).contains(&width)
                || decimals > 19
                || decimals > 0 && decimals.saturating_add(2) > width
            {
                return Err(ExpressionError::InvalidArgument);
            }
            usize::from(width)
        }
        _ => 0,
    };
    if isnull(value) {
        return Ok(Value::Null(Some(target.value_type())));
    }
    match target {
        CastType::Character { .. } => {
            let mut bytes = character_bytes(value)?;
            bytes.resize(width, b' ');
            Ok(Value::Character(decode_windows_1252(&bytes)))
        }
        CastType::Numeric { decimals, .. } => {
            let number = numeric_value(value)?;
            let factor = 10f64.powi(i32::from(decimals));
            let rounded = (number * factor).round() / factor;
            let rounded = if rounded == 0.0 { 0.0 } else { rounded };
            if !rounded.is_finite() || format!("{rounded:.0$}", usize::from(decimals)).len() > width
            {
                return Err(ExpressionError::OutOfRange);
            }
            Ok(Value::Number(rounded))
        }
        CastType::Integer => {
            let number = numeric_value(value)?.round();
            if !(f64::from(i32::MIN)..=f64::from(i32::MAX)).contains(&number) {
                return Err(ExpressionError::OutOfRange);
            }
            Ok(Value::Integer(number as i32))
        }
        CastType::Logical => Ok(Value::Logical(match value {
            Value::Logical(logical) => *logical,
            Value::BlankField(BlankField::Logical) => false,
            Value::Character(text) => matches!(
                text.trim_ascii().to_ascii_uppercase().as_str(),
                "T" | ".T." | "TRUE" | "Y" | "YES" | "1"
            ),
            _ => numeric_value(value)? != 0.0,
        })),
        CastType::Currency => Ok(Value::Currency(currency_units(value)?)),
        CastType::Date => match value {
            Value::Date(date) => Ok(Value::Date(*date)),
            Value::DateTime(datetime) => Ok(Value::Date(datetime.map(|instant| instant.date))),
            Value::Character(text) => Ok(Value::Date(parse_date(text))),
            _ => Err(ExpressionError::InvalidConversion),
        },
        CastType::Blob => match value {
            Value::Character(text) => Ok(Value::Blob(legacy_bytes(text)?)),
            Value::Blob(bytes) => Ok(Value::Blob(bytes.clone())),
            _ => Err(ExpressionError::InvalidConversion),
        },
    }
}

fn legacy_bytes(text: &str) -> Result<Vec<u8>, ExpressionError> {
    encode_windows_1252(text).ok_or(ExpressionError::InvalidConversion)
}

fn character_bytes(value: &Value) -> Result<Vec<u8>, ExpressionError> {
    let text = match value {
        Value::Character(text) => return legacy_bytes(text),
        Value::Blob(bytes) => return Ok(bytes.clone()),
        Value::Number(number) if number.is_finite() => number.to_string(),
        Value::Number(_) => return Err(ExpressionError::OutOfRange),
        Value::Integer(number) => number.to_string(),
        Value::Currency(units) => {
            let magnitude = units.unsigned_abs();
            let scale = CURRENCY_SCALE as u64;
            let sign = if *units < 0 { "-" } else { "" };
            format!("{sign}{}.{:04}", magnitude / scale, magnitude % scale)
        }
        Value::Logical(logical) => if *logical { "T" } else { "F" }.into(),
        Value::Date(date) => format_date(*date)?,
        Value::DateTime(dt) => match dt {
            Some(dt) if dt.seconds_since_midnight < 86_400 => {
                let seconds = dt.seconds_since_midnight;
                format!(
                    "{} {:02}:{:02}:{:02}",
                    format_date(Some(dt.date))?,
                    seconds / 3600,
                    seconds / 60 % 60,
                    seconds % 60,
                )
            }
            None => "  /  /       :  :  ".into(),
            Some(_) => return Err(ExpressionError::OutOfRange),
        },
        Value::BlankField(_) => String::new(),
        _ => return Err(ExpressionError::InvalidConversion),
    };
    Ok(text.into_bytes())
}

fn numeric_text(text: &str) -> &str {
    let text = text.trim_ascii_start();
    let sign = usize::from(text.starts_with(['+', '-']));
    let width = numeric_prefix(&text.as_bytes()[sign..]);
    if width == 0 {
        ""
    } else {
        &text[..sign + width]
    }
}

fn numeric_value(value: &Value) -> Result<f64, ExpressionError> {
    let number = match value {
        Value::Character(text) => numeric_text(text).parse().unwrap_or(0.0),
        Value::Number(number) => *number,
        Value::Integer(integer) => f64::from(*integer),
        Value::Logical(logical) => f64::from(u8::from(*logical)),
        Value::Currency(units) => *units as f64 / CURRENCY_SCALE as f64,
        Value::BlankField(_) => 0.0,
        _ => return Err(ExpressionError::InvalidConversion),
    };
    if number.is_finite() {
        Ok(number)
    } else {
        Err(ExpressionError::OutOfRange)
    }
}

fn currency_units(value: &Value) -> Result<i64, ExpressionError> {
    match value {
        Value::Currency(units) => return Ok(*units),
        Value::Integer(integer) => return Ok(i64::from(*integer) * CURRENCY_SCALE),
        // Preserve the full signed DBF range for plain decimal strings.
        Value::Character(text) => {
            let text = numeric_text(text);
            if !text.contains(['e', 'E']) {
                return decimal_currency(text);
            }
        }
        _ => {}
    }
    let units = (numeric_value(value)? * CURRENCY_SCALE as f64).round();
    if units < i64::MIN as f64 || units >= -(i64::MIN as f64) {
        return Err(ExpressionError::OutOfRange);
    }
    Ok(units as i64)
}

fn decimal_currency(text: &str) -> Result<i64, ExpressionError> {
    let negative = text.starts_with('-');
    let text = text.trim_start_matches(['+', '-']);
    let (whole, fraction) = text.split_once('.').unwrap_or((text, ""));
    let whole = if whole.is_empty() {
        0
    } else {
        whole
            .parse::<u64>()
            .map_err(|_| ExpressionError::OutOfRange)?
    };
    let mut digits = fraction.bytes().chain(std::iter::repeat(b'0'));
    let fraction = digits
        .by_ref()
        .take(4)
        .fold(0u64, |result, digit| result * 10 + u64::from(digit - b'0'));
    let rounding = u64::from(digits.next().is_some_and(|digit| digit >= b'5'));
    let units = i128::from(whole) * i128::from(CURRENCY_SCALE) + i128::from(fraction + rounding);
    i64::try_from(if negative { -units } else { units }).map_err(|_| ExpressionError::OutOfRange)
}

fn parse_date(text: &str) -> Option<[u8; 8]> {
    let text = text.trim_ascii();
    if !(8..=10).contains(&text.len()) {
        return None;
    }
    if let Some((month, rest)) = text.split_once('/') {
        let (day, year) = rest.split_once('/')?;
        if !(1..=2).contains(&month.len()) || !(1..=2).contains(&day.len()) {
            return None;
        }
        return date_literal(&format!("{year}-{month:0>2}-{day:0>2}"));
    }
    date_literal(text)
}

fn format_date(date: Option<[u8; 8]>) -> Result<String, ExpressionError> {
    let Some(date) = date else {
        return Ok("  /  /    ".into());
    };
    if !date.iter().all(u8::is_ascii_digit) {
        return Err(ExpressionError::InvalidConversion);
    }
    let date = std::str::from_utf8(&date).map_err(|_| ExpressionError::InvalidConversion)?;
    Ok(format!("{}/{}/{}", &date[4..6], &date[6..8], &date[..4]))
}

pub const fn rgb(red: u8, green: u8, blue: u8) -> u32 {
    u32::from_le_bytes([red, green, blue, 0])
}

#[derive(Clone)]
struct Workspace {
    root: PathBuf,
    supplied_root: PathBuf,
}

impl Workspace {
    fn new(root: &Path) -> io::Result<Self> {
        let supplied_root = std::path::absolute(root)?;
        let root = supplied_root.canonicalize()?;
        if !fs::metadata(&root)?.is_dir() {
            return Err(invalid_input("workspace root must be a directory"));
        }
        Ok(Self {
            root,
            supplied_root,
        })
    }

    fn resolve(&self, base: &Path, name: &str, allow_missing: bool) -> io::Result<PathBuf> {
        if name.is_empty() || name.len() > MAX_PATH_BYTES || name.contains('\0') {
            return Err(invalid_input("invalid workspace path"));
        }
        if name.split(['/', '\\']).any(|part| part == "..") {
            return Err(outside_workspace());
        }
        let native = if cfg!(windows) {
            name.replace('/', "\\")
        } else {
            name.replace('\\', "/")
        };
        let path = Path::new(&native);
        let (mut resolved, path) = if path.is_absolute() {
            let relative = path
                .strip_prefix(&self.root)
                .or_else(|_| path.strip_prefix(&self.supplied_root))
                .map_err(|_| outside_workspace())?;
            (self.root.clone(), relative)
        } else {
            (base.to_owned(), path)
        };

        if !resolved.starts_with(&self.root) {
            return Err(outside_workspace());
        }
        let mut missing = false;
        for component in path.components() {
            let part = match component {
                Component::CurDir => continue,
                Component::Normal(part) if valid_component(part) => part,
                _ => return Err(invalid_input("invalid workspace path component")),
            };
            resolved.push(part);
            if missing {
                continue;
            }
            // Canonicalize an existing component before resolving the next one.
            // The separate symlink metadata lookup distinguishes absent names from
            // dangling links, including when the final path may be created.
            match fs::symlink_metadata(&resolved) {
                Ok(_) => {
                    resolved = resolved.canonicalize()?;
                    if !resolved.starts_with(&self.root) {
                        return Err(outside_workspace());
                    }
                }
                Err(error) if allow_missing && error.kind() == io::ErrorKind::NotFound => {
                    missing = true;
                }
                Err(error) => return Err(error),
            }
        }
        Ok(resolved)
    }
}

fn valid_component(part: &OsStr) -> bool {
    let Some(name) = part.to_str() else {
        return false;
    };
    if name.ends_with(['.', ' ']) || name.contains([':', '*', '?', '<', '>', '|', '"']) {
        return false;
    }
    let stem = name
        .split('.')
        .next()
        .unwrap_or(name)
        .trim_end()
        .to_ascii_uppercase();
    if matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) {
        return false;
    }
    !["COM", "LPT"].iter().any(|prefix| {
        stem.strip_prefix(prefix).is_some_and(|suffix| {
            matches!(
                suffix,
                "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        })
    })
}

fn invalid_input(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

fn outside_workspace() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "path leaves the VFP workspace",
    )
}

fn file_too_large() -> io::Error {
    io::Error::new(
        io::ErrorKind::FileTooLarge,
        "file exceeds the VFP workspace transfer limit",
    )
}

fn exists(root: &Path, name: &str, flag: Option<u8>, directory: bool) -> io::Result<bool> {
    let flag = flag.unwrap_or(0);
    if flag > 1 {
        return Err(invalid_input("expected a file attribute flag of 0 or 1"));
    }
    let workspace = Workspace::new(root)?;
    let metadata = workspace
        .resolve(&workspace.root, name, false)
        .and_then(fs::metadata);
    match metadata {
        Ok(metadata) => {
            let matches_type = if directory {
                metadata.is_dir()
            } else {
                metadata.is_file()
            };
            let leaf = name
                .trim_end_matches(['/', '\\'])
                .rsplit(['/', '\\'])
                .next()
                .unwrap_or(name);
            let flags = file_attributes(OsStr::new(leaf), &metadata);
            Ok(matches_type && (flag == 1 || flags & (ATTR_HIDDEN | ATTR_SYSTEM) == 0))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

pub fn file(root: &Path, name: &str, flag: Option<u8>) -> io::Result<bool> {
    exists(root, name, flag, false)
}

pub fn directory(root: &Path, name: &str, flag: Option<u8>) -> io::Result<bool> {
    exists(root, name, flag, true)
}

pub fn filetostr(root: &Path, name: &str) -> io::Result<Vec<u8>> {
    let workspace = Workspace::new(root)?;
    let path = workspace.resolve(&workspace.root, name, false)?;
    let file = open_regular(&path, MAX_FILE_BYTES)?;
    let mut bytes = Vec::new();
    file.take(MAX_FILE_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(file_too_large());
    }
    Ok(bytes)
}

fn open_regular(path: &Path, limit: u64) -> io::Result<File> {
    let expected = fs::symlink_metadata(path)?;
    check_readable_file(&expected, limit)?;
    let file = File::open(path)?;
    let actual = file.metadata()?;
    check_readable_file(&actual, limit)?;
    if path.canonicalize()? != path {
        return Err(outside_workspace());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if (expected.dev(), expected.ino()) != (actual.dev(), actual.ino()) {
            return Err(outside_workspace());
        }
    }
    Ok(file)
}

fn check_readable_file(metadata: &Metadata, limit: u64) -> io::Result<()> {
    if !metadata.is_file() {
        return Err(invalid_input("expected a regular workspace file"));
    }
    if metadata.len() > limit {
        return Err(file_too_large());
    }
    Ok(())
}

/// Write flags at the HeritageWare workspace boundary.
///
/// The numeric mapping requested for this interface differs from the legacy
/// VFP mapping (2 marks UTF-16LE and 4 marks UTF-8 there).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WriteMode {
    #[default]
    Overwrite,
    Append,
    Utf8Bom,
    Utf8,
}

impl From<bool> for WriteMode {
    fn from(additive: bool) -> Self {
        if additive {
            Self::Append
        } else {
            Self::Overwrite
        }
    }
}

impl TryFrom<u8> for WriteMode {
    type Error = io::Error;

    fn try_from(flag: u8) -> io::Result<Self> {
        match flag {
            0 => Ok(Self::Overwrite),
            1 => Ok(Self::Append),
            2 => Ok(Self::Utf8Bom),
            4 => Ok(Self::Utf8),
            _ => Err(invalid_input("expected a STRTOFILE flag of 0, 1, 2, or 4")),
        }
    }
}

/// Writes bytes atomically. In UTF-8 modes the input must already be UTF-8.
/// The return count includes a BOM written by this call and excludes bytes
/// already present in an appended file.
pub fn strtofile(root: &Path, bytes: &[u8], name: &str, mode: WriteMode) -> io::Result<u64> {
    static WRITES: Mutex<()> = Mutex::new(());

    let bom = if mode == WriteMode::Utf8Bom && !bytes.starts_with(UTF8_BOM) {
        UTF8_BOM
    } else {
        b""
    };
    let count = bytes.len() as u64 + bom.len() as u64;
    let remaining = MAX_FILE_BYTES
        .checked_sub(count)
        .ok_or_else(file_too_large)?;
    if matches!(mode, WriteMode::Utf8Bom | WriteMode::Utf8) && std::str::from_utf8(bytes).is_err() {
        return Err(invalid_input("STRTOFILE input must be UTF-8 for this flag"));
    }

    let _guard = WRITES
        .lock()
        .map_err(|_| io::Error::other("workspace write lock poisoned"))?;
    let workspace = Workspace::new(root)?;
    let target = workspace.resolve(&workspace.root, name, true)?;
    let parent = target
        .parent()
        .filter(|path| path.starts_with(&workspace.root))
        .ok_or_else(|| invalid_input("expected a workspace file name"))?;
    let metadata = match fs::symlink_metadata(&target) {
        Ok(metadata) if metadata.is_file() && !metadata.permissions().readonly() => Some(metadata),
        Ok(_) => {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "STRTOFILE requires a writable regular file",
            ));
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(error),
    };
    let existing = if mode == WriteMode::Append && metadata.is_some() {
        Some(open_regular(&target, remaining)?)
    } else {
        None
    };

    let (mut output, staged) = StagedFile::create(parent)?;
    if let Some(existing) = existing {
        let copied = io::copy(&mut existing.take(remaining + 1), &mut output)?;
        if copied > remaining {
            return Err(file_too_large());
        }
    }
    output.write_all(bom)?;
    output.write_all(bytes)?;
    if let Some(metadata) = metadata {
        output.set_permissions(metadata.permissions())?;
    }
    output.sync_all()?;
    drop(output);
    if workspace.resolve(&workspace.root, name, true)? != target {
        return Err(outside_workspace());
    }
    staged.commit(&target)?;
    Ok(count)
}

struct StagedFile {
    path: PathBuf,
    committed: bool,
}

impl StagedFile {
    fn create(parent: &Path) -> io::Result<(File, Self)> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        for _ in 0..64 {
            let nonce = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = parent.join(format!("{WRITE_PREFIX}{}-{nonce:x}", std::process::id()));
            match File::create_new(&path) {
                Ok(file) => {
                    return Ok((
                        file,
                        Self {
                            path,
                            committed: false,
                        },
                    ));
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "could not stage workspace file",
        ))
    }

    fn commit(mut self, target: &Path) -> io::Result<()> {
        fs::rename(&self.path, target)?;
        self.committed = true;
        Ok(())
    }
}

impl Drop for StagedFile {
    fn drop(&mut self) {
        if !self.committed
            && self.path.parent().is_some_and(|parent| {
                parent
                    .canonicalize()
                    .is_ok_and(|resolved| resolved == parent)
            })
        {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// Resolves a path even if it does not yet exist. An optional reference file
/// changes the base to its parent. An existing reference directory is itself
/// a base. Absolute names must stay within the workspace.
pub fn fullpath(root: &Path, name: &str, relative_to: Option<&str>) -> io::Result<PathBuf> {
    let workspace = Workspace::new(root)?;
    let Some(relative_to) = relative_to else {
        return workspace.resolve(&workspace.root, name, true);
    };
    let reference = workspace.resolve(&workspace.root, relative_to, true)?;
    let base = match fs::metadata(&reference) {
        Ok(metadata) if metadata.is_dir() => reference.as_path(),
        Ok(_) => reference.parent().ok_or_else(outside_workspace)?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            reference.parent().ok_or_else(outside_workspace)?
        }
        Err(error) => return Err(error),
    };
    workspace.resolve(base, name, true)
}

pub fn curdir(root: &Path) -> io::Result<PathBuf> {
    Ok(Workspace::new(root)?.root)
}

pub fn fsize(root: &Path, name: &str) -> io::Result<u64> {
    let workspace = Workspace::new(root)?;
    match workspace
        .resolve(&workspace.root, name, false)
        .and_then(fs::metadata)
    {
        Ok(metadata) if metadata.is_file() => Ok(metadata.len()),
        Ok(_) => Ok(0),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(0),
        Err(error) => Err(error),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdirEntry {
    pub name: String,
    pub size: u64,
    /// Modification date and time, expressed as a host timestamp.
    pub modified: SystemTime,
    /// VFP attribute letters A (archive), H (hidden), R (read-only),
    /// S (system), and D (directory).
    pub attributes: String,
}

/// Returns files and directories matching one filename pattern. The pattern
/// may have a literal directory prefix. Names retain their original spelling.
pub fn adir_entries(root: &Path, pattern: &str) -> io::Result<Vec<AdirEntry>> {
    list_entries(&Workspace::new(root)?, pattern)
}

const ATTR_READONLY: u32 = 0x01;
const ATTR_HIDDEN: u32 = 0x02;
const ATTR_SYSTEM: u32 = 0x04;
const ATTR_DIRECTORY: u32 = 0x10;
const ATTR_ARCHIVE: u32 = 0x20;

#[cfg(windows)]
fn file_attributes(_name: &OsStr, metadata: &Metadata) -> u32 {
    use std::os::windows::fs::MetadataExt;
    metadata.file_attributes()
}

#[cfg(not(windows))]
fn file_attributes(name: &OsStr, metadata: &Metadata) -> u32 {
    let mut flags = if metadata.is_dir() {
        ATTR_DIRECTORY
    } else {
        ATTR_ARCHIVE
    };
    if metadata.permissions().readonly() {
        flags |= ATTR_READONLY;
    }
    if name != "." && name.as_encoded_bytes().starts_with(b".") {
        flags |= ATTR_HIDDEN;
    }
    flags
}

fn list_entries(workspace: &Workspace, pattern: &str) -> io::Result<Vec<AdirEntry>> {
    if pattern.is_empty() || pattern.len() > MAX_PATH_BYTES || pattern.contains('\0') {
        return Err(invalid_input("invalid workspace file pattern"));
    }
    let (directory, pattern) = match pattern.rfind(['/', '\\']) {
        Some(last) => (&pattern[..=last], &pattern[last + 1..]),
        None => (".", pattern),
    };
    if pattern.is_empty()
        || pattern == "."
        || pattern == ".."
        || pattern.contains([':', '<', '>', '|', '"'])
    {
        return Err(invalid_input("expected a filename pattern"));
    }
    if workspace.root.canonicalize()? != workspace.root {
        return Err(outside_workspace());
    }
    let directory = workspace.resolve(&workspace.root, directory, true)?;
    let path = match fs::read_dir(&directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let pattern: Vec<_> = pattern.chars().map(|c| c.to_ascii_lowercase()).collect();
    let mut entries = Vec::new();
    for (index, entry) in path.enumerate() {
        if index >= MAX_DIRECTORY_ENTRIES {
            return Err(io::Error::other(
                "workspace directory exceeds the entry limit",
            ));
        }
        let entry = entry?;
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if name.starts_with(WRITE_PREFIX) || !valid_component(OsStr::new(&name)) {
            continue;
        }
        let candidate: Vec<_> = name.chars().map(|c| c.to_ascii_lowercase()).collect();
        if !wildcard_matches(&pattern, &candidate)
            && !pattern
                .strip_suffix(&['.', '*'])
                .is_some_and(|stem| !candidate.contains(&'.') && wildcard_matches(stem, &candidate))
        {
            continue;
        }
        let metadata = workspace
            .resolve(&directory, &name, false)
            .and_then(fs::metadata);
        let metadata = match metadata {
            Ok(metadata) if metadata.is_file() || metadata.is_dir() => metadata,
            Ok(_) => continue,
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied
                ) =>
            {
                continue;
            }
            Err(error) => return Err(error),
        };
        let flags = file_attributes(OsStr::new(&name), &metadata);
        let attributes = [
            (ATTR_ARCHIVE, 'A'),
            (ATTR_HIDDEN, 'H'),
            (ATTR_READONLY, 'R'),
            (ATTR_SYSTEM, 'S'),
            (ATTR_DIRECTORY, 'D'),
        ]
        .into_iter()
        .filter_map(|(flag, letter)| (flags & flag != 0).then_some(letter))
        .collect();
        entries.push(AdirEntry {
            name,
            size: if metadata.is_dir() { 0 } else { metadata.len() },
            modified: metadata.modified()?,
            attributes,
        });
    }
    entries.sort_by_cached_key(|entry| (entry.name.to_ascii_lowercase(), entry.name.clone()));
    Ok(entries)
}

fn wildcard_matches(pattern: &[char], name: &[char]) -> bool {
    let (mut pattern_index, mut name_index) = (0, 0);
    let mut star = None;
    while name_index < name.len() {
        match pattern.get(pattern_index) {
            Some('*') => {
                pattern_index += 1;
                star = Some((pattern_index, name_index));
            }
            Some(&character) if character == '?' || character == name[name_index] => {
                pattern_index += 1;
                name_index += 1;
            }
            _ => match star {
                Some((resume, previous)) => {
                    pattern_index = resume;
                    name_index = previous + 1;
                    star = Some((resume, name_index));
                }
                None => return false,
            },
        }
    }
    pattern[pattern_index..]
        .iter()
        .all(|&character| character == '*')
}

/// Returns HeritageWare's runtime-only compatibility identity. The zero build
/// component in option 4 identifies a compatibility version.
pub fn version(kind: Option<u8>) -> Result<Value, ExpressionError> {
    Ok(match kind.unwrap_or(0) {
        0 => Value::Character("HeritageWare Visual FoxPro 9.0 SP2 compatibility runtime".into()),
        1 => Value::Character("HeritageWare Visual FoxPro 9.0 SP2 compatibility".into()),
        2 => Value::Integer(0),
        3 => Value::Character("00".into()),
        4 => Value::Character("09.00.0000.0000".into()),
        5 => Value::Integer(900),
        _ => return Err(ExpressionError::InvalidArgument),
    })
}

/// OS reports the host and its available release fields. Unsupported
/// Windows-specific fields use the documented empty string or zero.
pub fn os(kind: Option<u8>) -> Result<String, ExpressionError> {
    let kind = kind.unwrap_or(1);
    Ok(match kind {
        0 | 1 => {
            let name = match std::env::consts::OS {
                "windows" => "Windows",
                "macos" => "macOS",
                "linux" => "Linux",
                platform => platform,
            };
            match host_release() {
                Some(release) => format!("{name} {release}"),
                None => name.into(),
            }
        }
        2 | 7 => String::new(),
        3..=5 => host_release()
            .and_then(|release| release.split('.').nth(usize::from(kind - 3)))
            .unwrap_or("0")
            .into(),
        6 if cfg!(windows) => "2".into(),
        6 | 8..=11 => "0".into(),
        _ => return Err(ExpressionError::InvalidArgument),
    })
}

fn host_release() -> Option<&'static str> {
    static RELEASE: OnceLock<Option<String>> = OnceLock::new();
    RELEASE
        .get_or_init(|| {
            let output = host_release_output()?;
            release_number(&output).map(str::to_owned)
        })
        .as_deref()
}

fn release_number(output: &str) -> Option<&str> {
    output
        .split(|c: char| !(c.is_ascii_digit() || c == '.'))
        .find(|part| part.contains('.') && part.split('.').all(|component| !component.is_empty()))
}

fn host_release_output() -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        let mut output = String::new();
        File::open("/proc/sys/kernel/osrelease")
            .ok()?
            .take(256)
            .read_to_string(&mut output)
            .ok()?;
        Some(output)
    }
    #[cfg(any(target_os = "macos", windows))]
    {
        use std::process::Command;

        #[cfg(target_os = "macos")]
        let mut command = {
            let mut command = Command::new("/usr/bin/sw_vers");
            command.arg("-productVersion");
            command
        };
        #[cfg(windows)]
        let mut command = {
            let root = PathBuf::from(std::env::var_os("SystemRoot")?);
            if !root.is_absolute() {
                return None;
            }
            let mut command = Command::new(root.join("System32").join("cmd.exe"));
            command.args(["/D", "/C", "ver"]);
            command
        };
        let output = command.output().ok()?;
        output
            .status
            .success()
            .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        None
    }
}

/// The default drive on Windows, or the workspace root on other platforms.
pub fn sys_5(root: &Path) -> io::Result<PathBuf> {
    let root = curdir(root)?;
    #[cfg(windows)]
    if let Some(Component::Prefix(prefix)) = root.components().next() {
        use std::path::Prefix;
        match prefix.kind() {
            Prefix::Disk(drive) | Prefix::VerbatimDisk(drive) => {
                return Ok(PathBuf::from(format!("{}:", char::from(drive))));
            }
            _ => {}
        }
    }
    Ok(root)
}

/// Translate bytes 1 through 255 using their one-based positions in the
/// translation table. Zero and bytes beyond the table are copied unchanged.
pub fn sys_15(table: &[u8], expression: &[u8]) -> Vec<u8> {
    expression
        .iter()
        .map(|&byte| {
            byte.checked_sub(1)
                .and_then(|index| table.get(usize::from(index)))
                .copied()
                .unwrap_or(byte)
        })
        .collect()
}

/// The SYS(2000) file-search cursor belongs to the calling session. Starting
/// a search takes an alphabetized snapshot of visible regular files.
#[derive(Clone)]
pub struct FileSearch {
    workspace: Workspace,
    skeleton: String,
    remaining: std::vec::IntoIter<String>,
}

impl FileSearch {
    pub fn new(root: &Path) -> io::Result<Self> {
        Ok(Self {
            workspace: Workspace::new(root)?,
            skeleton: String::new(),
            remaining: Vec::new().into_iter(),
        })
    }

    pub fn sys_2000(&mut self, skeleton: &str, next: Option<u8>) -> io::Result<String> {
        match next {
            None => {
                let entries = list_entries(&self.workspace, skeleton)?;
                self.skeleton = skeleton.to_owned();
                self.remaining = entries
                    .into_iter()
                    .filter(|entry| !entry.attributes.contains(['D', 'H', 'S']))
                    .map(|entry| entry.name)
                    .collect::<Vec<_>>()
                    .into_iter();
            }
            Some(1) if self.skeleton.eq_ignore_ascii_case(skeleton) => {}
            Some(1) => return Ok(String::new()),
            _ => return Err(invalid_input("expected continuation flag 1 for SYS(2000)")),
        }
        Ok(self.remaining.next().unwrap_or_default())
    }
}

pub fn sys_2003(root: &Path) -> io::Result<PathBuf> {
    curdir(root)
}

/// The flag's low bit selects CRC-32/ISO-HDLC, which ignores the seed.
/// The default is CRC-16/CCITT with seed 0xffff. A supplied 0 or -1 selects
/// that same default. CRC-16 uses VFP's five-character decimal field.
pub fn sys_2007(expression: &[u8], seed: Option<i32>, flags: Option<u32>) -> String {
    if flags.unwrap_or(0) & 1 != 0 {
        let mut crc = u32::MAX;
        for &byte in expression {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                crc = if crc & 1 != 0 {
                    (crc >> 1) ^ 0xedb8_8320
                } else {
                    crc >> 1
                };
            }
        }
        return (!crc).to_string();
    }

    let mut crc = match seed {
        None | Some(0 | -1) => u16::MAX,
        Some(seed) => seed as u16,
    };
    for &byte in expression {
        crc ^= u16::from(byte) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 {
                (crc << 1) ^ 0x1021
            } else {
                crc << 1
            };
        }
    }
    format!("{crc:<5}")
}

/// Generates a ten-character procedure name, unique within the process
/// until the nine base-36 digits wrap.
pub fn sys_2015() -> String {
    const SPACE: u64 = 36u64.pow(9);
    const DIGITS: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ";
    static NEXT: OnceLock<AtomicU64> = OnceLock::new();
    let sequence = NEXT.get_or_init(|| {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        let offset = now.as_nanos() + u128::from(std::process::id());
        AtomicU64::new((offset % u128::from(SPACE)) as u64)
    });
    let mut number = sequence.fetch_add(1, Ordering::Relaxed) % SPACE;
    let mut name = [b'_'; 10];
    for byte in name[1..].iter_mut().rev() {
        *byte = DIGITS[(number % 36) as usize];
        number /= 36;
    }
    std::str::from_utf8(&name)
        .expect("ASCII procedure name")
        .to_owned()
}

/// Returns a temporary directory inside the supplied workspace, creating it
/// on the first call.
pub fn sys_2023(root: &Path) -> io::Result<PathBuf> {
    let workspace = Workspace::new(root)?;
    let path = workspace.resolve(&workspace.root, TEMP_DIRECTORY, true)?;
    match fs::create_dir(path) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    let path = workspace.resolve(&workspace.root, TEMP_DIRECTORY, false)?;
    if !fs::metadata(&path)?.is_dir() {
        return Err(invalid_input(
            "expected a directory for workspace temporary files",
        ));
    }
    Ok(path)
}

/// The DBF header type byte of the selected work area, in decimal.
pub fn sys_2029(table_type: Option<u8>) -> String {
    table_type.unwrap_or(0).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    struct Sandbox(PathBuf);

    impl Sandbox {
        fn new() -> Self {
            let parent = std::env::temp_dir();
            loop {
                let path = parent.join(format!(
                    "heritage-vfp-test-{}-{}",
                    std::process::id(),
                    sys_2015()
                ));
                match fs::create_dir(&path) {
                    Ok(()) => return Self(path),
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                    Err(error) => panic!("could not create test sandbox: {error}"),
                }
            }
        }

        fn root(&self) -> &Path {
            &self.0
        }

        fn put(&self, name: &str, bytes: &[u8]) {
            fs::write(self.0.join(name), bytes).unwrap();
        }
    }

    impl Drop for Sandbox {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn text(value: &str) -> Value {
        Value::Character(value.into())
    }

    fn skipped() -> Result<Value, ExpressionError> {
        panic!("a skipped expression was evaluated")
    }

    #[test]
    fn vartype_classifies_the_scalar_types() {
        for (value, code) in [
            (text("example"), "C"),
            (Value::Number(2.0), "N"),
            (Value::Integer(2), "N"),
            (Value::Logical(false), "L"),
            (Value::Date(None), "D"),
            (Value::DateTime(None), "T"),
            (Value::Currency(0), "Y"),
            (Value::Object(42), "O"),
            (Value::Blob(vec![]), "Q"),
            (Value::Null(None), "X"),
            (Value::Unknown, "U"),
        ] {
            assert_eq!(vartype(&value, None), code);
        }
    }

    #[test]
    fn vartype_can_report_the_underlying_null_type() {
        let value = Value::Null(Some(ValueType::Currency));
        assert_eq!(vartype(&value, None), "X");
        assert_eq!(vartype(&value, Some(false)), "X");
        assert_eq!(vartype(&value, Some(true)), "Y");
        assert_eq!(vartype(&Value::Null(None), Some(true)), "X");
    }

    #[test]
    fn empty_accepts_only_vfp_character_whitespace() {
        assert!(empty(&text("")));
        assert!(empty(&text(" \t\r\n")));
        assert!(!empty(&text("  A")));
        assert!(!empty(&text("\u{000c}")));
        assert!(!empty(&text("\u{a0}")));
    }

    #[test]
    fn empty_checks_scalar_zero_and_blank_dates() {
        for value in [
            Value::Number(-0.0),
            Value::Integer(0),
            Value::Currency(0),
            Value::Date(None),
            Value::DateTime(None),
            Value::Logical(false),
        ] {
            assert!(empty(&value));
        }
        assert!(!empty(&Value::Date(Some(*b"20000229"))));
        assert!(!empty(&Value::Logical(true)));
    }

    #[test]
    fn empty_does_not_consider_null_or_an_object_empty() {
        assert!(!empty(&Value::Null(None)));
        assert!(!empty(&Value::Null(Some(ValueType::Date))));
        assert!(!empty(&Value::Object(0)));
    }

    #[test]
    fn isblank_only_accepts_literal_spaces_in_character_data() {
        assert!(isblank(&text("")));
        assert!(isblank(&text("  ")));
        assert!(!isblank(&text(" \t")));
        assert!(!isblank(&text("\0")));
    }

    #[test]
    fn isblank_distinguishes_unset_fields_from_zero_and_false() {
        assert!(isblank(&Value::BlankField(BlankField::Numeric)));
        assert!(isblank(&Value::BlankField(BlankField::Logical)));
        assert!(isblank(&Value::Date(None)));
        assert!(isblank(&Value::DateTime(None)));
        assert!(!isblank(&Value::Number(0.0)));
        assert!(!isblank(&Value::Integer(0)));
        assert!(!isblank(&Value::Currency(0)));
        assert!(!isblank(&Value::Logical(false)));
        assert!(!isblank(&Value::Null(None)));
    }

    #[test]
    fn empty_and_isblank_accept_all_zero_blobs() {
        let zero = Value::Blob(vec![0, 0]);
        let nonzero = Value::Blob(vec![0, 1, 0]);
        assert!(empty(&Value::Blob(vec![])));
        assert!(empty(&zero));
        assert!(isblank(&zero));
        assert!(!empty(&nonzero));
        assert!(!isblank(&nonzero));
    }

    #[test]
    fn isnull_recognizes_typed_and_untyped_null() {
        assert!(isnull(&Value::Null(None)));
        assert!(isnull(&Value::Null(Some(ValueType::Object))));
        assert!(!isnull(&Value::Unknown));
        assert!(!isnull(&Value::Date(None)));
    }

    #[test]
    fn nvl_replaces_null_and_retains_empty_values() {
        assert_eq!(nvl(Value::Null(None), text("fallback")), text("fallback"));
        assert_eq!(nvl(Value::Null(None), Value::Null(None)), Value::Null(None));
        assert_eq!(
            nvl(Value::Logical(false), text("fallback")),
            Value::Logical(false)
        );
    }

    #[test]
    fn evl_replaces_empty_values_and_retains_null() {
        assert_eq!(
            evl(Value::Logical(false), text("fallback")),
            Ok(text("fallback"))
        );
        assert_eq!(
            evl(Value::Date(None), Value::Integer(4)),
            Ok(Value::Integer(4))
        );
        assert_eq!(
            evl(Value::Null(None), text("fallback")),
            Ok(Value::Null(None))
        );
    }

    #[test]
    fn evl_rejects_object_references() {
        assert_eq!(
            evl(Value::Object(1), text("fallback")),
            Err(ExpressionError::TypeMismatch)
        );
        assert_eq!(
            evl(Value::Integer(1), Value::Object(2)),
            Err(ExpressionError::TypeMismatch)
        );
    }

    #[test]
    fn iif_evaluates_only_the_true_result() {
        assert_eq!(
            iif(&Value::Logical(true), || Ok(text("selected")), skipped),
            Ok(text("selected"))
        );
    }

    #[test]
    fn iif_treats_a_null_condition_as_false() {
        for value in [Value::Logical(false), Value::Null(None)] {
            assert_eq!(
                iif(&value, skipped, || Ok(Value::Integer(42))),
                Ok(Value::Integer(42))
            );
        }
    }

    #[test]
    fn iif_rejects_nonlogical_conditions_and_propagates_branch_errors() {
        assert_eq!(
            iif(&Value::Integer(1), skipped, skipped),
            Err(ExpressionError::TypeMismatch)
        );
        assert_eq!(
            iif(
                &Value::Logical(true),
                || Err(ExpressionError::OutOfRange),
                skipped
            ),
            Err(ExpressionError::OutOfRange)
        );
    }

    #[test]
    fn icase_short_circuits_conditions_and_results() {
        let result = icase(&mut [
            &mut || Ok(Value::Null(None)),
            &mut skipped,
            &mut || Ok(Value::Logical(true)),
            &mut || Ok(text("second")),
            &mut skipped,
            &mut skipped,
            &mut skipped,
        ]);
        assert_eq!(result, Ok(text("second")));
    }

    #[test]
    fn icase_uses_the_default_or_null() {
        assert_eq!(
            icase(
                &mut [&mut || Ok(Value::Logical(false)), &mut skipped, &mut || Ok(
                    Value::Integer(7)
                )]
            ),
            Ok(Value::Integer(7)),
        );
        assert_eq!(
            icase(&mut [&mut || Ok(Value::Logical(false)), &mut skipped]),
            Ok(Value::Null(None)),
        );
    }

    #[test]
    fn icase_rejects_invalid_arity_and_condition_type() {
        let mut too_short: [&mut Expression<'_>; 1] = [&mut skipped];
        assert_eq!(icase(&mut []), Err(ExpressionError::InvalidArgument));
        assert_eq!(icase(&mut too_short), Err(ExpressionError::InvalidArgument));
        assert_eq!(
            icase(&mut [&mut || Ok(text("invalid")), &mut skipped]),
            Err(ExpressionError::TypeMismatch),
        );
    }

    #[test]
    fn cast_pads_and_truncates_character_data_by_legacy_width() {
        let width = |width| CastType::Character { width: Some(width) };
        assert_eq!(cast(&text("é€ABC"), width(3)), Ok(text("é€A")));
        assert_eq!(cast(&text("é€"), width(4)), Ok(text("é€  ")));
        assert_eq!(
            cast(&text("A"), CastType::Character { width: None }),
            Ok(text("A         "))
        );
    }

    #[test]
    fn cast_character_has_a_checked_field_width() {
        for width in [0, 255] {
            assert_eq!(
                cast(&text("a"), CastType::Character { width: Some(width) }),
                Err(ExpressionError::InvalidArgument),
            );
        }
    }

    #[test]
    fn cast_numeric_rounds_to_requested_precision() {
        let target = CastType::Numeric {
            width: Some(7),
            decimals: 2,
        };
        assert_eq!(
            cast(&text("  -12.377 units"), target),
            Ok(Value::Number(-12.38))
        );
        assert_eq!(
            cast(&Value::Currency(125_001), target),
            Ok(Value::Number(12.5))
        );
    }

    #[test]
    fn cast_numeric_rejects_nonfinite_and_out_of_width() {
        let target = CastType::Numeric {
            width: Some(4),
            decimals: 1,
        };
        assert_eq!(
            cast(&Value::Number(f64::NAN), target),
            Err(ExpressionError::OutOfRange)
        );
        assert_eq!(
            cast(&text("123.4"), target),
            Err(ExpressionError::OutOfRange)
        );
    }

    #[test]
    fn cast_integer_rounds_and_checks_signed_range() {
        assert_eq!(
            cast(&Value::Number(-3.5), CastType::Integer),
            Ok(Value::Integer(-4))
        );
        assert_eq!(
            cast(&text("2147483647"), CastType::Integer),
            Ok(Value::Integer(i32::MAX))
        );
        assert_eq!(
            cast(&text("-2147483649"), CastType::Integer),
            Err(ExpressionError::OutOfRange)
        );
    }

    #[test]
    fn cast_converts_logical_and_numeric_values() {
        assert_eq!(
            cast(&Value::Integer(-3), CastType::Logical),
            Ok(Value::Logical(true))
        );
        assert_eq!(
            cast(&Value::Currency(0), CastType::Logical),
            Ok(Value::Logical(false))
        );
        assert_eq!(
            cast(&text(" .t. "), CastType::Logical),
            Ok(Value::Logical(true))
        );
        assert_eq!(
            cast(&text("F"), CastType::Logical),
            Ok(Value::Logical(false))
        );
        assert_eq!(
            cast(&Value::Logical(true), CastType::Integer),
            Ok(Value::Integer(1))
        );
    }

    #[test]
    fn cast_currency_preserves_four_decimal_places_and_exact_integer_boundaries() {
        let currency = CastType::Currency;
        assert_eq!(
            cast(&text("-1.02495"), currency),
            Ok(Value::Currency(-10_250))
        );
        assert_eq!(
            cast(&text("922337203685477.5807"), currency),
            Ok(Value::Currency(i64::MAX))
        );
        assert_eq!(
            cast(&text("-922337203685477.5808"), currency),
            Ok(Value::Currency(i64::MIN))
        );
        assert_eq!(
            cast(&text("922337203685477.5808"), currency),
            Err(ExpressionError::OutOfRange)
        );
        assert_eq!(
            cast(
                &Value::Currency(-50),
                CastType::Character { width: Some(7) }
            ),
            Ok(text("-0.0050"))
        );
    }

    #[test]
    fn cast_date_handles_leap_days_blank_and_datetime() {
        let date = *b"20000229";
        let datetime = DateTime {
            date,
            seconds_since_midnight: 3723,
        };
        assert_eq!(
            cast(&text("2000-02-29"), CastType::Date),
            Ok(Value::Date(Some(date)))
        );
        assert_eq!(
            cast(&text("2/29/2000"), CastType::Date),
            Ok(Value::Date(Some(date)))
        );
        assert_eq!(
            cast(&text("1900-02-29"), CastType::Date),
            Ok(Value::Date(None))
        );
        assert_eq!(cast(&text(""), CastType::Date), Ok(Value::Date(None)));
        assert_eq!(
            cast(&Value::DateTime(Some(datetime)), CastType::Date),
            Ok(Value::Date(Some(date)))
        );
        assert_eq!(
            cast(
                &Value::Date(Some(date)),
                CastType::Character { width: None }
            ),
            Ok(text("02/29/2000"))
        );
    }

    #[test]
    fn cast_blob_round_trips_the_legacy_byte_view() {
        let blob = Value::Blob(vec![0x80, 0x00, 0xff]);
        assert_eq!(cast(&text("€\0ÿ"), CastType::Blob), Ok(blob.clone()));
        assert_eq!(
            cast(&blob, CastType::Character { width: Some(3) }),
            Ok(text("€\0ÿ")),
        );
        assert_eq!(
            cast(&text("🦊"), CastType::Blob),
            Err(ExpressionError::InvalidConversion)
        );
    }

    #[test]
    fn cast_preserves_null_with_the_target_type_and_rejects_incompatible_types() {
        let value = cast(&Value::Null(None), CastType::Date).unwrap();
        assert!(isnull(&value));
        assert_eq!(vartype(&value, Some(true)), "D");
        assert_eq!(
            cast(&Value::Integer(1), CastType::Date),
            Err(ExpressionError::InvalidConversion)
        );
        assert_eq!(
            cast(&Value::Date(None), CastType::Blob),
            Err(ExpressionError::InvalidConversion)
        );
    }

    #[test]
    fn rgb_packs_red_in_the_least_significant_byte() {
        assert_eq!(rgb(1, 2, 3), 0x03_02_01);
        assert_eq!(rgb(0, 0, 255), 16_711_680);
        assert_eq!(rgb(255, 255, 255), 16_777_215);
        assert_eq!(rgb(0, 0, 0), 0);
    }

    #[test]
    fn file_distinguishes_sized_files_directories_and_missing_paths() {
        let sandbox = Sandbox::new();
        sandbox.put("data", b"");
        fs::create_dir(sandbox.root().join("nested")).unwrap();
        assert!(file(sandbox.root(), "data", None).unwrap());
        assert!(!file(sandbox.root(), "nested", None).unwrap());
        assert!(!file(sandbox.root(), "missing", None).unwrap());
        assert_eq!(
            file(sandbox.root(), "data", Some(4)).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
    }

    #[test]
    fn directory_distinguishes_directories_and_regular_files() {
        let sandbox = Sandbox::new();
        sandbox.put("data", b"x");
        fs::create_dir(sandbox.root().join("nested")).unwrap();
        assert!(directory(sandbox.root(), ".", None).unwrap());
        assert!(directory(sandbox.root(), "nested", None).unwrap());
        assert!(!directory(sandbox.root(), "data", None).unwrap());
        assert!(!directory(sandbox.root(), "missing", Some(1)).unwrap());
    }

    #[cfg(not(windows))]
    #[test]
    fn file_and_directory_flags_control_hidden_entries() {
        let sandbox = Sandbox::new();
        sandbox.put(".hidden", b"x");
        fs::create_dir(sandbox.root().join(".hidden-dir")).unwrap();
        assert!(!file(sandbox.root(), ".hidden", Some(0)).unwrap());
        assert!(file(sandbox.root(), ".hidden", Some(1)).unwrap());
        assert!(!directory(sandbox.root(), ".hidden-dir", None).unwrap());
        assert!(directory(sandbox.root(), ".hidden-dir", Some(1)).unwrap());
    }

    #[test]
    fn filetostr_preserves_nul_newlines_bom_and_opaque_bytes() {
        let sandbox = Sandbox::new();
        let bytes = b"\xef\xbb\xbf\x00line\r\n\x1a\xfe";
        sandbox.put("legacy.dat", bytes);
        assert_eq!(filetostr(sandbox.root(), "legacy.dat").unwrap(), bytes);
    }

    #[test]
    fn filetostr_rejects_large_and_nonregular_files() {
        let sandbox = Sandbox::new();
        let large = File::create(sandbox.root().join("large")).unwrap();
        large.set_len(MAX_FILE_BYTES + 1).unwrap();
        assert_eq!(
            filetostr(sandbox.root(), "large").unwrap_err().kind(),
            io::ErrorKind::FileTooLarge
        );
        assert_eq!(
            filetostr(sandbox.root(), ".").unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
        assert_eq!(
            filetostr(sandbox.root(), "missing").unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
    }

    #[test]
    fn strtofile_overwrites_and_appends_exact_bytes() {
        let sandbox = Sandbox::new();
        let root = sandbox.root();
        assert_eq!(
            strtofile(root, b"old", "sample", WriteMode::default()).unwrap(),
            3
        );
        assert_eq!(strtofile(root, b"new", "sample", false.into()).unwrap(), 3);
        assert_eq!(
            strtofile(root, b"\x00\xff", "sample", true.into()).unwrap(),
            2
        );
        assert_eq!(filetostr(root, "sample").unwrap(), b"new\x00\xff");
        assert_eq!(strtofile(root, b"+", "new", WriteMode::Append).unwrap(), 1);
        assert_eq!(filetostr(root, "new").unwrap(), b"+");
    }

    #[test]
    fn strtofile_utf8_flags_handle_a_bom_and_validate_input() {
        let sandbox = Sandbox::new();
        let root = sandbox.root();
        let utf8 = "café".as_bytes();
        let bom = WriteMode::try_from(2).unwrap();
        let plain = WriteMode::try_from(4).unwrap();
        assert_eq!(strtofile(root, utf8, "sample", bom).unwrap(), 8);
        let marked = [UTF8_BOM, utf8].concat();
        assert_eq!(filetostr(root, "sample").unwrap(), marked);
        assert_eq!(strtofile(root, &marked, "sample", bom).unwrap(), 8);
        assert_eq!(filetostr(root, "sample").unwrap(), marked);
        assert_eq!(strtofile(root, utf8, "sample", plain).unwrap(), 5);
        assert_eq!(filetostr(root, "sample").unwrap(), utf8);
        assert_eq!(
            strtofile(root, b"\xff", "sample", plain)
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidInput
        );
        assert_eq!(filetostr(root, "sample").unwrap(), utf8);
        assert!(WriteMode::try_from(3).is_err());
        assert!(WriteMode::try_from(5).is_err());
    }

    #[test]
    fn strtofile_append_limit_preserves_the_original_target() {
        let sandbox = Sandbox::new();
        let path = sandbox.root().join("sample");
        let large = File::create(&path).unwrap();
        large.set_len(MAX_FILE_BYTES).unwrap();
        assert_eq!(
            strtofile(sandbox.root(), b"more", "sample", WriteMode::Append)
                .unwrap_err()
                .kind(),
            io::ErrorKind::FileTooLarge,
        );
        assert_eq!(fs::metadata(path).unwrap().len(), MAX_FILE_BYTES);
        assert_eq!(fs::read_dir(sandbox.root()).unwrap().count(), 1);
    }

    #[test]
    fn strtofile_serializes_concurrent_appends() {
        let sandbox = Sandbox::new();
        std::thread::scope(|scope| {
            for byte in b'A'..=b'H' {
                let root = sandbox.root();
                scope.spawn(move || {
                    strtofile(root, &[byte; 16], "shared", WriteMode::Append).unwrap();
                });
            }
        });
        let mut bytes = filetostr(sandbox.root(), "shared").unwrap();
        bytes.sort_unstable();
        assert_eq!(
            bytes,
            (b'A'..=b'H')
                .flat_map(|byte| [byte; 16])
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn strtofile_publishes_a_replacement_without_modifying_open_handles() {
        let sandbox = Sandbox::new();
        sandbox.put("sample", b"original");
        let mut old = File::open(sandbox.root().join("sample")).unwrap();
        strtofile(
            sandbox.root(),
            b"replacement",
            "sample",
            WriteMode::Overwrite,
        )
        .unwrap();
        let mut bytes = Vec::new();
        old.read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes, b"original");
        assert_eq!(filetostr(sandbox.root(), "sample").unwrap(), b"replacement");
        assert_eq!(fs::read_dir(sandbox.root()).unwrap().count(), 1);
    }

    #[test]
    fn fullpath_resolves_missing_names_and_reference_files() {
        let sandbox = Sandbox::new();
        let root = sandbox.root();
        let canonical = root.canonicalize().unwrap();
        fs::create_dir(root.join("nested")).unwrap();
        assert_eq!(
            fullpath(root, "future/leaf", None).unwrap(),
            canonical.join("future/leaf")
        );
        assert_eq!(
            fullpath(root, "leaf", Some("nested\\host.prg")).unwrap(),
            canonical.join("nested/leaf")
        );
        assert_eq!(
            fullpath(root, "leaf", Some("nested")).unwrap(),
            canonical.join("nested/leaf")
        );
    }

    #[test]
    fn fullpath_round_trips_scoped_absolute_paths() {
        let sandbox = Sandbox::new();
        let root = sandbox.root();
        let path = fullpath(root, "sample", None).unwrap();
        strtofile(root, b"a", path.to_str().unwrap(), WriteMode::Overwrite).unwrap();
        assert_eq!(fullpath(root, path.to_str().unwrap(), None).unwrap(), path);
        assert_eq!(filetostr(root, path.to_str().unwrap()).unwrap(), b"a");
    }

    #[test]
    fn file_operations_reject_parent_and_absolute_escape() {
        let sandbox = Sandbox::new();
        let outside = Sandbox::new();
        for name in [
            "../x",
            "nested/../x",
            "nested\\..\\x",
            outside.root().to_str().unwrap(),
        ] {
            assert_eq!(
                file(sandbox.root(), name, None).unwrap_err().kind(),
                io::ErrorKind::PermissionDenied
            );
            assert_eq!(
                fullpath(sandbox.root(), name, None).unwrap_err().kind(),
                io::ErrorKind::PermissionDenied
            );
            assert_eq!(
                strtofile(sandbox.root(), b"x", name, WriteMode::Overwrite)
                    .unwrap_err()
                    .kind(),
                io::ErrorKind::PermissionDenied
            );
        }
        assert!(fullpath(sandbox.root(), "leaf", Some("../outside")).is_err());
        assert!(adir_entries(sandbox.root(), "../*").is_err());
    }

    #[test]
    fn workspace_paths_reject_windows_device_names_and_streams() {
        let sandbox = Sandbox::new();
        for name in [
            "NUL.txt",
            "COM1",
            "LPT¹",
            "sample:stream",
            "folder/.. /leaf",
            "C:drive-relative",
        ] {
            assert_eq!(
                fullpath(sandbox.root(), name, None).unwrap_err().kind(),
                io::ErrorKind::InvalidInput
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn file_operations_reject_symlinks_outside_the_root() {
        use std::os::unix::fs::symlink;

        let sandbox = Sandbox::new();
        let outside = Sandbox::new();
        outside.put("data", b"original");
        symlink(outside.root(), sandbox.root().join("foreign-dir")).unwrap();
        symlink(
            outside.root().join("data"),
            sandbox.root().join("foreign-file"),
        )
        .unwrap();
        let root = sandbox.root();
        assert_eq!(
            filetostr(root, "foreign-file").unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        assert_eq!(
            directory(root, "foreign-dir", None).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        assert_eq!(
            strtofile(root, b"altered", "foreign-dir/data", WriteMode::Append)
                .unwrap_err()
                .kind(),
            io::ErrorKind::PermissionDenied
        );
        assert_eq!(fs::read(outside.root().join("data")).unwrap(), b"original");
        assert!(adir_entries(root, "foreign-*").unwrap().is_empty());
        assert!(adir_entries(root, "foreign-dir/*").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn file_operations_follow_in_root_symlinks_and_reject_dangling_ones() {
        use std::os::unix::fs::symlink;

        let sandbox = Sandbox::new();
        sandbox.put("data", b"local");
        let root = sandbox.root();
        symlink("data", root.join("alias")).unwrap();
        symlink("missing", root.join("dangling")).unwrap();
        assert_eq!(filetostr(root, "alias").unwrap(), b"local");
        strtofile(root, b"!", "alias", WriteMode::Append).unwrap();
        assert_eq!(filetostr(root, "data").unwrap(), b"local!");
        assert!(
            fs::symlink_metadata(root.join("alias"))
                .unwrap()
                .is_symlink()
        );
        assert!(strtofile(root, b"new", "dangling", WriteMode::Overwrite).is_err());
        assert!(!root.join("missing").exists());
    }

    #[test]
    fn fsize_reports_exact_bytes_or_zero() {
        let sandbox = Sandbox::new();
        sandbox.put("data", b"x\0y");
        assert_eq!(fsize(sandbox.root(), "data").unwrap(), 3);
        assert_eq!(fsize(sandbox.root(), "missing").unwrap(), 0);
        assert_eq!(fsize(sandbox.root(), ".").unwrap(), 0);
    }

    #[test]
    fn adir_entries_matches_case_insensitive_wildcards_and_returns_metadata() {
        let sandbox = Sandbox::new();
        sandbox.put("Z1.DBF", b"abc");
        sandbox.put("a2.dbf", b"b");
        sandbox.put("A22.dbf", b"no");
        sandbox.put("note.txt", b"no");
        let results = adir_entries(sandbox.root(), "?[2].dbf").unwrap();
        assert!(results.is_empty());
        let entries = adir_entries(sandbox.root(), "??.dBf").unwrap();
        assert_eq!(
            entries
                .iter()
                .map(|entry| entry.name.as_str())
                .collect::<Vec<_>>(),
            ["a2.dbf", "Z1.DBF"]
        );
        assert_eq!(entries[1].size, 3);
        assert_eq!(
            entries[1].modified,
            fs::metadata(sandbox.root().join("Z1.DBF"))
                .unwrap()
                .modified()
                .unwrap()
        );
        assert!(entries[1].attributes.contains('A'));
    }

    #[test]
    fn adir_entries_handles_relative_subdirectories_and_extensionless_names() {
        let sandbox = Sandbox::new();
        fs::create_dir(sandbox.root().join("folder")).unwrap();
        sandbox.put("folder/README", b"x");
        sandbox.put("folder/info.txt", b"x");
        let entries = adir_entries(sandbox.root(), "folder\\*.*").unwrap();
        assert_eq!(
            entries
                .iter()
                .map(|entry| entry.name.as_str())
                .collect::<Vec<_>>(),
            ["info.txt", "README"]
        );
        let directory = &adir_entries(sandbox.root(), "f*").unwrap()[0];
        assert!(directory.attributes.contains('D'));
        assert_eq!(directory.size, 0);
    }

    #[cfg(unix)]
    #[test]
    fn adir_entries_exposes_readonly_and_hidden_attributes() {
        use std::os::unix::fs::PermissionsExt;

        let sandbox = Sandbox::new();
        sandbox.put(".data", b"x");
        fs::set_permissions(
            sandbox.root().join(".data"),
            fs::Permissions::from_mode(0o444),
        )
        .unwrap();
        let entry = &adir_entries(sandbox.root(), "*").unwrap()[0];
        assert_eq!(entry.attributes, "AHR");
        assert_eq!(
            strtofile(sandbox.root(), b"y", ".data", WriteMode::Overwrite)
                .unwrap_err()
                .kind(),
            io::ErrorKind::PermissionDenied,
        );
    }

    #[test]
    fn version_returns_the_compatibility_identity_and_original_result_types() {
        assert_eq!(version(None), version(Some(0)));
        assert_eq!(
            version(Some(0)),
            Ok(text(
                "HeritageWare Visual FoxPro 9.0 SP2 compatibility runtime"
            ))
        );
        assert_eq!(
            version(Some(1)),
            Ok(text("HeritageWare Visual FoxPro 9.0 SP2 compatibility"))
        );
        assert_eq!(version(Some(2)), Ok(Value::Integer(0)));
        assert_eq!(version(Some(3)), Ok(text("00")));
        assert_eq!(version(Some(4)), Ok(text("09.00.0000.0000")));
        assert_eq!(version(Some(5)), Ok(Value::Integer(900)));
        assert_eq!(version(Some(6)), Err(ExpressionError::InvalidArgument));
    }

    #[test]
    fn os_uses_the_host_and_falls_back_for_unavailable_fields() {
        assert_eq!(os(None), os(Some(1)));
        assert!(!os(None).unwrap().is_empty());
        assert_eq!(os(Some(2)).unwrap(), "");
        assert_eq!(os(Some(7)).unwrap(), "");
        assert_eq!(os(Some(11)).unwrap(), "0");
        assert_eq!(os(Some(12)), Err(ExpressionError::InvalidArgument));
    }

    #[test]
    fn os_extracts_release_fields_from_supported_host_formats() {
        assert_eq!(
            release_number("Microsoft Windows [Version 10.0.26100.1]"),
            Some("10.0.26100.1")
        );
        assert_eq!(release_number("6.19.2-custom\n"), Some("6.19.2"));
        assert_eq!(release_number("15.7\n"), Some("15.7"));
        assert_eq!(release_number("unknown"), None);
    }

    #[test]
    fn curdir_and_sys_current_directory_use_the_workspace() {
        let sandbox = Sandbox::new();
        let path = sandbox.root().canonicalize().unwrap();
        assert_eq!(curdir(sandbox.root()).unwrap(), path);
        assert_eq!(sys_2003(sandbox.root()).unwrap(), path);
        #[cfg(not(windows))]
        assert_eq!(sys_5(sandbox.root()).unwrap(), path);
    }

    #[test]
    fn sys_15_translates_one_based_byte_positions() {
        let mut table = (1..=255).collect::<Vec<u8>>();
        table[usize::from(b'A') - 1] = b'a';
        table[254] = 0x80;
        assert_eq!(sys_15(&table, b"A!\0\xff"), b"a!\0\x80");
        assert_eq!(sys_15(b"xy", b"\x01\x02\x03A"), b"xy\x03A");
        assert_eq!(sys_15(b"", b"\0abc"), b"\0abc");
    }

    #[test]
    fn sys_2000_advances_in_alphabetical_order_and_restarts() {
        let sandbox = Sandbox::new();
        sandbox.put("Z.dbf", b"1");
        sandbox.put("a.DBF", b"2");
        fs::create_dir(sandbox.root().join("directory.dbf")).unwrap();
        let mut search = FileSearch::new(sandbox.root()).unwrap();
        assert_eq!(search.sys_2000("*.dbf", None).unwrap(), "a.DBF");
        assert_eq!(search.sys_2000("*.dbf", Some(1)).unwrap(), "Z.dbf");
        assert_eq!(search.sys_2000("*.dbf", Some(1)).unwrap(), "");
        assert_eq!(search.sys_2000("*.dbf", None).unwrap(), "a.DBF");
        assert_eq!(search.sys_2000("*.txt", None).unwrap(), "");
    }

    #[test]
    fn sys_2000_keeps_independent_cursors_and_validates_the_flag() {
        let sandbox = Sandbox::new();
        sandbox.put("a", b"x");
        sandbox.put("b", b"x");
        let mut first = FileSearch::new(sandbox.root()).unwrap();
        let mut second = FileSearch::new(sandbox.root()).unwrap();
        assert_eq!(first.sys_2000("*", None).unwrap(), "a");
        assert_eq!(first.sys_2000("*", Some(1)).unwrap(), "b");
        assert_eq!(second.sys_2000("*", Some(1)).unwrap(), "");
        assert_eq!(second.sys_2000("*", None).unwrap(), "a");
        assert!(first.sys_2000("*", Some(0)).is_err());
    }

    #[test]
    fn sys_2007_matches_crc16_reference_and_standard_vectors() {
        assert_eq!(sys_2007(b"", None, None), "65535");
        assert_eq!(sys_2007(b"abc", None, None), "20810");
        assert_eq!(sys_2007(b"123456789", None, None), "10673");
        assert_eq!(sys_2007(&[b'x'; 300], None, None), "1023 ");
    }

    #[test]
    fn sys_2007_uses_the_explicit_crc16_seed() {
        assert_eq!(sys_2007(b"abc", Some(5), None), "25123");
        assert_eq!(sys_2007(b"abc", Some(1234), None), "12883");
        for seed in [0, -1] {
            assert_eq!(sys_2007(b"abc", Some(seed), Some(0)), "20810");
        }
    }

    #[test]
    fn sys_2007_crc32_uses_the_flag_and_ignores_the_seed() {
        assert_eq!(sys_2007(b"123456789", None, Some(1)), "3421780262");
        assert_eq!(sys_2007(b"abc", Some(5), Some(1)), "891568578");
        assert_eq!(sys_2007(b"abc", Some(5), Some(3)), "891568578");
        assert_eq!(sys_2007(b"", None, Some(1)), "0");
    }

    #[test]
    fn sys_2015_produces_distinct_ten_character_identifiers() {
        let names = (0..1_000).map(|_| sys_2015()).collect::<HashSet<_>>();
        assert_eq!(names.len(), 1_000);
        assert!(names.iter().all(|name| {
            name.len() == 10
                && name.starts_with('_')
                && name[1..]
                    .bytes()
                    .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit())
        }));
    }

    #[test]
    fn sys_2023_creates_and_reuses_the_workspace_temp_directory() {
        let sandbox = Sandbox::new();
        let path = sys_2023(sandbox.root()).unwrap();
        assert_eq!(
            path.parent(),
            Some(sandbox.root().canonicalize().unwrap().as_path())
        );
        assert!(path.is_dir());
        assert_eq!(sys_2023(sandbox.root()).unwrap(), path);
    }

    #[cfg(unix)]
    #[test]
    fn sys_2023_rejects_an_external_temp_directory_symlink() {
        use std::os::unix::fs::symlink;

        let sandbox = Sandbox::new();
        let outside = Sandbox::new();
        symlink(outside.root(), sandbox.root().join(TEMP_DIRECTORY)).unwrap();
        assert_eq!(
            sys_2023(sandbox.root()).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
    }

    #[test]
    fn sys_2029_returns_the_decimal_table_type_byte() {
        assert_eq!(sys_2029(None), "0");
        assert_eq!(sys_2029(Some(0x30)), "48");
        assert_eq!(sys_2029(Some(0x31)), "49");
        assert_eq!(sys_2029(Some(0x32)), "50");
        assert_eq!(sys_2029(Some(0xf5)), "245");
    }
}
