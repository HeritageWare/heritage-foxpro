//! Visual FoxPro 9.0 SP2 string built-ins, derived from the published
//! [VFP Help] and [Hacker's Guide], with synthetic tests.
//!
//! Character values use the runtime's Windows-1252 byte projection. This
//! dispatcher uses the default English comparison, formatting and memo
//! settings. It has no session state for SET commands or `_MLINE`.
//!
//! [VFP Help]: https://www.vfphelp.com/vfp9/index.htm
//! [Hacker's Guide]: https://hackfox.github.io/section4/

use std::borrow::Cow;
use std::collections::HashMap;
use std::ops::Range;

use crate::text::{CodePage, decode_windows_1252, encode_windows_1252};

use super::super::numeric_prefix;

const MAX_STRING_LEN: usize = 16_777_184;
const MEMO_WIDTH: usize = 50;
const WORD_DELIMITERS: &str = " \t\r\n";

/// Scalar values accepted by the string dispatcher.
#[derive(Clone, Debug, PartialEq)]
pub enum StdVal {
    /// Each scalar represents a Windows-1252 byte, including embedded NULs.
    Character(String),
    Varbinary(Vec<u8>),
    Number(f64),
    /// The signed number of ten-thousandths in a currency value.
    Currency(i64),
    /// Eight ASCII digits in YYYYMMDD order, or eight spaces for an empty date.
    Date([u8; 8]),
    Logical(bool),
    Null,
}

type EvalResult = Result<StdVal, String>;

pub(in crate::runtime::prg) fn arity(name: &str) -> Option<(usize, usize)> {
    Some(match name {
        "ALLTRIM" | "LTRIM" | "RTRIM" | "TRIM" => (1, 25),
        "PADL" | "PADR" | "PADC" | "SUBSTR" | "AT" | "ATC" | "RAT" | "GETWORDNUM" | "MLINE" => {
            (2, 3)
        }
        "SPACE" | "LEN" | "LENC" | "UPPER" | "LOWER" | "PROPER" | "VAL" | "ASC" | "CHR"
        | "ISALPHA" | "ISDIGIT" | "ISLOWER" | "ISUPPER" | "MEMLINES" | "SOUNDEX" | "JUSTFNAME"
        | "JUSTPATH" | "JUSTEXT" | "JUSTSTEM" | "JUSTDRIVE" | "ADDBS" => (1, 1),
        "REPLICATE" | "LEFT" | "RIGHT" | "ATLINE" | "ATCLINE" | "OCCURS" | "LIKE"
        | "DIFFERENCE" | "FORCEEXT" | "FORCEPATH" | "DEFAULTEXT" => (2, 2),
        "STUFF" => (4, 4),
        "INLIST" => (2, 26),
        "STRTRAN" => (2, 6),
        "CHRTRAN" => (3, 3),
        "TRANSFORM" | "GETWORDCOUNT" => (1, 2),
        "STR" => (1, 3),
        "STRCONV" => (2, 4),
        "STREXTRACT" => (2, 5),
        _ => return None,
    })
}

/// Evaluate a built-in by its uppercase name. An unknown name returns `None`.
pub fn eval_string_function(name_upper: &str, args: &[StdVal]) -> Option<Result<StdVal, String>> {
    eval_with_memo_width(name_upper, args, MEMO_WIDTH)
}

pub(in crate::runtime::prg) fn eval_with_memo_width(
    name_upper: &str,
    args: &[StdVal],
    memo_width: usize,
) -> Option<Result<StdVal, String>> {
    let (min, max) = arity(name_upper)?;
    let memo_width = memo_width.max(1);
    Some(
        if !(min..=max).contains(&args.len()) {
            Err("wrong number of arguments".into())
        } else if name_upper == "INLIST" {
            inlist(args)
        } else if args.contains(&StdVal::Null) {
            Ok(StdVal::Null)
        } else if name_upper != "TRANSFORM"
            && args
                .iter()
                .any(|value| matches!(value, StdVal::Varbinary(_)))
        {
            evaluate_binary(name_upper, args, memo_width)
        } else {
            evaluate(name_upper, Args(args), memo_width)
        }
        .map_err(|error| format!("{name_upper}: {error}")),
    )
}

struct Args<'a>(&'a [StdVal]);

impl<'a> Args<'a> {
    fn text(&self, index: usize) -> Result<&'a str, String> {
        match &self.0[index] {
            StdVal::Character(text) => Ok(text),
            _ => Err(format!("argument {} must be character", index + 1)),
        }
    }

    fn text_or(&self, index: usize, default: &'a str) -> Result<&'a str, String> {
        if index < self.0.len() {
            self.text(index)
        } else {
            Ok(default)
        }
    }

    fn number(&self, index: usize) -> Result<f64, String> {
        match self.0[index] {
            StdVal::Number(number) if number.is_finite() => Ok(number),
            StdVal::Currency(scaled) => Ok(scaled as f64 / 10_000.0),
            _ => Err(format!("argument {} must be a finite number", index + 1)),
        }
    }

    fn int(&self, index: usize) -> Result<i64, String> {
        Ok(self.number(index)? as i64)
    }

    fn int_or(&self, index: usize, default: i64) -> Result<i64, String> {
        if index < self.0.len() {
            self.int(index)
        } else {
            Ok(default)
        }
    }
}

fn character(text: impl Into<String>) -> EvalResult {
    Ok(StdVal::Character(text.into()))
}

fn numeric(value: usize) -> EvalResult {
    Ok(StdVal::Number(value as f64))
}

fn logical(value: bool) -> EvalResult {
    Ok(StdVal::Logical(value))
}

fn byte_offset(text: &str, characters: usize) -> usize {
    text.char_indices()
        .nth(characters)
        .map_or(text.len(), |(offset, _)| offset)
}

fn count(value: i64) -> usize {
    usize::try_from(value.max(0)).unwrap_or(usize::MAX)
}

fn ordinal(value: i64) -> Option<usize> {
    (value > 0).then(|| count(value - 1))
}

fn check_size(characters: usize) -> Result<(), String> {
    if characters > MAX_STRING_LEN {
        return Err("result exceeds the character string limit".into());
    }
    Ok(())
}

fn evaluate(name: &str, args: Args<'_>, memo_width: usize) -> EvalResult {
    match name {
        "ALLTRIM" | "LTRIM" | "RTRIM" | "TRIM" => trim(name, &args),
        "PADL" | "PADR" | "PADC" => pad(name, &args),
        "SPACE" => {
            let length = count(args.int(0)?);
            check_size(length)?;
            character(" ".repeat(length))
        }
        "REPLICATE" => {
            let text = args.text(0)?;
            let times = count(args.int(1)?);
            if text.is_empty() {
                return character("");
            }
            check_size(text.chars().count().saturating_mul(times))?;
            character(text.repeat(times))
        }
        "LEFT" | "RIGHT" | "SUBSTR" | "STUFF" => slice(name, &args),
        "LEN" | "LENC" => numeric(args.text(0)?.chars().count()),
        "AT" | "ATC" | "RAT" | "OCCURS" | "ATLINE" | "ATCLINE" => search(name, &args, memo_width),
        "LIKE" => logical(wildcard(args.text(0)?, args.text(1)?)),
        "STRTRAN" => replace(&args),
        "CHRTRAN" => translate(&args),
        "UPPER" => character(change_case(args.text(0)?, true)),
        "LOWER" => character(change_case(args.text(0)?, false)),
        "PROPER" => character(proper(args.text(0)?)),
        "STR" => number_to_string(&args),
        "VAL" => value_from_string(args.text(0)?),
        "TRANSFORM" => transform(&args),
        "ASC" => {
            let text = args.text(0)?;
            let bytes = encode_windows_1252(&text[..byte_offset(text, 1)])
                .ok_or("first character is outside Windows-1252")?;
            numeric(usize::from(
                *bytes.first().ok_or("expected a nonempty string")?,
            ))
        }
        "CHR" => {
            let value = args.number(0)?;
            if !(0.0..=255.0).contains(&value) || value.fract() != 0.0 {
                return Err("expected an integer from 0 to 255".into());
            }
            character(decode_windows_1252(&[value as u8]))
        }
        "STRCONV" => convert(&args),
        "ISALPHA" | "ISDIGIT" | "ISLOWER" | "ISUPPER" => {
            logical(args.text(0)?.chars().next().is_some_and(|ch| match name {
                "ISALPHA" => ch.is_alphabetic(),
                "ISDIGIT" => ch.is_ascii_digit(),
                "ISLOWER" => ch.is_lowercase(),
                _ => ch.is_uppercase(),
            }))
        }
        "GETWORDCOUNT" | "GETWORDNUM" => {
            let indexed = name == "GETWORDNUM";
            let delimiters = args.text_or(if indexed { 2 } else { 1 }, WORD_DELIMITERS)?;
            let mut words = args
                .text(0)?
                .split(|ch| delimiters.contains(ch))
                .filter(|word| !word.is_empty());
            if indexed {
                character(
                    ordinal(args.int(1)?)
                        .and_then(|n| words.nth(n))
                        .unwrap_or(""),
                )
            } else {
                numeric(words.count())
            }
        }
        "STREXTRACT" => extract(&args),
        "MLINE" => {
            let text = args.text(0)?;
            let offset = byte_offset(text, count(args.int_or(2, 0)?));
            let mut lines = memo_lines(&text[offset..], memo_width);
            character(
                ordinal(args.int(1)?)
                    .and_then(|n| lines.nth(n))
                    .unwrap_or(""),
            )
        }
        "MEMLINES" => numeric(memo_lines(args.text(0)?, memo_width).count()),
        "SOUNDEX" => character(String::from_iter(soundex(args.text(0)?))),
        "DIFFERENCE" => numeric(
            soundex(args.text(0)?)
                .into_iter()
                .zip(soundex(args.text(1)?))
                .filter(|(left, right)| left == right)
                .count(),
        ),
        "JUSTFNAME" | "JUSTPATH" | "JUSTEXT" | "JUSTSTEM" | "JUSTDRIVE" | "FORCEEXT"
        | "FORCEPATH" | "ADDBS" | "DEFAULTEXT" => path_function(name, &args),
        _ => unreachable!("dispatcher validated the built-in name"),
    }
}

fn evaluate_binary(name: &str, args: &[StdVal], memo_width: usize) -> EvalResult {
    let binary_first = matches!(args[0], StdVal::Varbinary(_));
    let is_trim = matches!(name, "ALLTRIM" | "LTRIM" | "RTRIM" | "TRIM");
    let binary_arguments: &[usize] = match name {
        "STRTRAN" | "STREXTRACT" => &[0, 1, 2],
        "LEFT" | "RIGHT" | "SUBSTR" | "LEN" | "MLINE" => &[0],
        _ if is_trim && binary_first => &[0],
        _ => return Err("expected character input".into()),
    };
    let mut projected = args
        .iter()
        .enumerate()
        .map(|(index, value)| match value {
            StdVal::Varbinary(bytes)
                if binary_arguments.contains(&index) || is_trim && index >= 2 =>
            {
                character(decode_windows_1252(bytes))
            }
            StdVal::Varbinary(_) => Err(format!("argument {} cannot be varbinary", index + 1)),
            value => Ok(value.clone()),
        })
        .collect::<Result<Vec<_>, _>>()?;
    if is_trim && args.len() < 3 {
        if args.len() == 1 {
            projected.push(StdVal::Number(0.0));
        }
        projected.push(StdVal::Character("\0".into()));
    }
    let result = evaluate(name, Args(&projected), memo_width)?;
    match result {
        StdVal::Character(text) if binary_first => {
            let bytes = encode_windows_1252(&text).ok_or("result is outside Windows-1252")?;
            Ok(StdVal::Varbinary(bytes))
        }
        result => Ok(result),
    }
}

fn change_character_case(ch: char, upper: bool) -> char {
    if upper {
        let mut uppercase = ch.to_uppercase();
        let mapped = uppercase.next().unwrap_or(ch);
        // Windows-1252 casing cannot expand a character or introduce a byte
        // that the current code page cannot represent.
        if uppercase.next().is_some() || matches!(ch, 'µ' | 'ƒ') {
            ch
        } else {
            mapped
        }
    } else {
        ch.to_lowercase().next().unwrap_or(ch)
    }
}

fn change_case(text: &str, upper: bool) -> String {
    text.chars()
        .map(|ch| change_character_case(ch, upper))
        .collect()
}

fn proper(text: &str) -> String {
    let mut word_start = true;
    text.chars()
        .map(|ch| {
            let converted = change_character_case(ch, word_start);
            word_start = !ch.is_alphanumeric();
            converted
        })
        .collect()
}

fn folded(text: &str, insensitive: bool) -> Cow<'_, str> {
    if insensitive {
        Cow::Owned(change_case(text, true))
    } else {
        Cow::Borrowed(text)
    }
}

fn trim(name: &str, args: &Args<'_>) -> EvalResult {
    let text = args.text(0)?;
    let flags = args.int_or(1, 0)?;
    if !(0..=1).contains(&flags) {
        return Err("trim flags must be 0 or 1".into());
    }
    let left = matches!(name, "LTRIM" | "ALLTRIM");
    let right = name != "LTRIM";
    let insensitive = flags == 1;
    let tokens = (2..args.0.len())
        .map(|index| {
            let token = args.text(index)?;
            Ok((folded(token, insensitive), token.chars().count()))
        })
        .collect::<Result<Vec<_>, String>>()?;
    if tokens.is_empty() {
        let text = if left {
            text.trim_start_matches(' ')
        } else {
            text
        };
        return character(if right {
            text.trim_end_matches(' ')
        } else {
            text
        });
    }

    let folded_text = folded(text, insensitive);
    let mut remaining = folded_text.as_ref();
    let mut start = 0;
    if left {
        while let Some((rest, length)) =
            tokens
                .iter()
                .filter(|(_, length)| *length != 0)
                .find_map(|(token, length)| {
                    remaining
                        .strip_prefix(token.as_ref())
                        .map(|rest| (rest, length))
                })
        {
            remaining = rest;
            start += length;
        }
    }
    if right {
        while let Some(rest) = tokens
            .iter()
            .filter(|(_, length)| *length != 0)
            .find_map(|(token, _)| remaining.strip_suffix(token.as_ref()))
        {
            remaining = rest;
        }
    }
    let text = &text[byte_offset(text, start)..];
    let end = if insensitive {
        byte_offset(text, remaining.chars().count())
    } else {
        remaining.len()
    };
    character(&text[..end])
}

fn pad(name: &str, args: &Args<'_>) -> EvalResult {
    let text = match &args.0[0] {
        StdVal::Character(text) => Cow::Borrowed(text.as_str()),
        StdVal::Number(value) if value.is_finite() => Cow::Owned(value.to_string()),
        StdVal::Currency(value) => Cow::Owned(currency_text(*value)),
        StdVal::Date(date) => Cow::Owned(date_text(date, false)?),
        _ => return Err("argument 1 must be character, numeric or date".into()),
    };
    let length = count(args.int(1)?);
    let mut pattern = args.text_or(2, " ")?;
    if pattern.is_empty() {
        pattern = " ";
    }
    check_size(length)?;
    let padding = length.saturating_sub(text.chars().count());
    if padding == 0 {
        return character(&text[..byte_offset(&text, length)]);
    }
    let left = match name {
        "PADL" => padding,
        "PADC" => padding / 2,
        _ => 0,
    };
    let mut output = String::with_capacity(length);
    output.extend(pattern.chars().cycle().take(left));
    output.push_str(&text);
    output.extend(pattern.chars().cycle().take(padding - left));
    character(output)
}

fn slice(name: &str, args: &Args<'_>) -> EvalResult {
    let text = args.text(0)?;
    let position = args.int(1)?;
    let limit = count(position);
    match name {
        "LEFT" => character(&text[..byte_offset(text, limit)]),
        "RIGHT" => {
            let start = text.chars().count().saturating_sub(limit);
            character(&text[byte_offset(text, start)..])
        }
        "SUBSTR" | "STUFF" => {
            let start = ordinal(position).ok_or("starting position must be positive")?;
            let start = byte_offset(text, start);
            let length = args.int_or(2, i64::MAX)?;
            let end = start + byte_offset(&text[start..], count(length));
            if name == "SUBSTR" {
                return character(&text[start..end]);
            }
            let replacement = args.text(3)?;
            if length < 0 {
                return Err("replacement length must be nonnegative".into());
            }
            check_size(
                text[..start].chars().count()
                    + replacement.chars().count()
                    + text[end..].chars().count(),
            )?;
            character([&text[..start], replacement, &text[end..]].concat())
        }
        _ => unreachable!("invalid slicing function"),
    }
}

fn search(name: &str, args: &Args<'_>, memo_width: usize) -> EvalResult {
    let insensitive = matches!(name, "ATC" | "ATCLINE");
    let needle = folded(args.text(0)?, insensitive);
    let text = args.text(1)?;
    let occurrence = ordinal(args.int_or(2, 1)?);
    if needle.is_empty() {
        return numeric(0);
    }

    if matches!(name, "ATLINE" | "ATCLINE") {
        return numeric(
            memo_lines(text, memo_width)
                .position(|line| folded(line, insensitive).contains(needle.as_ref()))
                .map_or(0, |line| line + 1),
        );
    }
    let haystack = folded(text, insensitive);
    let needle = needle.as_ref();
    if name == "OCCURS" {
        return numeric(haystack.matches(needle).count());
    }
    let position = occurrence.and_then(|n| {
        if name == "RAT" {
            haystack.rmatch_indices(needle).nth(n)
        } else {
            haystack.match_indices(needle).nth(n)
        }
    });
    numeric(position.map_or(0, |(offset, _)| haystack[..offset].chars().count() + 1))
}

fn wildcard(mut pattern: &str, mut text: &str) -> bool {
    let mut retry = None;
    while let Some(input) = text.chars().next() {
        if let Some(rest) = pattern.strip_prefix('*') {
            pattern = rest.trim_start_matches('*');
            if pattern.is_empty() {
                return true;
            }
            retry = Some((pattern, text));
        } else if let Some(token) = pattern
            .chars()
            .next()
            .filter(|token| *token == '?' || *token == input)
        {
            pattern = &pattern[token.len_utf8()..];
            text = &text[input.len_utf8()..];
        } else if let Some((suffix, previous)) = retry {
            text = &previous[byte_offset(previous, 1)..];
            pattern = suffix;
            retry = Some((suffix, text));
        } else {
            return false;
        }
    }
    pattern.trim_start_matches('*').is_empty()
}

fn inlist(args: &[StdVal]) -> EvalResult {
    if args[0] == StdVal::Null {
        return Ok(StdVal::Null);
    }
    let mut found = false;
    let mut null = false;
    for value in &args[1..] {
        found |= match (&args[0], value) {
            (_, StdVal::Null) => {
                null = true;
                false
            }
            (StdVal::Character(left), StdVal::Character(right)) => left == right,
            (StdVal::Varbinary(left), StdVal::Varbinary(right)) => left == right,
            (StdVal::Logical(left), StdVal::Logical(right)) => left == right,
            (StdVal::Date(left), StdVal::Date(right)) => left == right,
            (StdVal::Number(left), StdVal::Number(right)) => left == right,
            (StdVal::Currency(left), StdVal::Currency(right)) => left == right,
            (StdVal::Number(number), StdVal::Currency(scaled))
            | (StdVal::Currency(scaled), StdVal::Number(number)) => {
                *number == *scaled as f64 / 10_000.0
            }
            _ => return Err("list elements must have compatible types".into()),
        };
    }
    if null && !found {
        return Ok(StdVal::Null);
    }
    logical(found)
}

/// Match an optionally folded copy while reporting byte ranges in the original.
fn match_ranges<'a>(
    text: &'a str,
    haystack: &'a str,
    needle: &'a str,
    insensitive: bool,
) -> impl Iterator<Item = Range<usize>> + 'a {
    let mut last_folded = 0;
    let mut last_original = 0;
    haystack.match_indices(needle).map(move |(start, matched)| {
        let end = start + matched.len();
        if !insensitive {
            return start..end;
        }
        let original_start = last_original
            + byte_offset(
                &text[last_original..],
                haystack[last_folded..start].chars().count(),
            );
        let original_end =
            original_start + byte_offset(&text[original_start..], matched.chars().count());
        last_folded = end;
        last_original = original_end;
        original_start..original_end
    })
}

fn replace(args: &Args<'_>) -> EvalResult {
    let text = args.text(0)?;
    let needle = args.text(1)?;
    let replacement = args.text_or(2, "")?;
    let first = args.int_or(3, -1)?;
    let amount = args.int_or(4, -1)?;
    let flags = args.int_or(5, -1)?;
    if !(-1..=3).contains(&flags) {
        return Err("replacement flags must be between -1 and 3".into());
    }
    if first < -1 || amount < -1 {
        return Err("invalid replacement occurrence or count".into());
    }
    if needle.is_empty() || first == 0 || amount == 0 {
        return character(text);
    }
    let insensitive = flags > 0 && flags & 1 != 0;
    let match_case = flags >= 2;
    let skipped = count(first.max(1) - 1);
    let limit = if amount == -1 {
        usize::MAX
    } else {
        count(amount)
    };
    let haystack = folded(text, insensitive);
    let needle = folded(needle, insensitive);
    let replacement_length = replacement.chars().count();
    let matched_length = needle.chars().count();
    let mut result_length = text.chars().count();
    let mut output = String::new();
    let mut copied = 0;
    for range in match_ranges(text, &haystack, &needle, insensitive)
        .skip(skipped)
        .take(limit)
    {
        result_length = (result_length - matched_length).saturating_add(replacement_length);
        if replacement_length > matched_length {
            check_size(result_length)?;
        }
        output.push_str(&text[copied..range.start]);
        if match_case {
            let found = &text[range.clone()];
            if found.chars().any(char::is_uppercase) && found.chars().all(|ch| !ch.is_lowercase()) {
                output.push_str(&change_case(replacement, true));
            } else if found.chars().any(char::is_lowercase)
                && found.chars().all(|ch| !ch.is_uppercase())
            {
                output.push_str(&change_case(replacement, false));
            } else if found.chars().any(char::is_alphabetic) && proper(found) == found {
                output.push_str(&proper(replacement));
            } else {
                output.push_str(replacement);
            }
        } else {
            output.push_str(replacement);
        }
        copied = range.end;
    }
    output.push_str(&text[copied..]);
    character(output)
}

fn translate(args: &Args<'_>) -> EvalResult {
    let text = args.text(0)?;
    let mut mapping = HashMap::new();
    let mut replacements = args.text(2)?.chars();
    for ch in args.text(1)?.chars() {
        let substitute = replacements.next();
        mapping.entry(ch).or_insert(substitute);
    }
    character(
        text.chars()
            .filter_map(|ch| mapping.get(&ch).copied().unwrap_or(Some(ch)))
            .collect::<String>(),
    )
}

fn extract(args: &Args<'_>) -> EvalResult {
    let text = args.text(0)?;
    let begin = args.text(1)?;
    let end = args.text_or(2, "")?;
    let occurrence = ordinal(args.int_or(3, 1)?);
    let flags = args.int_or(4, 0)?;
    if !(0..=7).contains(&flags) {
        return Err("extraction flags must be between 0 and 7".into());
    }
    let Some(occurrence) = occurrence else {
        return character("");
    };
    let insensitive = flags & 1 != 0;
    let include = flags & 4 != 0;
    let haystack = folded(text, insensitive);
    let start = if begin.is_empty() {
        0..0
    } else {
        let begin = folded(begin, insensitive);
        let Some(range) = match_ranges(text, &haystack, &begin, insensitive).nth(occurrence) else {
            return character("");
        };
        range
    };
    let remaining = &text[start.end..];
    let end_position = if end.is_empty() {
        text.len()
    } else {
        let haystack = folded(remaining, insensitive);
        let end = folded(end, insensitive);
        match match_ranges(remaining, &haystack, &end, insensitive).next() {
            Some(range) => start.end + if include { range.end } else { range.start },
            None if flags & 2 != 0 => text.len(),
            None => return character(""),
        }
    };
    character(&text[if include { start.start } else { start.end }..end_position])
}

fn memo_lines(mut remaining: &str, width: usize) -> impl Iterator<Item = &str> {
    std::iter::from_fn(move || {
        if remaining.is_empty() {
            return None;
        }
        // A hard break takes precedence within the current memo width.
        // A bare LF is content. CRLF is a single break.
        let limit = byte_offset(remaining, width);
        let head = &remaining[..limit];
        let (line_end, next) = if let Some(cr) = head.find('\r') {
            (
                cr,
                cr + 1 + usize::from(remaining[cr + 1..].starts_with('\n')),
            )
        } else if let Some(after_cr) = remaining[limit..].strip_prefix('\r') {
            (limit, limit + 1 + usize::from(after_cr.starts_with('\n')))
        } else if limit == remaining.len() {
            (limit, limit)
        } else if remaining[limit..].starts_with(' ') {
            (limit, limit + 1)
        } else if let Some(space) = head.rfind(' ').filter(|&space| space != 0) {
            (space, space + 1)
        } else {
            (limit, limit)
        };
        let line = remaining[..line_end].trim_end_matches(' ');
        remaining = &remaining[next..];
        Some(line)
    })
}

fn soundex(text: &str) -> [char; 4] {
    fn digit(ch: char) -> char {
        match ch {
            'B' | 'F' | 'P' | 'V' => '1',
            'C' | 'G' | 'J' | 'K' | 'Q' | 'S' | 'X' | 'Z' => '2',
            'D' | 'T' => '3',
            'L' => '4',
            'M' | 'N' => '5',
            'R' => '6',
            _ => '0',
        }
    }

    let mut letters = text
        .chars()
        .filter(char::is_ascii_alphabetic)
        .map(|ch| ch.to_ascii_uppercase());
    let Some(first) = letters.next() else {
        return ['0'; 4];
    };
    let mut result = [first, '0', '0', '0'];
    let mut previous = digit(first);
    let mut position = 1;
    for letter in letters {
        if matches!(letter, 'H' | 'W') {
            continue;
        }
        let digit = digit(letter);
        if digit != '0' && digit != previous {
            result[position] = digit;
            position += 1;
            if position == result.len() {
                break;
            }
        }
        previous = digit;
    }
    result
}

fn number_to_string(args: &Args<'_>) -> EvalResult {
    let number = args.number(0)?;
    let width = args.int_or(1, 10)?.clamp(1, 237) as usize;
    let decimals = count(args.int_or(2, 0)?).min(18);
    let integer_len = format!("{:.0}", number.trunc()).len();
    if integer_len > width {
        return character(
            (width >= 7 && number.abs() >= 10_000_000_000.0)
                .then(|| scientific(number, Some(width)))
                .flatten()
                .unwrap_or_else(|| "*".repeat(width)),
        );
    }

    let mut precision = decimals.min(width.saturating_sub(integer_len + 1));
    loop {
        let value = decimal_text(number, precision);
        if value.len() <= width {
            return character(format!("{value:>width$}"));
        }
        if precision == 0 {
            return character("*".repeat(width));
        }
        precision -= 1;
    }
}

fn decimal_text(number: f64, precision: usize) -> String {
    let scale = 10_f64.powi(precision as i32);
    let scaled = number * scale;
    let rounded = if scaled.abs() < (1_u64 << 52) as f64 {
        scaled.round() / scale
    } else {
        number
    };
    format!("{rounded:.precision$}")
}

fn scientific(number: f64, width: Option<usize>) -> Option<String> {
    let raw = format!("{number:.15E}");
    let (mantissa, exponent) = raw.split_once('E')?;
    let exponent = exponent.parse::<i32>().ok()?;
    let exponent = format!("E{exponent:+}");
    let max_mantissa = match width {
        None => mantissa.trim_end_matches('0').trim_end_matches('.').len(),
        Some(width) => width.checked_sub(exponent.len() + 1)?,
    };
    if max_mantissa < 1 + usize::from(number.is_sign_negative()) {
        return None;
    }
    Some(format!(
        "{}{exponent}",
        &mantissa[..mantissa.len().min(max_mantissa)]
    ))
}

fn value_from_string(text: &str) -> EvalResult {
    let currency = text.starts_with('$');
    let text = if currency { &text[1..] } else { text }.trim_start_matches(' ');
    let sign = usize::from(text.starts_with(['+', '-']));
    let end = sign + numeric_prefix(&text.as_bytes()[sign..]);
    if currency {
        let value = currency_from_decimal(&text[sign..end], text.starts_with('-'))?;
        return Ok(StdVal::Currency(value));
    }
    let amount = if end == sign || &text[sign..end] == "." {
        0.0
    } else {
        text[..end]
            .parse::<f64>()
            .map_err(|_| "invalid numeric value")?
    };
    if !amount.is_finite() {
        return Err("numeric value is out of range".into());
    }
    Ok(StdVal::Number(amount))
}

fn currency_from_decimal(text: &str, negative: bool) -> Result<i64, String> {
    let (mantissa, exponent) = text.split_once(['E', 'e']).unwrap_or((text, "0"));
    let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let exponent = exponent.parse::<i64>().unwrap_or_else(|_| {
        if exponent.starts_with('-') {
            i64::MIN
        } else {
            i64::MAX
        }
    });
    let mut digits = whole.bytes().chain(fraction.bytes()).peekable();
    let mut places = exponent.saturating_add(whole.len() as i64 + 4);
    while digits.next_if_eq(&b'0').is_some() {
        places = places.saturating_sub(1);
    }
    if digits.peek().is_none() || places < 0 {
        return Ok(0);
    }
    if places > 19 {
        return Err("currency value is out of range".into());
    }
    let mut magnitude = 0_i128;
    for _ in 0..places {
        magnitude = magnitude * 10 + i128::from(digits.next().unwrap_or(b'0') - b'0');
    }
    if digits.next().is_some_and(|digit| digit >= b'5') {
        magnitude += 1;
    }
    i64::try_from(if negative { -magnitude } else { magnitude })
        .map_err(|_| "currency value is out of range".into())
}

fn currency_text(scaled: i64) -> String {
    let magnitude = scaled.unsigned_abs();
    let sign = if scaled < 0 { "-" } else { "" };
    format!("{sign}{}.{:04}", magnitude / 10_000, magnitude % 10_000)
}

fn date_text(date: &[u8; 8], british: bool) -> Result<String, String> {
    if date == b"        " {
        return Ok("  /  /  ".into());
    }
    if !date.iter().all(u8::is_ascii_digit) {
        return Err("date must contain eight digits or be empty".into());
    }
    let text = std::str::from_utf8(date).map_err(|error| error.to_string())?;
    let month = &text[4..6];
    let day = &text[6..8];
    let year = &text[2..4];
    if british {
        Ok(format!("{day}/{month}/{year}"))
    } else {
        Ok(format!("{month}/{day}/{year}"))
    }
}

fn transform(args: &Args<'_>) -> EvalResult {
    let format = args.text_or(1, "")?;
    let (codes, picture) = if let Some(rest) = format.strip_prefix('@') {
        rest.split_once(' ').unwrap_or((rest, ""))
    } else {
        ("", format)
    };
    let codes = codes.to_ascii_uppercase();

    match &args.0[0] {
        StdVal::Character(text) => {
            let text = if codes.contains('T') {
                text.trim_matches(' ')
            } else {
                text
            };
            let upper = codes.contains('!');
            if picture.is_empty() {
                return if upper {
                    character(change_case(text, true))
                } else {
                    character(text)
                };
            }
            let insert_literals = codes.contains('R');
            let mut source = text.chars();
            let mut output = String::new();
            for ch in picture.chars() {
                let slot = matches!(ch, 'A' | 'L' | 'N' | 'X' | 'Y' | '9' | '#' | '!');
                if slot {
                    let Some(mut value) = source.next() else {
                        break;
                    };
                    if ch == 'Y' {
                        value = match value {
                            'y' | 'Y' | 't' | 'T' => 'Y',
                            'n' | 'N' | 'f' | 'F' => 'N',
                            _ => value,
                        };
                    }
                    output.push(change_character_case(value, upper || ch == '!'));
                } else {
                    if !insert_literals && source.next().is_none() {
                        break;
                    }
                    output.push(ch);
                }
            }
            character(output)
        }
        StdVal::Varbinary(bytes) => {
            let width = picture
                .chars()
                .filter(|ch| matches!(ch, 'X' | '9' | '#'))
                .count();
            if width == 0 {
                check_size(bytes.len().saturating_mul(2))?;
                character(encode_hex(bytes))
            } else {
                let width = width.min(255);
                let mut result = encode_hex(&bytes[..bytes.len().min(width.div_ceil(2))]);
                result.truncate(width);
                character(result)
            }
        }
        StdVal::Number(_) | StdVal::Currency(_) => {
            let number = args.number(0)?;
            let is_currency = matches!(args.0[0], StdVal::Currency(_));
            if codes.contains('0') {
                if !(0.0..4_294_967_296.0).contains(&number) {
                    return Err("hexadecimal format requires a value from 0 to 4294967295".into());
                }
                return character(format!("0x{:08X}", number as u32));
            }
            if codes.contains('^') {
                return character(scientific(number, None).ok_or("invalid scientific format")?);
            }
            let mut result = if picture.is_empty() {
                match args.0[0] {
                    StdVal::Currency(scaled) => currency_text(scaled),
                    _ => number.to_string(),
                }
            } else {
                numeric_picture(number, picture, &codes)
            };
            if (picture.is_empty() && is_currency)
                || (codes.contains('$') && !picture.contains('$'))
            {
                result.insert(usize::from(result.starts_with('-')), '$');
            }
            if codes.contains('Z') && number == 0.0 {
                return character(" ".repeat(result.chars().count()));
            }
            if codes.contains('B') {
                result = result.trim_start_matches(' ').to_owned();
            }
            if codes.contains('C') && number > 0.0 {
                result.push_str(" CR");
            }
            if codes.contains('X') && number < 0.0 {
                result.push_str(" DB");
            }
            character(result)
        }
        StdVal::Date(date) => character(date_text(date, codes.contains('E'))?),
        StdVal::Logical(value) => character(match (picture.starts_with('Y'), value) {
            (true, true) => "Y",
            (true, false) => "N",
            (false, true) => ".T.",
            (false, false) => ".F.",
        }),
        StdVal::Null => Ok(StdVal::Null),
    }
}

fn numeric_picture(number: f64, picture: &str, codes: &str) -> String {
    let (int_mask, decimal_mask) = picture.split_once('.').unwrap_or((picture, ""));
    let integer_width = int_mask.chars().count();
    let places = decimal_mask.chars().count().min(18);
    let currency = int_mask.contains('$');
    let negative = number < 0.0;

    // If the whole part needs one more column, the decimal point
    // becomes that column and the fractional digits fill with zeroes.
    let format_integer = |digits: &str| {
        let mut integer = String::new();
        if negative {
            integer.push(if codes.contains('(') { '(' } else { '-' });
        }
        if currency {
            integer.push('$');
        }
        for (index, ch) in digits.chars().enumerate() {
            if int_mask.contains(',') && index != 0 && (digits.len() - index).is_multiple_of(3) {
                integer.push(',');
            }
            integer.push(ch);
        }
        integer
    };
    let rounded = decimal_text(number.abs(), places);
    let (digits, fraction) = rounded.split_once('.').unwrap_or((&rounded, ""));
    let mut integer = format_integer(digits);

    let extra_column = integer.len() == integer_width + 1 && places != 0 && negative;
    if extra_column {
        integer = format_integer(&decimal_text(number.abs(), 0));
    }
    if integer.len() > integer_width + usize::from(extra_column) {
        let mut overflow = "*".repeat(integer_width);
        if picture.contains('.') {
            overflow.push('.');
            overflow.push_str(&"*".repeat(places));
        }
        return overflow;
    }
    let padding = integer_width.saturating_sub(integer.len());
    if codes.contains('L') {
        let offset = usize::from(negative) + usize::from(currency);
        integer.insert_str(offset, &"0".repeat(padding));
    } else {
        integer.insert_str(0, &" ".repeat(padding));
    }
    if picture.contains('.') {
        integer.push('.');
        if extra_column {
            integer.push_str(&"0".repeat(places));
        } else {
            integer.push_str(fraction);
        }
    }
    if negative && codes.contains('(') {
        integer.push(')');
    }
    integer
}

fn convert(args: &Args<'_>) -> EvalResult {
    let text = args.text(0)?;
    let conversion = args.int(1)?;
    let regional_type = args.int_or(3, 0)?;
    let regional_id = args.int_or(2, if regional_type == 1 { 1252 } else { 1033 })?;
    if !(0..=2).contains(&regional_type) {
        return Err("regional identifier type must be 0, 1 or 2".into());
    }
    let bytes = encode_windows_1252(text).ok_or("expected Windows-1252 byte storage")?;
    match conversion {
        9 | 11 => {
            let page = match (regional_type, regional_id) {
                (0, 1029 | 1031 | 1033 | 1034 | 1036 | 1040 | 1046 | 2070)
                | (1, 1252)
                | (2, 0 | 1) => CodePage::Windows1252,
                (1, 437) => CodePage::Cp437,
                (1, 850) => CodePage::Cp850,
                _ => return Err("regional identifier has no supported code page".into()),
            };
            if conversion == 9 {
                let utf8 = match page {
                    CodePage::Windows1252 => Cow::Borrowed(text),
                    page => Cow::Owned(page.decode(&bytes).map_err(|error| error.to_string())?),
                };
                check_size(utf8.len())?;
                character(decode_windows_1252(utf8.as_bytes()))
            } else {
                let utf8 = String::from_utf8_lossy(&bytes);
                let legacy = match page {
                    CodePage::Windows1252 => encode_windows_1252(&utf8)
                        .ok_or("UTF-8 cannot be represented in Windows-1252")?,
                    page => page.encode(&utf8).map_err(|error| error.to_string())?,
                };
                character(decode_windows_1252(&legacy))
            }
        }
        13 => {
            check_size(bytes.len().div_ceil(3).saturating_mul(4))?;
            character(encode_base64(&bytes))
        }
        14 => character(decode_windows_1252(&decode_base64(&bytes))),
        15 => {
            check_size(bytes.len().saturating_mul(2))?;
            character(encode_hex(&bytes))
        }
        16 => {
            let mut digits = bytes.iter().filter_map(|&ch| char::from(ch).to_digit(16));
            let decoded: Vec<u8> =
                std::iter::from_fn(|| Some(((digits.next()? << 4) | digits.next()?) as u8))
                    .collect();
            character(decode_windows_1252(&decoded))
        }
        _ => Err("unsupported STRCONV conversion; expected 9, 11, 13, 14, 15 or 16".into()),
    }
}

fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        output.push(char::from(HEX[usize::from(byte >> 4)]));
        output.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    output
}

const BASE64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn encode_base64(bytes: &[u8]) -> String {
    let mut output = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let a = usize::from(chunk[0]);
        let b = usize::from(chunk.get(1).copied().unwrap_or(0));
        let c = usize::from(chunk.get(2).copied().unwrap_or(0));
        let symbols = [
            a >> 2,
            ((a & 3) << 4) | (b >> 4),
            ((b & 15) << 2) | (c >> 6),
            c & 63,
        ];
        for (index, symbol) in symbols.into_iter().enumerate() {
            output.push(if index <= chunk.len() {
                char::from(BASE64[symbol])
            } else {
                '='
            });
        }
    }
    output
}

fn decode_base64(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len() / 4 * 3);
    let mut pending = 0_u16;
    let mut bits = 0;
    for &byte in bytes {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            _ => continue,
        };
        pending = (pending << 6) | u16::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((pending >> bits) as u8);
        }
    }
    out
}

fn drive(path: &str) -> &str {
    let bytes = path.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return &path[..2];
    }
    if path.starts_with("\\\\") || path.starts_with("//") {
        let mut separators = path[2..].match_indices(['\\', '/']);
        if let Some((server_end, _)) = separators.next()
            && server_end != 0
            && path.len() > server_end + 3
        {
            let share_end = separators.next().map_or(path.len(), |(end, _)| end + 2);
            if share_end > server_end + 3 {
                return &path[..share_end];
            }
        }
    }
    ""
}

fn add_backslash(path: &str) -> String {
    if path.is_empty() || path.ends_with(['\\', '/']) {
        path.to_owned()
    } else {
        format!("{path}\\")
    }
}

fn path_function(name: &str, args: &Args<'_>) -> EvalResult {
    let file = args.text(0)?.trim_matches(' ');
    if file.chars().count() > 259 {
        return Err("path exceeds 259 characters".into());
    }
    if name == "ADDBS" {
        return character(add_backslash(file));
    }
    let drive = drive(file);
    let tail = &file[drive.len()..];
    let last_separator = tail
        .rfind(['\\', '/'])
        .map(|position| drive.len() + position);
    let filename_start = last_separator.map_or(drive.len(), |position| position + 1);
    let filename = &file[filename_start..];
    let path = match last_separator {
        Some(position) if position == drive.len() => &file[..=position],
        Some(position) => &file[..position],
        None => drive,
    };
    let (stem, extension) = filename.split_once('.').unwrap_or((filename, ""));
    match name {
        "JUSTFNAME" => character(filename),
        "JUSTPATH" => character(path),
        "JUSTEXT" => character(extension),
        "JUSTSTEM" => character(stem),
        "JUSTDRIVE" => character(if drive.ends_with(':') {
            drive.to_ascii_uppercase()
        } else {
            drive.to_owned()
        }),
        "FORCEPATH" => {
            let directory = args.text(1)?.trim_matches(' ');
            let result = format!("{}{filename}", add_backslash(directory));
            if result.chars().count() > 259 {
                return Err("path exceeds 259 characters".into());
            }
            character(result)
        }
        "FORCEEXT" | "DEFAULTEXT" => {
            let extension_arg = args.text(1)?.trim_matches(' ').trim_start_matches('.');
            if name == "DEFAULTEXT" && !extension.is_empty() {
                return character(file);
            }
            let base = &file[..filename_start + stem.len()];
            let result = if extension_arg.is_empty() {
                base.to_owned()
            } else {
                format!("{base}.{extension_arg}")
            };
            if result.chars().count() > 259 {
                return Err("path exceeds 259 characters".into());
            }
            character(result)
        }
        _ => unreachable!("invalid path function"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(text: &str) -> StdVal {
        StdVal::Character(text.into())
    }

    fn n(number: i32) -> StdVal {
        StdVal::Number(f64::from(number))
    }

    fn b(value: bool) -> StdVal {
        StdVal::Logical(value)
    }

    fn call(name: &str, args: &[StdVal]) -> StdVal {
        eval_string_function(name, args).unwrap().unwrap()
    }

    fn check(name: &str, args: &[StdVal], expected: StdVal) {
        assert_eq!(call(name, args), expected, "{name}({args:?})");
    }

    #[test]
    fn alltrim_removes_spaces_but_keeps_tabs_and_internal_spaces() {
        check("ALLTRIM", &[s("  \ta b  ")], s("\ta b"));
    }

    #[test]
    fn alltrim_accepts_multiple_case_insensitive_tokens() {
        check(
            "ALLTRIM",
            &[s("ÿX!keep!Ÿx"), n(1), s("Ÿx"), s("!")],
            s("keep"),
        );
    }

    #[test]
    fn ltrim_uses_only_the_leading_edge() {
        check("LTRIM", &[s(">>><"), n(0), s(">")], s("<"));
        check("LTRIM", &[s("  l  ")], s("l  "));
    }

    #[test]
    fn rtrim_uses_only_the_trailing_edge() {
        check("RTRIM", &[s(" ..abc...."), n(0), s("..")], s(" ..abc"));
    }

    #[test]
    fn trim_alias_ignores_empty_tokens() {
        check("TRIM", &[s("abc    ")], s("abc"));
        check("TRIM", &[s(" abc.."), n(0), s(""), s(".")], s(" abc"));
    }

    #[test]
    fn padl_formats_numbers_and_cycles_a_pattern() {
        check("PADL", &[n(42), n(7), s("ab")], s("ababa42"));
    }

    #[test]
    fn padr_pads_on_the_right_and_truncates_long_input() {
        check("PADR", &[s("ab"), n(5)], s("ab   "));
        check("PADR", &[s("café"), n(3)], s("caf"));
    }

    #[test]
    fn padc_puts_the_extra_padding_on_the_right() {
        check("PADC", &[s("é"), n(6), s(".")], s("..é..."));
    }

    #[test]
    fn space_counts_and_truncates_fractional_lengths() {
        check("SPACE", &[StdVal::Number(3.9)], s("   "));
        check("SPACE", &[n(-5)], s(""));
    }

    #[test]
    fn replicate_preserves_bytes_and_handles_empty_arguments() {
        check("REPLICATE", &[s("\0é"), n(3)], s("\0é\0é\0é"));
        check("REPLICATE", &[s("x"), n(0)], s(""));
        check("REPLICATE", &[s(""), n(i32::MAX)], s(""));
    }

    #[test]
    fn left_clips_counts_to_the_string() {
        check("LEFT", &[s("é€z"), n(2)], s("é€"));
        check("LEFT", &[s("abc"), n(20)], s("abc"));
        check("LEFT", &[s("abc"), n(-2)], s(""));
    }

    #[test]
    fn right_preserves_trailing_spaces() {
        check("RIGHT", &[s("aé "), n(2)], s("é "));
        check("RIGHT", &[s("abc"), n(0)], s(""));
    }

    #[test]
    fn substr_is_one_based_and_defaults_to_the_remainder() {
        check("SUBSTR", &[s("aébc"), n(2), n(2)], s("éb"));
        check("SUBSTR", &[s("foxpro"), n(4)], s("pro"));
        check("SUBSTR", &[s("fox"), n(4)], s(""));
    }

    #[test]
    fn stuff_replaces_deletes_inserts_and_appends() {
        check("STUFF", &[s("aébcd"), n(2), n(2), s("XY")], s("aXYcd"));
        check("STUFF", &[s("abcd"), n(2), n(1), s("")], s("acd"));
        check("STUFF", &[s("abcd"), n(3), n(0), s("!")], s("ab!cd"));
        check("STUFF", &[s("abcd"), n(5), n(0), s("!")], s("abcd!"));
    }

    #[test]
    fn len_counts_legacy_bytes_including_embedded_nuls() {
        check("LEN", &[s("é\0€ ")], n(4));
        check("LEN", &[s("")], n(0));
    }

    #[test]
    fn lenc_counts_the_same_characters_in_windows_1252() {
        check("LENC", &[s("£½Ž")], n(3));
    }

    #[test]
    fn at_is_case_sensitive_and_counts_nonoverlapping_occurrences() {
        check("AT", &[s("a"), s("A-a-a"), n(2)], n(5));
        check("AT", &[s("aa"), s("aaaaa"), n(2)], n(3));
        check("AT", &[s(""), s("abc")], n(0));
    }

    #[test]
    fn atc_is_case_insensitive_and_reports_character_offsets() {
        check("ATC", &[s("Ÿ"), s("éŸ-ÿ"), n(2)], n(4));
        check("ATC", &[s("no"), s("abc")], n(0));
    }

    #[test]
    fn rat_counts_from_the_right_but_reports_from_the_left() {
        check("RAT", &[s("aa"), s("aaaaa")], n(4));
        check("RAT", &[s("aa"), s("aaaaa"), n(2)], n(2));
        check("RAT", &[s("a"), s("abc"), n(2)], n(0));
    }

    #[test]
    fn atline_is_case_sensitive_and_observes_hard_breaks() {
        check("ATLINE", &[s("b"), s("B\r\nb\rtail")], n(2));
        check("ATLINE", &[s("B"), s("a\rb")], n(0));
    }

    #[test]
    fn atcline_is_case_insensitive_and_observes_memo_width() {
        let text = format!("{} target", "x".repeat(48));
        check("ATCLINE", &[s("TARGET"), s(&text)], n(2));
    }

    #[test]
    fn occurs_counts_only_nonoverlapping_case_sensitive_matches() {
        check("OCCURS", &[s("aa"), s("AAAAaaaaa")], n(2));
        check("OCCURS", &[s(""), s("aaaa")], n(0));
    }

    #[test]
    fn like_matches_globs_with_significant_case_and_spaces() {
        check("LIKE", &[s("*?x**.DBF"), s("éx.DBF")], b(true));
        check("LIKE", &[s("*.DBF"), s("file.dbf")], b(false));
        check("LIKE", &[s("x"), s("x ")], b(false));
        check("LIKE", &[s("*"), s("")], b(true));
        check("LIKE", &[s(""), s("")], b(true));
        check("LIKE", &[s("a*a*b"), s("aaaaaaa")], b(false));
    }

    #[test]
    fn inlist_uses_exact_case_and_compatible_numeric_types() {
        check("INLIST", &[s("Fox"), s("FOX"), s("Fo")], b(false));
        check("INLIST", &[n(2), n(1), StdVal::Currency(20_000)], b(true));
        check("INLIST", &[b(true), b(false)], b(false));
    }

    #[test]
    fn inlist_implements_null_membership() {
        check("INLIST", &[StdVal::Null, n(2)], StdVal::Null);
        check("INLIST", &[n(2), StdVal::Null, n(2)], b(true));
        check("INLIST", &[n(2), StdVal::Null, n(3)], StdVal::Null);
    }

    #[test]
    fn strtran_selects_occurrences_and_defaults_to_deletion() {
        check(
            "STRTRAN",
            &[s("1a2a3a4a5a"), s("a"), s("b"), n(3), n(2)],
            s("1a2a3b4b5a"),
        );
        check("STRTRAN", &[s("x.x."), s(".")], s("xx"));
    }

    #[test]
    fn strtran_folds_and_preserves_original_offsets() {
        check(
            "STRTRAN",
            &[s("ÿŸé"), s("Ÿ"), s("!"), n(-1), n(-1), n(1)],
            s("!!é"),
        );
    }

    #[test]
    fn strtran_matches_case_for_flags_two_and_three() {
        check(
            "STRTRAN",
            &[
                s("RED Red red rEd"),
                s("red"),
                s("blue"),
                n(-1),
                n(-1),
                n(3),
            ],
            s("BLUE Blue blue blue"),
        );
        check(
            "STRTRAN",
            &[s("RED Red"), s("RED"), s("blue"), n(-1), n(-1), n(2)],
            s("BLUE Red"),
        );
    }

    #[test]
    fn chrtran_uses_positional_mapping_and_deletes_missing_replacements() {
        check("CHRTRAN", &[s("ABCDE"), s("ACE"), s("X")], s("XBD"));
        check("CHRTRAN", &[s("a\0é"), s("\0é"), s("!!?")], s("a!!"));
    }

    #[test]
    fn upper_converts_single_byte_letters_without_expanding_them() {
        check("UPPER", &[s("café ßÿ")], s("CAFÉ ßŸ"));
    }

    #[test]
    fn lower_converts_windows_1252_letters() {
        check("LOWER", &[s("CAFÉ ŸŽ")], s("café ÿž"));
    }

    #[test]
    fn proper_capitalizes_words_and_lowercases_the_rest() {
        check("PROPER", &[s("  VISUAL FOXPRO")], s("  Visual Foxpro"));
    }

    #[test]
    fn str_uses_default_width_and_rounds_half_up() {
        check("STR", &[n(12)], s("        12"));
        check("STR", &[StdVal::Number(-2.5), n(5)], s("   -3"));
    }

    #[test]
    fn str_reduces_decimals_to_fit_and_reports_overflow() {
        check(
            "STR",
            &[StdVal::Number(12345.6789), n(7), n(2)],
            s("12345.7"),
        );
        check("STR", &[n(123), n(2)], s("**"));
    }

    #[test]
    fn str_uses_scientific_notation_for_wide_numbers() {
        let value = StdVal::Number(1_234_567_890_123.0);
        check("STR", &[value.clone(), n(7)], s("1.E+12"));
        check("STR", &[value, n(12)], s("1.23456E+12"));
    }

    #[test]
    fn val_reads_a_signed_numeric_prefix_and_exponents() {
        check("VAL", &[s("  -1.25e2tail")], n(-125));
        check("VAL", &[s("123,456")], n(123));
        check("VAL", &[s("stuff42")], n(0));
        check("VAL", &[s("+.")], n(0));
    }

    #[test]
    fn val_returns_currency_for_a_leading_dollar_sign() {
        check("VAL", &[s("$ -12.34567")], StdVal::Currency(-123_457));
        check(
            "VAL",
            &[s("$922337203685477.5807")],
            StdVal::Currency(i64::MAX),
        );
        check(
            "VAL",
            &[s("$-922337203685477.5808")],
            StdVal::Currency(i64::MIN),
        );
        check("VAL", &[s("$.00005")], StdVal::Currency(1));
        check("VAL", &[s("$125e-2")], StdVal::Currency(12_500));
        assert!(
            eval_string_function("VAL", &[s("$922337203685477.5808")])
                .unwrap()
                .is_err()
        );
    }

    #[test]
    fn transform_default_formats_each_supported_scalar() {
        check("TRANSFORM", &[s(" padded ")], s(" padded "));
        check("TRANSFORM", &[StdVal::Number(0.4)], s("0.4"));
        check("TRANSFORM", &[StdVal::Number(4.0)], s("4"));
        check("TRANSFORM", &[b(false)], s(".F."));
        check("TRANSFORM", &[StdVal::Date(*b"20050317")], s("03/17/05"));
        check(
            "TRANSFORM",
            &[StdVal::Date(*b"20050317"), s("@E")],
            s("17/03/05"),
        );
    }

    #[test]
    fn transform_supports_character_pictures_and_format_codes() {
        check("TRANSFORM", &[s("abcde"), s("!!!")], s("ABC"));
        check("TRANSFORM", &[s(" élan "), s("@!T")], s("ÉLAN"));
        check(
            "TRANSFORM",
            &[s("6175551212"), s("@R (999) 999-9999")],
            s("(617) 555-1212"),
        );
    }

    #[test]
    fn transform_supports_numeric_pictures_and_logical_y() {
        check(
            "TRANSFORM",
            &[StdVal::Number(12.34), s("999.99")],
            s(" 12.34"),
        );
        check(
            "TRANSFORM",
            &[StdVal::Number(12.34), s("$$$$.99")],
            s(" $12.34"),
        );
        check("TRANSFORM", &[n(12345), s("@B $$9,999,999")], s("$12,345"));
        check("TRANSFORM", &[n(12), s("@L 9999")], s("0012"));
        check("TRANSFORM", &[n(12345), s("@0")], s("0x00003039"));
        check("TRANSFORM", &[b(true), s("Y")], s("Y"));
        check(
            "TRANSFORM",
            &[StdVal::Number(-555.5), s("999.99")],
            s("-556.00"),
        );
    }

    #[test]
    fn varbinary_trims_zero_bytes_and_preserves_the_result_type() {
        let input = StdVal::Varbinary(vec![0, 0, 32, 0x81, 0]);
        check("LEN", std::slice::from_ref(&input), n(5));
        check(
            "ALLTRIM",
            std::slice::from_ref(&input),
            StdVal::Varbinary(vec![32, 0x81]),
        );
        check(
            "SUBSTR",
            &[input, n(4), n(1)],
            StdVal::Varbinary(vec![0x81]),
        );
        check(
            "STRTRAN",
            &[StdVal::Varbinary(vec![0x61, 0x62]), s("a"), s("z")],
            StdVal::Varbinary(vec![0x7a, 0x62]),
        );
    }

    #[test]
    fn transform_formats_varbinary_as_hex_and_observes_picture_width() {
        let input = StdVal::Varbinary(vec![0xfe, 0x0a, 0xf2]);
        check("TRANSFORM", std::slice::from_ref(&input), s("FE0AF2"));
        check("TRANSFORM", &[input, s("XXXX")], s("FE0A"));
    }

    #[test]
    fn asc_reads_the_first_windows_1252_byte() {
        check("ASC", &[s("€abc")], n(128));
        check("ASC", &[s("\0!")], n(0));
        assert!(eval_string_function("ASC", &[s("")]).unwrap().is_err());
    }

    #[test]
    fn chr_and_asc_round_trip_every_byte() {
        for byte in 0..=255 {
            let value = call("CHR", &[n(byte)]);
            check("ASC", &[value], n(byte));
        }
        assert!(eval_string_function("CHR", &[n(256)]).unwrap().is_err());
    }

    #[test]
    fn strconv_base64_encodes_and_decodes_binary_data() {
        for (plain, encoded) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("\0€", "AIA="),
        ] {
            check("STRCONV", &[s(plain), n(13)], s(encoded));
            check("STRCONV", &[s(encoded), n(14)], s(plain));
        }
        check("STRCONV", &[s("Z m\r\n 9v"), n(14)], s("foo"));
    }

    #[test]
    fn strconv_hex_encodes_case_and_decodes_bytes() {
        check("STRCONV", &[s("\0é€"), n(15)], s("00E980"));
        check("STRCONV", &[s("00 e9 80 F"), n(16)], s("\0é€"));
    }

    #[test]
    fn strconv_utf8_preserves_its_bytes_in_the_legacy_projection() {
        let encoded = decode_windows_1252("é€Œ".as_bytes());
        check("STRCONV", &[s("é€Œ"), n(9)], s(&encoded));
        check("STRCONV", &[s(&encoded), n(11)], s("é€Œ"));
        check(
            "STRCONV",
            &[s("‚"), n(9), n(850), n(1)],
            s(&decode_windows_1252("é".as_bytes())),
        );
    }

    #[test]
    fn isalpha_reads_only_the_first_windows_letter() {
        check("ISALPHA", &[s("ƒ1")], b(true));
        check("ISALPHA", &[s("1A")], b(false));
    }

    #[test]
    fn isdigit_reads_an_ascii_digit_at_the_start() {
        check("ISDIGIT", &[s("1abc")], b(true));
        check("ISDIGIT", &[s("²abc")], b(false));
    }

    #[test]
    fn islower_reads_a_lowercase_letter_at_the_start() {
        check("ISLOWER", &[s("éA")], b(true));
        check("ISLOWER", &[s("")], b(false));
    }

    #[test]
    fn isupper_reads_an_uppercase_letter_at_the_start() {
        check("ISUPPER", &[s("Œa")], b(true));
        check("ISUPPER", &[s(" Œ")], b(false));
    }

    #[test]
    fn getwordcount_handles_default_and_custom_delimiters() {
        check("GETWORDCOUNT", &[s(" one\ttwo\rthree\nfour ")], n(4));
        check("GETWORDCOUNT", &[s(",one two;;three,"), s(",;")], n(2));
    }

    #[test]
    fn getwordnum_is_one_based_and_skips_empty_fields() {
        check("GETWORDNUM", &[s(",one,,two,"), n(2), s(",")], s("two"));
        check("GETWORDNUM", &[s("one two"), n(0)], s(""));
        check("GETWORDNUM", &[s("one two"), n(3)], s(""));
    }

    #[test]
    fn strextract_selects_begin_occurrences_and_checks_end_delimiters() {
        check(
            "STREXTRACT",
            &[s("<one><two>"), s("<"), s(">"), n(2)],
            s("two"),
        );
        check("STREXTRACT", &[s("<one"), s("<"), s(">")], s(""));
        check("STREXTRACT", &[s("before:after"), s(":")], s("after"));
    }

    #[test]
    fn strextract_supports_empty_delimiters_and_all_flags() {
        check("STREXTRACT", &[s("pre:post"), s(""), s(":")], s("pre"));
        check(
            "STREXTRACT",
            &[s("ŸONEÿEND"), s("ÿ"), s("Ÿe"), n(1), n(5)],
            s("ŸONEÿE"),
        );
        check(
            "STREXTRACT",
            &[s("A<one"), s("a<"), s(">"), n(1), n(7)],
            s("A<one"),
        );
    }

    #[test]
    fn mline_respects_zero_based_offsets_and_trims_trailing_spaces() {
        check("MLINE", &[s("one\r\n two  \rthree"), n(2)], s(" two"));
        check("MLINE", &[s("one\r\ntwo"), n(1), n(5)], s("two"));
        check("MLINE", &[s("one"), n(-1)], s(""));
    }

    #[test]
    fn memlines_wraps_at_spaces_or_at_the_memo_width() {
        check("MEMLINES", &[s("one\r\n\rtwo\r")], n(3));
        check("MEMLINES", &[s("one\ntwo")], n(1));
        check("MEMLINES", &[s(&"é".repeat(51))], n(2));
        check("MEMLINES", &[s("")], n(0));
    }

    #[test]
    fn soundex_matches_published_examples() {
        check("SOUNDEX", &[s("Smith")], s("S530"));
        check("SOUNDEX", &[s("Schmidt")], s("S530"));
        check("SOUNDEX", &[s("Computer")], s("C513"));
        check("SOUNDEX", &[s("tamar")], s("T560"));
    }

    #[test]
    fn difference_counts_matching_soundex_positions() {
        check("DIFFERENCE", &[s("tamar"), s("ted")], n(2));
        check("DIFFERENCE", &[s("ted"), s("teddy")], n(4));
        check("DIFFERENCE", &[s("Smith"), s("")], n(1));
    }

    #[test]
    fn justfname_strips_drive_and_directory_prefixes() {
        check(
            "JUSTFNAME",
            &[s(r"c:\Program Files\test.document")],
            s("test.document"),
        );
        check("JUSTFNAME", &[s("C:relative")], s("relative"));
    }

    #[test]
    fn justpath_keeps_root_separators_and_strips_other_separators() {
        check("JUSTPATH", &[s(r"c:\test.document")], s(r"c:\"));
        check("JUSTPATH", &[s(r"c:\temp\test.document")], s(r"c:\temp"));
        check("JUSTPATH", &[s("test.document")], s(""));
    }

    #[test]
    fn justext_ignores_dots_in_parent_directories() {
        check("JUSTEXT", &[s(r"c:\dir.name\test.document")], s("document"));
        check("JUSTEXT", &[s(r"c:\dir.name\test")], s(""));
    }

    #[test]
    fn juststem_splits_on_the_first_filename_period() {
        check("JUSTSTEM", &[s(r"c:\dir.name\test.two.dbf")], s("test"));
    }

    #[test]
    fn justdrive_uppercases_drive_letters_and_handles_relative_paths() {
        check("JUSTDRIVE", &[s(r"c:\test.document")], s("C:"));
        check("JUSTDRIVE", &[s("test.document")], s(""));
        check(
            "JUSTDRIVE",
            &[s(r"\\server\share\dir\name.dbf")],
            s(r"\\server\share"),
        );
    }

    #[test]
    fn forceext_replaces_or_removes_the_extension() {
        check(
            "FORCEEXT",
            &[s(r"c:\test.document"), s("txt")],
            s(r"c:\test.txt"),
        );
        check("FORCEEXT", &[s(r"c:\test.document"), s("")], s(r"c:\test"));
    }

    #[test]
    fn forcepath_joins_the_new_directory_to_the_original_filename() {
        check(
            "FORCEPATH",
            &[s(r"c:\old\test.document"), s(r"D:\new")],
            s(r"D:\new\test.document"),
        );
        check(
            "FORCEPATH",
            &[s(r"c:\test.document"), s("")],
            s("test.document"),
        );
    }

    #[test]
    fn addbs_avoids_duplicate_backslashes() {
        check("ADDBS", &[s(r"C:\Windows")], s(r"C:\Windows\"));
        check("ADDBS", &[s(r"C:\Windows\")], s(r"C:\Windows\"));
    }

    #[test]
    fn defaultext_keeps_existing_extensions() {
        check("DEFAULTEXT", &[s(r"c:\test"), s("txt")], s(r"c:\test.txt"));
        check(
            "DEFAULTEXT",
            &[s(r"c:\test.document"), s("txt")],
            s(r"c:\test.document"),
        );
    }

    #[test]
    fn dispatch_returns_none_for_unknown_or_nonuppercase_names() {
        assert!(eval_string_function("UNKNOWN", &[]).is_none());
        assert!(eval_string_function("trim", &[s("x ")]).is_none());
    }

    #[test]
    fn null_propagates_across_required_and_optional_arguments() {
        check("TRIM", &[StdVal::Null], StdVal::Null);
        check("SUBSTR", &[s("abc"), n(1), StdVal::Null], StdVal::Null);
        check("STRTRAN", &[s("ab"), s("a"), StdVal::Null], StdVal::Null);
        check("FORCEPATH", &[s("file"), StdVal::Null], StdVal::Null);
    }

    #[test]
    fn reports_wrong_arity_types_and_invalid_parameters() {
        for (name, args) in [
            ("ALLTRIM", vec![]),
            ("LEN", vec![StdVal::Null, n(2)]),
            ("LEN", vec![n(2)]),
            ("PADL", vec![b(true), n(2)]),
            ("SUBSTR", vec![s("abc"), n(0)]),
            ("STUFF", vec![s("x"), n(1), n(-1), s("")]),
            ("INLIST", vec![n(2), s("2")]),
            ("STRCONV", vec![s("x"), n(17)]),
        ] {
            let error = eval_string_function(name, &args).unwrap().unwrap_err();
            assert!(error.starts_with(name), "{name}: {error}");
        }
    }

    #[test]
    fn rejects_oversized_allocating_operations() {
        check("REPLICATE", &[s(""), n(i32::MAX)], s(""));
        for (name, args) in [
            ("SPACE", vec![n(i32::MAX)]),
            ("PADR", vec![s("x"), n(i32::MAX)]),
            ("REPLICATE", vec![s("hi"), n(i32::MAX)]),
        ] {
            assert!(eval_string_function(name, &args).unwrap().is_err());
        }
    }
}
