//! Standalone array operations for Visual FoxPro 9.0 SP2.
//!
//! Behavior is specification-derived from the [VFPX Help] and the [Hacker's
//! Guide], with synthetic tests. Array subscripts and element numbers are
//! one-based. The caller supplies session settings and metadata snapshots.
//!
//! [VFPX Help]: https://www.vfphelp.com/vfp9/index.htm
//! [Hacker's Guide]: https://hackfox.github.io/section4/index.html

use std::borrow::Cow;
use std::cmp::Ordering;
use std::fmt;
use std::ops::Range;
use std::sync::Arc;

use crate::text::encode_windows_1252;

const MAX_ARRAY_BYTES: usize = i32::MAX as usize;
const FALSE: ArrayValue = ArrayValue::Logical(false);

/// A value stored in a Visual FoxPro array cell.
#[derive(Clone, Debug, PartialEq)]
pub enum ArrayValue {
    Character(Arc<str>),
    Number(f64),
    Logical(bool),
    /// A date in YYYYMMDD form, or eight ASCII spaces for an empty date.
    Date([u8; 8]),
    /// A date and time in YYYYMMDDHHMMSS form.
    DateTime([u8; 14]),
    /// Currency in ten-thousandths.
    Currency(i64),
    Binary(Arc<[u8]>),
    FormObject(super::super::FormReference),
    Null,
}

impl From<&str> for ArrayValue {
    fn from(value: &str) -> Self {
        Self::Character(value.into())
    }
}

impl From<bool> for ArrayValue {
    fn from(value: bool) -> Self {
        Self::Logical(value)
    }
}

impl From<f64> for ArrayValue {
    fn from(value: f64) -> Self {
        Self::Number(value)
    }
}

impl From<u32> for ArrayValue {
    fn from(value: u32) -> Self {
        Self::Number(f64::from(value))
    }
}

/// A documented Visual FoxPro error number from an array operation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u16)]
pub enum ArrayError {
    InvalidArgument = 11,
    InvalidSubscript = 31,
    OutOfMemory = 43,
    InvalidDimensions = 230,
    SubscriptOutOfRange = 1234,
}

impl ArrayError {
    pub const fn code(self) -> u16 {
        self as u16
    }

    pub const fn message(self) -> &'static str {
        match self {
            Self::InvalidArgument => "Function argument value, type, or count is invalid.",
            Self::InvalidSubscript => "Invalid subscript reference.",
            Self::OutOfMemory => "There is not enough memory to complete this operation.",
            Self::InvalidDimensions => "Array dimensions are invalid.",
            Self::SubscriptOutOfRange => "Subscript is outside defined range.",
        }
    }
}

impl fmt::Display for ArrayError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{} ({})", self.message(), self.code())
    }
}

impl std::error::Error for ArrayError {}

/// A one- or two-dimensional array with contiguous, row-major storage.
#[derive(Clone, Debug, PartialEq)]
pub struct VfpArray {
    rows: usize,
    cols: usize,
    elements: Vec<ArrayValue>,
}

impl VfpArray {
    /// Creates an array of logical false values. Zero columns selects one dimension.
    pub fn new(rows: usize, cols: usize) -> Result<Self, ArrayError> {
        let mut elements = Vec::new();
        resize_elements(&mut elements, rows, cols)?;
        Ok(Self {
            rows,
            cols,
            elements,
        })
    }

    /// Returns an element by its linear subscript in either array shape.
    pub fn get_1d(&self, index: usize) -> Result<&ArrayValue, ArrayError> {
        Ok(&self.elements[checked_index(index, self.elements.len())?])
    }

    /// Returns an element by row and column in a two-dimensional array.
    pub fn get_2d(&self, row: usize, col: usize) -> Result<&ArrayValue, ArrayError> {
        Ok(&self.elements[self.offset_2d(row, col)?])
    }

    pub fn set_1d(&mut self, index: usize, value: ArrayValue) -> Result<(), ArrayError> {
        let offset = checked_index(index, self.elements.len())?;
        self.elements[offset] = value;
        Ok(())
    }

    pub fn set_2d(&mut self, row: usize, col: usize, value: ArrayValue) -> Result<(), ArrayError> {
        let offset = self.offset_2d(row, col)?;
        self.elements[offset] = value;
        Ok(())
    }

    /// Changes shape, preserving cells by linear element number under the
    /// default SET COMPATIBLE setting.
    pub fn redimension(&mut self, rows: usize, cols: usize) -> Result<(), ArrayError> {
        resize_elements(&mut self.elements, rows, cols)?;
        self.rows = rows;
        self.cols = cols;
        Ok(())
    }

    pub(in crate::runtime::prg) fn grow_to_include(
        &mut self,
        row: usize,
        column: Option<usize>,
        max_cells: usize,
    ) -> Result<(), ArrayError> {
        let cols = self.cols.max(column.unwrap_or(0));
        let rows = match column {
            Some(_) => self.rows.max(row),
            None => self.rows.max(row.div_ceil(self.width())),
        };
        let width = cols.max(1);
        if rows.saturating_mul(width) > max_cells {
            return Err(ArrayError::OutOfMemory);
        }
        if width == self.width() {
            return self.redimension(rows, cols);
        }
        let mut array = Self::new(rows, cols)?;
        for (source, target) in self
            .elements
            .chunks(self.width())
            .zip(array.elements.chunks_mut(width))
        {
            target[..source.len()].clone_from_slice(source);
        }
        *self = array;
        Ok(())
    }

    fn width(&self) -> usize {
        self.cols.max(1)
    }

    fn offset_2d(&self, row: usize, col: usize) -> Result<usize, ArrayError> {
        if self.cols == 0 {
            return Err(ArrayError::InvalidSubscript);
        }
        Ok(checked_index(row, self.rows)? * self.cols + checked_index(col, self.cols)?)
    }
}

fn element_count(rows: usize, cols: usize) -> Result<usize, ArrayError> {
    if rows == 0 {
        return Err(ArrayError::InvalidDimensions);
    }
    rows.checked_mul(cols.max(1))
        .filter(|&count| count <= MAX_ARRAY_BYTES / size_of::<ArrayValue>())
        .ok_or(ArrayError::InvalidDimensions)
}

fn resize_elements(
    elements: &mut Vec<ArrayValue>,
    rows: usize,
    cols: usize,
) -> Result<(), ArrayError> {
    let len = element_count(rows, cols)?;
    elements
        .try_reserve_exact(len.saturating_sub(elements.len()))
        .map_err(|_| ArrayError::OutOfMemory)?;
    elements.resize(len, FALSE);
    Ok(())
}

fn checked_index(index: usize, length: usize) -> Result<usize, ArrayError> {
    if (1..=length).contains(&index) {
        Ok(index - 1)
    } else {
        Err(ArrayError::SubscriptOutOfRange)
    }
}

/// Returns the total elements (0), rows (1), or columns (2).
pub fn alen(array: &VfpArray, attribute: Option<u8>) -> Result<usize, ArrayError> {
    match attribute.unwrap_or_default() {
        0 => Ok(array.elements.len()),
        1 => Ok(array.rows),
        2 => Ok(array.cols),
        _ => Err(ArrayError::InvalidArgument),
    }
}

/// Converts row and column to a linear element number. Omitting the column
/// returns the supplied row subscript after checking it against the row count.
pub fn aelement(array: &VfpArray, row: usize, col: Option<usize>) -> Result<usize, ArrayError> {
    match col {
        Some(col) => Ok(array.offset_2d(row, col)? + 1),
        None => Ok(checked_index(row, array.rows)? + 1),
    }
}

/// Extracts the row (1) or column (2) from a linear element number.
pub fn asubscript(array: &VfpArray, elem: usize, subscript: u8) -> Result<usize, ArrayError> {
    let offset = checked_index(elem, array.elements.len())?;
    match subscript {
        1 => Ok(offset / array.width() + 1),
        2 if array.cols > 0 => Ok(offset % array.cols + 1),
        2 => Err(ArrayError::InvalidSubscript),
        _ => Err(ArrayError::InvalidArgument),
    }
}

/// Optional ASCAN arguments and the calling data session's SET EXACT setting.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ScanOptions {
    pub start: Option<isize>,
    pub count: Option<isize>,
    pub column: Option<isize>,
    pub flags: u8,
    pub exact: bool,
}

const CASE_INSENSITIVE: u8 = 1;
const EXACT_ON: u8 = 2;
const OVERRIDE_EXACT: u8 = 4;
const RETURN_ROW: u8 = 8;

/// Returns the first matching element (or row, with flag 8), or zero.
/// With a positive column, start and count refer to positions in that column.
pub fn ascan(
    array: &VfpArray,
    sought: &ArrayValue,
    options: ScanOptions,
) -> Result<usize, ArrayError> {
    let column = options.column.unwrap_or_default().max(0) as usize;
    let (len, stride, first) = if column == 0 {
        (array.elements.len(), 1, 0)
    } else {
        (
            array.rows,
            array.width(),
            checked_index(column, array.cols)?,
        )
    };
    let start = start_index(options.start, len)?;
    let end = start + remaining_count(options.count, len - start);
    let insensitive = options.flags & CASE_INSENSITIVE != 0;
    let exact = if options.flags & OVERRIDE_EXACT != 0 {
        options.flags & EXACT_ON != 0
    } else {
        options.exact
    };

    for index in start..end {
        let offset = index * stride + first;
        let value = &array.elements[offset];
        let matches = match (value, sought) {
            (ArrayValue::Character(value), ArrayValue::Character(sought)) => {
                match_prefix(value, sought, insensitive)
                    .is_some_and(|matched| !exact || matched == value.len())
            }
            (ArrayValue::Binary(value), ArrayValue::Binary(sought)) if !exact => {
                value.starts_with(sought)
            }
            _ => value == sought,
        };
        if matches {
            return Ok(if options.flags & RETURN_ROW != 0 {
                offset / array.width() + 1
            } else {
                offset + 1
            });
        }
    }
    Ok(0)
}

fn start_index(start: Option<isize>, len: usize) -> Result<usize, ArrayError> {
    let start = start.unwrap_or(1);
    checked_index(if start < 0 { 1 } else { start as usize }, len)
}

fn remaining_count(count: Option<isize>, remaining: usize) -> usize {
    match count {
        Some(count) if count >= 0 => remaining.min(count as usize),
        _ => remaining,
    }
}

/// Uses a single-character fold for Windows-1252 characters.
fn fold_char(ch: char) -> char {
    let mut upper = ch.to_uppercase();
    let first = upper.next().unwrap_or(ch);
    if upper.next().is_some() { ch } else { first }
}

fn match_prefix(text: &str, prefix: &str, insensitive: bool) -> Option<usize> {
    if !insensitive {
        return text.starts_with(prefix).then_some(prefix.len());
    }

    let mut chars = text.chars();
    for expected in prefix.chars() {
        if fold_char(chars.next()?) != fold_char(expected) {
            return None;
        }
    }
    Some(text.len() - chars.as_str().len())
}

/// Sorts a range of elements or entire rows. In two dimensions the start
/// element selects the first row and the key column. Character comparison
/// uses Windows-1252 MACHINE collation. Mixed key types return -1.
pub fn asort(
    array: &mut VfpArray,
    start: Option<isize>,
    count: Option<isize>,
    order: Option<isize>,
    flags: Option<u8>,
) -> Result<i32, ArrayError> {
    let flags = flags.unwrap_or_default();
    if flags > CASE_INSENSITIVE {
        return Err(ArrayError::InvalidArgument);
    }
    let offset = start_index(start, array.elements.len())?;
    let width = array.width();
    let row = offset / width;
    let col = offset % width;
    let count = remaining_count(count.filter(|&count| count != 0), array.rows - row);
    let elements = &mut array.elements[row * width..(row + count) * width];

    let kind = std::mem::discriminant(&elements[col]);
    if elements[col..]
        .iter()
        .step_by(width)
        .any(|value| std::mem::discriminant(value) != kind)
    {
        return Ok(-1);
    }

    let compare = |left: &ArrayValue, right: &ArrayValue| {
        let result = sort_order(left, right, flags == CASE_INSENSITIVE);
        if order.unwrap_or_default() > 0 {
            result.reverse()
        } else {
            result
        }
    };

    if width == 1 {
        elements.sort_unstable_by(compare);
    } else {
        let mut sources = Vec::new();
        sources
            .try_reserve_exact(count)
            .map_err(|_| ArrayError::OutOfMemory)?;
        sources.extend(0..count);
        sources.sort_unstable_by(|&left, &right| {
            compare(
                &elements[left * width + col],
                &elements[right * width + col],
            )
        });
        // Apply each permutation cycle in place and mark each visited row.
        for first in 0..count {
            let mut row = first;
            loop {
                let next = std::mem::replace(&mut sources[row], row);
                if next == first {
                    break;
                }
                for col in 0..width {
                    elements.swap(row * width + col, next * width + col);
                }
                row = next;
            }
        }
    }
    Ok(1)
}

fn sort_order(left: &ArrayValue, right: &ArrayValue, insensitive: bool) -> Ordering {
    match (left, right) {
        (ArrayValue::Character(left), ArrayValue::Character(right)) => {
            if insensitive {
                if left.is_ascii() && right.is_ascii() {
                    return left
                        .bytes()
                        .map(|byte| byte.to_ascii_uppercase())
                        .cmp(right.bytes().map(|byte| byte.to_ascii_uppercase()));
                }
                let left: String = left.chars().map(fold_char).collect();
                let right: String = right.chars().map(fold_char).collect();
                machine_key(&left).cmp(&machine_key(&right))
            } else {
                machine_key(left).cmp(&machine_key(right))
            }
        }
        (ArrayValue::Number(left), ArrayValue::Number(right)) => left
            .partial_cmp(right)
            .unwrap_or_else(|| left.total_cmp(right)),
        (ArrayValue::Logical(left), ArrayValue::Logical(right)) => left.cmp(right),
        (ArrayValue::Date(left), ArrayValue::Date(right)) => left.cmp(right),
        (ArrayValue::DateTime(left), ArrayValue::DateTime(right)) => left.cmp(right),
        (ArrayValue::Currency(left), ArrayValue::Currency(right)) => left.cmp(right),
        (ArrayValue::Binary(left), ArrayValue::Binary(right)) => left.cmp(right),
        _ => Ordering::Equal,
    }
}

fn machine_key(text: &str) -> Cow<'_, [u8]> {
    if text.is_ascii() {
        return Cow::Borrowed(text.as_bytes());
    }
    encode_windows_1252(text).map_or_else(|| Cow::Borrowed(text.as_bytes()), Cow::Owned)
}

/// Copies consecutive elements in linear order. A missing destination takes
/// the source shape. A small existing destination receives as many cells as
/// fit before error 1234 is returned.
pub fn acopy(
    src: &VfpArray,
    dst: &mut Option<VfpArray>,
    first_src: Option<usize>,
    count: Option<isize>,
    first_dst: Option<usize>,
) -> Result<usize, ArrayError> {
    let src_range = copy_range(src, first_src, count)?;
    let dst_len = dst
        .as_ref()
        .map_or(src.elements.len(), |dst| dst.elements.len());
    let dst_start = checked_index(first_dst.unwrap_or(1), dst_len)?;
    let dst = match dst {
        Some(dst) => dst,
        None => dst.insert(VfpArray::new(src.rows, src.cols)?),
    };
    let copied = src_range.len().min(dst_len - dst_start);
    dst.elements[dst_start..dst_start + copied]
        .clone_from_slice(&src.elements[src_range.start..src_range.start + copied]);
    copy_result(copied, src_range.len())
}

/// Copies within the same array, including overlapping ranges.
pub fn acopy_within(
    array: &mut VfpArray,
    first_src: Option<usize>,
    count: Option<isize>,
    first_dst: Option<usize>,
) -> Result<usize, ArrayError> {
    let src = copy_range(array, first_src, count)?;
    let dst = checked_index(first_dst.unwrap_or(1), array.elements.len())?;
    let copied = src.len().min(array.elements.len() - dst);
    for index in 0..copied {
        let index = if dst > src.start {
            copied - 1 - index
        } else {
            index
        };
        array.elements[dst + index] = array.elements[src.start + index].clone();
    }
    copy_result(copied, src.len())
}

fn copy_range(
    array: &VfpArray,
    first: Option<usize>,
    count: Option<isize>,
) -> Result<Range<usize>, ArrayError> {
    let start = checked_index(first.unwrap_or(1), array.elements.len())?;
    if count.is_some_and(|count| count < -1) {
        return Err(ArrayError::InvalidArgument);
    }
    Ok(start..start + remaining_count(count, array.elements.len() - start))
}

fn copy_result(copied: usize, requested: usize) -> Result<usize, ArrayError> {
    if copied < requested {
        return Err(ArrayError::SubscriptOutOfRange);
    }
    Ok(copied)
}

/// Deletes an element, row, or column. The vacated tail is filled with .F.
pub fn adel(array: &mut VfpArray, index: usize, axis: Option<isize>) -> Result<i32, ArrayError> {
    shift(array, index, axis, false)
}

/// Inserts a .F. element, row, or column and drops the trailing values.
pub fn ains(array: &mut VfpArray, index: usize, axis: Option<isize>) -> Result<i32, ArrayError> {
    shift(array, index, axis, true)
}

fn shift(
    array: &mut VfpArray,
    index: usize,
    axis: Option<isize>,
    insert: bool,
) -> Result<i32, ArrayError> {
    match axis.unwrap_or(1) {
        ..=1 => {
            let width = array.width();
            let row = checked_index(index, array.rows)?;
            shift_tail(&mut array.elements[row * width..], width, insert);
        }
        2 if array.cols == 0 => return Err(ArrayError::InvalidSubscript),
        2 => {
            let col = checked_index(index, array.cols)?;
            for row in array.elements.chunks_exact_mut(array.cols) {
                shift_tail(&mut row[col..], 1, insert);
            }
        }
        _ => return Err(ArrayError::InvalidArgument),
    }
    Ok(1)
}

fn shift_tail(tail: &mut [ArrayValue], width: usize, insert: bool) {
    if insert {
        tail.rotate_right(width);
        tail[..width].fill(FALSE);
    } else {
        tail.rotate_left(width);
        let last = tail.len() - width;
        tail[last..].fill(FALSE);
    }
}

const TRIM_LINES: u8 = 1;
const KEEP_LAST_EMPTY: u8 = 2;
const SKIP_EMPTY: u8 = 4;
const FOLD_DELIMITERS: u8 = 8;
const KEEP_DELIMITERS: u8 = 16;
const DEFAULT_DELIMITERS: [&str; 4] = ["\r\n", "\n\r", "\r", "\n"];

/// Splits character or memo text into a one-dimensional array. Omitted flags
/// default to 1 (trim ASCII spaces). Explicit delimiters replace line breaks.
/// Empty or null input yields one empty string. No retained lines yields None.
pub fn alines<'a>(
    text: impl Into<Option<&'a str>>,
    flags: Option<u8>,
    delimiters: &[&str],
) -> Result<Option<VfpArray>, ArrayError> {
    if delimiters.len() > 23 || delimiters.contains(&"") {
        return Err(ArrayError::InvalidArgument);
    }
    let text = text.into().unwrap_or_default();
    if text.is_empty() {
        return metadata_array(std::iter::once([ArrayValue::from("")]));
    }

    let flags = flags.unwrap_or(TRIM_LINES);
    let delimiters = if delimiters.is_empty() {
        &DEFAULT_DELIMITERS
    } else {
        delimiters
    };
    let mut lines = Vec::new();
    let mut line_start = 0;
    let mut offset = 0;
    while offset < text.len() {
        let rest = &text[offset..];
        if let Some(size) = delimiters
            .iter()
            .find_map(|delimiter| match_prefix(rest, delimiter, flags & FOLD_DELIMITERS != 0))
        {
            push_line(&mut lines, &text[line_start..offset], &rest[..size], flags)?;
            offset += size;
            line_start = offset;
        } else {
            offset += rest.chars().next().expect("remaining input").len_utf8();
        }
    }
    if line_start < text.len() || flags & KEEP_LAST_EMPTY != 0 {
        push_line(&mut lines, &text[line_start..], "", flags)?;
    }
    Ok((!lines.is_empty()).then_some(VfpArray {
        rows: lines.len(),
        cols: 0,
        elements: lines,
    }))
}

fn push_line(
    lines: &mut Vec<ArrayValue>,
    text: &str,
    delimiter: &str,
    flags: u8,
) -> Result<(), ArrayError> {
    let text = if flags & TRIM_LINES != 0 {
        text.trim_matches(' ')
    } else {
        text
    };
    if flags & SKIP_EMPTY != 0 && text.is_empty() {
        return Ok(());
    }

    element_count(lines.len() + 1, 0)?;
    lines.try_reserve(1).map_err(|_| ArrayError::OutOfMemory)?;
    let value = if flags & KEEP_DELIMITERS != 0 && !delimiter.is_empty() {
        ArrayValue::Character([text, delimiter].concat().into())
    } else {
        ArrayValue::from(text)
    };
    lines.push(value);
    Ok(())
}

/// Field-level inputs to AFIELDS, in table field order.
#[derive(Clone, Copy, Debug, Default)]
pub struct FieldDescriptor<'a> {
    pub name: &'a str,
    pub kind: &'a str,
    pub width: u32,
    pub decimals: u32,
    pub nullable: bool,
    pub no_code_page_translation: bool,
    pub validation_expression: &'a str,
    pub validation_text: &'a str,
    pub default_expression: &'a str,
    pub autoincrement: Option<crate::dbf::Autoincrement>,
}

/// Table-level inputs to AFIELDS. Free tables use the default empty values.
#[derive(Clone, Copy, Debug, Default)]
pub struct TableDescriptor<'a> {
    pub validation_expression: &'a str,
    pub validation_text: &'a str,
    pub long_name: &'a str,
    pub insert_trigger: &'a str,
    pub update_trigger: &'a str,
    pub delete_trigger: &'a str,
    pub comment: &'a str,
}

/// Builds the 18-column field metadata array. Table properties occupy
/// columns 10 through 16 of the first row.
pub fn afields(
    fields: &[FieldDescriptor<'_>],
    table: TableDescriptor<'_>,
) -> Result<Option<VfpArray>, ArrayError> {
    metadata_array(fields.iter().enumerate().map(|(index, field)| {
        let [rule, rule_text, name, insert, update, delete, comment] = if index == 0 {
            [
                table.validation_expression,
                table.validation_text,
                table.long_name,
                table.insert_trigger,
                table.update_trigger,
                table.delete_trigger,
                table.comment,
            ]
            .map(ArrayValue::from)
        } else {
            [FALSE; 7]
        };
        let (next_value, step) = field
            .autoincrement
            .map_or((0, 0), |increment| (increment.next_value, increment.step));
        [
            field.name.into(),
            field.kind.into(),
            field.width.into(),
            field.decimals.into(),
            field.nullable.into(),
            field.no_code_page_translation.into(),
            field.validation_expression.into(),
            field.validation_text.into(),
            field.default_expression.into(),
            rule,
            rule_text,
            name,
            insert,
            update,
            delete,
            comment,
            f64::from(next_value).into(),
            f64::from(step).into(),
        ]
    }))
}

/// An open work area in the selected data session.
#[derive(Clone, Copy, Debug)]
pub struct WorkAreaDescriptor<'a> {
    pub alias: &'a str,
    pub number: u16,
}

/// Builds alias and work area columns. Supply matching tables in the order
/// they were opened. The most recently opened table is returned first.
pub fn aused(areas: &[WorkAreaDescriptor<'_>]) -> Result<Option<VfpArray>, ArrayError> {
    metadata_array(
        areas
            .iter()
            .rev()
            .map(|area| [area.alias.into(), f64::from(area.number).into()]),
    )
}

/// A selected ADIR entry with its display name, timestamp and attributes.
#[derive(Clone, Copy, Debug)]
pub struct FileDescriptor<'a> {
    pub name: &'a str,
    pub size: u64,
    pub modified_date: [u8; 8],
    pub modified_time: &'a str,
    pub attributes: &'a str,
}

/// Builds filename, size, date, time and attribute columns. The caller
/// supplies matching entries with their names already formatted for nFlag.
pub fn adir(entries: &[FileDescriptor<'_>]) -> Result<Option<VfpArray>, ArrayError> {
    metadata_array(entries.iter().map(|entry| {
        [
            entry.name.into(),
            ArrayValue::Number(entry.size as f64),
            ArrayValue::Date(entry.modified_date),
            entry.modified_time.into(),
            entry.attributes.into(),
        ]
    }))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MemberKind {
    Property,
    Event,
    Method,
    Object,
}

impl MemberKind {
    fn label(self) -> &'static str {
        match self {
            Self::Property => "Property",
            Self::Event => "Event",
            Self::Method => "Method",
            Self::Object => "Object",
        }
    }
}

/// The shape of the AMEMBERS result, corresponding to nArrayContentsID.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[repr(u8)]
pub enum MemberContents {
    #[default]
    Properties = 0,
    Typed = 1,
    ChildObjects = 2,
    Signatures = 3,
}

/// An object member and its optional type-library information.
#[derive(Clone, Copy, Debug)]
pub struct MemberDescriptor<'a> {
    pub name: &'a str,
    pub kind: MemberKind,
    pub invocation: &'a str,
    pub signature: &'a str,
    pub help: &'a str,
}

/// Builds the requested member layout from the caller's filtered metadata.
pub fn amembers(
    members: &[MemberDescriptor<'_>],
    contents: MemberContents,
) -> Result<Option<VfpArray>, ArrayError> {
    match contents {
        MemberContents::Properties | MemberContents::ChildObjects => {
            let kind = if contents == MemberContents::Properties {
                MemberKind::Property
            } else {
                MemberKind::Object
            };
            let count = members.iter().filter(|member| member.kind == kind).count();
            let mut elements = metadata_buffer(count, 1)?;
            elements.extend(
                members
                    .iter()
                    .filter(|member| member.kind == kind)
                    .map(|member| member.name.into()),
            );
            Ok((count != 0).then_some(VfpArray {
                rows: count,
                cols: 0,
                elements,
            }))
        }
        MemberContents::Typed => metadata_array(
            members
                .iter()
                .map(|member| [member.name.into(), member.kind.label().into()]),
        ),
        MemberContents::Signatures => metadata_array(members.iter().map(|member| {
            [
                member.name.into(),
                member.invocation.into(),
                member.signature.into(),
                member.help.into(),
            ]
        })),
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum TriggerFailure {
    Insert = 1,
    Update = 2,
    Delete = 3,
}

/// One ODBC diagnostic record, in the driver's reported order.
#[derive(Clone, Copy, Debug)]
pub struct OdbcError<'a> {
    pub message: &'a str,
    pub sql_state: &'a str,
    pub native_code: i32,
}

/// Information about the most recent error known to the host.
#[derive(Clone, Copy, Debug)]
pub enum ErrorDescriptor<'a> {
    FoxPro {
        code: u16,
        message: &'a str,
        parameter: Option<&'a str>,
        work_area: Option<u16>,
        trigger: Option<TriggerFailure>,
    },
    Ole {
        code: u16,
        message: &'a str,
        ole_message: &'a str,
        application: &'a str,
        help_file: Option<&'a str>,
        help_context: Option<&'a str>,
        exception: i32,
    },
    Odbc {
        message: &'a str,
        connection: u32,
        diagnostics: &'a [OdbcError<'a>],
    },
}

/// Builds the seven-column error array. No error yields None.
pub fn aerror(error: Option<ErrorDescriptor<'_>>) -> Result<Option<VfpArray>, ArrayError> {
    match error {
        None => Ok(None),
        Some(ErrorDescriptor::FoxPro {
            code,
            message,
            parameter,
            work_area,
            trigger,
        }) => metadata_array(std::iter::once([
            f64::from(code).into(),
            message.into(),
            parameter.map_or(ArrayValue::Null, ArrayValue::from),
            work_area.map_or(ArrayValue::Null, |area| f64::from(area).into()),
            trigger
                .filter(|_| code == 1539)
                .map_or(ArrayValue::Null, |trigger| f64::from(trigger as u8).into()),
            ArrayValue::Null,
            ArrayValue::Null,
        ])),
        Some(ErrorDescriptor::Ole {
            code,
            message,
            ole_message,
            application,
            help_file,
            help_context,
            exception,
        }) => {
            if !matches!(code, 1427 | 1429) {
                return Err(ArrayError::InvalidArgument);
            }
            metadata_array(std::iter::once([
                f64::from(code).into(),
                message.into(),
                ole_message.into(),
                application.into(),
                help_file.map_or(ArrayValue::Null, ArrayValue::from),
                help_context.map_or(ArrayValue::Null, ArrayValue::from),
                f64::from(exception).into(),
            ]))
        }
        Some(ErrorDescriptor::Odbc {
            message,
            connection,
            diagnostics,
        }) => metadata_array(diagnostics.iter().map(|error| {
            [
                ArrayValue::Number(1526.0),
                message.into(),
                error.message.into(),
                error.sql_state.into(),
                f64::from(error.native_code).into(),
                connection.into(),
                ArrayValue::Null,
            ]
        })),
    }
}

fn metadata_array<const COLS: usize>(
    rows: impl ExactSizeIterator<Item = [ArrayValue; COLS]>,
) -> Result<Option<VfpArray>, ArrayError> {
    let count = rows.len();
    if count == 0 {
        return Ok(None);
    }
    let mut elements = metadata_buffer(count, COLS)?;
    elements.extend(rows.flatten());
    Ok(Some(VfpArray {
        rows: count,
        cols: if COLS == 1 { 0 } else { COLS },
        elements,
    }))
}

fn metadata_buffer(rows: usize, cols: usize) -> Result<Vec<ArrayValue>, ArrayError> {
    let mut elements = Vec::new();
    if rows != 0 {
        elements
            .try_reserve_exact(element_count(rows, cols)?)
            .map_err(|_| ArrayError::OutOfMemory)?;
    }
    Ok(elements)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn numbers(rows: usize, cols: usize, values: &[u32]) -> VfpArray {
        let mut array = VfpArray::new(rows, cols).unwrap();
        assert_eq!(array.elements.len(), values.len());
        for (index, &value) in values.iter().enumerate() {
            array.set_1d(index + 1, value.into()).unwrap();
        }
        array
    }

    fn strings(values: &[&str]) -> VfpArray {
        let mut array = VfpArray::new(values.len(), 0).unwrap();
        for (index, &value) in values.iter().enumerate() {
            array.set_1d(index + 1, value.into()).unwrap();
        }
        array
    }

    fn assert_lines(text: &str, flags: Option<u8>, delimiters: &[&str], expected: &[&str]) {
        let expected = (!expected.is_empty()).then(|| strings(expected));
        assert_eq!(alines(text, flags, delimiters).unwrap(), expected);
    }

    #[test]
    fn new_array_initializes_every_cell_to_false() {
        let array = VfpArray::new(2, 3).unwrap();
        assert_eq!(array.elements, [FALSE; 6]);
    }

    #[test]
    fn invalid_dimensions_have_vfp_error_230() {
        assert_eq!(VfpArray::new(0, 3).unwrap_err().code(), 230);
        assert_eq!(VfpArray::new(usize::MAX, 2).unwrap_err().code(), 230);
        assert_eq!(VfpArray::new(MAX_ARRAY_BYTES, 0).unwrap_err().code(), 230);
    }

    #[test]
    fn array_reads_and_writes_share_linear_storage() {
        let mut array = VfpArray::new(3, 2).unwrap();
        array.set_2d(2, 1, "invoice".into()).unwrap();
        array.set_1d(6, ArrayValue::Null).unwrap();
        assert_eq!(array.get_1d(3), Ok(&"invoice".into()));
        assert_eq!(array.get_2d(3, 2), Ok(&ArrayValue::Null));
    }

    #[test]
    fn linear_index_is_one_based_and_bounded() {
        let mut array = VfpArray::new(2, 0).unwrap();
        assert_eq!(array.get_1d(0).unwrap_err().code(), 1234);
        assert_eq!(array.set_1d(3, "outside".into()).unwrap_err().code(), 1234);
        assert_eq!(array.get_1d(2), Ok(&FALSE));
    }

    #[test]
    fn coordinate_index_validates_columns_before_crossing_rows() {
        let mut array = VfpArray::new(2, 2).unwrap();
        assert_eq!(
            array.set_2d(1, 3, TRUE),
            Err(ArrayError::SubscriptOutOfRange)
        );
        assert_eq!(array.get_2d(3, 1), Err(ArrayError::SubscriptOutOfRange));
        assert_eq!(array.get_2d(2, 0), Err(ArrayError::SubscriptOutOfRange));
        assert_eq!(array.get_1d(3), Ok(&FALSE));
    }

    const TRUE: ArrayValue = ArrayValue::Logical(true);

    #[test]
    fn two_subscripts_on_one_dimension_have_vfp_error_31() {
        let mut array = VfpArray::new(2, 0).unwrap();
        assert_eq!(array.get_2d(1, 1).unwrap_err().code(), 31);
        assert_eq!(array.set_2d(1, 1, TRUE).unwrap_err().code(), 31);
    }

    #[test]
    fn one_column_matrix_keeps_two_dimensions() {
        let array = numbers(2, 1, &[5, 9]);
        assert_eq!(array.get_2d(2, 1), Ok(&9_u32.into()));
        assert_eq!(alen(&array, Some(2)), Ok(1));
    }

    #[test]
    fn redimension_expands_into_new_shape_in_linear_order() {
        let mut array = numbers(4, 0, &[1, 2, 3, 4]);
        array.redimension(2, 3).unwrap();
        assert_eq!(array.get_2d(2, 1), Ok(&4_u32.into()));
        assert_eq!(array.get_2d(2, 2), Ok(&FALSE));
        assert_eq!(array.get_2d(2, 3), Ok(&FALSE));
    }

    #[test]
    fn redimension_drops_linear_tail_when_reducing_columns() {
        let mut array = numbers(2, 3, &[1, 2, 3, 4, 5, 6]);
        array.redimension(2, 2).unwrap();
        assert_eq!(array, numbers(2, 2, &[1, 2, 3, 4]));
    }

    #[test]
    fn redimension_changes_shape_at_constant_size() {
        let mut array = numbers(2, 2, &[1, 2, 3, 4]);
        array.redimension(4, 0).unwrap();
        assert_eq!(array, numbers(4, 0, &[1, 2, 3, 4]));
    }

    #[test]
    fn invalid_redimension_preserves_original_array() {
        let original = numbers(2, 2, &[1, 2, 3, 4]);
        let mut array = original.clone();
        assert_eq!(array.redimension(0, 1), Err(ArrayError::InvalidDimensions));
        assert_eq!(array, original);
    }

    #[test]
    fn alen_reports_total_rows_and_distinct_column_counts() {
        let array = VfpArray::new(5, 3).unwrap();
        assert_eq!(alen(&array, None), Ok(15));
        assert_eq!(alen(&array, Some(0)), Ok(15));
        assert_eq!(alen(&array, Some(1)), Ok(5));
        assert_eq!(alen(&array, Some(2)), Ok(3));
        assert_eq!(alen(&VfpArray::new(5, 0).unwrap(), Some(2)), Ok(0));
        assert_eq!(alen(&array, Some(3)), Err(ArrayError::InvalidArgument));
    }

    #[test]
    fn aelement_and_asubscript_round_trip_every_matrix_cell() {
        let array = VfpArray::new(5, 3).unwrap();
        for row in 1..=5 {
            for col in 1..=3 {
                let elem = aelement(&array, row, Some(col)).unwrap();
                assert_eq!(elem, (row - 1) * 3 + col);
                assert_eq!(asubscript(&array, elem, 1), Ok(row));
                assert_eq!(asubscript(&array, elem, 2), Ok(col));
            }
        }
    }

    #[test]
    fn aelement_without_column_returns_row_subscript() {
        let array = VfpArray::new(4, 2).unwrap();
        assert_eq!(aelement(&array, 3, None), Ok(3));
        assert_eq!(
            aelement(&array, 5, None),
            Err(ArrayError::SubscriptOutOfRange)
        );
        assert_eq!(aelement(&VfpArray::new(4, 0).unwrap(), 4, None), Ok(4));
    }

    #[test]
    fn asubscript_checks_shape_argument_and_linear_extent() {
        let array = VfpArray::new(3, 0).unwrap();
        assert_eq!(asubscript(&array, 3, 1), Ok(3));
        assert_eq!(asubscript(&array, 2, 2), Err(ArrayError::InvalidSubscript));
        assert_eq!(asubscript(&array, 1, 3), Err(ArrayError::InvalidArgument));
        assert_eq!(
            asubscript(&array, 4, 1),
            Err(ArrayError::SubscriptOutOfRange)
        );
    }

    #[test]
    fn ascan_finds_first_exact_type_match() {
        let mut array = numbers(4, 0, &[0, 4, 0, 0]);
        array.set_1d(3, FALSE).unwrap();
        array.set_1d(4, ArrayValue::Null).unwrap();
        assert_eq!(ascan(&array, &FALSE, ScanOptions::default()), Ok(3));
        assert_eq!(ascan(&array, &0_u32.into(), ScanOptions::default()), Ok(1));
        assert_eq!(
            ascan(&array, &ArrayValue::Null, ScanOptions::default()),
            Ok(4)
        );
        assert_eq!(ascan(&array, &TRUE, ScanOptions::default()), Ok(0));
    }

    #[test]
    fn ascan_default_uses_case_sensitive_prefixes() {
        let array = strings(&["ALPHA", "Alphabet", "Alpha"]);
        assert_eq!(
            ascan(&array, &"Alpha".into(), ScanOptions::default()),
            Ok(2)
        );
        assert_eq!(
            ascan(&array, &"alpha".into(), ScanOptions::default()),
            Ok(0)
        );
    }

    #[test]
    fn ascan_combines_case_insensitivity_with_exact_override() {
        let array = strings(&["Éclair Extra", "Éclair"]);
        let options = ScanOptions {
            flags: 7,
            ..ScanOptions::default()
        };
        assert_eq!(ascan(&array, &"éclair".into(), options), Ok(2));
    }

    #[test]
    fn ascan_exact_on_bit_requires_the_override_bit() {
        let array = strings(&["Alpha plus", "Alpha"]);
        let options = ScanOptions {
            flags: 2,
            ..ScanOptions::default()
        };
        assert_eq!(ascan(&array, &"Alpha".into(), options), Ok(1));
        assert_eq!(
            ascan(
                &array,
                &"Alpha".into(),
                ScanOptions {
                    flags: 6,
                    ..options
                }
            ),
            Ok(2)
        );
    }

    #[test]
    fn ascan_exact_off_flag_overrides_calling_session() {
        let array = strings(&["Alpha plus", "Alpha", "Alpha "]);
        let options = ScanOptions {
            exact: true,
            ..ScanOptions::default()
        };
        assert_eq!(ascan(&array, &"Alpha".into(), options), Ok(2));
        assert_eq!(
            ascan(
                &array,
                &"Alpha".into(),
                ScanOptions {
                    flags: 4,
                    ..options
                }
            ),
            Ok(1)
        );
        assert_eq!(ascan(&array, &"Alpha ".into(), options), Ok(3));
    }

    #[test]
    fn ascan_count_limits_the_linear_search_window() {
        let array = numbers(3, 2, &[5, 0, 5, 7, 0, 5]);
        let options = ScanOptions {
            start: Some(2),
            count: Some(1),
            ..ScanOptions::default()
        };
        assert_eq!(ascan(&array, &5_u32.into(), options), Ok(0));
        assert_eq!(
            ascan(
                &array,
                &5_u32.into(),
                ScanOptions {
                    count: Some(-1),
                    ..options
                }
            ),
            Ok(3)
        );
    }

    #[test]
    fn ascan_positive_column_uses_row_relative_start_and_count() {
        let array = numbers(4, 2, &[0, 8, 8, 0, 0, 8, 0, 8]);
        let options = ScanOptions {
            start: Some(2),
            count: Some(2),
            column: Some(2),
            ..ScanOptions::default()
        };
        assert_eq!(ascan(&array, &8_u32.into(), options), Ok(6));
        assert_eq!(
            ascan(
                &array,
                &8_u32.into(),
                ScanOptions {
                    flags: 8,
                    ..options
                }
            ),
            Ok(3)
        );
        assert_eq!(
            ascan(
                &array,
                &8_u32.into(),
                ScanOptions {
                    count: Some(1),
                    ..options
                }
            ),
            Ok(0)
        );
    }

    #[test]
    fn ascan_row_flag_works_without_a_column_filter() {
        let array = numbers(2, 3, &[0, 0, 0, 0, 1, 0]);
        let options = ScanOptions {
            start: Some(-1),
            column: Some(-1),
            flags: 8,
            ..ScanOptions::default()
        };
        assert_eq!(ascan(&array, &1_u32.into(), options), Ok(2));
    }

    #[test]
    fn ascan_reports_invalid_search_column_and_start() {
        let array = VfpArray::new(2, 2).unwrap();
        for options in [
            ScanOptions {
                column: Some(3),
                ..ScanOptions::default()
            },
            ScanOptions {
                start: Some(5),
                ..ScanOptions::default()
            },
            ScanOptions {
                start: Some(3),
                column: Some(2),
                ..ScanOptions::default()
            },
        ] {
            assert_eq!(
                ascan(&array, &FALSE, options),
                Err(ArrayError::SubscriptOutOfRange)
            );
        }
    }

    #[test]
    fn asort_sorts_numeric_vector_ascending() {
        let mut array = numbers(4, 0, &[9, 7, 4, 0]);
        assert_eq!(asort(&mut array, None, None, None, None), Ok(1));
        assert_eq!(array, numbers(4, 0, &[0, 4, 7, 9]));
    }

    #[test]
    fn asort_sorts_selected_elements_descending() {
        let mut array = numbers(5, 0, &[0, 1, 4, 2, 9]);
        assert_eq!(asort(&mut array, Some(2), Some(3), Some(1), None), Ok(1));
        assert_eq!(array, numbers(5, 0, &[0, 4, 2, 1, 9]));
    }

    #[test]
    fn asort_sorts_whole_rows_using_the_start_element_column() {
        let mut array = numbers(5, 2, &[10, 3, 20, 9, 30, 7, 40, 4, 50, 1]);
        assert_eq!(asort(&mut array, Some(4), Some(3), None, None), Ok(1));
        assert_eq!(array, numbers(5, 2, &[10, 3, 40, 4, 30, 7, 20, 9, 50, 1]));
    }

    #[test]
    fn asort_applies_a_multi_row_permutation_cycle() {
        let mut array = numbers(3, 2, &[10, 3, 20, 1, 30, 2]);
        assert_eq!(asort(&mut array, Some(2), None, None, None), Ok(1));
        assert_eq!(array, numbers(3, 2, &[20, 1, 30, 2, 10, 3]));
    }

    #[test]
    fn asort_allows_mixed_types_outside_the_sort_key() {
        let mut array = numbers(2, 2, &[20, 2, 10, 1]);
        array.set_2d(1, 1, "twenty".into()).unwrap();
        assert_eq!(asort(&mut array, Some(2), None, None, None), Ok(1));
        assert_eq!(array.get_2d(2, 1), Ok(&"twenty".into()));
        assert_eq!(array.get_2d(1, 1), Ok(&10_u32.into()));
    }

    #[test]
    fn asort_rejects_mixed_keys_and_preserves_rows() {
        let mut array = strings(&["b", "a", "c"]);
        array.set_1d(3, FALSE).unwrap();
        let original = array.clone();
        assert_eq!(asort(&mut array, None, None, None, None), Ok(-1));
        assert_eq!(array, original);
    }

    #[test]
    fn asort_honors_case_flag_in_machine_collation() {
        let mut array = strings(&["b", "Z", "A", "a2"]);
        asort(&mut array, None, None, None, None).unwrap();
        assert_eq!(array, strings(&["A", "Z", "a2", "b"]));
        asort(&mut array, Some(-1), Some(-1), Some(-1), Some(1)).unwrap();
        assert_eq!(array, strings(&["A", "a2", "b", "Z"]));
    }

    #[test]
    fn asort_uses_windows_1252_byte_order() {
        let mut array = strings(&["é", "Z", "€"]);
        asort(&mut array, None, None, None, None).unwrap();
        assert_eq!(array, strings(&["Z", "€", "é"]));
    }

    #[test]
    fn acopy_allocates_the_source_shape_for_a_subset() {
        let source = numbers(2, 2, &[1, 2, 3, 4]);
        let mut destination = None;
        assert_eq!(acopy(&source, &mut destination, Some(3), None, None), Ok(2));
        let destination = destination.unwrap();
        assert_eq!(destination.rows, 2);
        assert_eq!(destination.cols, 2);
        assert_eq!(
            destination.elements,
            [3_u32.into(), 4_u32.into(), FALSE, FALSE]
        );
    }

    #[test]
    fn acopy_preserves_existing_destination_shape_and_unwritten_cells() {
        let source = numbers(2, 2, &[1, 2, 3, 4]);
        let mut destination = Some(numbers(5, 0, &[9, 9, 9, 9, 9]));
        assert_eq!(
            acopy(&source, &mut destination, Some(2), Some(2), Some(3)),
            Ok(2)
        );
        assert_eq!(destination, Some(numbers(5, 0, &[9, 9, 2, 3, 9])));
    }

    #[test]
    fn acopy_writes_the_part_that_fits_a_short_destination() {
        let source = numbers(3, 0, &[1, 2, 3]);
        let mut destination = Some(numbers(2, 0, &[7, 8]));
        assert_eq!(
            acopy(&source, &mut destination, None, Some(-1), None),
            Err(ArrayError::SubscriptOutOfRange)
        );
        assert_eq!(destination, Some(numbers(2, 0, &[1, 2])));
    }

    #[test]
    fn acopy_within_handles_overlapping_ranges_in_both_directions() {
        let mut array = numbers(5, 0, &[1, 2, 3, 4, 5]);
        assert_eq!(acopy_within(&mut array, Some(1), Some(4), Some(2)), Ok(4));
        assert_eq!(array, numbers(5, 0, &[1, 1, 2, 3, 4]));
        assert_eq!(acopy_within(&mut array, Some(2), Some(-1), Some(1)), Ok(4));
        assert_eq!(array, numbers(5, 0, &[1, 2, 3, 4, 4]));
    }

    #[test]
    fn adel_shifts_vector_elements_and_clears_tail() {
        let mut array = numbers(4, 0, &[1, 2, 3, 4]);
        assert_eq!(adel(&mut array, 2, None), Ok(1));
        assert_eq!(
            array.elements,
            [1_u32.into(), 3_u32.into(), 4_u32.into(), FALSE]
        );
        assert_eq!(alen(&array, None), Ok(4));
    }

    #[test]
    fn adel_shifts_whole_rows_and_clears_last_row() {
        let mut array = numbers(3, 2, &[1, 2, 3, 4, 5, 6]);
        assert_eq!(adel(&mut array, 1, None), Ok(1));
        assert_eq!(
            array.elements,
            [
                3_u32.into(),
                4_u32.into(),
                5_u32.into(),
                6_u32.into(),
                FALSE,
                FALSE
            ]
        );
    }

    #[test]
    fn adel_shifts_columns_and_clears_last_column() {
        let mut array = numbers(2, 3, &[1, 2, 3, 4, 5, 6]);
        assert_eq!(adel(&mut array, 2, Some(2)), Ok(1));
        assert_eq!(
            array.elements,
            [
                1_u32.into(),
                3_u32.into(),
                FALSE,
                4_u32.into(),
                6_u32.into(),
                FALSE
            ]
        );
    }

    #[test]
    fn ains_shifts_vector_elements_and_drops_tail() {
        let mut array = numbers(4, 0, &[1, 2, 3, 4]);
        assert_eq!(ains(&mut array, 2, None), Ok(1));
        assert_eq!(
            array.elements,
            [1_u32.into(), FALSE, 2_u32.into(), 3_u32.into()]
        );
    }

    #[test]
    fn ains_inserts_false_row_and_drops_last_row() {
        let mut array = numbers(3, 2, &[1, 2, 3, 4, 5, 6]);
        assert_eq!(ains(&mut array, 2, Some(1)), Ok(1));
        assert_eq!(
            array.elements,
            [
                1_u32.into(),
                2_u32.into(),
                FALSE,
                FALSE,
                3_u32.into(),
                4_u32.into()
            ]
        );
    }

    #[test]
    fn ains_inserts_false_column_and_drops_last_column() {
        let mut array = numbers(2, 3, &[1, 2, 3, 4, 5, 6]);
        assert_eq!(ains(&mut array, 2, Some(2)), Ok(1));
        assert_eq!(
            array.elements,
            [
                1_u32.into(),
                FALSE,
                2_u32.into(),
                4_u32.into(),
                FALSE,
                5_u32.into()
            ]
        );
    }

    #[test]
    fn ains_and_adel_validate_axis_and_index() {
        let mut array = numbers(2, 0, &[1, 2]);
        assert_eq!(
            ains(&mut array, 1, Some(2)),
            Err(ArrayError::InvalidSubscript)
        );
        assert_eq!(
            adel(&mut array, 2, Some(3)),
            Err(ArrayError::InvalidArgument)
        );
        assert_eq!(
            ains(&mut array, 3, None),
            Err(ArrayError::SubscriptOutOfRange)
        );
        assert_eq!(array, numbers(2, 0, &[1, 2]));
    }

    #[test]
    fn alines_handles_all_default_line_endings() {
        assert_lines(
            "one\r\ntwo\n\rthree\nfour\rfive",
            None,
            &[],
            &["one", "two", "three", "four", "five"],
        );
    }

    #[test]
    fn alines_default_trims_spaces_and_zero_flags_preserve_them() {
        assert_lines("  one  ,\ttwo\t ", None, &[","], &["one", "\ttwo\t"]);
        assert_lines("  one  , two ", Some(0), &[","], &["  one  ", " two "]);
    }

    #[test]
    fn alines_only_uses_explicit_delimiters_when_supplied() {
        assert_lines(
            "one\ntwo<=>three|four",
            Some(0),
            &["<=>", "|"],
            &["one\ntwo", "three", "four"],
        );
    }

    #[test]
    fn alines_can_include_trailing_empty_elements() {
        assert_lines(",two,,", Some(0), &[","], &["", "two", ""]);
        assert_lines(",two,,", Some(2), &[","], &["", "two", "", ""]);
    }

    #[test]
    fn alines_removes_empty_elements_after_trimming() {
        assert_lines(" ,one,,   ,two,", Some(7), &[","], &["one", "two"]);
        assert_lines(" ,,,", Some(5), &[","], &[]);
    }

    #[test]
    fn alines_can_match_delimiters_case_insensitively() {
        assert_lines(
            "redÉnDgreenend",
            Some(10),
            &["énd", "END"],
            &["red", "green", ""],
        );
        assert_lines("redÉnDgreenend", Some(0), &["énd", "end"], &["redÉnDgreen"]);
    }

    #[test]
    fn alines_can_include_the_original_delimiter() {
        assert_lines(" one  STOP two", Some(25), &["stop"], &["oneSTOP", "two"]);
    }

    #[test]
    fn alines_returns_one_empty_string_for_empty_or_null_input() {
        assert_lines("", Some(4), &[], &[""]);
        assert_eq!(alines(None, None, &[]), Ok(Some(strings(&[""]))));
    }

    #[test]
    fn alines_rejects_empty_and_excess_delimiters() {
        assert_eq!(
            alines("word", None, &[""]),
            Err(ArrayError::InvalidArgument)
        );
        assert_eq!(
            alines("word", None, &["a"; 24]),
            Err(ArrayError::InvalidArgument)
        );
    }

    #[test]
    fn afields_uses_all_eighteen_columns() {
        let fields = [
            FieldDescriptor {
                name: "ID",
                kind: "I",
                width: 4,
                validation_expression: "id > 0",
                validation_text: "Positive ID needed",
                default_expression: "1",
                autoincrement: Some(crate::dbf::Autoincrement {
                    next_value: 20,
                    step: 5,
                }),
                ..FieldDescriptor::default()
            },
            FieldDescriptor {
                name: "LABEL",
                kind: "V",
                width: 80,
                decimals: 0,
                nullable: true,
                no_code_page_translation: true,
                ..FieldDescriptor::default()
            },
        ];
        let table = TableDescriptor {
            validation_expression: "id > 1",
            validation_text: "ID starts at two",
            long_name: "Inventory",
            insert_trigger: "onInsert()",
            update_trigger: "onUpdate()",
            delete_trigger: "onDelete()",
            comment: "Current inventory",
        };
        let array = afields(&fields, table).unwrap().unwrap();
        assert_eq!((array.rows, array.cols), (2, 18));
        assert_eq!(
            &array.elements[..18],
            &[
                "ID".into(),
                "I".into(),
                4_u32.into(),
                0_u32.into(),
                FALSE,
                FALSE,
                "id > 0".into(),
                "Positive ID needed".into(),
                "1".into(),
                "id > 1".into(),
                "ID starts at two".into(),
                "Inventory".into(),
                "onInsert()".into(),
                "onUpdate()".into(),
                "onDelete()".into(),
                "Current inventory".into(),
                20_u32.into(),
                5_u32.into(),
            ]
        );
        assert_eq!(array.get_2d(2, 5), Ok(&TRUE));
        assert_eq!(array.get_2d(2, 6), Ok(&TRUE));
        assert_eq!(&array.elements[27..34], &[FALSE; 7]);
        assert_eq!(array.get_2d(2, 17), Ok(&0_u32.into()));
        assert_eq!(array.get_2d(2, 18), Ok(&0_u32.into()));
    }

    #[test]
    fn aused_lists_aliases_in_reverse_open_order() {
        let areas = [
            WorkAreaDescriptor {
                alias: "SOURCE",
                number: 9,
            },
            WorkAreaDescriptor {
                alias: "RESULT",
                number: 2,
            },
        ];
        let array = aused(&areas).unwrap().unwrap();
        assert_eq!((array.rows, array.cols), (2, 2));
        assert_eq!(
            array.elements,
            ["RESULT".into(), 2_u32.into(), "SOURCE".into(), 9_u32.into()]
        );
    }

    #[test]
    fn adir_uses_native_column_types_including_date() {
        let time_stamp = *b"20261129";
        let entries = [FileDescriptor {
            name: "DATA.DBF",
            size: 500,
            modified_date: time_stamp,
            modified_time: "05:23:00",
            attributes: "AR",
        }];
        let array = adir(&entries).unwrap().unwrap();
        assert_eq!((array.rows, array.cols), (1, 5));
        assert_eq!(
            array.elements,
            [
                "DATA.DBF".into(),
                500_u32.into(),
                ArrayValue::Date(time_stamp),
                "05:23:00".into(),
                "AR".into()
            ]
        );
    }

    #[test]
    fn empty_metadata_slices_produce_no_array() {
        assert_eq!(afields(&[], TableDescriptor::default()), Ok(None));
        assert_eq!(adir(&[]), Ok(None));
        assert_eq!(aused(&[]), Ok(None));
        assert_eq!(amembers(&[], MemberContents::Typed), Ok(None));
    }

    fn test_members() -> [MemberDescriptor<'static>; 4] {
        let member = |name, kind| MemberDescriptor {
            name,
            kind,
            invocation: "",
            signature: "",
            help: "",
        };
        [
            member("Title", MemberKind::Property),
            member("Click", MemberKind::Event),
            member("Refresh", MemberKind::Method),
            member("TitleBox", MemberKind::Object),
        ]
    }

    #[test]
    fn amembers_properties_and_child_objects_are_one_dimensional() {
        let members = test_members();
        assert_eq!(
            amembers(&members, MemberContents::default()),
            Ok(Some(strings(&["Title"])))
        );
        assert_eq!(
            amembers(&members, MemberContents::ChildObjects),
            Ok(Some(strings(&["TitleBox"])))
        );
        assert_eq!(
            amembers(&members[..1], MemberContents::ChildObjects),
            Ok(None)
        );
    }

    #[test]
    fn amembers_typed_array_pairs_each_name_with_its_member_kind() {
        let array = amembers(&test_members(), MemberContents::Typed)
            .unwrap()
            .unwrap();
        assert_eq!((array.rows, array.cols), (4, 2));
        assert_eq!(
            array.elements,
            [
                "Title", "Property", "Click", "Event", "Refresh", "Method", "TitleBox", "Object"
            ]
            .map(ArrayValue::from)
        );
    }

    #[test]
    fn amembers_signature_array_contains_invocation_signature_and_help() {
        let members = [MemberDescriptor {
            name: "Title",
            kind: MemberKind::Property,
            invocation: "PROPERTYGET",
            signature: "Title() AS String",
            help: "Window title",
        }];
        let array = amembers(&members, MemberContents::Signatures)
            .unwrap()
            .unwrap();
        assert_eq!((array.rows, array.cols), (1, 4));
        assert_eq!(
            array.elements,
            ["Title", "PROPERTYGET", "Title() AS String", "Window title"].map(ArrayValue::from)
        );
    }

    #[test]
    fn aerror_absent_error_produces_no_array() {
        assert_eq!(aerror(None), Ok(None));
    }

    #[test]
    fn aerror_foxpro_errors_have_null_for_absent_details() {
        let array = aerror(Some(ErrorDescriptor::FoxPro {
            code: 31,
            message: "Invalid subscript reference.",
            parameter: None,
            work_area: None,
            trigger: None,
        }))
        .unwrap()
        .unwrap();
        assert_eq!((array.rows, array.cols), (1, 7));
        let null = ArrayValue::Null;
        assert_eq!(
            array.elements,
            [
                31_u32.into(),
                "Invalid subscript reference.".into(),
                null.clone(),
                null.clone(),
                null.clone(),
                null.clone(),
                null
            ]
        );
    }

    #[test]
    fn aerror_trigger_error_has_parameter_work_area_and_trigger_code() {
        let array = aerror(Some(ErrorDescriptor::FoxPro {
            code: 1539,
            message: "Trigger failed.",
            parameter: Some("Inventory"),
            work_area: Some(8),
            trigger: Some(TriggerFailure::Update),
        }))
        .unwrap()
        .unwrap();
        assert_eq!(array.get_2d(1, 3), Ok(&"Inventory".into()));
        assert_eq!(array.get_2d(1, 4), Ok(&8_u32.into()));
        assert_eq!(array.get_2d(1, 5), Ok(&2_u32.into()));
    }

    #[test]
    fn aerror_ole_uses_application_help_and_exception_columns() {
        let array = aerror(Some(ErrorDescriptor::Ole {
            code: 1429,
            message: "OLE error.",
            ole_message: "Device unavailable.",
            application: "Test Host",
            help_file: Some("host.chm"),
            help_context: None,
            exception: -17,
        }))
        .unwrap()
        .unwrap();
        assert_eq!((array.rows, array.cols), (1, 7));
        assert_eq!(
            array.elements,
            [
                1429_u32.into(),
                "OLE error.".into(),
                "Device unavailable.".into(),
                "Test Host".into(),
                "host.chm".into(),
                ArrayValue::Null,
                (-17.0).into()
            ]
        );
    }

    #[test]
    fn aerror_odbc_keeps_one_row_per_driver_error() {
        let diagnostics = [
            OdbcError {
                message: "Connection failed",
                sql_state: "08001",
                native_code: 15,
            },
            OdbcError {
                message: "Timeout",
                sql_state: "HYT00",
                native_code: 16,
            },
        ];
        let array = aerror(Some(ErrorDescriptor::Odbc {
            message: "Connectivity error.",
            connection: 3,
            diagnostics: &diagnostics,
        }))
        .unwrap()
        .unwrap();
        assert_eq!((array.rows, array.cols), (2, 7));
        assert_eq!(
            &array.elements[7..],
            &[
                1526_u32.into(),
                "Connectivity error.".into(),
                "Timeout".into(),
                "HYT00".into(),
                16_u32.into(),
                3_u32.into(),
                ArrayValue::Null
            ]
        );
    }
}
