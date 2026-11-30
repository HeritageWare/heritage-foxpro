//! High-level command helpers for Visual FoxPro 9.0 SP2.
//!
//! Behavior is specification-derived from the [VFP 9 SP2 Help] and the
//! [Hacker's Guide to Visual FoxPro], with synthetic tests. The caller supplies expression evaluation, work area navigation,
//! variable storage where applicable, and interactive I/O. Format conversion
//! operates on bytes so callers can apply their chosen xBase code page.
//!
//! [VFP 9 SP2 Help]: https://www.vfphelp.com/vfp9/index.htm
//! [Hacker's Guide to Visual FoxPro]: https://hackfox.github.io/

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;

use crate::data_session::EngineBehavior;

const MAX_COMMAND_BYTES: usize = 1024 * 1024;
const MAX_SET_PATH_CHARS: usize = 4095;
const MAX_NESTING: usize = 128;
const MAX_TEXT_BYTES: usize = 16 * 1024 * 1024;
const MAX_TRANSFER_BYTES: usize = 128 * 1024 * 1024;
const MAX_TRANSFER_CELLS: usize = 2_000_000;

type CommandResult<T> = Result<T, String>;

fn is_word(token: &str, word: &str) -> bool {
    token.eq_ignore_ascii_case(word)
}

fn keyword(token: &str, words: &[&str]) -> bool {
    words.iter().any(|word| is_word(token, word))
}

fn name_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

fn identifier(token: &str) -> CommandResult<String> {
    let token = token.trim();
    let name = token
        .get(..2)
        .filter(|prefix| prefix.eq_ignore_ascii_case("m."))
        .map_or(token, |_| &token[2..]);
    if name.is_empty() || name.as_bytes()[0].is_ascii_digit() || !name.bytes().all(name_byte) {
        return Err(format!("expected identifier, found {token:?}"));
    }
    Ok(name.to_ascii_uppercase())
}

fn variable_target(token: &str) -> CommandResult<String> {
    let token = token.trim();
    if let Some(index) = token.find(['[', '(']) {
        identifier(&token[..index])?;
        let end = if token.as_bytes()[index] == b'[' {
            ']'
        } else {
            ')'
        };
        if token.ends_with(end) {
            let subscripts = &token[index + 1..token.len() - 1];
            comma_list(subscripts)?;
            return Ok(token.to_owned());
        }
        return Err("expected array element".into());
    }
    identifier(token)
}

fn quoted_end(bytes: &[u8], start: usize, quote: u8) -> CommandResult<usize> {
    let mut index = start + 1;
    while index < bytes.len() {
        if bytes[index] == quote {
            index += 1;
            if quote == b']' || bytes.get(index) != Some(&quote) {
                return Ok(index);
            }
        }
        index += 1;
    }
    Err("unterminated character literal".into())
}

fn bracket_literal(bytes: &[u8], index: usize) -> bool {
    index == 0
        || !matches!(bytes[index - 1], b'0'..=b'9' | b'A'..=b'Z' | b'a'..=b'z' | b'_' | b')' | b']')
}

struct Parts<'a> {
    source: &'a str,
    spans: Vec<Range<usize>>,
    end: usize,
    first: usize,
}

impl<'a> Parts<'a> {
    fn new(source: &'a str) -> CommandResult<Self> {
        Self::with_separators(source, b",")
    }

    fn with_separators(source: &'a str, separators: &[u8]) -> CommandResult<Self> {
        if source.len() > MAX_COMMAND_BYTES {
            return Err("command size limit exceeded".into());
        }
        let bytes = source.as_bytes();
        let mut spans = Vec::new();
        let mut stack = Vec::new();
        let mut index = 0;
        let mut start = None;
        while index < bytes.len() {
            let byte = bytes[index];
            if bytes[index..].starts_with(b"&&") {
                break;
            }
            let separator = separators.contains(&byte);
            if stack.is_empty() && (byte.is_ascii_whitespace() || separator) {
                if let Some(start) = start.take() {
                    spans.push(start..index);
                }
                if separator {
                    spans.push(index..index + 1);
                }
                index += 1;
                continue;
            }
            start.get_or_insert(index);
            match byte {
                b'\'' | b'"' => {
                    index = quoted_end(bytes, index, byte)?;
                    continue;
                }
                b'[' if bracket_literal(bytes, index) => {
                    index = quoted_end(bytes, index, b']')?;
                    continue;
                }
                b'(' | b'[' | b'{' => {
                    if stack.len() == MAX_NESTING {
                        return Err("expression nesting limit exceeded".into());
                    }
                    stack.push(match byte {
                        b'(' => b')',
                        b'[' => b']',
                        _ => b'}',
                    });
                }
                b')' | b']' | b'}' if stack.pop() != Some(byte) => {
                    return Err("unbalanced expression".into());
                }
                _ => {}
            }
            index += 1;
        }
        if !stack.is_empty() {
            return Err("unbalanced expression".into());
        }
        if let Some(start) = start {
            spans.push(start..index);
        }
        Ok(Self {
            source,
            spans,
            end: index,
            first: 0,
        })
    }

    fn at(&self, index: usize) -> &'a str {
        self.spans
            .get(index)
            .map_or("", |span| &self.source[span.clone()])
    }

    fn peek(&self) -> &'a str {
        self.at(self.first)
    }

    fn pop(&mut self) -> &'a str {
        let value = self.peek();
        self.first += usize::from(!value.is_empty());
        value
    }

    fn take(&mut self, word: &str) -> bool {
        if is_word(self.peek(), word) {
            self.first += 1;
            true
        } else {
            false
        }
    }

    fn require(&mut self, word: &str) -> CommandResult<()> {
        self.take(word)
            .then_some(())
            .ok_or_else(|| format!("expected {word}"))
    }

    fn until(&mut self, words: &[&str]) -> &'a str {
        let start = self.first;
        while self.first < self.spans.len() && !keyword(self.peek(), words) {
            self.first += 1;
        }
        self.between(start, self.first)
    }

    fn between(&self, first: usize, last: usize) -> &'a str {
        if first >= last {
            return "";
        }
        &self.source[self.spans[first].start..self.spans[last - 1].end]
    }

    fn done(&self) -> bool {
        self.first == self.spans.len()
    }

    fn finish(&self) -> CommandResult<()> {
        if self.done() {
            Ok(())
        } else {
            Err(format!("unexpected command clause {:?}", self.peek()))
        }
    }
}

fn required(text: &str, what: &str) -> CommandResult<()> {
    if text.is_empty() {
        Err(format!("expected {what}"))
    } else {
        Ok(())
    }
}

fn comma_list(source: &str) -> CommandResult<Vec<&str>> {
    separated_list(Parts::new(source)?, &[","])
}

fn separated_list<'a>(mut parts: Parts<'a>, separators: &[&str]) -> CommandResult<Vec<&'a str>> {
    let mut values = Vec::new();
    loop {
        let value = parts.until(separators);
        required(value, "list element")?;
        values.push(value);
        if parts.done() {
            return Ok(values);
        }
        parts.pop();
    }
}

fn literal(token: &str) -> Option<String> {
    let first = *token.as_bytes().first()?;
    let delimiter = match first {
        b'\'' | b'"' => first,
        b'[' => b']',
        _ => return None,
    };
    if quoted_end(token.as_bytes(), 0, delimiter).ok()? != token.len() {
        return None;
    }
    let content = &token[1..token.len() - 1];
    Some(match delimiter {
        b'\'' => content.replace("''", "'"),
        b'"' => content.replace("\"\"", "\""),
        _ => content.to_owned(),
    })
}

fn argument(token: &str) -> String {
    literal(token).unwrap_or_else(|| token.to_owned())
}

fn number<T: std::str::FromStr>(input: &str, label: &str) -> CommandResult<T> {
    input
        .parse()
        .map_err(|_| format!("invalid {label}: {input:?}"))
}

fn on_off(input: &str) -> CommandResult<bool> {
    if is_word(input, "ON") {
        Ok(true)
    } else if is_word(input, "OFF") {
        Ok(false)
    } else {
        Err("expected ON or OFF".into())
    }
}

fn status(enabled: bool) -> String {
    if enabled { "ON" } else { "OFF" }.into()
}

fn character(value: &str, fallback: char) -> CommandResult<char> {
    if value.is_empty() {
        return Ok(fallback);
    }
    let mut chars = value.chars();
    let first = chars.next().expect("nonempty");
    if chars.next().is_some() {
        return Err("expected exactly one character".into());
    }
    Ok(first)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Toggle {
    Asserts,
    Bell,
    Century,
    Confirm,
    Console,
    Null,
    Deleted,
    Escape,
    Exact,
    Exclusive,
    Fixed,
    Help,
    Multilocks,
    Near,
    Safety,
    Seconds,
    Talk,
    TextMerge,
    Unique,
}

impl Toggle {
    fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "ASSERTS" => Self::Asserts,
            "BELL" => Self::Bell,
            "CENTURY" => Self::Century,
            "CONFIRM" => Self::Confirm,
            "CONSOLE" => Self::Console,
            "NULL" => Self::Null,
            "DELETED" => Self::Deleted,
            "ESCAPE" => Self::Escape,
            "EXACT" => Self::Exact,
            "EXCLUSIVE" => Self::Exclusive,
            "FIXED" => Self::Fixed,
            "HELP" => Self::Help,
            "MULTILOCKS" => Self::Multilocks,
            "NEAR" => Self::Near,
            "SAFETY" => Self::Safety,
            "SECONDS" => Self::Seconds,
            "TALK" => Self::Talk,
            "TEXTMERGE" => Self::TextMerge,
            "UNIQUE" => Self::Unique,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DateOrder {
    Mdy,
    Dmy,
    Ymd,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DateFormat {
    American,
    Ansi,
    British,
    German,
    Italian,
    Japan,
    Taiwan,
    Usa,
    Mdy,
    Dmy,
    Ymd,
    Short,
    Long,
}

impl DateFormat {
    fn parse(value: &str) -> CommandResult<Self> {
        let trimmed = value.trim();
        let unquoted = trimmed
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .or_else(|| {
                trimmed
                    .strip_prefix('\'')
                    .and_then(|s| s.strip_suffix('\''))
            })
            .or_else(|| trimmed.strip_prefix('[').and_then(|s| s.strip_suffix(']')))
            .unwrap_or(trimmed)
            .trim();
        Ok(match unquoted.to_ascii_uppercase().as_str() {
            "AMERICAN" | "AMER" => Self::American,
            "ANSI" => Self::Ansi,
            "BRITISH" | "BRIT" | "FRENCH" | "FREN" => Self::British,
            "GERMAN" | "GERM" => Self::German,
            "ITALIAN" | "ITAL" => Self::Italian,
            "JAPAN" | "JAPA" => Self::Japan,
            "TAIWAN" | "TAIW" => Self::Taiwan,
            "USA" => Self::Usa,
            "MDY" => Self::Mdy,
            "DMY" => Self::Dmy,
            "YMD" => Self::Ymd,
            "SHORT" | "SHOR" => Self::Short,
            "LONG" => Self::Long,
            _ => return Err(format!("unknown date format {value:?}")),
        })
    }

    fn setting(self) -> &'static str {
        match self {
            Self::American => "AMERICAN",
            Self::Ansi => "ANSI",
            Self::British => "BRITISH",
            Self::German => "GERMAN",
            Self::Italian => "ITALIAN",
            Self::Japan => "JAPAN",
            Self::Taiwan => "TAIWAN",
            Self::Usa => "USA",
            Self::Mdy => "MDY",
            Self::Dmy => "DMY",
            Self::Ymd => "YMD",
            Self::Short => "SHORT",
            Self::Long => "LONG",
        }
    }

    fn order(self, regional: DateOrder) -> DateOrder {
        match self {
            Self::American | Self::Usa | Self::Mdy => DateOrder::Mdy,
            Self::British | Self::German | Self::Italian | Self::Dmy => DateOrder::Dmy,
            Self::Ansi | Self::Japan | Self::Taiwan | Self::Ymd => DateOrder::Ymd,
            Self::Short | Self::Long => regional,
        }
    }

    fn separator(self) -> char {
        match self {
            Self::Ansi | Self::German => '.',
            Self::Italian | Self::Usa => '-',
            _ => '/',
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UdfParms {
    Value,
    Reference,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReportBehavior {
    V80,
    V90,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StrictDate {
    Off,
    Constants,
    ConstantsAndConversions,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hours {
    Twelve,
    TwentyFour,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CurrencyPosition {
    Left,
    Right,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TalkTarget {
    NoWindow,
    Window(Option<String>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextDelimiters {
    left: String,
    right: String,
}

impl Default for TextDelimiters {
    fn default() -> Self {
        Self {
            left: "<<".into(),
            right: ">>".into(),
        }
    }
}

impl TextDelimiters {
    pub fn new(left: &str, right: &str) -> CommandResult<Self> {
        if [left, right].into_iter().any(|value| {
            !(1..=2).contains(&value.chars().count()) || value.contains(['\r', '\n', '\0'])
        }) {
            return Err("text merge delimiters must contain one or two characters".into());
        }
        Ok(Self {
            left: left.into(),
            right: right.into(),
        })
    }

    pub fn left(&self) -> &str {
        &self.left
    }

    pub fn right(&self) -> &str {
        &self.right
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TextMergeSetting {
    pub enabled: Option<bool>,
    pub delimiters: Option<TextDelimiters>,
    pub file: Option<Option<String>>,
    pub memvar: Option<String>,
    pub window: Option<String>,
    pub additive: bool,
    pub show: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SetAction {
    Toggle(Toggle, bool),
    BellFile(String),
    HelpFile(String),
    CenturyWindow(Option<(u8, Option<u8>)>),
    Date(DateFormat),
    Decimals(u8),
    TalkTarget(TalkTarget),
    UdfParms(UdfParms),
    Path {
        value: String,
        additive: bool,
    },
    DefaultDirectory(String),
    EngineBehavior(EngineBehavior),
    ReportBehavior(ReportBehavior),
    Point(char),
    Mark(Option<char>),
    Collate(String),
    Separator(char),
    CurrencySymbol(String),
    CurrencyPosition(CurrencyPosition),
    TextMerge(TextMergeSetting),
    MemoWidth(u16),
    Hours(Hours),
    StrictDate(StrictDate),
    Compatibility {
        name: String,
        mode: u8,
        value: String,
    },
}

/// Session state for the supported SET registry. Registry updates never change
/// the host process directory or open a file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SetEnvironment {
    pub asserts: bool,
    pub bell: bool,
    pub bell_file: String,
    pub century: bool,
    pub century_number: u8,
    pub rollover: u8,
    pub confirm: bool,
    pub console: bool,
    pub null: bool,
    pub collate: String,
    pub mark: Option<char>,
    pub date: DateFormat,
    pub decimals: u8,
    pub default_directory: String,
    pub deleted: bool,
    pub engine_behavior: EngineBehavior,
    pub escape: bool,
    pub exact: bool,
    pub exclusive: bool,
    pub fixed: bool,
    pub help: bool,
    pub help_file: String,
    pub hours: Hours,
    pub memo_width: u16,
    pub multilocks: bool,
    pub near: bool,
    pub path: String,
    pub point: char,
    pub report_behavior: ReportBehavior,
    pub safety: bool,
    pub seconds: bool,
    pub separator: char,
    pub strict_date: StrictDate,
    pub talk: bool,
    pub talk_target: TalkTarget,
    pub textmerge: bool,
    pub textmerge_delimiters: TextDelimiters,
    pub textmerge_file: Option<String>,
    pub textmerge_memvar: Option<String>,
    pub textmerge_additive: bool,
    pub textmerge_window: Option<String>,
    pub textmerge_show: bool,
    pub textmerge_level: usize,
    pub udf_parms: UdfParms,
    pub unique: bool,
    pub currency_symbol: String,
    pub currency_position: CurrencyPosition,
    pub regional_date_order: DateOrder,
    pub regional_calendar: String,
    reference_year: u16,
    compatibility: std::collections::HashMap<(String, u8), String>,
}

impl Default for SetEnvironment {
    fn default() -> Self {
        let mut environment = Self {
            asserts: false,
            bell: true,
            bell_file: String::new(),
            century: false,
            century_number: 0,
            rollover: 0,
            confirm: false,
            console: true,
            null: false,
            collate: "MACHINE".into(),
            mark: None,
            date: DateFormat::American,
            decimals: 2,
            default_directory: String::new(),
            deleted: false,
            engine_behavior: EngineBehavior::V90,
            escape: true,
            exact: false,
            exclusive: true,
            fixed: false,
            help: true,
            help_file: String::new(),
            hours: Hours::Twelve,
            memo_width: 50,
            multilocks: false,
            near: false,
            path: String::new(),
            point: '.',
            report_behavior: ReportBehavior::V80,
            safety: true,
            seconds: true,
            separator: ',',
            strict_date: StrictDate::Off,
            talk: true,
            talk_target: TalkTarget::NoWindow,
            textmerge: false,
            textmerge_delimiters: TextDelimiters::default(),
            textmerge_file: None,
            textmerge_memvar: None,
            textmerge_additive: false,
            textmerge_window: None,
            textmerge_show: true,
            textmerge_level: 0,
            udf_parms: UdfParms::Value,
            unique: false,
            currency_symbol: "$".into(),
            currency_position: CurrencyPosition::Left,
            regional_date_order: DateOrder::Mdy,
            regional_calendar: String::new(),
            reference_year: 2000,
            compatibility: Default::default(),
        };
        environment.reset_century();
        environment
    }
}

impl SetEnvironment {
    /// Supplies machine-specific startup state. A private session opens tables shared by default.
    pub fn for_session(reference_year: u16, default_directory: String, private: bool) -> Self {
        let mut environment = Self {
            reference_year: reference_year.min(9999),
            default_directory,
            exclusive: !private,
            ..Self::default()
        };
        environment.reset_century();
        environment
    }

    fn reset_century(&mut self) {
        self.century_number = (self.reference_year / 100) as u8;
        self.rollover = ((self.reference_year + 50) % 100) as u8;
    }

    pub(in crate::runtime::prg) fn century_window(&self) -> Option<i32> {
        let default = Self::default();
        (self.century_number != default.century_number || self.rollover != default.rollover)
            .then(|| i32::from(self.century_number) * 100 + i32::from(self.rollover) - 100)
    }

    fn toggle(&mut self, option: Toggle) -> &mut bool {
        match option {
            Toggle::Asserts => &mut self.asserts,
            Toggle::Bell => &mut self.bell,
            Toggle::Century => &mut self.century,
            Toggle::Confirm => &mut self.confirm,
            Toggle::Console => &mut self.console,
            Toggle::Null => &mut self.null,
            Toggle::Deleted => &mut self.deleted,
            Toggle::Escape => &mut self.escape,
            Toggle::Exact => &mut self.exact,
            Toggle::Exclusive => &mut self.exclusive,
            Toggle::Fixed => &mut self.fixed,
            Toggle::Help => &mut self.help,
            Toggle::Multilocks => &mut self.multilocks,
            Toggle::Near => &mut self.near,
            Toggle::Safety => &mut self.safety,
            Toggle::Seconds => &mut self.seconds,
            Toggle::Talk => &mut self.talk,
            Toggle::TextMerge => &mut self.textmerge,
            Toggle::Unique => &mut self.unique,
        }
    }

    pub fn apply(&mut self, action: SetAction) -> CommandResult<()> {
        match action {
            SetAction::Toggle(option, value) => *self.toggle(option) = value,
            SetAction::BellFile(file) => self.bell_file = file,
            SetAction::HelpFile(file) => self.help_file = file,
            SetAction::CenturyWindow(Some((century, rollover))) => {
                self.century_number = century;
                if let Some(rollover) = rollover {
                    self.rollover = rollover;
                }
            }
            SetAction::CenturyWindow(None) => self.reset_century(),
            SetAction::Date(date) => self.date = date,
            SetAction::Decimals(decimals) => self.decimals = decimals,
            SetAction::TalkTarget(target) => self.talk_target = target,
            SetAction::UdfParms(mode) => self.udf_parms = mode,
            SetAction::Path { value, additive } => {
                let path = if additive && !self.path.is_empty() {
                    format!("{};{value}", self.path)
                } else {
                    value
                };
                validate_set_path(&path)?;
                self.path = path;
            }
            SetAction::DefaultDirectory(directory) => self.default_directory = directory,
            SetAction::EngineBehavior(behavior) => self.engine_behavior = behavior,
            SetAction::ReportBehavior(behavior) => self.report_behavior = behavior,
            SetAction::Point(point) => self.point = point,
            SetAction::Mark(mark) => self.mark = mark,
            SetAction::Collate(collate) => self.collate = collate,
            SetAction::Separator(separator) => self.separator = separator,
            SetAction::CurrencySymbol(symbol) => self.currency_symbol = symbol,
            SetAction::CurrencyPosition(position) => self.currency_position = position,
            SetAction::TextMerge(settings) => {
                if let Some(value) = settings.enabled {
                    self.textmerge = value;
                }
                if let Some(value) = settings.delimiters {
                    self.textmerge_delimiters = value;
                }
                if let Some(value) = settings.file {
                    self.textmerge_additive = settings.additive;
                    self.textmerge_file = value;
                    self.textmerge_memvar = settings.memvar;
                }
                if let Some(value) = settings.window {
                    self.textmerge_window = Some(value);
                }
                if let Some(value) = settings.show {
                    self.textmerge_show = value;
                }
            }
            SetAction::MemoWidth(width) => self.memo_width = width,
            SetAction::Hours(hours) => self.hours = hours,
            SetAction::StrictDate(strict) => self.strict_date = strict,
            SetAction::Compatibility { name, mode, value } => {
                self.compatibility.insert((name, mode), value);
            }
        }
        Ok(())
    }

    /// Parse the entire statement before modifying any state.
    pub fn execute_set(&mut self, line: &str) -> CommandResult<()> {
        self.apply(parse_set_command(line)?)
    }

    /// Mode 0 selects the ordinary SET() result. Unknown names return empty text.
    pub fn query_set(&self, name: &str, mode: u8) -> String {
        let name = name.trim().to_ascii_uppercase();
        let result = match (name.as_str(), mode) {
            ("BELL", 1) => &self.bell_file,
            ("HELP", 1) => &self.help_file,
            ("CENTURY", 1) => return self.century_number.to_string(),
            ("CENTURY", 2) => return format!("ROLLOVER {}", self.rollover),
            ("CENTURY", 3) => &self.regional_calendar,
            ("CURRENCY", 1) => &self.currency_symbol,
            ("DATE", 1) => match self.date.order(self.regional_date_order) {
                DateOrder::Mdy => "0",
                DateOrder::Dmy => "1",
                DateOrder::Ymd => "2",
            },
            ("TALK", 1) => match &self.talk_target {
                TalkTarget::NoWindow => "NOWINDOW",
                TalkTarget::Window(None) => "WINDOW",
                TalkTarget::Window(Some(name)) => name,
            },
            ("TEXTMERGE", 1) => {
                return format!(
                    "{}{}",
                    self.textmerge_delimiters.left(),
                    self.textmerge_delimiters.right()
                );
            }
            ("TEXTMERGE", 2) => self.textmerge_file.as_deref().unwrap_or_default(),
            ("TEXTMERGE", 3) => {
                if self.textmerge_show {
                    "SHOW"
                } else {
                    "NOSHOW"
                }
            }
            ("TEXTMERGE", 4) => return self.textmerge_level.to_string(),
            (
                "PALETTE" | "CLOCK" | "SCOREBOARD" | "DOHISTORY" | "COMPATIBLE" | "CARRY" | "SKIP"
                | "FIELDS" | "TOPIC" | "COLOR",
                _,
            ) => {
                return self
                    .compatibility
                    .get(&(name, mode))
                    .cloned()
                    .unwrap_or_default();
            }
            (_, 0) => match name.as_str() {
                "ASSERTS" => return status(self.asserts),
                "BELL" => return status(self.bell),
                "CENTURY" => return status(self.century),
                "CONFIRM" => return status(self.confirm),
                "CONSOLE" => return status(self.console),
                "NULL" => return status(self.null),
                "COLLATE" => &self.collate,
                "MARK" => {
                    return self
                        .mark
                        .unwrap_or_else(|| self.date.separator())
                        .to_string();
                }
                "CURRENCY" => match self.currency_position {
                    CurrencyPosition::Left => "LEFT",
                    CurrencyPosition::Right => "RIGHT",
                },
                "DATE" => self.date.setting(),
                "DECIMALS" => return self.decimals.to_string(),
                "DEFAULT" => &self.default_directory,
                "DELETED" => return status(self.deleted),
                "ENGINEBEHAVIOR" => match self.engine_behavior {
                    EngineBehavior::V70 => "70",
                    EngineBehavior::V80 => "80",
                    EngineBehavior::V90 => "90",
                },
                "ESCAPE" => return status(self.escape),
                "EXACT" => return status(self.exact),
                "EXCLUSIVE" => return status(self.exclusive),
                "FIXED" => return status(self.fixed),
                "HELP" => return status(self.help),
                "HOURS" => match self.hours {
                    Hours::Twelve => "12",
                    Hours::TwentyFour => "24",
                },
                "MEMOWIDTH" => return self.memo_width.to_string(),
                "MULTILOCKS" => return status(self.multilocks),
                "NEAR" => return status(self.near),
                "PATH" => &self.path,
                "POINT" => return self.point.to_string(),
                "REPORTBEHAVIOR" => match self.report_behavior {
                    ReportBehavior::V80 => "80",
                    ReportBehavior::V90 => "90",
                },
                "SAFETY" => return status(self.safety),
                "SECONDS" => return status(self.seconds),
                "SEPARATOR" => return self.separator.to_string(),
                "STRICT" | "STRICTDATE" => return status(self.strict_date != StrictDate::Off),
                "TALK" => return status(self.talk),
                "TEXTMERGE" => return status(self.textmerge),
                "UDFPARMS" => match self.udf_parms {
                    UdfParms::Value => "VALUE",
                    UdfParms::Reference => "REFERENCE",
                },
                "UNIQUE" => return status(self.unique),
                _ => "",
            },
            _ => "",
        };
        result.to_owned()
    }
}

pub fn parse_set_command(line: &str) -> CommandResult<SetAction> {
    let mut parts = Parts::new(line)?;
    parts.require("SET")?;
    let name = parts.pop().to_ascii_uppercase();
    let action = match name.as_str() {
        "BELL" if parts.take("TO") => SetAction::BellFile(argument(parts.pop())),
        "HELP" if parts.take("TO") => SetAction::HelpFile(argument(parts.until(&[]))),
        "CENTURY" if parts.take("TO") => {
            let window = if parts.done() {
                None
            } else {
                let century = number(parts.pop(), "century")?;
                let rollover = if parts.take("ROLLOVER") {
                    Some(number(parts.pop(), "rollover year")?)
                } else {
                    None
                };
                if century > 99 || rollover.is_some_and(|year| year > 99) {
                    return Err("CENTURY and ROLLOVER must be between 0 and 99".into());
                }
                Some((century, rollover))
            };
            SetAction::CenturyWindow(window)
        }
        "DATE" => {
            parts.take("TO");
            SetAction::Date(DateFormat::parse(parts.pop())?)
        }
        "DECIMALS" => {
            parts.take("TO");
            let decimals = number(parts.pop(), "decimal count")?;
            if decimals > 18 {
                return Err("DECIMALS must be between 0 and 18".into());
            }
            SetAction::Decimals(decimals)
        }
        "DEFAULT" => {
            parts.require("TO")?;
            SetAction::DefaultDirectory(argument(parts.until(&[])))
        }
        "PATH" => {
            parts.require("TO")?;
            let path = parts.until(&["ADDITIVE"]);
            let additive = parts.take("ADDITIVE");
            let value = if path.is_empty() && !additive {
                String::new()
            } else if let Some(path) = literal(path) {
                path
            } else {
                separated_list(Parts::with_separators(path, b",;")?, &[",", ";"])?
                    .into_iter()
                    .map(argument)
                    .collect::<Vec<_>>()
                    .join(";")
            };
            validate_set_path(&value)?;
            SetAction::Path { value, additive }
        }
        "ENGINEBEHAVIOR" => SetAction::EngineBehavior(match parts.pop() {
            "70" => EngineBehavior::V70,
            "80" => EngineBehavior::V80,
            "90" => EngineBehavior::V90,
            _ => return Err("expected ENGINEBEHAVIOR 70, 80 or 90".into()),
        }),
        "REPORTBEHAVIOR" => SetAction::ReportBehavior(match parts.pop() {
            "80" => ReportBehavior::V80,
            "90" => ReportBehavior::V90,
            _ => return Err("expected REPORTBEHAVIOR 80 or 90".into()),
        }),
        "CURRENCY" if parts.take("TO") => {
            let token = parts.pop();
            let symbol = if token.is_empty() {
                "$".into()
            } else {
                argument(token)
            };
            if !(1..=9).contains(&symbol.chars().count()) {
                return Err("currency symbol must contain one to nine characters".into());
            }
            SetAction::CurrencySymbol(symbol)
        }
        "CURRENCY" => {
            SetAction::CurrencyPosition(match parts.pop().to_ascii_uppercase().as_str() {
                "LEFT" => CurrencyPosition::Left,
                "RIGHT" => CurrencyPosition::Right,
                _ => return Err("expected CURRENCY LEFT or RIGHT".into()),
            })
        }
        "COLLATE" => {
            parts.require("TO")?;
            let value = argument(parts.pop());
            SetAction::Collate(if value.is_empty() {
                "MACHINE".into()
            } else {
                value.to_ascii_uppercase()
            })
        }
        "MARK" => {
            parts.require("TO")?;
            let value = argument(parts.pop());
            SetAction::Mark(if value.is_empty() {
                None
            } else {
                Some(character(&value, '/')?)
            })
        }
        "POINT" | "SEPARATOR" => {
            parts.require("TO")?;
            let value = argument(parts.pop());
            if name == "POINT" {
                SetAction::Point(character(&value, '.')?)
            } else {
                SetAction::Separator(character(&value, ',')?)
            }
        }
        "HOURS" => {
            parts.take("TO");
            SetAction::Hours(match parts.pop() {
                "" | "12" => Hours::Twelve,
                "24" => Hours::TwentyFour,
                _ => return Err("expected HOURS 12 or 24".into()),
            })
        }
        "MEMOWIDTH" => {
            parts.take("TO");
            let width: u32 = number(parts.pop(), "memo width")?;
            if width < 8 {
                return Err("MEMOWIDTH must be at least 8".into());
            }
            SetAction::MemoWidth(width.min(8192) as u16)
        }
        "STRICTDATE" | "STRICT" => {
            parts.take("TO");
            SetAction::StrictDate(match parts.pop().to_ascii_uppercase().as_str() {
                "0" | "OFF" => StrictDate::Off,
                "" | "1" | "ON" => StrictDate::Constants,
                "2" => StrictDate::ConstantsAndConversions,
                _ => return Err("expected STRICTDATE 0, 1 or 2".into()),
            })
        }
        "TALK" if parts.take("NOWINDOW") => SetAction::TalkTarget(TalkTarget::NoWindow),
        "TALK" if parts.take("WINDOW") => {
            let target = if parts.done() {
                None
            } else {
                Some(identifier(parts.pop())?)
            };
            SetAction::TalkTarget(TalkTarget::Window(target))
        }
        "TEXTMERGE" => SetAction::TextMerge(parse_set_textmerge(&mut parts)?),
        "UDFPARMS" => {
            parts.require("TO")?;
            SetAction::UdfParms(match parts.pop().to_ascii_uppercase().as_str() {
                "VALUE" => UdfParms::Value,
                "REFERENCE" => UdfParms::Reference,
                _ => return Err("expected UDFPARMS VALUE or REFERENCE".into()),
            })
        }
        "PALETTE" | "SCOREBOARD" | "DOHISTORY" | "CARRY" | "CLOCK" | "COMPATIBLE" | "SKIP"
        | "FIELDS" | "TOPIC" | "COLOR" => parse_compatibility_setting(name, &mut parts)?,
        _ => {
            let toggle =
                Toggle::parse(&name).ok_or_else(|| format!("unknown SET option {name:?}"))?;
            SetAction::Toggle(toggle, on_off(parts.pop())?)
        }
    };
    parts.finish()?;
    Ok(action)
}

fn parse_compatibility_setting(name: String, parts: &mut Parts<'_>) -> CommandResult<SetAction> {
    let mut mode = 0;
    let value = match name.as_str() {
        "FIELDS" if parts.take("TO") => {
            mode = 1;
            parts.until(&[]).to_owned()
        }
        "SKIP" | "TOPIC" => {
            parts.require("TO")?;
            parts.until(&[]).to_owned()
        }
        "COLOR" => parts.until(&[]).to_owned(),
        _ => {
            let value = parts.pop().to_ascii_uppercase();
            if !(matches!(value.as_str(), "ON" | "OFF")
                || name == "CLOCK" && value == "STATUS"
                || name == "COMPATIBLE" && matches!(value.as_str(), "FOXPLUS" | "DB4"))
            {
                return Err(format!("invalid SET {name} option"));
            }
            value
        }
    };
    Ok(SetAction::Compatibility { name, mode, value })
}

fn validate_set_path(path: &str) -> CommandResult<()> {
    if path.chars().count() > MAX_SET_PATH_CHARS {
        Err("SET PATH exceeds 4095 characters".into())
    } else {
        Ok(())
    }
}

fn parse_set_textmerge(parts: &mut Parts<'_>) -> CommandResult<TextMergeSetting> {
    let mut setting = TextMergeSetting::default();
    if parts.take("DELIMITERS") {
        parts.take("TO");
        let delimiters = if parts.done() {
            TextDelimiters::default()
        } else {
            let left = argument(parts.pop());
            let right = if parts.take(",") {
                required(parts.peek(), "right delimiter")?;
                argument(parts.pop())
            } else {
                left.clone()
            };
            TextDelimiters::new(&left, &right)?
        };
        setting.delimiters = Some(delimiters);
        return Ok(setting);
    }
    if keyword(parts.peek(), &["ON", "OFF"]) {
        setting.enabled = Some(on_off(parts.pop())?);
    }
    if parts.take("TO") {
        let file = parts.until(&["MEMVAR", "ADDITIVE", "WINDOW", "SHOW", "NOSHOW"]);
        setting.file = Some((!file.is_empty()).then(|| argument(file)));
        if parts.take("MEMVAR") {
            setting.memvar = Some(identifier(parts.pop())?);
        }
        setting.additive = parts.take("ADDITIVE");
        if setting.additive && file.is_empty() && setting.memvar.is_none() {
            return Err("TEXTMERGE ADDITIVE requires a file or memory variable".into());
        }
    }
    if parts.take("WINDOW") {
        setting.window = Some(identifier(parts.pop())?);
    }
    if keyword(parts.peek(), &["SHOW", "NOSHOW"]) {
        setting.show = Some(parts.take("SHOW"));
        if setting.show == Some(false) {
            parts.require("NOSHOW")?;
        }
    }
    if setting == TextMergeSetting::default() {
        return Err("expected TEXTMERGE setting".into());
    }
    Ok(setting)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Pretext {
    Flags(u8),
    Prefix(String),
    Expression(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PretextValue {
    Flags(i64),
    Prefix(String),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TextOptions {
    pub target: Option<String>,
    pub additive: bool,
    pub merge: bool,
    pub no_show: bool,
    pub flags: u8,
    pub pretext: Option<Pretext>,
}

pub fn parse_text_header(header: &str) -> CommandResult<TextOptions> {
    let mut parts = Parts::new(header)?;
    parts.require("TEXT")?;
    let mut options = TextOptions::default();
    let mut seen = BTreeSet::new();
    while !parts.done() {
        let key = parts.pop().to_ascii_uppercase();
        if !seen.insert(key.clone()) {
            return Err(format!("duplicate TEXT clause {key}"));
        }
        match key.as_str() {
            "TO" => options.target = Some(variable_target(parts.pop())?),
            "ADDITIVE" => options.additive = true,
            "TEXTMERGE" => options.merge = true,
            "NOSHOW" => options.no_show = true,
            "FLAGS" => {
                options.flags = number(parts.pop(), "TEXT flags")?;
                if options.flags > 3 {
                    return Err("TEXT FLAGS must be between 0 and 3".into());
                }
            }
            "PRETEXT" => {
                let input =
                    parts.until(&["TO", "ADDITIVE", "TEXTMERGE", "NOSHOW", "FLAGS", "PRETEXT"]);
                required(input, "PRETEXT expression")?;
                options.pretext = Some(if let Some(prefix) = literal(input) {
                    Pretext::Prefix(prefix)
                } else if let Ok(flags) = input.parse::<i64>() {
                    Pretext::Flags(pretext_flags(flags)?)
                } else {
                    Pretext::Expression(input.into())
                });
            }
            _ => return Err(format!("unknown TEXT clause {key:?}")),
        }
    }
    if options.additive && options.target.is_none() {
        return Err("TEXT ADDITIVE requires TO".into());
    }
    Ok(options)
}

fn pretext_flags(flags: i64) -> CommandResult<u8> {
    u8::try_from(flags)
        .ok()
        .filter(|&flags| flags <= 15)
        .ok_or_else(|| "PRETEXT must be between 0 and 15".into())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextBlock<'a> {
    pub options: TextOptions,
    pub body: &'a str,
}

pub fn parse_text_block(source: &str) -> CommandResult<TextBlock<'_>> {
    if source.len() > MAX_TEXT_BYTES {
        return Err("TEXT source limit exceeded".into());
    }
    let mut lines = source_lines(source);
    let header = lines.next().ok_or("expected TEXT header")?;
    let remaining = &source[header.len()..];
    let options = parse_text_header(header)?;
    let mut end = 0;
    for line in lines {
        if line_keyword(line, "ENDTEXT") {
            let mut marker = Parts::new(line)?;
            marker.require("ENDTEXT")?;
            marker.finish()?;
            if !remaining[end + line.len()..].trim().is_empty() {
                return Err("unexpected source after ENDTEXT".into());
            }
            return Ok(TextBlock {
                options,
                body: &remaining[..end],
            });
        }
        end += line.len();
    }
    Err("expected ENDTEXT".into())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextOutput {
    pub text: String,
    pub show: bool,
    pub write_file: bool,
    pub target: Option<String>,
    pub additive: bool,
}

impl TextOutput {
    /// Value assigned by TEXT TO. Display and file output use `text` directly.
    pub fn target_value(&self, previous: Option<&str>) -> CommandResult<Option<String>> {
        let Some(_) = self.target else {
            return Ok(None);
        };
        let mut value = String::new();
        if self.additive {
            push_text(&mut value, previous.unwrap_or_default())?;
        }
        push_text(&mut value, &self.text)?;
        Ok(Some(value))
    }
}

/// TEXT and TEXTMERGE() evaluation with a caller-provided PRG expression evaluator.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextMergeEngine {
    pub delimiters: TextDelimiters,
    pub enabled: bool,
    pub show: bool,
    pub pretext: String,
}

impl Default for TextMergeEngine {
    fn default() -> Self {
        Self::from_environment(&SetEnvironment::default())
    }
}

impl TextMergeEngine {
    pub fn from_environment(environment: &SetEnvironment) -> Self {
        Self {
            delimiters: environment.textmerge_delimiters.clone(),
            enabled: environment.textmerge,
            show: environment.textmerge_show,
            pretext: String::new(),
        }
    }

    /// Evaluate TEXTMERGE() independently of the SET TEXTMERGE ON/OFF switch.
    /// An explicit delimiter pair overrides the session pair for this call.
    pub fn textmerge<F>(
        &self,
        text: &str,
        recursive: bool,
        delimiters: Option<&TextDelimiters>,
        mut evaluate: F,
    ) -> CommandResult<String>
    where
        F: FnMut(&str) -> CommandResult<String>,
    {
        if text.len() > MAX_TEXT_BYTES {
            return Err("text merge input limit exceeded".into());
        }
        let delimiters = delimiters.unwrap_or(&self.delimiters);
        let mut current = text.to_owned();
        for _ in 0..MAX_NESTING {
            if !current.contains(delimiters.left()) {
                return Ok(current);
            }
            let updated = merge_pass(&current, delimiters, &mut evaluate)?;
            if !recursive || !updated.contains(delimiters.left()) {
                return Ok(updated);
            }
            if current == updated {
                return Err("recursive text merge".into());
            }
            current = updated;
        }
        Err("text merge nesting limit exceeded".into())
    }

    pub fn render<F>(&self, block: &TextBlock<'_>, evaluate: F) -> CommandResult<TextOutput>
    where
        F: FnMut(&str) -> CommandResult<String>,
    {
        self.render_inner(block, evaluate, |evaluate, expression| {
            let value = evaluate(expression)?;
            Ok(match value.parse::<i64>() {
                Ok(flags) => PretextValue::Flags(flags),
                Err(_) => PretextValue::Prefix(value),
            })
        })
    }

    /// Preserve the host's type when evaluating a dynamic PRETEXT expression.
    pub fn render_with_pretext(
        &self,
        block: &TextBlock<'_>,
        evaluate: impl FnMut(&str) -> CommandResult<String>,
        resolve_pretext: impl FnOnce(&str) -> CommandResult<PretextValue>,
    ) -> CommandResult<TextOutput> {
        self.render_inner(block, evaluate, |_, expression| resolve_pretext(expression))
    }

    fn render_inner<F>(
        &self,
        block: &TextBlock<'_>,
        mut evaluate: F,
        resolve_pretext: impl FnOnce(&mut F, &str) -> CommandResult<PretextValue>,
    ) -> CommandResult<TextOutput>
    where
        F: FnMut(&str) -> CommandResult<String>,
    {
        let options = &block.options;
        let pretext = match &options.pretext {
            Some(Pretext::Expression(expression)) => {
                Some(resolve_pretext(&mut evaluate, expression)?)
            }
            Some(Pretext::Flags(flags)) => Some(PretextValue::Flags(i64::from(*flags))),
            Some(Pretext::Prefix(prefix)) => Some(PretextValue::Prefix(prefix.clone())),
            None => None,
        };
        let (flags, prefix) = match &pretext {
            Some(PretextValue::Flags(flags)) => (pretext_flags(*flags)?, self.pretext.as_str()),
            Some(PretextValue::Prefix(prefix)) => {
                if prefix.chars().count() > 255 {
                    return Err("PRETEXT prefix exceeds 255 characters".into());
                }
                (0, prefix.as_str())
            }
            None => (0, self.pretext.as_str()),
        };
        let mut text = format_text_body(
            block.body,
            flags,
            prefix,
            options.no_show && options.flags & 2 != 0,
        )?;
        if self.enabled || options.merge {
            text = self.textmerge(&text, true, None, evaluate)?;
        }
        Ok(TextOutput {
            text,
            show: self.show && !options.no_show,
            write_file: options.flags & 1 == 0,
            target: options.target.clone(),
            additive: options.additive,
        })
    }
}

fn push_text(output: &mut String, text: &str) -> CommandResult<()> {
    if text.len() > MAX_TEXT_BYTES.saturating_sub(output.len()) {
        return Err("text merge output limit exceeded".into());
    }
    output.push_str(text);
    Ok(())
}

fn merge_pass<F>(text: &str, delimiters: &TextDelimiters, evaluate: &mut F) -> CommandResult<String>
where
    F: FnMut(&str) -> CommandResult<String>,
{
    let mut rest = text;
    let mut output = String::new();
    while let Some((before, expression)) = rest.split_once(delimiters.left()) {
        push_text(&mut output, before)?;
        let (expanded, end) = merge_expression(expression, delimiters, evaluate, 0)?;
        push_text(&mut output, &expanded)?;
        rest = &expression[end..];
    }
    push_text(&mut output, rest)?;
    Ok(output)
}

fn merge_expression<F>(
    text: &str,
    delimiters: &TextDelimiters,
    evaluate: &mut F,
    depth: usize,
) -> CommandResult<(String, usize)>
where
    F: FnMut(&str) -> CommandResult<String>,
{
    if depth == MAX_NESTING {
        return Err("text merge nesting limit exceeded".into());
    }
    let mut index = 0;
    let mut start = 0;
    let mut expression = String::new();
    while index < text.len() {
        let tail = &text[index..];
        if tail.starts_with(delimiters.right()) {
            push_text(&mut expression, &text[start..index])?;
            let expression = expression.trim();
            required(expression, "text merge expression")?;
            return Ok((evaluate(expression)?, index + delimiters.right().len()));
        }
        if tail.starts_with(delimiters.left()) {
            push_text(&mut expression, &text[start..index])?;
            let next = index + delimiters.left().len();
            let (expanded, consumed) =
                merge_expression(&text[next..], delimiters, evaluate, depth + 1)?;
            push_text(&mut expression, &expanded)?;
            index = next + consumed;
            start = index;
            continue;
        }
        let bytes = text.as_bytes();
        index = match bytes[index] {
            quote @ (b'\'' | b'"') => quoted_end(bytes, index, quote)?,
            b'[' if bracket_literal(bytes, index) => quoted_end(bytes, index, b']')?,
            _ => index + tail.chars().next().expect("remaining text").len_utf8(),
        };
    }
    Err("missing closing text merge delimiter".into())
}

fn format_text_body(
    body: &str,
    flags: u8,
    prefix: &str,
    keep_leading: bool,
) -> CommandResult<String> {
    if body.len() > MAX_TEXT_BYTES {
        return Err("TEXT input limit exceeded".into());
    }
    let mut output = String::new();
    let mut before_text = true;
    for line in source_lines(body) {
        let text = line.trim_end_matches(['\r', '\n']);
        let trimmed = text.trim_start_matches(|ch| {
            (ch == ' ' && flags & 1 != 0) || (ch == '\t' && flags & 2 != 0)
        });
        let blank = trimmed.trim_matches([' ', '\t']).is_empty();
        if blank && flags & 4 != 0 && !(keep_leading && before_text) {
            continue;
        }
        before_text &= blank;
        push_text(&mut output, prefix)?;
        push_text(&mut output, trimmed)?;
        if flags & 8 == 0 {
            push_text(&mut output, &line[text.len()..])?;
        }
    }
    Ok(output)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScopeClause {
    All,
    Next(usize),
    /// One-based physical record number.
    Record(usize),
    Rest,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FilterClauses {
    pub for_expr: Option<String>,
    pub while_expr: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScopeCommand {
    Scan,
    Sum,
    Average,
    Count,
    Calculate,
    CopyTo,
    Replace,
    Delete,
    Recall,
}

impl ScopeCommand {
    fn defaults_to_current(self) -> bool {
        matches!(self, Self::Replace | Self::Delete | Self::Recall)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScopeSpec {
    pub scope: Option<ScopeClause>,
    pub filters: FilterClauses,
    pub no_optimize: bool,
}

const SCOPE_KEYS: &[&str] = &[
    "ALL",
    "NEXT",
    "RECORD",
    "REST",
    "FOR",
    "WHILE",
    "NOOPTIMIZE",
];

pub fn parse_scope(source: &str) -> CommandResult<ScopeSpec> {
    parse_scope_with(source, |expression| {
        number(expression, "scope count or record number")
    })
}

/// Resolve NEXT and RECORD operands with the host's expression evaluator.
pub fn parse_scope_with(
    source: &str,
    mut evaluate: impl FnMut(&str) -> CommandResult<usize>,
) -> CommandResult<ScopeSpec> {
    let mut parts = Parts::new(source)?;
    let mut spec = ScopeSpec::default();
    while !parts.done() {
        read_scope_clause(&mut parts, &mut spec, &[], &mut evaluate)?;
    }
    Ok(spec)
}

fn take_operand<'a>(parts: &mut Parts<'a>, scope: bool, other_clauses: &[&str]) -> &'a str {
    let start = parts.first;
    while !parts.done()
        && !(scope && keyword(parts.peek(), SCOPE_KEYS))
        && !keyword(parts.peek(), other_clauses)
    {
        parts.pop();
    }
    parts.between(start, parts.first)
}

fn read_scope_clause(
    parts: &mut Parts<'_>,
    scope: &mut ScopeSpec,
    other_clauses: &[&str],
    evaluate: &mut impl FnMut(&str) -> CommandResult<usize>,
) -> CommandResult<()> {
    let token = parts.pop().to_ascii_uppercase();
    let clause = match token.as_str() {
        "ALL" => ScopeClause::All,
        "REST" => ScopeClause::Rest,
        "NEXT" | "RECORD" => {
            let expression = take_operand(parts, true, other_clauses);
            required(expression, "scope expression")?;
            let value = evaluate(expression)?;
            if token == "NEXT" {
                ScopeClause::Next(value)
            } else {
                if value == 0 {
                    return Err("RECORD numbers start at 1".into());
                }
                ScopeClause::Record(value)
            }
        }
        "FOR" | "WHILE" => {
            let expression = take_operand(parts, true, other_clauses);
            required(expression, "logical filter expression")?;
            let field = if token == "FOR" {
                &mut scope.filters.for_expr
            } else {
                &mut scope.filters.while_expr
            };
            if field.is_some() {
                return Err(format!("duplicate {token} clause"));
            }
            *field = Some(expression.into());
            return Ok(());
        }
        "NOOPTIMIZE" if !scope.no_optimize => {
            scope.no_optimize = true;
            return Ok(());
        }
        _ => return Err(format!("unexpected scope clause {token:?}")),
    };
    if scope.scope.is_some() {
        return Err("multiple record scope clauses".into());
    }
    scope.scope = Some(clause);
    Ok(())
}

/// Navigation for a live work area. Ordered movement honors the active index,
/// filter, and SET DELETED. Physical positioning bypasses all three.
pub trait ScopeCursor {
    fn record_number(&self) -> Option<usize>;
    fn go_top(&mut self) -> CommandResult<()>;
    fn go_record(&mut self, record: usize) -> CommandResult<()>;
    fn skip_visible(&mut self) -> CommandResult<()>;

    fn current_is_visible(&mut self) -> CommandResult<bool> {
        Ok(true)
    }

    /// Reselect the work area that entered SCAN when the body reaches ENDSCAN.
    fn reselect(&mut self) -> CommandResult<()> {
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoopControl {
    Continue,
    Loop,
    Exit,
}

impl ScopeSpec {
    pub fn effective_scope(&self, command: ScopeCommand) -> ScopeClause {
        self.scope.unwrap_or_else(|| {
            if self.filters.while_expr.is_some() {
                ScopeClause::Rest
            } else if self.filters.for_expr.is_some() || !command.defaults_to_current() {
                ScopeClause::All
            } else {
                ScopeClause::Next(1)
            }
        })
    }

    /// Visit matching records and leave the live pointer at the stopping position.
    /// NEXT counts candidates before FOR. WHILE short-circuits FOR and the body.
    pub fn walk<C, S>(
        &self,
        command: ScopeCommand,
        cursor: &mut C,
        state: &mut S,
        mut evaluate: impl FnMut(&mut C, &mut S, &str) -> CommandResult<bool>,
        mut visit: impl FnMut(&mut C, &mut S) -> CommandResult<LoopControl>,
    ) -> CommandResult<usize>
    where
        C: ScopeCursor,
    {
        let scope = self.effective_scope(command);
        let default_current = self.scope.is_none() && scope == ScopeClause::Next(1);
        let limit = match scope {
            ScopeClause::All => {
                cursor.go_top()?;
                None
            }
            ScopeClause::Record(record) => {
                if record == 0 {
                    return Err("RECORD numbers start at 1".into());
                }
                cursor.go_record(record)?;
                Some(1)
            }
            ScopeClause::Next(count) => Some(count),
            ScopeClause::Rest => None,
        };
        let single = matches!(scope, ScopeClause::Record(_) | ScopeClause::Next(1));
        let mut candidates = 0;
        let mut matches = 0;
        while cursor.record_number().is_some() && limit.is_none_or(|limit| candidates < limit) {
            if !single && !cursor.current_is_visible()? {
                cursor.skip_visible()?;
                continue;
            }
            candidates += 1;
            if let Some(condition) = &self.filters.while_expr
                && !evaluate(cursor, state, condition)?
            {
                break;
            }
            let include = match &self.filters.for_expr {
                Some(condition) => evaluate(cursor, state, condition)?,
                None => true,
            };
            if include {
                matches += 1;
                if visit(cursor, state)? == LoopControl::Exit {
                    break;
                }
                if command == ScopeCommand::Scan {
                    cursor.reselect()?;
                }
            }
            if default_current || matches!(scope, ScopeClause::Record(_)) {
                break;
            }
            cursor.skip_visible()?;
        }
        Ok(matches)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScanBlock<'a> {
    pub scope: ScopeSpec,
    pub body: &'a str,
}

pub fn parse_scan_block(source: &str) -> CommandResult<ScanBlock<'_>> {
    parse_scan_block_with(source, |expression| {
        number(expression, "scope count or record number")
    })
}

pub fn parse_scan_block_with(
    source: &str,
    evaluate: impl FnMut(&str) -> CommandResult<usize>,
) -> CommandResult<ScanBlock<'_>> {
    let (header, body, end) = block_parts(source, "SCAN", &["ENDSCAN"])?;
    let mut header = Parts::new(header)?;
    header.require("SCAN")?;
    Parts::new(end)?.finish_after("ENDSCAN")?;
    let scope = parse_scope_with(header.until(&[]), evaluate)?;
    Ok(ScanBlock { scope, body })
}

impl Parts<'_> {
    fn finish_after(mut self, word: &str) -> CommandResult<()> {
        self.require(word)?;
        self.finish()
    }
}

impl ScanBlock<'_> {
    pub fn execute<C: ScopeCursor, S>(
        &self,
        cursor: &mut C,
        state: &mut S,
        evaluate: impl FnMut(&mut C, &mut S, &str) -> CommandResult<bool>,
        mut execute: impl FnMut(&mut C, &mut S, &str) -> CommandResult<LoopControl>,
    ) -> CommandResult<usize> {
        self.scope.walk(
            ScopeCommand::Scan,
            cursor,
            state,
            evaluate,
            |cursor, state| execute(cursor, state, self.body),
        )
    }
}

/// A field or expression value at the command boundary. Text and memo values
/// contain bytes in the caller's code page. Dates use YYYYMMDD.
#[derive(Clone, Debug, PartialEq)]
pub enum CommandValue {
    Null,
    Text(Vec<u8>),
    Memo(Vec<u8>),
    Binary(Vec<u8>),
    Number(f64),
    Currency(i64),
    Logical(bool),
    Date([u8; 8]),
    DateTime(String),
}

impl CommandValue {
    fn numeric(&self) -> CommandResult<f64> {
        match self {
            Self::Number(number) => finite(*number),
            Self::Currency(amount) => Ok(*amount as f64 / 10_000.0),
            _ => Err("expected a numeric value".into()),
        }
    }

    fn condition(&self) -> CommandResult<bool> {
        match self {
            Self::Logical(value) => Ok(*value),
            Self::Null => Ok(false),
            _ => Err("expected a logical value".into()),
        }
    }
}

fn finite(value: f64) -> CommandResult<f64> {
    if value.is_finite() {
        Ok(value)
    } else {
        Err("numeric overflow".into())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AggregateKind {
    Sum,
    Average,
    Count,
    Calculate,
}

impl AggregateKind {
    fn scope_command(self) -> ScopeCommand {
        match self {
            Self::Sum => ScopeCommand::Sum,
            Self::Average => ScopeCommand::Average,
            Self::Count => ScopeCommand::Count,
            Self::Calculate => ScopeCommand::Calculate,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Calculation {
    Sum(String),
    Average(String),
    Count(Option<String>),
    Min(String),
    Max(String),
    Variance(String),
    StandardDeviation(String),
    Npv {
        rate: String,
        flow: String,
        initial: Option<String>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AggregateTarget {
    Display,
    Variables(Vec<String>),
    Array(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AggregateSpec {
    pub kind: AggregateKind,
    /// An empty SUM or AVERAGE list selects all numeric fields.
    pub calculations: Vec<Calculation>,
    pub scope: ScopeSpec,
    pub target: AggregateTarget,
    pub work_area: Option<String>,
}

pub fn parse_aggregate_command(line: &str) -> CommandResult<AggregateSpec> {
    parse_aggregate_with(line, |expression| {
        number(expression, "scope count or record number")
    })
}

pub fn parse_aggregate_with(
    line: &str,
    mut evaluate_scope: impl FnMut(&str) -> CommandResult<usize>,
) -> CommandResult<AggregateSpec> {
    let mut parts = Parts::new(line)?;
    let kind = match parts.pop().to_ascii_uppercase().as_str() {
        "SUM" => AggregateKind::Sum,
        "AVERAGE" => AggregateKind::Average,
        "COUNT" => AggregateKind::Count,
        "CALCULATE" => AggregateKind::Calculate,
        _ => return Err("expected SUM, AVERAGE, COUNT or CALCULATE".into()),
    };
    let keys = &["TO", "IN"];
    let source = take_operand(&mut parts, true, keys);
    let calculations = match kind {
        AggregateKind::Count => {
            if !source.is_empty() {
                return Err("COUNT takes scope clauses but no expression list".into());
            }
            vec![Calculation::Count(None)]
        }
        AggregateKind::Calculate => comma_list(source)?
            .into_iter()
            .map(parse_calculation)
            .collect::<CommandResult<_>>()?,
        _ if source.is_empty() => Vec::new(),
        AggregateKind::Sum => comma_list(source)?
            .into_iter()
            .map(|expr| Calculation::Sum(expr.into()))
            .collect(),
        AggregateKind::Average => comma_list(source)?
            .into_iter()
            .map(|expr| Calculation::Average(expr.into()))
            .collect(),
    };
    let mut spec = AggregateSpec {
        kind,
        calculations,
        scope: ScopeSpec::default(),
        target: AggregateTarget::Display,
        work_area: None,
    };
    while !parts.done() {
        if spec.target == AggregateTarget::Display && parts.take("TO") {
            spec.target = if parts.take("ARRAY") && kind != AggregateKind::Count {
                AggregateTarget::Array(identifier(parts.pop())?)
            } else {
                let targets = comma_list(take_operand(&mut parts, true, keys))?;
                if kind == AggregateKind::Count && targets.len() != 1 {
                    return Err("COUNT TO requires one variable".into());
                }
                AggregateTarget::Variables(
                    targets
                        .into_iter()
                        .map(variable_target)
                        .collect::<CommandResult<_>>()?,
                )
            };
        } else if kind == AggregateKind::Calculate && spec.work_area.is_none() && parts.take("IN") {
            let work_area = take_operand(&mut parts, true, keys);
            required(work_area, "work area")?;
            spec.work_area = Some(work_area.into());
        } else {
            read_scope_clause(&mut parts, &mut spec.scope, keys, &mut evaluate_scope)?;
        }
    }
    Ok(spec)
}

fn parse_calculation(source: &str) -> CommandResult<Calculation> {
    let (name, args) = source
        .split_once('(')
        .ok_or("expected a CALCULATE function")?;
    let args = args
        .strip_suffix(')')
        .ok_or("expected a closing parenthesis")?
        .trim();
    let name = name.trim().to_ascii_uppercase();
    if args.is_empty() && matches!(name.as_str(), "COUNT" | "CNT") {
        return Ok(Calculation::Count(None));
    }
    let args = comma_list(args)?;
    if let ("NPV", [rate, flow, initial @ ..]) = (name.as_str(), args.as_slice())
        && initial.len() <= 1
    {
        return Ok(Calculation::Npv {
            rate: (*rate).into(),
            flow: (*flow).into(),
            initial: initial.first().map(|expr| (*expr).into()),
        });
    }
    let [expression] = args.as_slice() else {
        return Err(format!("invalid number of arguments for {name}"));
    };
    let expr = (*expression).into();
    Ok(match name.as_str() {
        "SUM" => Calculation::Sum(expr),
        "AVG" => Calculation::Average(expr),
        "COUNT" | "CNT" => Calculation::Count(Some(expr)),
        "MIN" => Calculation::Min(expr),
        "MAX" => Calculation::Max(expr),
        "VAR" => Calculation::Variance(expr),
        "STD" => Calculation::StandardDeviation(expr),
        _ => return Err(format!("unknown CALCULATE function {name:?}")),
    })
}

#[derive(Clone, Debug, PartialEq)]
pub struct AggregateOutput {
    pub values: Vec<CommandValue>,
    pub tally: usize,
}

impl AggregateOutput {
    pub fn store(
        &self,
        target: &AggregateTarget,
        mut assign: impl FnMut(&str, CommandValue) -> CommandResult<()>,
        arrays: &mut BTreeMap<String, Vec<CommandValue>>,
    ) -> CommandResult<()> {
        match target {
            AggregateTarget::Display => {}
            AggregateTarget::Variables(names) => {
                for (name, value) in names.iter().zip(&self.values) {
                    assign(name, value.clone())?;
                }
            }
            AggregateTarget::Array(name) => {
                let array = arrays.entry(name.clone()).or_default();
                store_array_prefix(array, self.values.clone());
            }
        }
        Ok(())
    }
}

impl AggregateSpec {
    pub fn execute<C: ScopeCursor>(
        &self,
        cursor: &mut C,
        numeric_fields: &[&str],
        evaluate: impl FnMut(&mut C, &str) -> CommandResult<CommandValue>,
    ) -> CommandResult<AggregateOutput> {
        self.execute_with_collation(cursor, numeric_fields, evaluate, <[u8]>::cmp)
    }

    pub fn execute_with_collation<C: ScopeCursor>(
        &self,
        cursor: &mut C,
        numeric_fields: &[&str],
        evaluate: impl FnMut(&mut C, &str) -> CommandResult<CommandValue>,
        mut compare_text: impl FnMut(&[u8], &[u8]) -> Ordering,
    ) -> CommandResult<AggregateOutput> {
        let implicit;
        let calculations = if self.calculations.is_empty() {
            implicit = numeric_fields
                .iter()
                .map(|field| match self.kind {
                    AggregateKind::Average => Calculation::Average((*field).into()),
                    _ => Calculation::Sum((*field).into()),
                })
                .collect::<Vec<_>>();
            &implicit
        } else {
            &self.calculations
        };
        let mut state = (evaluate, vec![Accumulator::default(); calculations.len()]);
        let tally = self.scope.walk(
            self.kind.scope_command(),
            cursor,
            &mut state,
            |cursor, (evaluate, _), condition| evaluate(cursor, condition)?.condition(),
            |cursor, (evaluate, accumulators)| {
                for (accumulator, calculation) in accumulators.iter_mut().zip(calculations) {
                    accumulator.push(
                        calculation,
                        |expr| evaluate(cursor, expr),
                        &mut compare_text,
                    )?;
                }
                Ok(LoopControl::Continue)
            },
        )?;
        let values = state
            .1
            .into_iter()
            .zip(calculations)
            .map(|(accumulator, calculation)| accumulator.finish(calculation))
            .collect::<CommandResult<_>>()?;
        Ok(AggregateOutput { values, tally })
    }
}

#[derive(Clone, Debug, Default)]
struct Accumulator {
    rows: usize,
    sum: f64,
    mean: f64,
    squares: f64,
    extremum: Option<CommandValue>,
    discount: f64,
    rate: f64,
}

impl Accumulator {
    fn push(
        &mut self,
        calculation: &Calculation,
        mut evaluate: impl FnMut(&str) -> CommandResult<CommandValue>,
        compare_text: &mut impl FnMut(&[u8], &[u8]) -> Ordering,
    ) -> CommandResult<()> {
        let expression = match calculation {
            Calculation::Count(None) => {
                self.rows += 1;
                return Ok(());
            }
            Calculation::Npv {
                rate,
                flow,
                initial,
            } => {
                let flow = evaluate(flow)?;
                if flow == CommandValue::Null {
                    return Ok(());
                }
                if self.rows == 0 {
                    self.rate = 1.0 + evaluate(rate)?.numeric()?;
                    if self.rate == 0.0 {
                        return Err("NPV discount factor is zero".into());
                    }
                    self.discount = 1.0;
                    if let Some(initial) = initial {
                        self.sum = evaluate(initial)?.numeric()?;
                    }
                }
                self.discount = finite(self.discount * self.rate)?;
                self.sum = finite(self.sum + flow.numeric()? / self.discount)?;
                self.rows += 1;
                return Ok(());
            }
            Calculation::Sum(expr)
            | Calculation::Average(expr)
            | Calculation::Count(Some(expr))
            | Calculation::Min(expr)
            | Calculation::Max(expr)
            | Calculation::Variance(expr)
            | Calculation::StandardDeviation(expr) => expr,
        };
        let value = evaluate(expression)?;
        if value == CommandValue::Null {
            return Ok(());
        }
        self.rows += 1;
        match calculation {
            Calculation::Count(_) => {}
            Calculation::Min(_) | Calculation::Max(_) => {
                let comparison = compare_values(
                    &value,
                    self.extremum.as_ref().unwrap_or(&value),
                    compare_text,
                )?;
                let wanted = if matches!(calculation, Calculation::Min(_)) {
                    Ordering::Less
                } else {
                    Ordering::Greater
                };
                if self.extremum.is_none() || comparison == wanted {
                    self.extremum = Some(value);
                }
            }
            Calculation::Variance(_) | Calculation::StandardDeviation(_) => {
                let number = value.numeric()?;
                let delta = number - self.mean;
                self.mean += delta / self.rows as f64;
                self.squares = finite(self.squares + delta * (number - self.mean))?;
            }
            _ => self.sum = finite(self.sum + value.numeric()?)?,
        }
        Ok(())
    }

    fn finish(self, calculation: &Calculation) -> CommandResult<CommandValue> {
        let value = match calculation {
            Calculation::Count(_) => self.rows as f64,
            Calculation::Min(_) | Calculation::Max(_) => {
                return Ok(self.extremum.unwrap_or(CommandValue::Null));
            }
            Calculation::Average(_) if self.rows != 0 => self.sum / self.rows as f64,
            Calculation::Variance(_) | Calculation::StandardDeviation(_) if self.rows > 1 => {
                let variance = (self.squares / (self.rows - 1) as f64).max(0.0);
                if matches!(calculation, Calculation::StandardDeviation(_)) {
                    variance.sqrt()
                } else {
                    variance
                }
            }
            _ => self.sum,
        };
        finite(value).map(CommandValue::Number)
    }
}

fn compare_values(
    left: &CommandValue,
    right: &CommandValue,
    compare_text: &mut impl FnMut(&[u8], &[u8]) -> Ordering,
) -> CommandResult<Ordering> {
    match (left, right) {
        (CommandValue::Text(left), CommandValue::Text(right)) => Ok(compare_text(left, right)),
        (CommandValue::Date(left), CommandValue::Date(right)) => Ok(left.cmp(right)),
        (CommandValue::DateTime(left), CommandValue::DateTime(right)) => Ok(left.cmp(right)),
        (CommandValue::Currency(left), CommandValue::Currency(right)) => Ok(left.cmp(right)),
        _ => left
            .numeric()?
            .partial_cmp(&right.numeric()?)
            .ok_or_else(|| "incomparable values".into()),
    }
}

fn store_array_prefix<T>(array: &mut Vec<T>, values: Vec<T>) {
    let end = array.len().min(values.len());
    array.splice(..end, values);
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FieldSelection {
    pub fields: Vec<String>,
    pub like: Vec<String>,
    pub except: Vec<String>,
}

impl FieldSelection {
    /// An explicit field list establishes transfer order. Skeletons preserve table order.
    pub fn indices(&self, fields: &[TransferField]) -> CommandResult<Vec<usize>> {
        let mut indices = if self.fields.is_empty() {
            (0..fields.len()).collect()
        } else {
            let mut seen = BTreeSet::new();
            self.fields
                .iter()
                .map(|name| {
                    let index = fields
                        .iter()
                        .position(|field| is_word(&field.name, name))
                        .ok_or_else(|| format!("unknown field {name}"))?;
                    if !seen.insert(index) {
                        return Err(format!("duplicate field {name}"));
                    }
                    Ok(index)
                })
                .collect::<CommandResult<Vec<_>>>()?
        };
        indices.retain(|&index| {
            let name = fields[index].name.as_bytes();
            (self.like.is_empty()
                || self
                    .like
                    .iter()
                    .any(|pattern| matches_skeleton(pattern.as_bytes(), name)))
                && !self
                    .except
                    .iter()
                    .any(|pattern| matches_skeleton(pattern.as_bytes(), name))
        });
        Ok(indices)
    }
}

fn matches_skeleton(pattern: &[u8], name: &[u8]) -> bool {
    let (mut p, mut n, mut retry) = (0, 0, None);
    while n < name.len() {
        match pattern.get(p) {
            Some(b'*') => {
                p += 1;
                retry = Some((p, n));
            }
            Some(ch) if *ch == b'?' || ch.eq_ignore_ascii_case(&name[n]) => {
                p += 1;
                n += 1;
            }
            _ => {
                let Some((after_star, previous)) = retry else {
                    return false;
                };
                p = after_star;
                n = previous + 1;
                retry = Some((p, n));
            }
        }
    }
    pattern[p..].iter().all(|&byte| byte == b'*')
}

fn read_fields(parts: &mut Parts<'_>, keys: &[&str], scope: bool) -> CommandResult<FieldSelection> {
    let mut result = FieldSelection::default();
    loop {
        let mode = if parts.take("LIKE") {
            &mut result.like
        } else if parts.take("EXCEPT") {
            &mut result.except
        } else if result.like.is_empty() && result.except.is_empty() && result.fields.is_empty() {
            &mut result.fields
        } else {
            break;
        };
        if !mode.is_empty() {
            return Err("duplicate FIELDS clause".into());
        }
        let start = parts.first;
        while !parts.done()
            && !keyword(parts.peek(), &["LIKE", "EXCEPT", "FIELDS"])
            && !(scope && keyword(parts.peek(), SCOPE_KEYS))
            && !keyword(parts.peek(), keys)
        {
            parts.pop();
        }
        let values = comma_list(parts.between(start, parts.first))?;
        for value in values {
            let value = argument(value).to_ascii_uppercase();
            if value.is_empty() || !value.bytes().all(|ch| name_byte(ch) || b"*?".contains(&ch)) {
                return Err(format!("invalid field name or skeleton {value:?}"));
            }
            mode.push(value);
        }
        if !result.fields.is_empty() || !keyword(parts.peek(), &["LIKE", "EXCEPT"]) {
            break;
        }
    }
    Ok(result)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TransferField {
    pub name: String,
    /// xBase field descriptor type byte.
    pub kind: u8,
    pub width: usize,
    pub decimals: u8,
}

impl From<&crate::dbf::Field> for TransferField {
    fn from(field: &crate::dbf::Field) -> Self {
        Self {
            name: field.name.clone(),
            kind: field.kind,
            width: field.width,
            decimals: field.decimals,
        }
    }
}

impl TransferField {
    pub fn blank(&self) -> CommandValue {
        match self.kind {
            b'C' => CommandValue::Text(vec![b' '; self.width.min(MAX_TRANSFER_BYTES)]),
            b'V' => CommandValue::Text(Vec::new()),
            b'M' => CommandValue::Memo(Vec::new()),
            b'Q' | b'W' | b'G' | b'P' => CommandValue::Binary(Vec::new()),
            b'Y' => CommandValue::Currency(0),
            b'L' => CommandValue::Logical(false),
            b'D' => CommandValue::Date(*b"        "),
            b'T' => CommandValue::DateTime(String::new()),
            _ => CommandValue::Number(0.0),
        }
    }

    fn memo(&self) -> bool {
        matches!(self.kind, b'M' | b'W')
    }

    fn text_export(&self) -> bool {
        !self.memo() && !matches!(self.kind, b'G' | b'P' | b'Q')
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScatterMode {
    Memvar,
    Name { var: String, additive: bool },
    Array(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GatherMode {
    Memvar,
    Name(String),
    Array(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScatterSpec {
    pub mode: ScatterMode,
    pub fields: FieldSelection,
    pub memo: bool,
    pub blank: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GatherSpec {
    pub mode: GatherMode,
    pub fields: FieldSelection,
    pub memo: bool,
}

pub fn parse_scatter_command(line: &str) -> CommandResult<ScatterSpec> {
    let (mode, fields, memo, blank) = parse_record_transfer(line, true)?;
    Ok(ScatterSpec {
        mode,
        fields,
        memo,
        blank,
    })
}

pub fn parse_gather_command(line: &str) -> CommandResult<GatherSpec> {
    let (mode, fields, memo, _) = parse_record_transfer(line, false)?;
    let mode = match mode {
        ScatterMode::Memvar => GatherMode::Memvar,
        ScatterMode::Name { var, .. } => GatherMode::Name(var),
        ScatterMode::Array(name) => GatherMode::Array(name),
    };
    Ok(GatherSpec { mode, fields, memo })
}

fn parse_record_transfer(
    line: &str,
    scatter: bool,
) -> CommandResult<(ScatterMode, FieldSelection, bool, bool)> {
    let mut parts = Parts::new(line)?;
    parts.require(if scatter { "SCATTER" } else { "GATHER" })?;
    let mut mode = None;
    let mut fields = None;
    let mut memo = false;
    let mut blank = false;
    let mut additive = false;
    let keys = &["MEMVAR", "NAME", "TO", "FROM", "MEMO", "BLANK", "ADDITIVE"];
    while !parts.done() {
        let key = parts.pop().to_ascii_uppercase();
        let destination = match key.as_str() {
            "FIELDS" if fields.is_none() => {
                fields = Some(read_fields(&mut parts, keys, false)?);
                continue;
            }
            "MEMO" if !memo => {
                memo = true;
                continue;
            }
            "BLANK" if scatter && !blank => {
                blank = true;
                continue;
            }
            "ADDITIVE" if scatter && !additive => {
                additive = true;
                continue;
            }
            "MEMVAR" => ScatterMode::Memvar,
            "NAME" => ScatterMode::Name {
                var: variable_target(parts.pop())?,
                additive: false,
            },
            "TO" if scatter => ScatterMode::Array(identifier(parts.pop())?),
            "FROM" if !scatter => {
                if parts.take("MEMVAR") {
                    ScatterMode::Memvar
                } else if parts.take("NAME") {
                    ScatterMode::Name {
                        var: variable_target(parts.pop())?,
                        additive: false,
                    }
                } else {
                    ScatterMode::Array(identifier(parts.pop())?)
                }
            }
            _ => return Err(format!("unexpected record transfer clause {key:?}")),
        };
        if mode.replace(destination).is_some() {
            return Err("multiple record transfer modes".into());
        }
    }
    let mut mode = mode.unwrap_or(ScatterMode::Memvar);
    if additive {
        let ScatterMode::Name { additive, .. } = &mut mode else {
            return Err("SCATTER ADDITIVE requires NAME".into());
        };
        *additive = true;
    }
    Ok((mode, fields.unwrap_or_default(), memo, blank))
}

pub type NamedValues = BTreeMap<String, CommandValue>;

/// Storage for simple command variables, arrays, and SCATTER NAME objects.
/// The caller can adapt a native object model using the field selection helpers.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TransferMemory {
    pub memvars: NamedValues,
    pub arrays: BTreeMap<String, Vec<CommandValue>>,
    pub objects: BTreeMap<String, NamedValues>,
}

fn record_transfer_indices(
    selection: &FieldSelection,
    fields: &[TransferField],
    memo: bool,
) -> CommandResult<Vec<usize>> {
    Ok(selection
        .indices(fields)?
        .into_iter()
        .filter(|&i| !matches!(fields[i].kind, b'G' | b'P') && (memo || !fields[i].memo()))
        .collect())
}

fn get_named<'a, T>(map: &'a BTreeMap<String, T>, name: &str) -> Option<&'a T> {
    map.get(name).or_else(|| {
        map.iter()
            .find_map(|(key, value)| is_word(key, name).then_some(value))
    })
}

fn set_named(map: &mut NamedValues, name: &str, value: CommandValue, preserve: bool) {
    if let Some((_, previous)) = map.iter_mut().find(|(key, _)| is_word(key, name)) {
        if !preserve {
            *previous = value;
        }
    } else {
        map.insert(name.to_ascii_uppercase(), value);
    }
}

impl ScatterSpec {
    pub fn execute(
        &self,
        fields: &[TransferField],
        row: Option<&[CommandValue]>,
        memory: &mut TransferMemory,
    ) -> CommandResult<()> {
        let selected = record_transfer_indices(&self.fields, fields, self.memo)?;
        if !self.blank && row.is_none_or(|row| row.len() != fields.len()) {
            return Err("SCATTER requires a current record matching the table structure".into());
        }
        let values = selected.into_iter().map(|index| {
            let field = &fields[index];
            let value = if self.blank {
                field.blank()
            } else {
                row.expect("checked row")[index].clone()
            };
            (field.name.as_str(), value)
        });
        match &self.mode {
            ScatterMode::Memvar => {
                for (field, value) in values {
                    set_named(&mut memory.memvars, field, value, false);
                }
            }
            ScatterMode::Array(name) => {
                store_array_prefix(
                    memory.arrays.entry(name.to_ascii_uppercase()).or_default(),
                    values.map(|(_, value)| value).collect(),
                );
            }
            ScatterMode::Name { var, additive } => {
                let object = memory.objects.entry(var.to_ascii_uppercase()).or_default();
                if !additive {
                    object.clear();
                }
                for (field, value) in values {
                    set_named(object, field, value, self.blank && *additive);
                }
            }
        }
        Ok(())
    }
}

impl GatherSpec {
    /// Produce the field replacements for the current record in transfer order.
    pub fn replacements(
        &self,
        fields: &[TransferField],
        memory: &TransferMemory,
    ) -> CommandResult<Vec<(usize, CommandValue)>> {
        let indices = record_transfer_indices(&self.fields, fields, self.memo)?;
        let named = |values: &NamedValues| {
            indices
                .iter()
                .filter_map(|&index| {
                    get_named(values, &fields[index].name)
                        .cloned()
                        .map(|value| (index, value))
                })
                .collect()
        };
        Ok(match &self.mode {
            GatherMode::Memvar => named(&memory.memvars),
            GatherMode::Name(name) => named(
                get_named(&memory.objects, name).ok_or_else(|| format!("unknown object {name}"))?,
            ),
            GatherMode::Array(name) => {
                let array = get_named(&memory.arrays, name)
                    .ok_or_else(|| format!("unknown array {name}"))?;
                indices.into_iter().zip(array.iter().cloned()).collect()
            }
        })
    }

    pub fn execute(
        &self,
        fields: &[TransferField],
        row: &mut [CommandValue],
        memory: &TransferMemory,
    ) -> CommandResult<()> {
        if row.len() != fields.len() {
            return Err("GATHER requires a current record matching the table structure".into());
        }
        for (index, value) in self.replacements(fields, memory)? {
            row[index] = value;
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CopyFormat {
    Dbf,
    /// `with_char` surrounds character values. `delimiter` separates columns.
    Delimited {
        with_char: Option<u8>,
        delimiter: u8,
    },
    Csv,
    Sdf,
    TypeFox2x,
}

const FORMATS: &[&str] = &["DELIMITED", "CSV", "SDF", "FOX2X"];
const COPY_KEYS: &[&str] = &[
    "TO",
    "FIELDS",
    "TYPE",
    "AS",
    "DELIMITED",
    "CSV",
    "SDF",
    "FOX2X",
];
const APPEND_KEYS: &[&str] = &[
    "FIELDS",
    "FOR",
    "TYPE",
    "AS",
    "DELIMITED",
    "CSV",
    "SDF",
    "FOX2X",
];

impl CopyFormat {
    pub fn default_extension(self) -> &'static str {
        match self {
            Self::Delimited { .. } | Self::Sdf => "txt",
            Self::Csv => "csv",
            Self::Dbf | Self::TypeFox2x => "dbf",
        }
    }

    fn punctuation(self) -> Option<(u8, Option<u8>)> {
        match self {
            Self::Csv => Some((b',', Some(b'"'))),
            Self::Delimited {
                with_char,
                delimiter,
            } => Some((delimiter, with_char)),
            _ => None,
        }
    }
}

fn format_byte(token: &str) -> CommandResult<Option<u8>> {
    required(token, "delimiter")?;
    let value = argument(token);
    let byte = if is_word(token, "BLANK") {
        b' '
    } else if is_word(token, "TAB") {
        b'\t'
    } else {
        match value.as_bytes() {
            [] => return Ok(None),
            [byte] => *byte,
            _ => return Err("file delimiters must contain one byte".into()),
        }
    };
    if matches!(byte, b'\r' | b'\n' | 0) {
        return Err("invalid file delimiter".into());
    }
    Ok(Some(byte))
}

fn read_copy_format(parts: &mut Parts<'_>) -> CommandResult<CopyFormat> {
    parts.take("TYPE");
    let format = match parts.pop().to_ascii_uppercase().as_str() {
        "CSV" => CopyFormat::Csv,
        "SDF" => CopyFormat::Sdf,
        "FOX2X" => CopyFormat::TypeFox2x,
        "DELIMITED" => {
            let mut separator = None;
            let mut quote = None;
            while parts.take("WITH") {
                if parts.take("CHARACTER") || keyword(parts.peek(), &["BLANK", "TAB"]) {
                    if separator.is_some() {
                        return Err("multiple field separators".into());
                    }
                    separator =
                        Some(format_byte(parts.pop())?.ok_or("field separator cannot be empty")?);
                } else {
                    if quote.is_some() {
                        return Err("multiple character delimiters".into());
                    }
                    quote = Some(format_byte(parts.pop())?);
                }
            }
            let delimiter = separator.unwrap_or(b',');
            let with_char = quote.unwrap_or(Some(b'"'));
            check_punctuation(delimiter, with_char)?;
            CopyFormat::Delimited {
                with_char,
                delimiter,
            }
        }
        _ => return Err("expected CSV, DELIMITED, SDF or FOX2X".into()),
    };
    Ok(format)
}

fn check_punctuation(separator: u8, quote: Option<u8>) -> CommandResult<()> {
    if matches!(separator, b'\r' | b'\n' | 0)
        || quote.is_some_and(|quote| matches!(quote, b'\r' | b'\n' | 0) || quote == separator)
    {
        return Err("invalid file delimiter".into());
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CopySpec {
    pub file: String,
    pub format: CopyFormat,
    pub fields: FieldSelection,
    pub scope: ScopeSpec,
    pub code_page: Option<u16>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppendFromSpec {
    pub file: String,
    pub format: CopyFormat,
    pub fields: FieldSelection,
    pub for_expr: Option<String>,
    pub code_page: Option<u16>,
}

pub fn parse_copy_to(line: &str) -> CommandResult<CopySpec> {
    parse_copy_to_with(line, |expression| {
        number(expression, "scope count or record number")
    })
}

pub fn parse_copy_to_with(
    line: &str,
    evaluate_scope: impl FnMut(&str) -> CommandResult<usize>,
) -> CommandResult<CopySpec> {
    parse_copy(line, evaluate_scope, None)
}

pub(in crate::runtime::prg) fn parse_copy_runtime(line: &str) -> CommandResult<CopySpec> {
    parse_copy(
        line,
        |expression| number(expression, "scope count or record number"),
        Some(CopyFormat::Dbf),
    )
}

fn parse_copy(
    line: &str,
    mut evaluate_scope: impl FnMut(&str) -> CommandResult<usize>,
    default_format: Option<CopyFormat>,
) -> CommandResult<CopySpec> {
    let mut parts = Parts::new(line)?;
    parts.require("COPY")?;
    let mut file = None;
    let mut fields = None;
    let mut format = None;
    let mut code_page = None;
    let mut scope = ScopeSpec::default();
    while !parts.done() {
        if file.is_none() && parts.take("TO") {
            let token = parts.pop();
            required(token, "COPY TO file name")?;
            file = Some(argument(token));
        } else if fields.is_none() && parts.take("FIELDS") {
            fields = Some(read_fields(&mut parts, COPY_KEYS, true)?);
        } else if code_page.is_none() && parts.take("AS") {
            code_page = Some(number(parts.pop(), "code page")?);
        } else if format.is_none()
            && (is_word(parts.peek(), "TYPE") || keyword(parts.peek(), FORMATS))
        {
            format = Some(read_copy_format(&mut parts)?);
        } else {
            read_scope_clause(&mut parts, &mut scope, COPY_KEYS, &mut evaluate_scope)?;
        }
    }
    Ok(CopySpec {
        file: file.ok_or("expected COPY TO file name")?,
        format: format
            .or(default_format)
            .ok_or("expected an explicit COPY TO format")?,
        fields: fields.unwrap_or_default(),
        scope,
        code_page,
    })
}

pub fn parse_append_from(line: &str) -> CommandResult<AppendFromSpec> {
    parse_append(line, None)
}

pub(in crate::runtime::prg) fn parse_append_runtime(line: &str) -> CommandResult<AppendFromSpec> {
    parse_append(line, Some(CopyFormat::Dbf))
}

fn parse_append(line: &str, default_format: Option<CopyFormat>) -> CommandResult<AppendFromSpec> {
    let mut parts = Parts::new(line)?;
    parts.require("APPEND")?;
    parts.require("FROM")?;
    let token = parts.pop();
    required(token, "APPEND FROM file name")?;
    let mut spec = AppendFromSpec {
        file: argument(token),
        format: CopyFormat::Csv,
        fields: FieldSelection::default(),
        for_expr: None,
        code_page: None,
    };
    let mut has_fields = false;
    let mut has_format = false;
    while !parts.done() {
        if !has_fields && parts.take("FIELDS") {
            spec.fields = read_fields(&mut parts, APPEND_KEYS, false)?;
            has_fields = true;
        } else if spec.for_expr.is_none() && parts.take("FOR") {
            let expression = parts.until(APPEND_KEYS);
            required(expression, "APPEND FROM filter")?;
            spec.for_expr = Some(expression.into());
        } else if spec.code_page.is_none() && parts.take("AS") {
            spec.code_page = Some(number(parts.pop(), "code page")?);
        } else if !has_format && (is_word(parts.peek(), "TYPE") || keyword(parts.peek(), FORMATS)) {
            spec.format = read_copy_format(&mut parts)?;
            if spec.format == CopyFormat::TypeFox2x {
                return Err("APPEND FROM text requires CSV, DELIMITED or SDF".into());
            }
            has_format = true;
        } else {
            return Err(format!("unexpected APPEND FROM clause {:?}", parts.peek()));
        }
    }
    if !has_format {
        spec.format = default_format.ok_or("expected an explicit APPEND FROM text format")?;
    }
    Ok(spec)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CopyOutput {
    pub data: Vec<u8>,
    /// FPT sidecar for FOX2X tables with memo fields.
    pub memo: Option<Vec<u8>>,
}

/// Encode selected fields in the supplied order. Text formats omit memo,
/// general, picture, Blob, and Varbinary data.
pub fn serialize_copy(
    format: CopyFormat,
    fields: &[TransferField],
    rows: &[Vec<CommandValue>],
    environment: &SetEnvironment,
) -> CommandResult<CopyOutput> {
    if format == CopyFormat::TypeFox2x {
        return serialize_fox2x(fields, rows, Fox2xHeader::default());
    }
    if format == CopyFormat::Dbf {
        return Err("VFP DBF copy requires a source table image".into());
    }
    let selected: Vec<_> = fields
        .iter()
        .enumerate()
        .filter(|(_, field)| field.text_export())
        .collect();
    check_transfer_shape(fields.len(), rows.len())?;
    let mut data = Vec::new();
    if let Some((separator, quote)) = format.punctuation() {
        check_punctuation(separator, quote)?;
        if format == CopyFormat::Csv && !selected.is_empty() {
            for (column, (_, field)) in selected.iter().enumerate() {
                if column != 0 {
                    push_bytes(&mut data, &[separator])?;
                }
                write_delimited(&mut data, field.name.as_bytes(), separator, quote, false)?;
            }
            push_bytes(&mut data, b"\r\n")?;
        }
    }
    for row in rows {
        if row.len() != fields.len() {
            return Err("COPY TO record does not match field count".into());
        }
        for (column, &(index, field)) in selected.iter().enumerate() {
            let bytes = transfer_bytes(field, &row[index], format == CopyFormat::Sdf, environment)?;
            if let Some((separator, quote)) = format.punctuation() {
                if column != 0 {
                    push_bytes(&mut data, &[separator])?;
                }
                write_delimited(
                    &mut data,
                    &bytes,
                    separator,
                    quote,
                    matches!(field.kind, b'C' | b'V'),
                )?;
            } else {
                write_fixed(&mut data, &bytes, field.width, numeric_kind(field.kind))?;
            }
        }
        push_bytes(&mut data, b"\r\n")?;
    }
    Ok(CopyOutput { data, memo: None })
}

impl CopySpec {
    /// Collect and serialize the selected rows using the same live cursor as SCAN.
    pub fn execute<C: ScopeCursor>(
        &self,
        cursor: &mut C,
        fields: &[TransferField],
        environment: &SetEnvironment,
        evaluate: impl FnMut(&mut C, &str) -> CommandResult<bool>,
        mut read: impl FnMut(&mut C, usize) -> CommandResult<CommandValue>,
    ) -> CommandResult<CopyOutput> {
        let mut indices = self.fields.indices(fields)?;
        if self.format != CopyFormat::TypeFox2x {
            indices.retain(|&index| fields[index].text_export());
        }
        let selected: Vec<_> = indices.iter().map(|&index| fields[index].clone()).collect();
        let mut context = (evaluate, Vec::new(), 0usize);
        self.scope.walk(
            ScopeCommand::CopyTo,
            cursor,
            &mut context,
            |cursor, (evaluate, ..), expression| evaluate(cursor, expression),
            |cursor, (_, rows, size)| {
                check_transfer_shape(indices.len(), rows.len() + 1)?;
                let mut row = Vec::with_capacity(indices.len());
                for &index in &indices {
                    let value = read(cursor, index)?;
                    *size = size
                        .checked_add(value_storage_bytes(&value))
                        .filter(|&bytes| bytes <= MAX_TRANSFER_BYTES)
                        .ok_or("COPY TO record data limit exceeded")?;
                    row.push(value);
                }
                rows.push(row);
                Ok(LoopControl::Continue)
            },
        )?;
        serialize_copy(self.format, &selected, &context.1, environment)
    }
}

fn value_storage_bytes(value: &CommandValue) -> usize {
    match value {
        CommandValue::Text(bytes) | CommandValue::Memo(bytes) | CommandValue::Binary(bytes) => {
            bytes.len()
        }
        CommandValue::DateTime(value) => value.len(),
        _ => 0,
    }
}

fn check_transfer_shape(columns: usize, rows: usize) -> CommandResult<()> {
    if rows.saturating_mul(columns.max(1)) > MAX_TRANSFER_CELLS {
        Err("file transfer cell limit exceeded".into())
    } else {
        Ok(())
    }
}

fn push_bytes(output: &mut Vec<u8>, bytes: &[u8]) -> CommandResult<()> {
    if bytes.len() > MAX_TRANSFER_BYTES.saturating_sub(output.len()) {
        return Err("file transfer output limit exceeded".into());
    }
    output.extend_from_slice(bytes);
    Ok(())
}

fn write_delimited(
    output: &mut Vec<u8>,
    bytes: &[u8],
    separator: u8,
    quote: Option<u8>,
    quote_text: bool,
) -> CommandResult<()> {
    let needs_escape = bytes
        .iter()
        .any(|&byte| byte == separator || matches!(byte, b'\r' | b'\n') || Some(byte) == quote);
    if let Some(quote) = quote.filter(|_| quote_text || needs_escape) {
        push_bytes(output, &[quote])?;
        let mut first = 0;
        for (index, &byte) in bytes.iter().enumerate() {
            if byte == quote {
                push_bytes(output, &bytes[first..=index])?;
                push_bytes(output, &[quote])?;
                first = index + 1;
            }
        }
        push_bytes(output, &bytes[first..])?;
        push_bytes(output, &[quote])
    } else if needs_escape {
        Err("unquoted value contains a field or record separator".into())
    } else {
        push_bytes(output, bytes)
    }
}

fn write_fixed(output: &mut Vec<u8>, bytes: &[u8], width: usize, right: bool) -> CommandResult<()> {
    if bytes.len() > width {
        return Err("value exceeds fixed field width".into());
    }
    if width > MAX_TRANSFER_BYTES.saturating_sub(output.len()) {
        return Err("file transfer output limit exceeded".into());
    }
    if right {
        output.resize(output.len() + width - bytes.len(), b' ');
    }
    output.extend_from_slice(bytes);
    if !right {
        output.resize(output.len() + width - bytes.len(), b' ');
    }
    Ok(())
}

fn numeric_kind(kind: u8) -> bool {
    matches!(kind, b'N' | b'F' | b'I' | b'B' | b'Y')
}

fn transfer_bytes(
    field: &TransferField,
    value: &CommandValue,
    fixed: bool,
    environment: &SetEnvironment,
) -> CommandResult<Vec<u8>> {
    let bytes = match value {
        CommandValue::Null => Vec::new(),
        CommandValue::Text(bytes) if matches!(field.kind, b'C' | b'V') => {
            let end = if fixed {
                bytes.len()
            } else {
                bytes
                    .iter()
                    .rposition(|&byte| byte != b' ')
                    .map_or(0, |end| end + 1)
            };
            bytes[..end].to_vec()
        }
        CommandValue::Number(number) if numeric_kind(field.kind) => {
            let number = finite(*number)?;
            format!(
                "{number:.precision$}",
                precision = usize::from(field.decimals)
            )
            .into_bytes()
        }
        CommandValue::Currency(number) if numeric_kind(field.kind) => {
            let sign = if *number < 0 { "-" } else { "" };
            let amount = number.unsigned_abs();
            if field.decimals == 4 {
                format!("{sign}{}.{:04}", amount / 10_000, amount % 10_000).into_bytes()
            } else {
                format!(
                    "{:.precision$}",
                    value.numeric()?,
                    precision = usize::from(field.decimals)
                )
                .into_bytes()
            }
        }
        CommandValue::Logical(value) if field.kind == b'L' => {
            vec![if *value { b'T' } else { b'F' }]
        }
        CommandValue::Date(date) if field.kind == b'D' => {
            if fixed {
                date.to_vec()
            } else {
                display_date(date, environment)?
            }
        }
        CommandValue::DateTime(value) if field.kind == b'T' => value.as_bytes().to_vec(),
        _ => return Err(format!("value type does not match field {}", field.name)),
    };
    Ok(bytes)
}

fn display_date(date: &[u8; 8], environment: &SetEnvironment) -> CommandResult<Vec<u8>> {
    let separator = environment
        .mark
        .unwrap_or_else(|| environment.date.separator());
    let mut character = [0; 4];
    let separator = crate::text::encode_windows_1252(separator.encode_utf8(&mut character))
        .ok_or("date mark requires Windows-1252")?[0];
    if date == b"        " {
        return Ok(vec![separator, b' ', b' ', separator]);
    }
    if !date.iter().all(u8::is_ascii_digit) {
        return Err("invalid date field".into());
    }
    let year = &date[if environment.century { 0 } else { 2 }..4];
    let month = &date[4..6];
    let day = &date[6..];
    let parts = match environment.date.order(environment.regional_date_order) {
        DateOrder::Mdy => [month, day, year],
        DateOrder::Dmy => [day, month, year],
        DateOrder::Ymd => [year, month, day],
    };
    Ok(parts.join(&separator))
}

/// Parse transfer rows as raw fields. CSV consumes the first record as a
/// header. SDF uses byte widths in field order and retains padding.
pub fn parse_append_data(
    format: CopyFormat,
    bytes: &[u8],
    widths: &[usize],
) -> CommandResult<Vec<Vec<Vec<u8>>>> {
    if bytes.len() > MAX_TRANSFER_BYTES {
        return Err("file transfer input limit exceeded".into());
    }
    if let Some((separator, quote)) = format.punctuation() {
        check_punctuation(separator, quote)?;
        return read_delimited(bytes, separator, quote, format == CopyFormat::Csv);
    }
    if format != CopyFormat::Sdf {
        return Err("APPEND FROM text requires CSV, DELIMITED or SDF".into());
    }
    if widths.is_empty() || widths.contains(&0) {
        return Err("SDF requires positive field widths".into());
    }
    let width = widths
        .iter()
        .try_fold(0usize, |sum, &width| sum.checked_add(width))
        .filter(|&width| width <= MAX_TRANSFER_BYTES)
        .ok_or("SDF record width exceeds limit")?;
    let mut data = bytes;
    let mut rows = Vec::new();
    while !data.is_empty() {
        check_transfer_shape(widths.len(), rows.len() + 1)?;
        let (record, tail) = data.split_at_checked(width).ok_or("truncated SDF record")?;
        if record.iter().any(|byte| matches!(byte, b'\r' | b'\n')) {
            return Err("SDF record is shorter than the declared width".into());
        }
        let mut offset = 0;
        let row = widths
            .iter()
            .map(|&width| {
                let field = record[offset..offset + width].to_vec();
                offset += width;
                field
            })
            .collect();
        rows.push(row);
        data = match tail {
            [b'\r', b'\n', rest @ ..] | [b'\n', rest @ ..] | [b'\r', rest @ ..] => rest,
            [] => tail,
            _ => return Err("SDF record is longer than the declared width".into()),
        };
    }
    Ok(rows)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DelimitedState {
    Start,
    Bare,
    Quoted,
    Closed,
}

fn read_delimited(
    bytes: &[u8],
    separator: u8,
    quote: Option<u8>,
    mut skip_header: bool,
) -> CommandResult<Vec<Vec<Vec<u8>>>> {
    let mut rows = Vec::new();
    let mut row = Vec::new();
    let mut value = Vec::new();
    let mut cells = 0usize;
    let mut state = DelimitedState::Start;
    let mut input = bytes.iter().copied().peekable();
    while let Some(byte) = input.next() {
        if state == DelimitedState::Quoted {
            if Some(byte) != quote {
                value.push(byte);
            } else if input.peek() == Some(&byte) {
                input.next();
                value.push(byte);
            } else {
                state = DelimitedState::Closed;
            }
            continue;
        }
        if byte == separator || matches!(byte, b'\r' | b'\n') {
            push_cell(&mut row, &mut value, &mut cells)?;
            state = DelimitedState::Start;
            if byte != separator {
                if byte == b'\r' && input.peek() == Some(&b'\n') {
                    input.next();
                }
                if skip_header {
                    row.clear();
                    skip_header = false;
                } else {
                    rows.push(std::mem::take(&mut row));
                }
            }
        } else if state == DelimitedState::Start && Some(byte) == quote {
            state = DelimitedState::Quoted;
        } else if state == DelimitedState::Closed {
            return Err("unexpected character after quoted field".into());
        } else if Some(byte) == quote {
            return Err("unexpected quote in unquoted field".into());
        } else {
            state = DelimitedState::Bare;
            value.push(byte);
        }
    }
    if state == DelimitedState::Quoted {
        return Err("unterminated quoted field".into());
    }
    if !skip_header && (state != DelimitedState::Start || !row.is_empty()) {
        push_cell(&mut row, &mut value, &mut cells)?;
        rows.push(row);
    }
    Ok(rows)
}

fn push_cell(row: &mut Vec<Vec<u8>>, value: &mut Vec<u8>, cells: &mut usize) -> CommandResult<()> {
    *cells += 1;
    if *cells > MAX_TRANSFER_CELLS {
        return Err("file transfer cell limit exceeded".into());
    }
    row.push(std::mem::take(value));
    Ok(())
}

impl AppendFromSpec {
    /// Stage decoded and filtered rows. The caller publishes them as a table edit.
    pub fn decode(
        &self,
        bytes: &[u8],
        fields: &[TransferField],
        environment: &SetEnvironment,
        mut evaluate: impl FnMut(&[CommandValue], &str) -> CommandResult<bool>,
    ) -> CommandResult<Vec<Vec<CommandValue>>> {
        let selected: Vec<_> = self
            .fields
            .indices(fields)?
            .into_iter()
            .filter(|&index| fields[index].text_export())
            .collect();
        let widths: Vec<_> = selected.iter().map(|&index| fields[index].width).collect();
        let input = parse_append_data(self.format, bytes, &widths)?;
        check_transfer_shape(fields.len(), input.len())?;
        let mut rows = Vec::new();
        let mut size = 0usize;
        let width = fields
            .iter()
            .try_fold(0usize, |sum, field| sum.checked_add(field.width))
            .ok_or("APPEND FROM record width limit exceeded")?;
        if width.saturating_mul(input.len()) > MAX_TRANSFER_BYTES {
            return Err("APPEND FROM record data limit exceeded".into());
        }
        for raw in input {
            let mut row: Vec<_> = fields.iter().map(TransferField::blank).collect();
            for (index, bytes) in selected.iter().copied().zip(raw) {
                row[index] =
                    decode_transfer_field(&fields[index], bytes, self.format, environment)?;
            }
            if let Some(expression) = &self.for_expr
                && !evaluate(&row, expression)?
            {
                continue;
            }
            for value in &row {
                size = size
                    .checked_add(value_storage_bytes(value))
                    .filter(|&size| size <= MAX_TRANSFER_BYTES)
                    .ok_or("APPEND FROM record data limit exceeded")?;
            }
            rows.push(row);
        }
        Ok(rows)
    }
}

fn decode_transfer_field(
    field: &TransferField,
    mut bytes: Vec<u8>,
    format: CopyFormat,
    environment: &SetEnvironment,
) -> CommandResult<CommandValue> {
    if matches!(field.kind, b'C' | b'V') {
        bytes.truncate(field.width);
        if field.kind == b'C' {
            bytes.resize(field.width, b' ');
        }
        return Ok(CommandValue::Text(bytes));
    }
    let trimmed = bytes.trim_ascii();
    if trimmed.is_empty() {
        return Ok(field.blank());
    }
    if field.kind == b'L' {
        return Ok(match trimmed {
            b"T" | b"t" | b"Y" | b"y" | b".T." | b".t." => CommandValue::Logical(true),
            b"F" | b"f" | b"N" | b"n" | b"?" | b".F." | b".f." => CommandValue::Logical(false),
            _ => return Err(format!("invalid logical field {}", field.name)),
        });
    }
    let token = std::str::from_utf8(trimmed)
        .map_err(|_| format!("invalid field data in {}", field.name))?;
    match field.kind {
        b'D' => decode_transfer_date(token, format, environment).map(CommandValue::Date),
        b'T' => Ok(CommandValue::DateTime(token.into())),
        b'Y' => parse_currency(token).map(CommandValue::Currency),
        kind if numeric_kind(kind) => {
            finite(number(token, "field value")?).map(CommandValue::Number)
        }
        _ => Err(format!("unsupported text transfer type for {}", field.name)),
    }
}

pub(in crate::runtime::prg) fn parse_currency(token: &str) -> CommandResult<i64> {
    let negative = token.starts_with('-');
    let token = token.strip_prefix(['-', '+']).unwrap_or(token);
    let (whole, fraction) = token.split_once('.').unwrap_or((token, ""));
    if fraction.len() > 4
        || (whole.is_empty() && fraction.is_empty())
        || !whole
            .bytes()
            .chain(fraction.bytes())
            .all(|byte| byte.is_ascii_digit())
    {
        return Err("invalid currency field".into());
    }
    let whole = if whole.is_empty() {
        0
    } else {
        number::<i128>(whole, "currency value")?
    };
    let fraction_value = if fraction.is_empty() {
        0
    } else {
        number::<i128>(fraction, "currency fraction")? * 10_i128.pow(4 - fraction.len() as u32)
    };
    let amount = whole
        .checked_mul(10_000)
        .and_then(|whole| whole.checked_add(fraction_value))
        .ok_or("currency overflow")?;
    i64::try_from(if negative { -amount } else { amount }).map_err(|_| "currency overflow".into())
}

fn decode_transfer_date(
    token: &str,
    format: CopyFormat,
    environment: &SetEnvironment,
) -> CommandResult<[u8; 8]> {
    if token.bytes().all(|byte| !byte.is_ascii_digit()) {
        return Ok(*b"        ");
    }
    let (year, month, day) = if format == CopyFormat::Sdf {
        if token.len() != 8 || !token.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err("expected SDF date in YYYYMMDD form".into());
        }
        (&token[..4], &token[4..6], &token[6..])
    } else {
        let pieces: Vec<_> = token.split(|ch: char| !ch.is_ascii_digit()).collect();
        let [first, second, third] = pieces.as_slice() else {
            return Err("invalid delimited date".into());
        };
        match environment.date.order(environment.regional_date_order) {
            DateOrder::Mdy => (*third, *first, *second),
            DateOrder::Dmy => (*third, *second, *first),
            DateOrder::Ymd => (*first, *second, *third),
        }
    };
    let mut y: u16 = number(year, "date year")?;
    if year.len() == 2 {
        y += 1900;
    }
    let m: u8 = number(month, "date month")?;
    let d: u8 = number(day, "date day")?;
    super::super::date_literal(&format!("{y:04}-{m:02}-{d:02}"))
        .ok_or_else(|| "invalid transfer date".into())
}

/// Deterministic legacy DBF header metadata supplied by the caller.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Fox2xHeader {
    pub last_update: [u8; 3],
    pub code_page_mark: u8,
}

/// Write a FoxPro 2.x DBF and, when needed, its FPT sidecar.
pub fn serialize_fox2x(
    fields: &[TransferField],
    rows: &[Vec<CommandValue>],
    header: Fox2xHeader,
) -> CommandResult<CopyOutput> {
    if fields.is_empty() || fields.len() > 255 {
        return Err("FOX2X requires one to 255 fields".into());
    }
    check_transfer_shape(fields.len(), rows.len())?;
    let fields = fields
        .iter()
        .map(fox2x_field)
        .collect::<CommandResult<Vec<_>>>()?;
    let has_memo = fields
        .iter()
        .any(|field| matches!(field.kind, b'M' | b'G' | b'P'));
    let mut memo = has_memo.then(empty_memo).transpose()?;
    let header_len = 33 + 32 * fields.len();
    let record_len: usize = 1 + fields.iter().map(|field| field.width).sum::<usize>();
    let record_width = u16::try_from(record_len).map_err(|_| "FOX2X record width exceeds limit")?;
    let length = header_len + record_len.saturating_mul(rows.len()) + 1;
    if length > MAX_TRANSFER_BYTES {
        return Err("FOX2X output limit exceeded".into());
    }
    let mut data = vec![0; header_len];
    data[0] = if has_memo { 0xf5 } else { 0x03 };
    data[1..4].copy_from_slice(&header.last_update);
    data[4..8].copy_from_slice(&(rows.len() as u32).to_le_bytes());
    data[8..10].copy_from_slice(&(header_len as u16).to_le_bytes());
    data[10..12].copy_from_slice(&record_width.to_le_bytes());
    data[29] = header.code_page_mark;
    data[header_len - 1] = 0x0d;
    let mut names = BTreeSet::new();
    let mut offset = 1u32;
    for (field, descriptor) in fields
        .iter()
        .zip(data[32..header_len - 1].as_chunks_mut::<32>().0)
    {
        let name = identifier(&field.name)?;
        if name.len() > 10 || !names.insert(name.clone()) {
            return Err(format!("invalid or duplicate FOX2X field name {name}"));
        }
        descriptor[..name.len()].copy_from_slice(name.as_bytes());
        descriptor[11] = field.kind;
        descriptor[12..16].copy_from_slice(&offset.to_le_bytes());
        descriptor[16] = field.width as u8;
        descriptor[17] = field.decimals;
        offset += field.width as u32;
    }
    let environment = SetEnvironment::default();
    for row in rows {
        if row.len() != fields.len() {
            return Err("FOX2X record does not match field count".into());
        }
        data.push(b' ');
        for (field, value) in fields.iter().zip(row) {
            let blank;
            let value = if *value == CommandValue::Null && numeric_kind(field.kind) {
                blank = field.blank();
                &blank
            } else {
                value
            };
            let bytes = match (field.kind, value) {
                (b'M' | b'G' | b'P', value) => {
                    fox2x_memo(memo.as_mut().expect("memo fields"), field, value)?
                }
                (b'D', CommandValue::DateTime(date)) => {
                    if date.is_empty() {
                        b"        ".to_vec()
                    } else {
                        let date = date
                            .get(..10)
                            .and_then(super::super::date_literal)
                            .ok_or("expected ISO date at start of DateTime")?;
                        date.to_vec()
                    }
                }
                _ => transfer_bytes(field, value, true, &environment)?,
            };
            write_fixed(
                &mut data,
                &bytes,
                field.width,
                numeric_kind(field.kind) || matches!(field.kind, b'M' | b'G' | b'P'),
            )?;
        }
    }
    data.push(0x1a);
    Ok(CopyOutput { data, memo })
}

fn fox2x_field(field: &TransferField) -> CommandResult<TransferField> {
    let (kind, width, decimals) = match field.kind {
        b'W' | b'Q' | b'V' | b'M' => (b'M', 10, 0),
        b'G' | b'P' => (field.kind, 10, 0),
        b'Y' => (b'F', 21, 4),
        b'B' => (b'F', 20, field.decimals.min(18)),
        b'I' => (b'N', 11, 0),
        b'T' | b'D' => (b'D', 8, 0),
        b'L' => (b'L', 1, 0),
        b'C' | b'N' | b'F' => (field.kind, field.width, field.decimals),
        _ => return Err(format!("unsupported FOX2X field type for {}", field.name)),
    };
    if !(1..=254).contains(&width)
        || (numeric_kind(kind) && decimals != 0 && usize::from(decimals) + 2 > width)
    {
        return Err(format!("invalid FOX2X field width for {}", field.name));
    }
    Ok(TransferField {
        name: field.name.clone(),
        kind,
        width,
        decimals,
    })
}

fn empty_memo() -> CommandResult<Vec<u8>> {
    crate::dbf::create(&[("MEMO", b'M', 4, 0)])?
        .1
        .ok_or_else(|| "could not initialize FPT".into())
}

fn fox2x_memo(
    memo: &mut Vec<u8>,
    field: &TransferField,
    value: &CommandValue,
) -> CommandResult<Vec<u8>> {
    let (bytes, kind) = match (field.kind, value) {
        (_, CommandValue::Null) => return Ok(Vec::new()),
        (b'M', CommandValue::Text(bytes) | CommandValue::Memo(bytes)) => (bytes, 1u32),
        (b'M' | b'P', CommandValue::Binary(bytes)) => (bytes, 0),
        (b'G', CommandValue::Binary(bytes)) => (bytes, 2),
        _ => return Err(format!("invalid FOX2X memo data for {}", field.name)),
    };
    if bytes.is_empty() {
        return Ok(Vec::new());
    }
    if bytes.len() > MAX_TRANSFER_BYTES.saturating_sub(memo.len()) {
        return Err("FOX2X memo size limit exceeded".into());
    }
    let block = u32::from_le_bytes(crate::dbf::append_memo(memo, bytes)?);
    let block_size = usize::from(u16::from_be_bytes([memo[6], memo[7]]));
    let start = block as usize * block_size;
    memo[start..start + 4].copy_from_slice(&kind.to_be_bytes());
    Ok(block.to_string().into_bytes())
}

fn source_lines(mut text: &str) -> impl Iterator<Item = &str> {
    std::iter::from_fn(move || {
        if text.is_empty() {
            return None;
        }
        let length = text.find(['\r', '\n']).map_or(text.len(), |index| {
            index
                + if text[index..].starts_with("\r\n") {
                    2
                } else {
                    1
                }
        });
        let (line, remaining) = text.split_at(length);
        text = remaining;
        Some(line)
    })
}

fn line_keyword(line: &str, word: &str) -> bool {
    let line = line.trim_start();
    let boundary = line
        .find(|ch: char| ch.is_ascii_whitespace() || ch == '&')
        .unwrap_or(line.len());
    is_word(&line[..boundary], word)
}

/// Find a block's outer terminator, ignoring raw TEXT bodies.
fn block_parts<'a>(
    source: &'a str,
    start: &str,
    ends: &[&str],
) -> CommandResult<(&'a str, &'a str, &'a str)> {
    if source.len() > MAX_TEXT_BYTES {
        return Err("block source limit exceeded".into());
    }
    let mut lines = source_lines(source);
    let header = lines.next().ok_or("expected command block")?;
    let source = &source[header.len()..];
    if !line_keyword(header, start) {
        return Err(format!("expected {start}"));
    }
    let mut offset = 0;
    let mut depth = 0;
    let mut in_text = false;
    for line in lines {
        if in_text {
            in_text = !line_keyword(line, "ENDTEXT");
        } else if line_keyword(line, "TEXT") {
            in_text = true;
        } else if line_keyword(line, start) {
            depth += 1;
            if depth == MAX_NESTING {
                return Err("command block nesting limit exceeded".into());
            }
        } else if ends.iter().any(|end| line_keyword(line, end)) {
            if depth == 0 {
                if !source[offset + line.len()..].trim().is_empty() {
                    return Err("unexpected source after block terminator".into());
                }
                return Ok((header, &source[..offset], line));
            }
            depth -= 1;
        }
        offset += line.len();
    }
    Err(format!("expected {}", ends.join(" or ")))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForEachSpec {
    pub variable: String,
    pub collection: String,
    pub foxobject: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForEachBlock<'a> {
    pub spec: ForEachSpec,
    pub body: &'a str,
}

pub fn parse_for_each_header(line: &str) -> CommandResult<ForEachSpec> {
    let mut parts = Parts::new(line)?;
    parts.require("FOR")?;
    parts.require("EACH")?;
    let variable = variable_target(parts.pop())?;
    if parts.take("AS") {
        read_type_annotation(&mut parts)?;
    }
    parts.require("IN")?;
    let collection = parts.until(&["FOXOBJECT"]);
    required(collection, "collection expression")?;
    let foxobject = parts.take("FOXOBJECT");
    parts.finish()?;
    Ok(ForEachSpec {
        variable,
        collection: collection.into(),
        foxobject,
    })
}

fn read_type_annotation(parts: &mut Parts<'_>) -> CommandResult<()> {
    required(parts.pop(), "class or type name")?;
    if parts.take("OF") {
        required(parts.pop(), "class library")?;
    }
    Ok(())
}

pub fn parse_for_each_block(source: &str) -> CommandResult<ForEachBlock<'_>> {
    let (header, body, end) = block_parts(source, "FOR", &["ENDFOR", "NEXT"])?;
    let spec = parse_for_each_header(header)?;
    let mut end = Parts::new(end)?;
    if end.take("NEXT") {
        if !end.done() && !is_word(&variable_target(end.pop())?, &spec.variable) {
            return Err("NEXT variable does not match FOR EACH variable".into());
        }
    } else {
        end.require("ENDFOR")?;
    }
    end.finish()?;
    Ok(ForEachBlock { spec, body })
}

impl ForEachBlock<'_> {
    /// Enumerate the group once. The host implements FOXOBJECT and assignment.
    pub fn execute<S, I>(
        &self,
        state: &mut S,
        collection: impl FnOnce(&mut S, &str, bool) -> CommandResult<I>,
        mut assign: impl FnMut(&mut S, &str, I::Item) -> CommandResult<()>,
        mut execute: impl FnMut(&mut S, &str) -> CommandResult<LoopControl>,
    ) -> CommandResult<usize>
    where
        I: IntoIterator,
    {
        let mut count = 0;
        for item in collection(state, &self.spec.collection, self.spec.foxobject)? {
            assign(state, &self.spec.variable, item)?;
            count += 1;
            if execute(state, self.body)? == LoopControl::Exit {
                break;
            }
        }
        Ok(count)
    }
}

pub fn parse_with_header(line: &str) -> CommandResult<String> {
    let mut parts = Parts::new(line)?;
    parts.require("WITH")?;
    let expression = parts.until(&["AS"]);
    required(expression, "WITH object expression")?;
    if parts.take("AS") {
        read_type_annotation(&mut parts)?;
    }
    parts.finish()?;
    Ok(expression.into())
}

/// Lower WITH blocks to a local binding evaluated once and qualified property
/// expressions. Nested WITH headers are evaluated in the enclosing context.
pub fn rewrite_with_blocks(source: &str) -> CommandResult<String> {
    if source.len() > MAX_TEXT_BYTES {
        return Err("WITH source limit exceeded".into());
    }
    let mut reserved: BTreeSet<String> = source
        .split(|ch: char| !ch.is_ascii_alphanumeric() && ch != '_')
        .filter(|token| {
            token
                .get(..7)
                .is_some_and(|prefix| is_word(prefix, "__with_"))
        })
        .map(str::to_ascii_lowercase)
        .collect();
    let mut next = 0;
    let mut names = Vec::<String>::new();
    let mut output = String::new();
    let mut raw_text = false;
    for raw in source_lines(source) {
        if raw_text || line_keyword(raw, "TEXT") {
            raw_text = !line_keyword(raw, "ENDTEXT");
            push_text(&mut output, raw)?;
            continue;
        }
        if line_keyword(raw, "WITH") {
            let expression = parse_with_header(raw)?;
            let expression = match names.last() {
                Some(name) => rewrite_dots(&expression, name)?,
                None => expression,
            };
            if names.len() == MAX_NESTING {
                return Err("WITH nesting limit exceeded".into());
            }
            let temp = loop {
                let name = format!("__with_{next}");
                next += 1;
                if reserved.insert(name.clone()) {
                    break name;
                }
            };
            let indentation = &raw[..raw.len() - raw.trim_start().len()];
            let newline = if raw.ends_with("\r\n") { "\r\n" } else { "\n" };
            let statement = Parts::new(raw)?;
            let comment = raw[statement.end..].trim_end_matches(['\r', '\n']);
            push_text(
                &mut output,
                &format!("{indentation}LOCAL {temp}{newline}{indentation}{temp} = {expression}"),
            )?;
            if !comment.is_empty() {
                push_text(&mut output, " ")?;
                push_text(&mut output, comment)?;
            }
            push_text(&mut output, newline)?;
            names.push(temp);
        } else if line_keyword(raw, "ENDWITH") {
            let statement = Parts::new(raw)?;
            let comment = &raw[statement.end..];
            statement.finish_after("ENDWITH")?;
            names.pop().ok_or("ENDWITH without WITH")?;
            if !comment.is_empty() {
                let indentation = &raw[..raw.len() - raw.trim_start().len()];
                push_text(&mut output, indentation)?;
                push_text(&mut output, comment)?;
            } else if raw.ends_with("\r\n") {
                push_text(&mut output, "\r\n")?;
            } else if raw.ends_with('\n') {
                push_text(&mut output, "\n")?;
            } else if raw.ends_with('\r') {
                push_text(&mut output, "\r")?;
            }
        } else if let Some(name) = names.last() {
            push_text(&mut output, &rewrite_dots(raw, name)?)?;
        } else {
            push_text(&mut output, raw)?;
        }
    }
    if !names.is_empty() {
        return Err("WITH without ENDWITH".into());
    }
    Ok(output)
}

fn rewrite_dots(line: &str, base: &str) -> CommandResult<String> {
    let bytes = line.as_bytes();
    let mut result = String::new();
    let mut index = 0;
    let mut start = 0;
    while index < bytes.len() {
        if bytes[index..].starts_with(b"&&")
            || (bytes[index] == b'*' && line[..index].trim().is_empty())
        {
            break;
        }
        match bytes[index] {
            quote @ (b'\'' | b'"') => index = quoted_end(bytes, index, quote)?,
            b'[' if bracket_literal(bytes, index) => index = quoted_end(bytes, index, b']')?,
            b'.' => {
                let next = index + 1;
                let keyword_end = next
                    + bytes[next..]
                        .iter()
                        .take_while(|&&byte| name_byte(byte))
                        .count();
                if bytes.get(keyword_end) == Some(&b'.')
                    && keyword(
                        &line[next..keyword_end],
                        &["T", "F", "Y", "N", "NULL", "AND", "OR", "NOT", "XOR"],
                    )
                {
                    index = keyword_end + 1;
                    continue;
                }
                let starts_property = bytes
                    .get(next)
                    .is_some_and(|byte| byte.is_ascii_alphabetic() || *byte == b'_');
                let qualified = index > 0
                    && (name_byte(bytes[index - 1]) || b").]".contains(&bytes[index - 1]));
                if starts_property && !qualified {
                    push_text(&mut result, &line[start..index])?;
                    push_text(&mut result, base)?;
                    start = index;
                }
                index = next;
            }
            _ => index += 1,
        }
    }
    push_text(&mut result, &line[start..])?;
    Ok(result)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AssertSpec {
    pub condition: String,
    pub message: Option<String>,
}

pub fn parse_assert_command(line: &str) -> CommandResult<AssertSpec> {
    let mut parts = Parts::new(line)?;
    parts.require("ASSERT")?;
    let condition = parts.until(&["MESSAGE"]);
    required(condition, "ASSERT condition")?;
    let message = if parts.take("MESSAGE") {
        let expression = parts.until(&[]);
        required(expression, "ASSERT message")?;
        Some(expression.into())
    } else {
        None
    };
    Ok(AssertSpec {
        condition: condition.into(),
        message,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AssertResponse {
    Debug,
    Cancel,
    Ignore,
    IgnoreAll,
}

impl AssertSpec {
    /// A missing message asks the host to display its source location.
    pub fn execute(
        &self,
        settings: &mut SetEnvironment,
        mut evaluate: impl FnMut(&str) -> CommandResult<CommandValue>,
        mut report: impl FnMut(Option<&[u8]>) -> CommandResult<AssertResponse>,
    ) -> CommandResult<Option<AssertResponse>> {
        if !settings.asserts || evaluate(&self.condition)?.condition()? {
            return Ok(None);
        }
        let message = if let Some(expression) = &self.message {
            match evaluate(expression)? {
                CommandValue::Text(value) => Some(value),
                _ => return Err("ASSERT MESSAGE requires character data".into()),
            }
        } else {
            None
        };
        let response = report(message.as_deref())?;
        if response == AssertResponse::IgnoreAll {
            settings.asserts = false;
        }
        Ok(Some(response))
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WaitClear {
    #[default]
    Normal,
    Clear,
    NoClear,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WaitSpec {
    pub message: Option<String>,
    pub target: Option<String>,
    pub window: bool,
    pub position: Option<(String, String)>,
    pub no_wait: bool,
    pub clear: WaitClear,
    pub timeout: Option<String>,
}

pub fn parse_wait_command(line: &str) -> CommandResult<WaitSpec> {
    let mut parts = Parts::new(line)?;
    parts.require("WAIT")?;
    let keys = &[
        "TO", "WINDOW", "AT", "NOWAIT", "CLEAR", "NOCLEAR", "TIMEOUT",
    ];
    let mut result = WaitSpec::default();
    while !parts.done() {
        if result.message.is_none() && !keyword(parts.peek(), keys) {
            result.message = Some(parts.until(keys).into());
            continue;
        }
        let key = parts.pop().to_ascii_uppercase();
        match key.as_str() {
            "TO" if result.target.is_none() => result.target = Some(variable_target(parts.pop())?),
            "WINDOW" if !result.window => result.window = true,
            "AT" if result.window && result.position.is_none() => {
                let coords = comma_list(parts.until(keys))?;
                let [row, column] = coords.as_slice() else {
                    return Err("WAIT AT requires a row and a column".into());
                };
                result.position = Some(((*row).into(), (*column).into()));
            }
            "NOWAIT" if !result.no_wait => result.no_wait = true,
            "CLEAR" | "NOCLEAR" if result.clear == WaitClear::Normal => {
                result.clear = if key == "CLEAR" {
                    WaitClear::Clear
                } else {
                    WaitClear::NoClear
                };
            }
            "TIMEOUT" => {
                let expression = parts.until(keys);
                required(expression, "WAIT timeout")?;
                parts.finish()?;
                result.timeout = Some(expression.into());
            }
            _ => return Err(format!("unexpected WAIT clause {key:?}")),
        }
    }
    if result.clear == WaitClear::Clear
        && (result.message.is_some()
            || result.target.is_some()
            || result.window
            || result.no_wait
            || result.timeout.is_some())
    {
        return Err("WAIT CLEAR takes no other clauses".into());
    }
    Ok(result)
}

#[derive(Clone, Debug, PartialEq)]
pub struct WaitRequest {
    pub message: String,
    pub window: bool,
    pub position: Option<(f64, f64)>,
    pub no_wait: bool,
    pub clear: WaitClear,
    pub timeout: Option<f64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaitInput {
    Key(char),
    NonPrintable,
    Mouse,
    Timeout,
    Pending,
}

impl WaitSpec {
    /// Let the host display the message and handle waiting, including NOWAIT.
    /// Returns the optional TO variable assignment.
    pub fn execute(
        &self,
        mut evaluate: impl FnMut(&str) -> CommandResult<CommandValue>,
        mut display_value: impl FnMut(CommandValue) -> CommandResult<String>,
        mut wait: impl FnMut(&WaitRequest) -> CommandResult<WaitInput>,
    ) -> CommandResult<Option<(String, String)>> {
        let message = match &self.message {
            Some(expression) => display_value(evaluate(expression)?)?
                .chars()
                .take(255)
                .collect(),
            None if self.clear == WaitClear::Clear => String::new(),
            None => "Press any key to continue...".into(),
        };
        let position = self
            .position
            .as_ref()
            .map(|(row, column)| {
                Ok::<_, String>((evaluate(row)?.numeric()?, evaluate(column)?.numeric()?))
            })
            .transpose()?;
        let no_wait = self.no_wait && (self.window || message.is_empty());
        let timeout = if no_wait {
            None
        } else {
            self.timeout
                .as_ref()
                .map(|value| evaluate(value)?.numeric())
                .transpose()?
        };
        if timeout.is_some_and(|t| t < 0.0) {
            return Err("WAIT timeout cannot be negative".into());
        }
        let input = wait(&WaitRequest {
            message,
            window: self.window,
            position,
            no_wait,
            clear: self.clear,
            timeout,
        })?;
        Ok(self.target.as_ref().map(|name| {
            let value = match input {
                WaitInput::Key(ch) if !ch.is_control() && !no_wait => ch.to_string(),
                _ => String::new(),
            };
            (name.clone(), value)
        }))
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ZapSpec {
    pub work_area: Option<String>,
}

pub fn parse_zap_command(line: &str) -> CommandResult<ZapSpec> {
    let mut parts = Parts::new(line)?;
    parts.require("ZAP")?;
    let work_area = if parts.take("IN") {
        let work_area = parts.until(&[]);
        required(work_area, "ZAP work area")?;
        Some(work_area.into())
    } else {
        None
    };
    parts.finish()?;
    Ok(ZapSpec { work_area })
}

impl ZapSpec {
    /// Stage an empty DBF preserving the original field descriptors. The host
    /// owns exclusive access, confirmation, index updates and publication.
    pub fn execute(
        &self,
        bytes: &[u8],
        exclusive: bool,
        settings: &SetEnvironment,
        mut confirm: impl FnMut(Option<&str>) -> CommandResult<bool>,
    ) -> CommandResult<Option<CopyOutput>> {
        if !exclusive {
            return Err("ZAP requires exclusive access to the table".into());
        }
        let table = crate::dbf::Table::parse(bytes).map_err(|error| error.to_string())?;
        if settings.safety && !confirm(self.work_area.as_deref())? {
            return Ok(None);
        }
        let header = usize::from(u16::from_le_bytes([bytes[8], bytes[9]]));
        let mut data = bytes[..header].to_vec();
        data[4..8].fill(0);
        data.push(0x1a);
        let memo = (table.table_flags & 2 != 0).then(empty_memo).transpose()?;
        Ok(Some(CopyOutput { data, memo }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn field(name: &str, kind: u8, width: usize, decimals: u8) -> TransferField {
        TransferField {
            name: name.into(),
            kind,
            width,
            decimals,
        }
    }

    fn text(value: &str) -> CommandValue {
        CommandValue::Text(value.as_bytes().to_vec())
    }

    fn numeric(value: f64) -> CommandValue {
        CommandValue::Number(value)
    }

    fn transfer_fields() -> Vec<TransferField> {
        vec![
            field("LABEL", b'C', 8, 0),
            field("AMOUNT", b'N', 6, 2),
            field("NOTES", b'M', 4, 0),
            field("PICTURE", b'G', 4, 0),
        ]
    }

    fn transfer_row() -> Vec<CommandValue> {
        vec![
            text("Red"),
            numeric(12.5),
            CommandValue::Memo(b"memo".to_vec()),
            CommandValue::Binary(vec![1]),
        ]
    }

    #[test]
    fn set_reports_startup_values() {
        let settings = SetEnvironment::default();
        let expected = [
            ("DELETED", "OFF"),
            ("EXACT", "OFF"),
            ("CENTURY", "OFF"),
            ("DATE", "AMERICAN"),
            ("DECIMALS", "2"),
            ("NEAR", "OFF"),
            ("SAFETY", "ON"),
            ("TALK", "ON"),
            ("UDFPARMS", "VALUE"),
            ("PATH", ""),
            ("DEFAULT", ""),
            ("ENGINEBEHAVIOR", "90"),
            ("REPORTBEHAVIOR", "80"),
            ("MULTILOCKS", "OFF"),
            ("POINT", "."),
            ("SEPARATOR", ","),
            ("CURRENCY", "LEFT"),
            ("TEXTMERGE", "OFF"),
            ("MEMOWIDTH", "50"),
            ("EXCLUSIVE", "ON"),
            ("UNIQUE", "OFF"),
            ("ESCAPE", "ON"),
            ("BELL", "ON"),
            ("CONFIRM", "OFF"),
            ("FIXED", "OFF"),
            ("HOURS", "12"),
            ("SECONDS", "ON"),
            ("STRICTDATE", "OFF"),
            ("ASSERTS", "OFF"),
        ];
        for (name, value) in expected {
            assert_eq!(settings.query_set(name, 0), value, "{name}");
        }
    }

    #[test]
    fn every_set_toggle_round_trips() {
        let mut settings = SetEnvironment::default();
        for name in [
            "ASSERTS",
            "BELL",
            "CENTURY",
            "CONFIRM",
            "DELETED",
            "ESCAPE",
            "EXACT",
            "EXCLUSIVE",
            "FIXED",
            "MULTILOCKS",
            "NEAR",
            "SAFETY",
            "SECONDS",
            "TALK",
            "TEXTMERGE",
            "UNIQUE",
        ] {
            for toggle in ["ON", "OFF"] {
                settings
                    .execute_set(&format!(
                        "set {} {} && comment",
                        name.to_ascii_lowercase(),
                        toggle
                    ))
                    .unwrap();
                assert_eq!(settings.query_set(name, 0), toggle);
            }
        }
    }

    #[test]
    fn set_preserves_state_after_invalid_command() {
        let mut settings = SetEnvironment::default();
        let original = settings.clone();
        for command in [
            "SET DELETED ON trailing",
            "SET DECIMALS TO 19",
            "SET MEMOWIDTH TO 7",
            "SET ENGINEBEHAVIOR 85",
            "SET REPORTBEHAVIOR 70",
            "SET HOURS TO 13",
            "SET STRICTDATE TO 3",
            "SET CURRENCY TO '1234567890'",
            "SET CENTURY TO 100",
        ] {
            assert!(settings.execute_set(command).is_err(), "{command}");
            assert_eq!(settings, original);
        }
    }

    #[test]
    fn set_century_uses_session_year_and_can_reset() {
        let mut settings = SetEnvironment::for_session(2026, r"C:\Data".into(), true);
        assert_eq!(settings.query_set("EXCLUSIVE", 0), "OFF");
        assert_eq!(settings.query_set("DEFAULT", 0), r"C:\Data");
        assert_eq!(settings.query_set("CENTURY", 1), "20");
        assert_eq!(settings.query_set("CENTURY", 2), "ROLLOVER 76");
        settings
            .execute_set("SET CENTURY TO 19 ROLLOVER 45")
            .unwrap();
        assert_eq!(settings.query_set("CENTURY", 1), "19");
        assert_eq!(settings.query_set("CENTURY", 2), "ROLLOVER 45");
        settings.execute_set("SET CENTURY TO").unwrap();
        assert_eq!(settings.query_set("CENTURY", 2), "ROLLOVER 76");
    }

    #[test]
    fn set_date_order_tracks_format_and_regional_order() {
        let mut settings = SetEnvironment::default();
        settings.execute_set("SET DATE TO French").unwrap();
        assert_eq!(settings.query_set("DATE", 0), "BRITISH");
        assert_eq!(settings.query_set("DATE", 1), "1");
        settings.execute_set("SET DATE ANSI").unwrap();
        assert_eq!(settings.query_set("DATE", 1), "2");
        settings.regional_date_order = DateOrder::Dmy;
        settings.execute_set("SET DATE SHORT").unwrap();
        assert_eq!(settings.query_set("DATE", 1), "1");
    }

    #[test]
    fn set_typed_numeric_and_parameter_options() {
        let mut settings = SetEnvironment::default();
        for (command, name, expected) in [
            ("SET DECIMALS TO 18", "DECIMALS", "18"),
            ("SET ENGINEBEHAVIOR 70", "ENGINEBEHAVIOR", "70"),
            ("SET REPORTBEHAVIOR 90", "REPORTBEHAVIOR", "90"),
            ("SET MEMOWIDTH TO 9999", "MEMOWIDTH", "8192"),
            ("SET UDFPARMS TO REFERENCE", "UDFPARMS", "REFERENCE"),
            ("SET HOURS TO 24", "HOURS", "24"),
            ("SET HOURS TO", "HOURS", "12"),
            ("SET STRICTDATE TO 2", "STRICT", "ON"),
        ] {
            settings.execute_set(command).unwrap();
            assert_eq!(settings.query_set(name, 0), expected);
        }
        assert_eq!(settings.strict_date, StrictDate::ConstantsAndConversions);
    }

    #[test]
    fn set_location_sound_and_currency_values() {
        let mut settings = SetEnvironment::default();
        for (command, name, mode, expected) in [
            (r#"SET PATH TO "a b", "c""#, "PATH", 0, "a b;c"),
            (r#"SET DEFAULT TO "new dir""#, "DEFAULT", 0, "new dir"),
            ("SET POINT TO ','", "POINT", 0, ","),
            ("SET SEPARATOR TO '.'", "SEPARATOR", 0, "."),
            ("SET CURRENCY TO [€]", "CURRENCY", 1, "€"),
            ("SET CURRENCY RIGHT", "CURRENCY", 0, "RIGHT"),
            ("SET BELL TO 'ding.wav'", "BELL", 1, "ding.wav"),
            ("SET TALK WINDOW MessageWindow", "TALK", 1, "MESSAGEWINDOW"),
            ("SET TALK NOWINDOW", "TALK", 1, "NOWINDOW"),
        ] {
            settings.execute_set(command).unwrap();
            assert_eq!(settings.query_set(name, mode), expected);
        }
    }

    #[test]
    fn set_path_accepts_semicolons_and_additive_and_rejects_overflow_atomically() {
        let mut settings = SetEnvironment::default();
        settings
            .execute_set("SET PATH TO 'first';'second path'")
            .unwrap();
        settings
            .execute_set("SET PATH TO 'third' ADDITIVE")
            .unwrap();
        assert_eq!(settings.query_set("PATH", 0), "first;second path;third");
        let oversized = format!("SET PATH TO '{}' ADDITIVE", "a".repeat(MAX_SET_PATH_CHARS));
        assert!(settings.execute_set(&oversized).is_err());
        assert_eq!(settings.query_set("PATH", 0), "first;second path;third");
        settings.execute_set("SET PATH TO").unwrap();
        assert_eq!(settings.query_set("PATH", 0), "");
    }

    #[test]
    fn set_textmerge_modes_targets_and_delimiters() {
        let mut settings = SetEnvironment::default();
        assert_eq!(settings.query_set("TEXTMERGE", 1), "<<>>");
        settings
            .execute_set("SET TEXTMERGE DELIMITERS TO '{{', '}}'")
            .unwrap();
        assert_eq!(settings.query_set("TEXTMERGE", 1), "{{}}");
        settings
            .execute_set("SET TEXTMERGE ON TO 'out.txt' MEMVAR m.output ADDITIVE NOSHOW")
            .unwrap();
        assert_eq!(settings.query_set("TEXTMERGE", 0), "ON");
        assert_eq!(settings.query_set("TEXTMERGE", 2), "out.txt");
        assert_eq!(settings.query_set("TEXTMERGE", 3), "NOSHOW");
        assert_eq!(settings.query_set("TEXTMERGE", 4), "0");
        assert_eq!(settings.textmerge_memvar.as_deref(), Some("OUTPUT"));
        assert!(settings.textmerge_additive);
        settings.execute_set("SET TEXTMERGE TO").unwrap();
        assert!(settings.textmerge_memvar.is_none());
        assert_eq!(settings.query_set("TEXTMERGE", 2), "");
        settings.execute_set("SET TEXTMERGE DELIMITERS").unwrap();
        assert_eq!(settings.query_set("TEXTMERGE", 1), "<<>>");
    }

    #[test]
    fn text_output_respects_explicit_merge_and_noshow() {
        let block = parse_text_block(
            "TEXT TO m.out ADDITIVE NOSHOW TEXTMERGE\r\nHello, << user >>!\r\nENDTEXT && marker",
        )
        .unwrap();
        let output = TextMergeEngine::default()
            .render(&block, |expr| {
                assert_eq!(expr, "user");
                Ok("Ada".into())
            })
            .unwrap();
        assert_eq!(output.text, "Hello, Ada!\r\n");
        assert!(!output.show);
        assert_eq!(output.target.as_deref(), Some("OUT"));
        assert_eq!(
            output
                .target_value(Some("Previous\r\n"))
                .unwrap()
                .as_deref(),
            Some("Previous\r\nHello, Ada!\r\n")
        );
    }

    #[test]
    fn text_inactive_merge_preserves_comment_and_delimiters() {
        let block = parse_text_block("TEXT\n* <<keep>> && raw\nENDTEXT").unwrap();
        let output = TextMergeEngine::default()
            .render(&block, |_| panic!("inactive"))
            .unwrap();
        assert!(output.show);
        assert!(output.write_file);
        assert_eq!(output.text, "* <<keep>> && raw\n");
        assert_eq!(output.target_value(None).unwrap(), None);
    }

    #[test]
    fn text_pretext_keeps_dynamic_numeric_string_as_prefix() {
        let block = parse_text_block("TEXT PRETEXT prefix()\rfirst\rsecond\rENDTEXT").unwrap();
        let result = TextMergeEngine::default()
            .render_with_pretext(
                &block,
                |_| unreachable!(),
                |expr| {
                    assert_eq!(expr, "prefix()");
                    Ok(PretextValue::Prefix("8".into()))
                },
            )
            .unwrap();
        assert_eq!(result.text, "8first\r8second\r");
    }

    #[test]
    fn text_pretext_strips_leading_spaces() {
        let block = parse_text_block("TEXT PRETEXT 1\n  left  \n\tright\nENDTEXT").unwrap();
        assert_eq!(
            TextMergeEngine::default()
                .render(&block, |_| unreachable!())
                .unwrap()
                .text,
            "left  \n\tright\n"
        );
    }

    #[test]
    fn text_pretext_strips_leading_tabs() {
        let block = parse_text_block("TEXT PRETEXT 2\n\t\tleft\n  right\nENDTEXT").unwrap();
        assert_eq!(
            TextMergeEngine::default()
                .render(&block, |_| unreachable!())
                .unwrap()
                .text,
            "left\n  right\n"
        );
    }

    #[test]
    fn text_pretext_strips_blank_lines_without_trimming_content() {
        let block =
            parse_text_block("TEXT PRETEXT 4\r\n\r\n left\r\n \t\r\n right\r\nENDTEXT").unwrap();
        assert_eq!(
            TextMergeEngine::default()
                .render(&block, |_| unreachable!())
                .unwrap()
                .text,
            " left\r\n right\r\n"
        );
    }

    #[test]
    fn text_pretext_strips_line_breaks_before_merging() {
        let block =
            parse_text_block("TEXT TEXTMERGE PRETEXT 15\r\n\t A\r\n   <<msg>>\r\nENDTEXT").unwrap();
        assert_eq!(
            TextMergeEngine::default()
                .render(&block, |_| Ok("  B\r\nC".into()))
                .unwrap()
                .text,
            "A  B\r\nC"
        );
    }

    #[test]
    fn text_prefix_overrides_session_pretext_and_flags_suppress_file() {
        let engine = TextMergeEngine {
            pretext: "global ".into(),
            ..TextMergeEngine::default()
        };
        let block =
            parse_text_block("TEXT PRETEXT '[local] ' FLAGS 1\nalpha\nbeta\nENDTEXT").unwrap();
        let output = engine.render(&block, |_| unreachable!()).unwrap();
        assert_eq!(output.text, "[local] alpha\n[local] beta\n");
        assert!(!output.write_file);
    }

    #[test]
    fn text_flags_preserve_leading_empty_lines_with_noshow() {
        let block =
            parse_text_block("TEXT NOSHOW PRETEXT 4 FLAGS 2\n\none\n\ntwo\nENDTEXT").unwrap();
        assert_eq!(
            TextMergeEngine::default()
                .render(&block, |_| unreachable!())
                .unwrap()
                .text,
            "\none\ntwo\n"
        );
    }

    #[test]
    fn text_header_rejects_invalid_options_and_missing_marker() {
        for source in [
            "TEXT PRETEXT 16",
            "TEXT ADDITIVE",
            "TEXT NOSHOW NOSHOW",
            "TEXT FLAGS 4",
        ] {
            assert!(parse_text_header(source).is_err(), "{source}");
        }
        assert!(parse_text_block("TEXT\nplain").is_err());
    }

    #[test]
    fn textmerge_function_supports_nested_expressions_and_quoted_delimiters() {
        let engine = TextMergeEngine::default();
        let merged = engine
            .textmerge(
                "<<prefix + <<inner>>>> <<LEN('>>')>>",
                false,
                None,
                |expr| {
                    Ok(match expr {
                        "inner" => "suffix",
                        "prefix + suffix" => "answer",
                        "LEN('>>')" => "2",
                        _ => panic!("{expr}"),
                    }
                    .into())
                },
            )
            .unwrap();
        assert_eq!(merged, "answer 2");
    }

    #[test]
    fn textmerge_recursion_evaluates_generated_delimiters() {
        let engine = TextMergeEngine::default();
        let expand = |expr: &str| {
            Ok(if expr == "first" {
                "<<second>>"
            } else {
                "done"
            }
            .into())
        };
        assert_eq!(
            engine.textmerge("<<first>>", false, None, expand).unwrap(),
            "<<second>>"
        );
        assert_eq!(
            engine.textmerge("<<first>>", true, None, expand).unwrap(),
            "done"
        );
        assert!(
            engine
                .textmerge("<<self>>", true, None, |_| Ok("<<self>>".into()))
                .is_err()
        );
    }

    #[test]
    fn textmerge_supports_single_shared_and_override_delimiters() {
        let engine = TextMergeEngine::default();
        let pair = TextDelimiters::new("§", "§").unwrap();
        assert_eq!(
            engine
                .textmerge("<<x>> §x§", false, Some(&pair), |expr| Ok(
                    expr.to_uppercase()
                ))
                .unwrap(),
            "<<x>> X"
        );
        assert!(TextDelimiters::new("", ">").is_err());
        assert!(TextDelimiters::new("abc", ">").is_err());
        assert!(
            engine
                .textmerge("<<unclosed", false, None, |_| unreachable!())
                .is_err()
        );
    }

    #[derive(Default)]
    struct Cursor {
        order: Vec<usize>,
        hidden: Vec<usize>,
        index: usize,
        reselected: usize,
    }

    impl Cursor {
        fn with_order(order: &[usize], index: usize) -> Self {
            Self {
                order: order.to_vec(),
                index,
                ..Self::default()
            }
        }
    }

    impl ScopeCursor for Cursor {
        fn record_number(&self) -> Option<usize> {
            self.order.get(self.index).copied()
        }

        fn go_top(&mut self) -> CommandResult<()> {
            self.index = 0;
            if !self.current_is_visible()? {
                self.skip_visible()?;
            }
            Ok(())
        }

        fn go_record(&mut self, record: usize) -> CommandResult<()> {
            self.index = self
                .order
                .iter()
                .position(|&id| id == record)
                .ok_or("record out of range")?;
            Ok(())
        }

        fn skip_visible(&mut self) -> CommandResult<()> {
            self.index += 1;
            while !self.current_is_visible()? {
                self.index += 1;
            }
            Ok(())
        }

        fn current_is_visible(&mut self) -> CommandResult<bool> {
            Ok(self
                .record_number()
                .is_none_or(|record| !self.hidden.contains(&record)))
        }

        fn reselect(&mut self) -> CommandResult<()> {
            self.reselected += 1;
            Ok(())
        }
    }

    #[test]
    fn scope_parser_keeps_nested_for_and_while_text() {
        let scope =
            parse_scope("NEXT 3 FOR fn('WHILE', x[1]) WHILE name == [FOR] NOOPTIMIZE && note")
                .unwrap();
        assert_eq!(scope.scope, Some(ScopeClause::Next(3)));
        assert_eq!(scope.filters.for_expr.as_deref(), Some("fn('WHILE', x[1])"));
        assert_eq!(scope.filters.while_expr.as_deref(), Some("name == [FOR]"));
        assert!(scope.no_optimize);
    }

    #[test]
    fn scope_operands_can_be_host_expressions() {
        let scope = parse_scope_with("RECORD (base + 1) FOR .T.", |expr| {
            assert_eq!(expr, "(base + 1)");
            Ok(5)
        })
        .unwrap();
        assert_eq!(scope.scope, Some(ScopeClause::Record(5)));
    }

    #[test]
    fn scope_rejects_duplicates_and_invalid_records() {
        for source in [
            "ALL REST",
            "RECORD 0",
            "NEXT -5",
            "FOR",
            "FOR x FOR y",
            "NOOPTIMIZE NOOPTIMIZE",
        ] {
            assert!(parse_scope(source).is_err(), "{source}");
        }
    }

    #[test]
    fn scope_applies_all_rest_and_current_defaults() {
        for command in [
            ScopeCommand::Replace,
            ScopeCommand::Delete,
            ScopeCommand::Recall,
        ] {
            assert_eq!(
                ScopeSpec::default().effective_scope(command),
                ScopeClause::Next(1)
            );
            assert_eq!(
                parse_scope("FOR match").unwrap().effective_scope(command),
                ScopeClause::All
            );
            assert_eq!(
                parse_scope("WHILE match").unwrap().effective_scope(command),
                ScopeClause::Rest
            );
        }
        for command in [
            ScopeCommand::Scan,
            ScopeCommand::Sum,
            ScopeCommand::Average,
            ScopeCommand::Count,
            ScopeCommand::Calculate,
            ScopeCommand::CopyTo,
        ] {
            assert_eq!(
                ScopeSpec::default().effective_scope(command),
                ScopeClause::All
            );
        }
        assert_eq!(
            parse_scope("ALL WHILE match")
                .unwrap()
                .effective_scope(ScopeCommand::Scan),
            ScopeClause::All
        );
    }

    #[test]
    fn all_uses_index_order_visibility_and_eof() {
        let mut cursor = Cursor::with_order(&[3, 1, 4, 2], 3);
        cursor.hidden = vec![1];
        let mut seen = Vec::new();
        let tally = ScopeSpec::default()
            .walk(
                ScopeCommand::Count,
                &mut cursor,
                &mut seen,
                |_, _, _| unreachable!(),
                |cursor, seen| {
                    seen.push(cursor.record_number().unwrap());
                    Ok(LoopControl::Continue)
                },
            )
            .unwrap();
        assert_eq!(tally, 3);
        assert_eq!(seen, [3, 4, 2]);
        assert_eq!(cursor.record_number(), None);
    }

    #[test]
    fn next_counts_visible_candidates_before_for_filter() {
        let mut cursor = Cursor::with_order(&[3, 1, 4, 2, 5], 0);
        cursor.hidden = vec![1];
        let mut seen = Vec::new();
        let tally = parse_scope("NEXT 2 FOR even")
            .unwrap()
            .walk(
                ScopeCommand::Sum,
                &mut cursor,
                &mut seen,
                |cursor, _, _| Ok(cursor.record_number().unwrap().is_multiple_of(2)),
                |cursor, seen| {
                    seen.push(cursor.record_number().unwrap());
                    Ok(LoopControl::Continue)
                },
            )
            .unwrap();
        assert_eq!(tally, 1);
        assert_eq!(seen, [4]);
        assert_eq!(cursor.record_number(), Some(2));
    }

    #[test]
    fn record_scope_goes_to_hidden_physical_record() {
        let mut cursor = Cursor::with_order(&[3, 1, 4, 2], 0);
        cursor.hidden = vec![1];
        let count = parse_scope("RECORD 1")
            .unwrap()
            .walk(
                ScopeCommand::Recall,
                &mut cursor,
                &mut (),
                |_, _, _| unreachable!(),
                |cursor, _| {
                    assert_eq!(cursor.record_number(), Some(1));
                    Ok(LoopControl::Continue)
                },
            )
            .unwrap();
        assert_eq!(count, 1);
        assert_eq!(cursor.record_number(), Some(1));
    }

    #[test]
    fn default_record_edit_keeps_pointer_and_ignores_visibility() {
        let mut cursor = Cursor::with_order(&[2, 1], 0);
        cursor.hidden = vec![2];
        let count = ScopeSpec::default()
            .walk(
                ScopeCommand::Replace,
                &mut cursor,
                &mut (),
                |_, _, _| unreachable!(),
                |_, _| Ok(LoopControl::Continue),
            )
            .unwrap();
        assert_eq!(count, 1);
        assert_eq!(cursor.record_number(), Some(2));
    }

    #[test]
    fn while_stops_before_for_on_first_failing_record() {
        let mut cursor = Cursor::with_order(&[1, 2, 3, 4, 5], 1);
        let mut checked = Vec::new();
        let count = parse_scope("WHILE stop FOR take")
            .unwrap()
            .walk(
                ScopeCommand::Count,
                &mut cursor,
                &mut checked,
                |cursor, checked, expression| {
                    let record = cursor.record_number().unwrap();
                    checked.push((expression.to_owned(), record));
                    Ok(expression != "stop" || record < 4)
                },
                |_, _| Ok(LoopControl::Continue),
            )
            .unwrap();
        assert_eq!(count, 2);
        assert_eq!(cursor.record_number(), Some(4));
        assert_eq!(
            checked,
            [
                ("stop".into(), 2),
                ("take".into(), 2),
                ("stop".into(), 3),
                ("take".into(), 3),
                ("stop".into(), 4)
            ]
        );
    }

    #[test]
    fn scan_handles_nested_and_text_blocks_and_loop_control() {
        let block = parse_scan_block(
            "SCAN NOOPTIMIZE\nTEXT\nENDSCAN\nENDTEXT\nSCAN\nENDSCAN\nENDSCAN && end",
        )
        .unwrap();
        assert_eq!(block.body, "TEXT\nENDSCAN\nENDTEXT\nSCAN\nENDSCAN\n");
        let mut cursor = Cursor::with_order(&[2, 1, 3], 0);
        let count = block
            .execute(
                &mut cursor,
                &mut (),
                |_, _, _| unreachable!(),
                |cursor, _, _| {
                    Ok(if cursor.record_number() == Some(1) {
                        LoopControl::Exit
                    } else {
                        LoopControl::Loop
                    })
                },
            )
            .unwrap();
        assert_eq!(count, 2);
        assert_eq!(cursor.record_number(), Some(1));
        assert_eq!(cursor.reselected, 1);
    }

    #[test]
    fn aggregate_parses_nested_lists_and_targets() {
        let spec = parse_aggregate_command("CALCULATE SUM(IIF(X,Y,Z)), CNT(), NPV(0.1, flow, -100) NEXT 4 TO ARRAY results NOOPTIMIZE IN sales").unwrap();
        assert_eq!(
            spec.calculations,
            [
                Calculation::Sum("IIF(X,Y,Z)".into()),
                Calculation::Count(None),
                Calculation::Npv {
                    rate: "0.1".into(),
                    flow: "flow".into(),
                    initial: Some("-100".into())
                },
            ]
        );
        assert_eq!(spec.scope.scope, Some(ScopeClause::Next(4)));
        assert_eq!(spec.target, AggregateTarget::Array("RESULTS".into()));
        assert_eq!(spec.work_area.as_deref(), Some("sales"));
    }

    #[test]
    fn aggregate_sum_average_and_count_track_null_and_tally() {
        let mut cursor = Cursor::with_order(&[1, 2, 3], 0);
        let result = parse_aggregate_command("CALCULATE SUM(x), AVG(x), CNT(), CNT(x)")
            .unwrap()
            .execute(&mut cursor, &[], |cursor, _| {
                Ok(match cursor.record_number().unwrap() {
                    1 => numeric(2.0),
                    2 => CommandValue::Null,
                    _ => numeric(6.0),
                })
            })
            .unwrap();
        assert_eq!(
            result.values,
            [numeric(8.0), numeric(4.0), numeric(3.0), numeric(2.0)]
        );
        assert_eq!(result.tally, 3);
    }

    #[test]
    fn aggregate_implicit_numeric_fields_and_scope() {
        let mut cursor = Cursor::with_order(&[1, 2, 3], 1);
        let result = parse_aggregate_command("SUM NEXT 2 WHILE keep TO first, second")
            .unwrap()
            .execute(&mut cursor, &["price", "quantity"], |cursor, expression| {
                let record = cursor.record_number().unwrap() as f64;
                Ok(match expression {
                    "keep" => CommandValue::Logical(record < 3.0),
                    "price" => numeric(record * 10.0),
                    "quantity" => numeric(record),
                    _ => panic!("{expression}"),
                })
            })
            .unwrap();
        assert_eq!(result.values, [numeric(20.0), numeric(2.0)]);
        assert_eq!(result.tally, 1);
    }

    #[test]
    fn aggregate_variance_standard_deviation_and_npv() {
        let mut cursor = Cursor::with_order(&[1, 2, 3], 0);
        let result = parse_aggregate_command("CALCULATE VAR(x), STD(x), NPV(rate, flow, initial)")
            .unwrap()
            .execute(&mut cursor, &[], |cursor, expression| {
                Ok(numeric(match expression {
                    "x" => cursor.record_number().unwrap() as f64,
                    "flow" => 25.0,
                    "rate" => 0.0,
                    "initial" => -50.0,
                    _ => panic!("{expression}"),
                }))
            })
            .unwrap();
        assert_eq!(result.values, [numeric(1.0), numeric(1.0), numeric(25.0)]);
    }

    #[test]
    fn aggregate_extrema_use_host_collation_and_preserve_types() {
        let mut cursor = Cursor::with_order(&[1, 2], 0);
        let result = parse_aggregate_command("CALCULATE MIN(name), MAX(name), MAX(date)")
            .unwrap()
            .execute_with_collation(
                &mut cursor,
                &[],
                |cursor, expr| {
                    let first = cursor.record_number() == Some(1);
                    Ok(if expr == "date" {
                        CommandValue::Date(if first { *b"20210101" } else { *b"20220101" })
                    } else if first {
                        text("a")
                    } else {
                        text("Z")
                    })
                },
                |a, b| a.to_ascii_uppercase().cmp(&b.to_ascii_uppercase()),
            )
            .unwrap();
        assert_eq!(
            result.values,
            [text("a"), text("Z"), CommandValue::Date(*b"20220101")]
        );
    }

    #[test]
    fn aggregate_store_leaves_array_tail() {
        let spec = parse_aggregate_command("COUNT TO total").unwrap();
        let result = AggregateOutput {
            values: vec![numeric(42.0)],
            tally: 42,
        };
        let mut variables = Vec::new();
        let mut arrays = BTreeMap::from([("A".into(), vec![numeric(0.0), numeric(74.0)])]);
        result
            .store(
                &spec.target,
                |name, value| {
                    variables.push((name.to_owned(), value));
                    Ok(())
                },
                &mut arrays,
            )
            .unwrap();
        result
            .store(
                &AggregateTarget::Array("A".into()),
                |_, _| unreachable!(),
                &mut arrays,
            )
            .unwrap();
        assert_eq!(variables, [("TOTAL".into(), numeric(42.0))]);
        assert_eq!(arrays["A"], [numeric(42.0), numeric(74.0)]);
    }

    #[test]
    fn scatter_and_gather_parse_names_arrays_and_filters() {
        let scatter = parse_scatter_command(
            "SCATTER FIELDS LIKE A*, Q? EXCEPT Archived NAME row ADDITIVE MEMO BLANK",
        )
        .unwrap();
        assert_eq!(
            scatter.mode,
            ScatterMode::Name {
                var: "ROW".into(),
                additive: true
            }
        );
        assert_eq!(scatter.fields.like, ["A*", "Q?"]);
        assert_eq!(scatter.fields.except, ["ARCHIVED"]);
        assert!(scatter.memo && scatter.blank);
        let gather = parse_gather_command("GATHER FROM NAME m.row FIELDS EXCEPT A? MEMO").unwrap();
        assert_eq!(gather.mode, GatherMode::Name("ROW".into()));
        assert_eq!(gather.fields.except, ["A?"]);
        assert!(gather.memo);
        assert_eq!(
            parse_scatter_command("SCATTER TO MEMVAR").unwrap().mode,
            ScatterMode::Array("MEMVAR".into())
        );
        assert!(parse_scatter_command("SCATTER MEMVAR ADDITIVE").is_err());
        assert!(parse_gather_command("GATHER MEMVAR BLANK").is_err());
    }

    #[test]
    fn scatter_defaults_to_selected_nonmemo_and_nongeneral_fields() {
        let mut memory = TransferMemory::default();
        parse_scatter_command("SCATTER FIELDS LIKE * EXCEPT AM* MEMVAR")
            .unwrap()
            .execute(&transfer_fields(), Some(&transfer_row()), &mut memory)
            .unwrap();
        assert_eq!(
            memory.memvars,
            BTreeMap::from([("LABEL".into(), text("Red"))])
        );
    }

    #[test]
    fn scatter_memo_and_array_order_preserve_existing_tail() {
        let mut memory = TransferMemory {
            arrays: BTreeMap::from([("ROW".into(), vec![numeric(0.0); 4])]),
            ..TransferMemory::default()
        };
        parse_scatter_command("SCATTER FIELDS NOTES, AMOUNT, LABEL MEMO TO row")
            .unwrap()
            .execute(&transfer_fields(), Some(&transfer_row()), &mut memory)
            .unwrap();
        assert_eq!(
            memory.arrays["ROW"],
            [
                CommandValue::Memo(b"memo".to_vec()),
                numeric(12.5),
                text("Red"),
                numeric(0.0)
            ]
        );
    }

    #[test]
    fn scatter_name_blank_additive_preserves_matching_properties() {
        let mut memory = TransferMemory::default();
        let fields = transfer_fields();
        parse_scatter_command("SCATTER FIELDS LABEL NAME row")
            .unwrap()
            .execute(&fields, Some(&transfer_row()), &mut memory)
            .unwrap();
        parse_scatter_command("SCATTER NAME row ADDITIVE BLANK MEMO")
            .unwrap()
            .execute(&fields, None, &mut memory)
            .unwrap();
        assert_eq!(memory.objects["ROW"]["LABEL"], text("Red"));
        assert_eq!(memory.objects["ROW"]["AMOUNT"], numeric(0.0));
        assert_eq!(
            memory.objects["ROW"]["NOTES"],
            CommandValue::Memo(Vec::new())
        );
        assert!(!memory.objects["ROW"].contains_key("PICTURE"));
    }

    #[test]
    fn scatter_blank_assigns_field_typed_defaults() {
        let fields = [
            field("C", b'C', 3, 0),
            field("D", b'D', 8, 0),
            field("L", b'L', 1, 0),
        ];
        let mut memory = TransferMemory::default();
        parse_scatter_command("SCATTER BLANK TO row")
            .unwrap()
            .execute(&fields, None, &mut memory)
            .unwrap();
        assert_eq!(
            memory.arrays["ROW"],
            [
                text("   "),
                CommandValue::Date(*b"        "),
                CommandValue::Logical(false)
            ]
        );
    }

    #[test]
    fn gather_memvar_uses_case_insensitive_names_and_leaves_missing_fields() {
        let memory = TransferMemory {
            memvars: BTreeMap::from([("aMoUnT".into(), numeric(5.0))]),
            ..TransferMemory::default()
        };
        let mut row = transfer_row();
        parse_gather_command("GATHER MEMVAR")
            .unwrap()
            .execute(&transfer_fields(), &mut row, &memory)
            .unwrap();
        assert_eq!(row[0], text("Red"));
        assert_eq!(row[1], numeric(5.0));
        assert_eq!(row[2], CommandValue::Memo(b"memo".to_vec()));
    }

    #[test]
    fn gather_array_skips_memo_and_ignores_extra_or_missing_elements() {
        let mut memory = TransferMemory::default();
        memory.arrays.insert("SHORT".into(), vec![text("New")]);
        memory.arrays.insert(
            "LONG".into(),
            vec![text("Other"), numeric(2.0), text("ignored")],
        );
        let mut row = transfer_row();
        let fields = [
            field("LABEL", b'C', 8, 0),
            field("NOTES", b'M', 4, 0),
            field("AMOUNT", b'N', 6, 2),
        ];
        row.swap(1, 2);
        parse_gather_command("GATHER FROM short")
            .unwrap()
            .execute(&fields, &mut row[..3], &memory)
            .unwrap();
        assert_eq!(
            row[..3],
            [
                text("New"),
                CommandValue::Memo(b"memo".to_vec()),
                numeric(12.5)
            ]
        );
        parse_gather_command("GATHER FROM long")
            .unwrap()
            .execute(&fields, &mut row[..3], &memory)
            .unwrap();
        assert_eq!(
            row[..3],
            [
                text("Other"),
                CommandValue::Memo(b"memo".to_vec()),
                numeric(2.0)
            ]
        );
    }

    #[test]
    fn copy_and_append_parse_formats_fields_and_scopes() {
        let spec = parse_copy_to("COPY NEXT 2 TO 'a file' FIELDS EXCEPT Z* FOR f('AS') TYPE DELIMITED WITH '_' WITH CHARACTER ';' AS 1252").unwrap();
        assert_eq!(spec.file, "a file");
        assert_eq!(
            spec.format,
            CopyFormat::Delimited {
                with_char: Some(b'_'),
                delimiter: b';'
            }
        );
        assert_eq!(spec.fields.except, ["Z*"]);
        assert_eq!(spec.scope.scope, Some(ScopeClause::Next(2)));
        assert_eq!(spec.scope.filters.for_expr.as_deref(), Some("f('AS')"));
        assert_eq!(spec.code_page, Some(1252));
        let append =
            parse_append_from("APPEND FROM file FIELDS id, name FOR positive DELIMITED WITH TAB")
                .unwrap();
        assert_eq!(
            append.format,
            CopyFormat::Delimited {
                with_char: Some(b'"'),
                delimiter: b'\t'
            }
        );
        assert_eq!(append.fields.fields, ["ID", "NAME"]);
        assert_eq!(append.for_expr.as_deref(), Some("positive"));
    }

    #[test]
    fn copy_formats_accept_fox2x_and_known_extensions() {
        let copy = parse_copy_to("COPY TO old TYPE FOX2X").unwrap();
        assert_eq!(copy.format, CopyFormat::TypeFox2x);
        assert_eq!(copy.format.default_extension(), "dbf");
        assert_eq!(CopyFormat::Csv.default_extension(), "csv");
        assert_eq!(CopyFormat::Sdf.default_extension(), "txt");
        assert!(parse_append_from("APPEND FROM old TYPE FOX2X").is_err());
        assert!(parse_append_from("APPEND FROM old").is_err());
    }

    #[test]
    fn csv_quotes_headers_values_and_embedded_record_breaks() {
        let fields = [field("NAME", b'C', 24, 0), field("AMOUNT", b'N', 6, 2)];
        let rows = vec![vec![text(" red,\"blue\"\r\nwhite "), numeric(1.25)]];
        let bytes = serialize_copy(CopyFormat::Csv, &fields, &rows, &SetEnvironment::default())
            .unwrap()
            .data;
        assert_eq!(
            bytes,
            b"NAME,AMOUNT\r\n\" red,\"\"blue\"\"\r\nwhite\",1.25\r\n"
        );
        let records = parse_append_data(CopyFormat::Csv, &bytes, &[]).unwrap();
        assert_eq!(
            records,
            [[b" red,\"blue\"\r\nwhite".to_vec(), b"1.25".to_vec()]]
        );
    }

    #[test]
    fn csv_preserves_code_page_bytes_and_trailing_empty_field() {
        let records =
            parse_append_data(CopyFormat::Csv, b"A,B,C\n\"\xe9\",,\"x\"\nq,z,", &[]).unwrap();
        assert_eq!(
            records,
            [
                [vec![0xe9], Vec::new(), b"x".to_vec()],
                [b"q".to_vec(), b"z".to_vec(), Vec::new()],
            ]
        );
    }

    #[test]
    fn delimited_uses_configurable_quote_separator_and_escape() {
        let fields = [field("A", b'C', 10, 0), field("B", b'L', 1, 0)];
        let rows = vec![vec![text("a_b;c"), CommandValue::Logical(false)]];
        let format = CopyFormat::Delimited {
            with_char: Some(b'_'),
            delimiter: b';',
        };
        let bytes = serialize_copy(format, &fields, &rows, &SetEnvironment::default())
            .unwrap()
            .data;
        assert_eq!(bytes, b"_a__b;c_;F\r\n");
        assert_eq!(
            parse_append_data(format, &bytes, &[]).unwrap(),
            [[b"a_b;c".to_vec(), b"F".to_vec()]]
        );
    }

    #[test]
    fn delimited_no_quote_mode_detects_unrepresentable_values() {
        let spec = parse_copy_to("COPY TO out DELIMITED WITH []").unwrap();
        assert_eq!(
            spec.format,
            CopyFormat::Delimited {
                with_char: None,
                delimiter: b','
            }
        );
        let fields = [field("A", b'C', 10, 0)];
        assert!(
            serialize_copy(
                spec.format,
                &fields,
                &[vec![text("a,b")]],
                &SetEnvironment::default()
            )
            .is_err()
        );
        let result = serialize_copy(
            spec.format,
            &fields,
            &[vec![text("safe")]],
            &SetEnvironment::default(),
        )
        .unwrap();
        assert_eq!(result.data, b"safe\r\n");
    }

    #[test]
    fn delimited_rejects_unclosed_quotes_and_ambiguous_punctuation() {
        assert!(parse_append_data(CopyFormat::Csv, b"A\r\n\"missing", &[]).is_err());
        assert!(parse_append_data(CopyFormat::Csv, b"A\r\n\"bad\"x", &[]).is_err());
        assert!(parse_copy_to("COPY TO out DELIMITED WITH '_' WITH CHARACTER '_'").is_err());
    }

    #[test]
    fn sdf_has_exact_byte_width_and_numeric_alignment() {
        let fields = [
            field("A", b'C', 3, 0),
            field("B", b'N', 6, 2),
            field("C", b'D', 8, 0),
        ];
        let rows = vec![vec![
            CommandValue::Text(vec![0xe9]),
            numeric(-1.25),
            CommandValue::Date(*b"20240229"),
        ]];
        let bytes = serialize_copy(CopyFormat::Sdf, &fields, &rows, &SetEnvironment::default())
            .unwrap()
            .data;
        assert_eq!(bytes, b"\xe9   -1.2520240229\r\n");
        assert_eq!(
            parse_append_data(CopyFormat::Sdf, &bytes, &[3, 6, 8]).unwrap(),
            [[
                vec![0xe9, b' ', b' '],
                b" -1.25".to_vec(),
                b"20240229".to_vec()
            ]]
        );
    }

    #[test]
    fn sdf_rejects_mismatched_widths_and_invalid_dates() {
        assert!(parse_append_data(CopyFormat::Sdf, b"abc\r\n", &[2]).is_err());
        assert!(parse_append_data(CopyFormat::Sdf, b"a\r\n", &[2]).is_err());
        assert!(parse_append_data(CopyFormat::Sdf, b"a", &[0]).is_err());
        let spec = parse_append_from("APPEND FROM source SDF").unwrap();
        assert!(
            spec.decode(
                b"20230229\r\n",
                &[field("D", b'D', 8, 0)],
                &SetEnvironment::default(),
                |_, _| unreachable!()
            )
            .is_err()
        );
    }

    #[test]
    fn append_csv_maps_destination_fields_and_filters_decoded_rows() {
        let spec =
            parse_append_from("APPEND FROM source FIELDS AMOUNT, LABEL FOR positive CSV").unwrap();
        let rows = spec
            .decode(
                b"Ignored,Header\r\n12.50,\"red\"\r\n-1.00,\"blue\"\r\n",
                &transfer_fields(),
                &SetEnvironment::default(),
                |row, expression| {
                    assert_eq!(expression, "positive");
                    Ok(row[1].numeric()? > 0.0)
                },
            )
            .unwrap();
        assert_eq!(
            rows,
            [[
                text("red     "),
                numeric(12.5),
                CommandValue::Memo(Vec::new()),
                CommandValue::Binary(Vec::new())
            ]]
        );
    }

    #[test]
    fn delimited_dates_use_session_format_and_sdf_keeps_century() {
        let mut settings = SetEnvironment::default();
        settings.execute_set("SET DATE GERMAN").unwrap();
        settings.execute_set("SET CENTURY ON").unwrap();
        let fields = [field("D", b'D', 8, 0)];
        let rows = vec![vec![CommandValue::Date(*b"19951225")]];
        let bytes = serialize_copy(CopyFormat::Csv, &fields, &rows, &settings)
            .unwrap()
            .data;
        assert_eq!(bytes, b"D\r\n25.12.1995\r\n");
        let spec = parse_append_from("APPEND FROM source CSV").unwrap();
        assert_eq!(
            spec.decode(
                b"D\r\n25.12.95\r\n",
                &fields,
                &settings,
                |_, _| unreachable!()
            )
            .unwrap(),
            rows
        );
    }

    #[test]
    fn copy_scope_omits_memo_and_respects_requested_file_field_order() {
        let mut cursor = Cursor::with_order(&[3, 2, 1], 1);
        let spec = parse_copy_to("COPY TO dest FIELDS AMOUNT, NOTES, LABEL NEXT 1 CSV").unwrap();
        let output = spec
            .execute(
                &mut cursor,
                &transfer_fields(),
                &SetEnvironment::default(),
                |_, _| unreachable!(),
                |cursor, index| {
                    assert_eq!(cursor.record_number(), Some(2));
                    assert_ne!(index, 2);
                    Ok(transfer_row()[index].clone())
                },
            )
            .unwrap();
        assert_eq!(output.data, b"AMOUNT,LABEL\r\n12.50,\"Red\"\r\n");
    }

    #[test]
    fn fox2x_exports_legacy_header_types_and_null_conversions() {
        let fields = [
            field("I", b'I', 4, 0),
            field("C", b'C', 4, 0),
            field("T", b'T', 8, 0),
        ];
        let rows = vec![vec![
            CommandValue::Null,
            CommandValue::Null,
            CommandValue::DateTime("2024-02-29T12:00:00".into()),
        ]];
        let output = serialize_fox2x(
            &fields,
            &rows,
            Fox2xHeader {
                last_update: [124, 3, 1],
                code_page_mark: 3,
            },
        )
        .unwrap();
        let header = 129;
        assert_eq!(output.data[0..4], [3, 124, 3, 1]);
        assert_eq!(output.data[4..8], 1u32.to_le_bytes());
        assert_eq!(output.data[8..10], (header as u16).to_le_bytes());
        assert_eq!(output.data[43], b'N');
        assert_eq!(output.data[107], b'D');
        assert_eq!(output.data[header - 1], 0x0d);
        assert_eq!(&output.data[header..], b"           0    20240229\x1a");
        assert!(output.memo.is_none());
    }

    #[test]
    fn fox2x_exports_fpt_and_ascii_memo_pointer() {
        let fields = [field("V", b'V', 10, 0)];
        let output =
            serialize_fox2x(&fields, &[vec![text("abc")]], Fox2xHeader::default()).unwrap();
        let memo = output.memo.unwrap();
        assert_eq!(output.data[0], 0xf5);
        assert_eq!(output.data[43], b'M');
        assert_eq!(&output.data[65..], b"          1\x1a");
        assert_eq!(&memo[..4], &2u32.to_be_bytes());
        assert_eq!(&memo[512..523], b"\0\0\0\x01\0\0\0\x03abc");
    }

    #[test]
    fn with_rewrites_nested_headers_and_reuses_outer_binding() {
        let source = "WITH getObject()\n  .Caption = 'A'\n  WITH .Child AS Container\n    ? .Name, .Caption\n  ENDWITH\n  .Caption = 'B'\nENDWITH\n";
        assert_eq!(
            rewrite_with_blocks(source).unwrap(),
            "LOCAL __with_0\n__with_0 = getObject()\n  __with_0.Caption = 'A'\n  LOCAL __with_1\n  __with_1 = __with_0.Child\n    ? __with_1.Name, __with_1.Caption\n\n  __with_0.Caption = 'B'\n\n"
        );
    }

    #[test]
    fn with_ignores_strings_comments_text_blocks_and_dotted_operators() {
        let source = "WITH obj && begin\r\n* .Comment\r\nTEXT TO raw\r\nENDWITH\r\n.Caption\r\nENDTEXT\r\n? 'a''.X', \".Y\", [.Z], .T. .AND. .Flag, a[1].Code, .5 && .Ignored\r\nENDWITH && end\r\n";
        let result = rewrite_with_blocks(source).unwrap();
        assert!(result.contains("__with_0 = obj && begin\r\n"));
        assert!(result.contains("TEXT TO raw\r\nENDWITH\r\n.Caption\r\nENDTEXT"));
        assert!(result.contains(
            "? 'a''.X', \".Y\", [.Z], .T. .AND. __with_0.Flag, a[1].Code, .5 && .Ignored"
        ));
        assert!(result.ends_with("&& end\r\n"));
    }

    #[test]
    fn with_reserves_user_variables_and_rejects_mismatched_blocks() {
        assert!(
            rewrite_with_blocks("__WITH_0 = 7\nWITH obj\n? .X\nENDWITH")
                .unwrap()
                .contains("__with_1.X")
        );
        assert!(rewrite_with_blocks("WITH obj\n? .X").is_err());
        assert!(rewrite_with_blocks("ENDWITH").is_err());
        assert!(rewrite_with_blocks("WITH obj\nENDWITH unexpected").is_err());
    }

    #[test]
    fn for_each_parses_nested_numeric_and_collection_loops() {
        let block = parse_for_each_block("FOR EACH item AS Collection OF library.vcx IN getItems(x, y) FOXOBJECT\nFOR i = 1 TO 2\nNEXT i\n? item\nNEXT item").unwrap();
        assert_eq!(block.spec.variable, "ITEM");
        assert_eq!(block.spec.collection, "getItems(x, y)");
        assert!(block.spec.foxobject);
        assert_eq!(block.body, "FOR i = 1 TO 2\nNEXT i\n? item\n");
        assert!(parse_for_each_block("FOR EACH item IN items\nNEXT other").is_err());
    }

    #[test]
    fn for_each_evaluates_collection_once_and_honors_loop_exit() {
        let block = parse_for_each_block("FOR EACH item IN items\n? item\nENDFOR").unwrap();
        let mut assigned = Vec::new();
        let count = block
            .execute(
                &mut assigned,
                |state, expr, foxobject| {
                    assert!(state.is_empty());
                    assert_eq!(expr, "items");
                    assert!(!foxobject);
                    Ok([1, 2, 3])
                },
                |state, name, value| {
                    assert_eq!(name, "ITEM");
                    state.push(value);
                    Ok(())
                },
                |state, body| {
                    assert_eq!(body, "? item\n");
                    Ok(if state.last() == Some(&2) {
                        LoopControl::Exit
                    } else {
                        LoopControl::Loop
                    })
                },
            )
            .unwrap();
        assert_eq!(count, 2);
        assert_eq!(assigned, [1, 2]);
    }

    #[test]
    fn assert_skips_disabled_conditions_and_passed_messages() {
        let spec = parse_assert_command("ASSERT check('MESSAGE') MESSAGE createMessage()").unwrap();
        let mut settings = SetEnvironment::default();
        assert_eq!(
            spec.execute(&mut settings, |_| unreachable!(), |_| unreachable!())
                .unwrap(),
            None
        );
        settings.asserts = true;
        let response = spec
            .execute(
                &mut settings,
                |expression| {
                    assert_eq!(expression, "check('MESSAGE')");
                    Ok(CommandValue::Logical(true))
                },
                |_| unreachable!(),
            )
            .unwrap();
        assert_eq!(response, None);
        assert!(settings.asserts);
    }

    #[test]
    fn assert_ignore_all_updates_the_session() {
        let spec = parse_assert_command("ASSERT .F. MESSAGE 'failed'").unwrap();
        let mut settings = SetEnvironment {
            asserts: true,
            ..SetEnvironment::default()
        };
        let response = spec
            .execute(
                &mut settings,
                |expr| {
                    Ok(if expr == ".F." {
                        CommandValue::Logical(false)
                    } else {
                        text("failed")
                    })
                },
                |message| {
                    assert_eq!(message, Some(&b"failed"[..]));
                    Ok(AssertResponse::IgnoreAll)
                },
            )
            .unwrap();
        assert_eq!(response, Some(AssertResponse::IgnoreAll));
        assert!(!settings.asserts);
    }

    #[test]
    fn wait_passes_message_coordinates_and_fractional_timeout_to_host() {
        let spec =
            parse_wait_command("WAIT 'ready' TO key WINDOW AT 20, x + 1 NOCLEAR TIMEOUT 0.5")
                .unwrap();
        let assignment = spec
            .execute(
                |expression| {
                    Ok(match expression {
                        "'ready'" => text("ready"),
                        "20" => numeric(20.0),
                        "x + 1" => numeric(6.0),
                        "0.5" => numeric(0.5),
                        _ => panic!("{expression}"),
                    })
                },
                |value| {
                    if let CommandValue::Text(bytes) = value {
                        Ok(String::from_utf8(bytes).unwrap())
                    } else {
                        unreachable!()
                    }
                },
                |request| {
                    assert_eq!(request.message, "ready");
                    assert_eq!(request.position, Some((20.0, 6.0)));
                    assert_eq!(request.timeout, Some(0.5));
                    assert_eq!(request.clear, WaitClear::NoClear);
                    Ok(WaitInput::Key('a'))
                },
            )
            .unwrap();
        assert_eq!(assignment, Some(("KEY".into(), "a".into())));
    }

    #[test]
    fn wait_clear_nowait_and_unprintable_input() {
        let clear = parse_wait_command("WAIT CLEAR").unwrap();
        assert_eq!(
            clear
                .execute(
                    |_| unreachable!(),
                    |_| unreachable!(),
                    |request| {
                        assert_eq!(request.clear, WaitClear::Clear);
                        assert!(request.message.is_empty());
                        Ok(WaitInput::Pending)
                    }
                )
                .unwrap(),
            None
        );
        for (source, input) in [
            ("WAIT TO key", WaitInput::Key('\r')),
            ("WAIT WINDOW NOWAIT TO key", WaitInput::Pending),
        ] {
            let spec = parse_wait_command(source).unwrap();
            assert_eq!(
                spec.execute(|_| unreachable!(), |_| unreachable!(), |_| Ok(input))
                    .unwrap(),
                Some(("KEY".into(), String::new()))
            );
        }
        assert!(parse_wait_command("WAIT TIMEOUT 1 NOWAIT").is_err());
        assert!(parse_wait_command("WAIT AT 1,2").is_err());
    }

    #[test]
    fn wait_window_accepts_message_after_options_and_nowait_ignores_timeout() {
        let spec = parse_wait_command("WAIT WINDOW NOWAIT 'working' TIMEOUT 10").unwrap();
        spec.execute(
            |expr| {
                assert_eq!(expr, "'working'");
                Ok(text("working"))
            },
            |_| Ok("working".into()),
            |request| {
                assert!(request.no_wait);
                assert_eq!(request.message, "working");
                assert_eq!(request.timeout, None);
                Ok(WaitInput::Pending)
            },
        )
        .unwrap();
    }

    #[test]
    fn zap_preserves_structure_and_resets_memo() {
        let (bytes, _) =
            crate::dbf::create(&[("LABEL", b'C', 8, 0), ("NOTES", b'M', 4, 0)]).unwrap();
        let mut editor = crate::dbf::Editor::new(bytes).unwrap();
        let index = editor.append_blank().unwrap();
        editor.set(index, "LABEL", b"Hello", false).unwrap();
        let bytes = editor.finish();
        let original = crate::dbf::Table::parse(&bytes).unwrap();
        let spec = parse_zap_command("ZAP IN Sales").unwrap();
        let result = spec
            .execute(&bytes, true, &SetEnvironment::default(), |area| {
                assert_eq!(area, Some("Sales"));
                Ok(true)
            })
            .unwrap()
            .unwrap();
        let empty = crate::dbf::Table::parse(&result.data).unwrap();
        assert_eq!(empty.record_count, 0);
        assert_eq!(empty.fields, original.fields);
        assert_eq!(result.memo.unwrap().len(), 512);
    }

    #[test]
    fn zap_honors_exclusive_access_and_safety() {
        let (bytes, _) = crate::dbf::create(&[("LABEL", b'C', 8, 0)]).unwrap();
        let mut settings = SetEnvironment::default();
        let spec = parse_zap_command("ZAP").unwrap();
        assert!(
            spec.execute(&bytes, false, &settings, |_| unreachable!())
                .is_err()
        );
        assert!(
            spec.execute(&bytes, true, &settings, |_| Ok(false))
                .unwrap()
                .is_none()
        );
        settings.safety = false;
        assert!(
            spec.execute(&bytes, true, &settings, |_| unreachable!())
                .unwrap()
                .is_some()
        );
    }
}
