//! Math, numeric bitwise, and date functions for the Visual FoxPro 9.0 SP2 target.
//!
//! Semantics are specification-derived from the [VFP 9 SP2 Help] and the
//! [Hacker's Guide to Visual FoxPro], with independently written synthetic tests.
//! This evaluator uses the PRG runtime's finite numbers and date encoding.
//! DateTime values remain in this module until the PRG runtime represents them.
//! Calendar and time formatting use the English VFP resources. Character
//! comparisons use Windows-1252 machine order. RAND implements the documented
//! seed behavior with an LCG whose exact sequence has not been verified in VFP.
//!
//! [VFP 9 SP2 Help]: https://www.vfphelp.com/vfp9/index.htm
//! [Hacker's Guide to Visual FoxPro]: https://hackfox.github.io/section4/index.html

use std::cmp::Ordering;
use std::fmt;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use super::super::syntax::Value;
use crate::text::encode_windows_1252;

const SECONDS_PER_DAY: u32 = 86_400;
const NANOS_PER_SECOND: i128 = 1_000_000_000;
const UNIX_EPOCH_JULIAN_DAY: i32 = 2_440_588;
const MAX_ARGUMENTS: usize = 26;
const MONTH_NAMES: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];
const DAY_NAMES: [&str; 7] = [
    "Sunday",
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
];

/// A proleptic Gregorian date or the all-zero blank date.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct VfpDate {
    pub year: i32,
    pub month: u8,
    pub day: u8,
}

impl VfpDate {
    pub const BLANK: Self = Self {
        year: 0,
        month: 0,
        day: 0,
    };

    /// Creates a Gregorian date in the four-digit PRG date range.
    pub fn new(year: i32, month: u8, day: u8) -> Option<Self> {
        if !(1..=9999).contains(&year) || !(1..=days_in_month(year, month)).contains(&day) {
            return None;
        }
        Some(Self { year, month, day })
    }

    pub fn is_blank(self) -> bool {
        self == Self::BLANK
    }

    /// Returns its Julian day number, using zero for a blank date.
    ///
    /// Invalid calendar components return `None`.
    pub fn to_julian_day(self) -> Option<i32> {
        if self.is_blank() {
            return Some(0);
        }
        Self::new(self.year, self.month, self.day)?;
        Some(julian_day(self.year, self.month, self.day))
    }

    /// Converts a Julian day number in the supported range; zero is blank.
    pub fn from_julian_day(day: i32) -> Option<Self> {
        if day == 0 {
            return Some(Self::BLANK);
        }
        if !(julian_day(1, 1, 1)..=julian_day(9999, 12, 31)).contains(&day) {
            return None;
        }

        let a = day + 32_044;
        let b = (4 * a + 3) / 146_097;
        let c = a - 146_097 * b / 4;
        let d = (4 * c + 3) / 1_461;
        let e = c - 1_461 * d / 4;
        let m = (5 * e + 2) / 153;
        Some(Self {
            year: 100 * b + d - 4800 + m / 10,
            month: (m + 3 - 12 * (m / 10)) as u8,
            day: (e - (153 * m + 2) / 5 + 1) as u8,
        })
    }

    /// Decodes a PRG date stored as YYYYMMDD or eight spaces.
    pub fn from_prg_bytes(bytes: [u8; 8]) -> Option<Self> {
        if bytes == *b"        " {
            return Some(Self::BLANK);
        }
        if !bytes.iter().all(u8::is_ascii_digit) {
            return None;
        }
        let text = str::from_utf8(&bytes).ok()?;
        Self::new(
            text[..4].parse().ok()?,
            text[4..6].parse().ok()?,
            text[6..].parse().ok()?,
        )
    }

    /// Encodes a PRG date as YYYYMMDD or eight spaces.
    pub fn to_prg_bytes(self) -> Option<[u8; 8]> {
        self.to_julian_day()?;
        system_date(self).into_bytes().try_into().ok()
    }
}

fn julian_day(year: i32, month: u8, day: u8) -> i32 {
    let month = i32::from(month);
    let a = (14 - month) / 12;
    let y = year + 4800 - a;
    let m = month + 12 * a - 3;
    i32::from(day) + (153 * m + 2) / 5 + 365 * y + y / 4 - y / 100 + y / 400 - 32_045
}

fn days_in_month(year: i32, month: u8) -> u8 {
    match month {
        4 | 6 | 9 | 11 => 30,
        2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        2 => 28,
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        _ => 0,
    }
}

/// A date with a count of whole seconds since midnight.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct VfpDateTime {
    pub date: VfpDate,
    pub seconds: u32,
}

impl VfpDateTime {
    pub const BLANK: Self = Self {
        date: VfpDate::BLANK,
        seconds: 0,
    };

    pub fn new(date: VfpDate, seconds: u32) -> Option<Self> {
        date.to_julian_day()?;
        (seconds < SECONDS_PER_DAY && (!date.is_blank() || seconds == 0))
            .then_some(Self { date, seconds })
    }

    fn time_parts(self) -> (u32, u32, u32) {
        (
            self.seconds / 3600,
            self.seconds / 60 % 60,
            self.seconds % 60,
        )
    }
}

/// The supported SET DATE formats. SET CENTURY controls the year width.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DateFormat {
    #[default]
    American,
    British,
    Ansi,
    Dmy,
    Mdy,
    Ymd,
}

impl DateFormat {
    fn order(self) -> [usize; 3] {
        match self {
            Self::American | Self::Mdy => [1, 2, 0],
            Self::British | Self::Dmy => [2, 1, 0],
            Self::Ansi | Self::Ymd => [0, 1, 2],
        }
    }

    fn mark(self) -> char {
        match self {
            Self::Ansi => '.',
            _ => '/',
        }
    }
}

/// Scalar values accepted and returned by the math and date evaluator.
#[derive(Clone, Debug, PartialEq)]
pub enum MathDateValue {
    Number(f64),
    Character(Arc<str>),
    Logical(bool),
    Date(VfpDate),
    DateTime(VfpDateTime),
    Null,
}

impl TryFrom<Value> for MathDateValue {
    type Error = MathDateError;

    fn try_from(value: Value) -> Result<Self, Self::Error> {
        Ok(match value {
            Value::Number(number) => Self::Number(number),
            Value::Character(text) => Self::Character(text),
            Value::Logical(logical) => Self::Logical(logical),
            Value::Date(bytes) => {
                Self::Date(VfpDate::from_prg_bytes(bytes).ok_or(MathDateError::ArgumentValue)?)
            }
            Value::DateTime(value) => Self::DateTime(value),
            Value::Currency(value) => Self::Number(value as f64 / 10_000.0),
            Value::Null => Self::Null,
            _ => return Err(MathDateError::ArgumentType),
        })
    }
}

impl TryFrom<MathDateValue> for Value {
    type Error = MathDateError;

    fn try_from(value: MathDateValue) -> Result<Self, Self::Error> {
        Ok(match value {
            MathDateValue::Number(number) => Self::Number(number),
            MathDateValue::Character(text) => Self::Character(text),
            MathDateValue::Logical(logical) => Self::Logical(logical),
            MathDateValue::Date(date) => {
                Self::Date(date.to_prg_bytes().ok_or(MathDateError::ArgumentValue)?)
            }
            MathDateValue::Null => Self::Null,
            MathDateValue::DateTime(value) => Self::DateTime(value),
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MathDateError {
    UnknownFunction,
    ArgumentCount,
    ArgumentType,
    ArgumentValue,
    DivisionByZero,
    NumericRange,
    ClockRange,
}

impl fmt::Display for MathDateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::UnknownFunction => "unknown math or date function",
            Self::ArgumentCount => "invalid function argument count",
            Self::ArgumentType => "invalid function argument type",
            Self::ArgumentValue => "invalid function argument value",
            Self::DivisionByZero => "division by zero",
            Self::NumericRange => "numeric result is out of range or undefined",
            Self::ClockRange => "clock is outside the supported date range",
        })
    }
}

impl std::error::Error for MathDateError {}

/// Settings, clock access, and RAND state for one evaluator session.
#[derive(Clone)]
pub struct MathDateContext {
    pub date_format: DateFormat,
    pub century: bool,
    /// First year of the 100-year window for CTOD. The default window starts
    /// 50 years before the current year.
    pub two_digit_year_start: Option<i32>,
    pub date_mark: Option<char>,
    pub twenty_four_hour: bool,
    pub show_seconds: bool,
    /// SET FDOW, in the range 1 (Sunday) through 7 (Saturday).
    pub first_day_of_week: u8,
    /// SET FWEEK, in the range 1 through 3.
    pub first_week_of_year: u8,
    /// Offset east of UTC. Hosts may update this when their local offset changes.
    pub utc_offset_seconds: i32,
    clock: fn() -> SystemTime,
    rand_state: u32,
}

impl Default for MathDateContext {
    fn default() -> Self {
        Self {
            date_format: DateFormat::American,
            century: false,
            two_digit_year_start: None,
            date_mark: None,
            twenty_four_hour: false,
            show_seconds: true,
            first_day_of_week: 1,
            first_week_of_year: 1,
            utc_offset_seconds: 0,
            clock: SystemTime::now,
            rand_state: 100_001,
        }
    }
}

impl MathDateContext {
    /// Supplies a clock for hosts that manage time or tests that fix it.
    pub fn with_clock(mut self, clock: fn() -> SystemTime) -> Self {
        self.clock = clock;
        self
    }

    fn local_clock(&self) -> Result<(VfpDateTime, f64), MathDateError> {
        let nanoseconds = unix_nanoseconds((self.clock)())
            + i128::from(self.utc_offset_seconds) * NANOS_PER_SECOND;
        let day_ns = i128::from(SECONDS_PER_DAY) * NANOS_PER_SECOND;
        let julian = nanoseconds.div_euclid(day_ns) + i128::from(UNIX_EPOCH_JULIAN_DAY);
        let julian = i32::try_from(julian).map_err(|_| MathDateError::ClockRange)?;
        let date = VfpDate::from_julian_day(julian)
            .filter(|date| !date.is_blank())
            .ok_or(MathDateError::ClockRange)?;
        let time_ns = nanoseconds.rem_euclid(day_ns);
        let seconds = (time_ns / NANOS_PER_SECOND) as u32;
        let time = VfpDateTime { date, seconds };
        Ok((time, (time_ns / 10_000_000) as f64 / 100.0))
    }

    fn rand(&mut self, args: &[MathDateValue]) -> EvalResult {
        match args {
            [] => {}
            [MathDateValue::Null] => return Ok(MathDateValue::Null),
            [seed] => {
                let seed = number(seed)?.trunc();
                self.rand_state = if seed <= 0.0 {
                    unix_nanoseconds((self.clock)()) as u32
                } else {
                    seed.rem_euclid(4_294_967_296.0) as u32
                };
            }
            _ => return Err(MathDateError::ArgumentCount),
        }
        self.rand_state = self
            .rand_state
            .wrapping_mul(1_664_525)
            .wrapping_add(1_013_904_223);
        Ok(MathDateValue::Number(
            f64::from(self.rand_state) / 4_294_967_296.0,
        ))
    }
}

fn unix_nanoseconds(time: SystemTime) -> i128 {
    match time.duration_since(UNIX_EPOCH) {
        Ok(duration) => duration.as_nanos() as i128,
        Err(error) => -(error.duration().as_nanos() as i128),
    }
}

type EvalResult = Result<MathDateValue, MathDateError>;

/// Evaluates a built-in by its case-insensitive name and already evaluated arguments.
pub fn eval_math_date_function(
    name: &str,
    args: &[MathDateValue],
    context: &mut MathDateContext,
) -> Result<MathDateValue, MathDateError> {
    let name = name.to_ascii_uppercase();
    match name.as_str() {
        "ABS" => unary(args, f64::abs),
        "INT" => unary(args, f64::trunc),
        "FLOOR" => unary(args, f64::floor),
        "CEILING" => unary(args, f64::ceil),
        "SQRT" => unary(args, f64::sqrt),
        "EXP" => unary(args, f64::exp),
        "LOG" => unary(args, f64::ln),
        "LOG10" => unary(args, f64::log10),
        "SIN" => unary(args, f64::sin),
        "COS" => unary(args, f64::cos),
        "TAN" => unary(args, f64::tan),
        "ASIN" => unary(args, f64::asin),
        "ACOS" => unary(args, f64::acos),
        "ATAN" => unary(args, f64::atan),
        "DTOR" => unary(args, f64::to_radians),
        "RTOD" => unary(args, f64::to_degrees),
        "SIGN" => unary(args, |n| if n == 0.0 { 0.0 } else { n.signum() }),
        "ATN2" => numeric(args, |[y, x]| Ok(y.atan2(x))),
        "ROUND" => numeric(args, |[n, places]| round(n, places.trunc())),
        "MOD" => numeric(args, |[dividend, divisor]| modulo(dividend, divisor)),
        "PI" => numeric(args, |[]| Ok(std::f64::consts::PI)),
        "MAX" => extremum(args, Ordering::Greater),
        "MIN" => extremum(args, Ordering::Less),
        "BETWEEN" => between(exact(args)?),
        "RAND" => context.rand(args),
        "PAYMENT" | "PV" | "FV" => numeric(args, |[amount, rate, periods]| {
            finance(&name, amount, rate.abs(), periods.abs())
        }),
        "BITAND" | "BITOR" | "BITXOR" => bit_combine(&name, args),
        "BITNOT" => numeric(args, |[word]| Ok(f64::from(!bit_word(word)? as i32))),
        "BITLSHIFT" | "BITRSHIFT" => numeric(args, |[word, count]| {
            Ok(f64::from(bit_shift(word, count, name == "BITLSHIFT")?))
        }),
        "BITSET" | "BITCLEAR" | "BITTEST" => bit_at(&name, exact(args)?),
        "DATE" | "DATETIME" => calendar_value(&name, args, context),
        "CTOD" => ctod(exact(args)?, context),
        "SECONDS" => numeric(args, |[]| Ok(context.local_clock()?.1)),
        "HOUR" | "MINUTE" | "SEC" | "TTOD" | "TTOC" => datetime_function(&name, args, context),
        "DTOT" => dtot(exact(args)?),
        "YEAR" | "MONTH" | "DAY" | "DOW" | "CDOW" | "CMONTH" | "GOMONTH" | "DTOC" | "DTOS"
        | "DMY" | "MDY" | "WEEK" | "QUARTER" => date_function(&name, args, context),
        _ => Err(MathDateError::UnknownFunction),
    }
}

fn exact<const N: usize>(args: &[MathDateValue]) -> Result<&[MathDateValue; N], MathDateError> {
    args.try_into().map_err(|_| MathDateError::ArgumentCount)
}

fn number(value: &MathDateValue) -> Result<f64, MathDateError> {
    match value {
        MathDateValue::Number(number) if number.is_finite() => Ok(*number),
        MathDateValue::Number(_) => Err(MathDateError::ArgumentValue),
        _ => Err(MathDateError::ArgumentType),
    }
}

fn is_null(value: &MathDateValue) -> bool {
    matches!(value, MathDateValue::Null)
}

fn numeric<const N: usize>(
    args: &[MathDateValue],
    operation: impl FnOnce([f64; N]) -> Result<f64, MathDateError>,
) -> EvalResult {
    let args = exact::<N>(args)?;
    if args.iter().any(is_null) {
        return Ok(MathDateValue::Null);
    }
    let mut values = [0.0; N];
    for (value, arg) in values.iter_mut().zip(args) {
        *value = number(arg)?;
    }
    let result = operation(values)?;
    if !result.is_finite() {
        return Err(MathDateError::NumericRange);
    }
    Ok(MathDateValue::Number(if result == 0.0 {
        0.0
    } else {
        result
    }))
}

fn unary(args: &[MathDateValue], operation: impl FnOnce(f64) -> f64) -> EvalResult {
    numeric(args, |[n]| Ok(operation(n)))
}

fn round(value: f64, places: f64) -> Result<f64, MathDateError> {
    if places > 324.0 || value == 0.0 {
        return Ok(value);
    }
    if places < -308.0 {
        return Ok(0.0);
    }
    let places = places as i32;
    // Work on the shortest decimal representation so binary approximations
    // of decimal ties (such as 1.005) round in the intended direction.
    let decimal = value.abs().to_string();
    let whole = decimal.find('.').unwrap_or(decimal.len()) as i32;
    let digits = decimal.replace('.', "");
    let significant = digits.trim_end_matches('0');
    let keep = whole + places;
    if keep >= significant.len() as i32 {
        return Ok(value);
    }
    if keep < 0 {
        return Ok(0.0);
    }

    let keep = keep as usize;
    let kept: u64 = if keep == 0 {
        0
    } else {
        digits[..keep]
            .parse()
            .map_err(|_| MathDateError::NumericRange)?
    };
    let rounded = kept + u64::from(digits.as_bytes()[keep] >= b'5');
    let magnitude: f64 = format!("{rounded}e{}", -places)
        .parse()
        .map_err(|_| MathDateError::NumericRange)?;
    Ok(magnitude.copysign(value))
}

fn modulo(dividend: f64, divisor: f64) -> Result<f64, MathDateError> {
    if divisor == 0.0 {
        return Err(MathDateError::DivisionByZero);
    }
    let remainder = dividend % divisor;
    Ok(
        if remainder != 0.0 && remainder.is_sign_negative() != divisor.is_sign_negative() {
            remainder + divisor
        } else {
            remainder
        },
    )
}

fn finance(name: &str, amount: f64, rate: f64, periods: f64) -> Result<f64, MathDateError> {
    if name == "PAYMENT" && periods == 0.0 {
        return Err(MathDateError::DivisionByZero);
    }
    if amount == 0.0 || periods == 0.0 {
        return Ok(0.0);
    }
    if rate == 0.0 {
        return Ok(if name == "PAYMENT" {
            amount / periods
        } else {
            amount * periods
        });
    }

    let growth = periods * rate.ln_1p();
    let present_factor = -(-growth).exp_m1() / rate;
    Ok(match name {
        "PV" => amount * present_factor,
        "FV" => amount * (growth.exp_m1() / rate),
        "PAYMENT" => amount / present_factor,
        _ => unreachable!("financial function dispatch"),
    })
}

fn compare(left: &MathDateValue, right: &MathDateValue) -> Result<Ordering, MathDateError> {
    use MathDateValue::{Character, Date, DateTime, Logical, Number};
    match (left, right) {
        (Number(_), Number(_)) => Ok(number(left)?
            .partial_cmp(&number(right)?)
            .expect("finite numbers are ordered")),
        (Character(left), Character(right)) => {
            let left = encode_windows_1252(left).ok_or(MathDateError::ArgumentValue)?;
            let right = encode_windows_1252(right).ok_or(MathDateError::ArgumentValue)?;
            Ok(left.cmp(&right))
        }
        (Logical(left), Logical(right)) => Ok(left.cmp(right)),
        (Date(_) | DateTime(_), Date(_) | DateTime(_)) => {
            Ok(at_midnight(left)?.cmp(&at_midnight(right)?))
        }
        _ => Err(MathDateError::ArgumentType),
    }
}

fn extremum(args: &[MathDateValue], direction: Ordering) -> EvalResult {
    if !(2..=MAX_ARGUMENTS).contains(&args.len()) {
        return Err(MathDateError::ArgumentCount);
    }
    if args.iter().any(is_null) {
        return Ok(MathDateValue::Null);
    }
    if matches!(args[0], MathDateValue::Logical(_)) {
        return Err(MathDateError::ArgumentType);
    }
    let mut best = &args[0];
    let mut promote = matches!(best, MathDateValue::DateTime(_));
    for next in &args[1..] {
        if compare(next, best)? == direction {
            best = next;
        }
        promote |= matches!(next, MathDateValue::DateTime(_));
    }
    if promote {
        return Ok(MathDateValue::DateTime(at_midnight(best)?));
    }
    Ok(best.clone())
}

fn between([value, lower, upper]: &[MathDateValue; 3]) -> EvalResult {
    if is_null(value) {
        return Ok(MathDateValue::Null);
    }
    let below = !is_null(lower) && compare(value, lower)? == Ordering::Less;
    let above = !is_null(upper) && compare(value, upper)? == Ordering::Greater;
    if below || above {
        Ok(MathDateValue::Logical(false))
    } else if is_null(lower) || is_null(upper) {
        Ok(MathDateValue::Null)
    } else {
        Ok(MathDateValue::Logical(true))
    }
}

fn bit_word(value: f64) -> Result<u32, MathDateError> {
    let value = value.trunc();
    if value.abs() > f64::from(u32::MAX) {
        return Err(MathDateError::ArgumentValue);
    }
    Ok(value as i64 as u32)
}

fn bit_combine(name: &str, args: &[MathDateValue]) -> EvalResult {
    if !(2..=MAX_ARGUMENTS).contains(&args.len()) {
        return Err(MathDateError::ArgumentCount);
    }
    if args.iter().any(is_null) {
        return Ok(MathDateValue::Null);
    }

    let mut result = if name == "BITAND" { u32::MAX } else { 0 };
    let mut seen = 0;
    for arg in args {
        let word = bit_word(number(arg)?)?;
        result = match name {
            "BITAND" => result & word,
            "BITOR" => result | word,
            // The Hacker's Guide describes the variadic numeric form as
            // retaining bits that occur in exactly one argument.
            "BITXOR" => (result & !word) | (word & !seen),
            _ => unreachable!("bitwise function dispatch"),
        };
        seen |= word;
    }
    Ok(MathDateValue::Number(f64::from(result as i32)))
}

fn bit_shift(word: f64, count: f64, left: bool) -> Result<i32, MathDateError> {
    let word = bit_word(word)?;
    let count = count.trunc();
    if count.abs() >= 32.0 {
        return Ok(0);
    }
    let shift = count.abs() as u32;
    let result = if left ^ (count < 0.0) {
        word << shift
    } else {
        word >> shift
    };
    Ok(result as i32)
}

fn bit_at(name: &str, [word, index]: &[MathDateValue; 2]) -> EvalResult {
    if is_null(index) {
        return Err(MathDateError::ArgumentValue);
    }
    let mask = 1_u32 << integer(index, 0, 31)?;
    if is_null(word) {
        return Ok(MathDateValue::Null);
    }
    let word = bit_word(number(word)?)?;
    let result = match name {
        "BITSET" => word | mask,
        "BITCLEAR" => word & !mask,
        "BITTEST" => return Ok(MathDateValue::Logical(word & mask != 0)),
        _ => unreachable!("bitwise function dispatch"),
    };
    Ok(MathDateValue::Number(f64::from(result as i32)))
}

fn integer(value: &MathDateValue, min: i32, max: i32) -> Result<i32, MathDateError> {
    let value = number(value)?.trunc();
    if !(f64::from(min)..=f64::from(max)).contains(&value) {
        return Err(MathDateError::ArgumentValue);
    }
    Ok(value as i32)
}

fn calendar_value(name: &str, args: &[MathDateValue], context: &MathDateContext) -> EvalResult {
    use MathDateValue::{Date, DateTime};

    let datetime = name == "DATETIME";
    if args.is_empty() {
        let (now, _) = context.local_clock()?;
        return Ok(if datetime {
            DateTime(now)
        } else {
            Date(now.date)
        });
    }
    if args.len() < 3 || args.len() > if datetime { 6 } else { 3 } {
        return Err(MathDateError::ArgumentCount);
    }

    let today = if args[..3].iter().any(is_null) {
        context.local_clock()?.0.date
    } else {
        VfpDate::BLANK
    };
    let [year, month, day, time @ ..] = args else {
        unreachable!("validated date constructor arity");
    };
    let year = calendar_component(year, today.year, 100, 9999)?;
    let month = calendar_component(month, i32::from(today.month), 1, 12)? as u8;
    let day = calendar_component(day, i32::from(today.day), 1, 31)? as u8;
    let date = VfpDate::new(year, month, day).ok_or(MathDateError::ArgumentValue)?;
    if !datetime {
        return Ok(Date(date));
    }

    let mut seconds = 0;
    for (arg, (limit, units)) in time.iter().zip([(23, 3600), (59, 60), (59, 1)]) {
        seconds += calendar_component(arg, 0, 0, limit)? as u32 * units;
    }
    Ok(DateTime(VfpDateTime { date, seconds }))
}

fn calendar_component(
    arg: &MathDateValue,
    fallback: i32,
    min: i32,
    max: i32,
) -> Result<i32, MathDateError> {
    if is_null(arg) {
        Ok(fallback)
    } else {
        integer(arg, min, max)
    }
}

fn date_only(value: &MathDateValue) -> Result<VfpDate, MathDateError> {
    let MathDateValue::Date(date) = value else {
        return Err(MathDateError::ArgumentType);
    };
    date.to_julian_day().ok_or(MathDateError::ArgumentValue)?;
    Ok(*date)
}

fn datetime_only(value: &MathDateValue) -> Result<VfpDateTime, MathDateError> {
    let MathDateValue::DateTime(value) = value else {
        return Err(MathDateError::ArgumentType);
    };
    VfpDateTime::new(value.date, value.seconds).ok_or(MathDateError::ArgumentValue)
}

fn at_midnight(value: &MathDateValue) -> Result<VfpDateTime, MathDateError> {
    match value {
        MathDateValue::Date(_) => Ok(VfpDateTime {
            date: date_only(value)?,
            seconds: 0,
        }),
        _ => datetime_only(value),
    }
}

fn dtot([value]: &[MathDateValue; 1]) -> EvalResult {
    if is_null(value) {
        return Ok(MathDateValue::Null);
    }
    Ok(MathDateValue::DateTime(VfpDateTime {
        date: date_only(value)?,
        seconds: 0,
    }))
}

fn datetime_function(name: &str, args: &[MathDateValue], context: &MathDateContext) -> EvalResult {
    let (value, format) = match (name, args) {
        (_, [value]) => (value, None),
        ("TTOC", [value, format]) => (value, Some(format)),
        _ => return Err(MathDateError::ArgumentCount),
    };
    if is_null(value) {
        return Ok(MathDateValue::Null);
    }

    let datetime = datetime_only(value)?;
    let (hour, minute, second) = datetime.time_parts();
    Ok(match name {
        "HOUR" => MathDateValue::Number(f64::from(hour)),
        "MINUTE" => MathDateValue::Number(f64::from(minute)),
        "SEC" => MathDateValue::Number(f64::from(second)),
        "TTOD" => MathDateValue::Date(datetime.date),
        "TTOC" => MathDateValue::Character(ttoc(datetime, format, context).into()),
        _ => unreachable!("datetime function dispatch"),
    })
}

fn date_function(name: &str, args: &[MathDateValue], context: &MathDateContext) -> EvalResult {
    use MathDateValue::{Character, Date, Null, Number};

    let [value, options @ ..] = args else {
        return Err(MathDateError::ArgumentCount);
    };
    let option_count = match name {
        "GOMONTH" => 1..=1,
        "DTOC" | "DOW" | "QUARTER" => 0..=1,
        "WEEK" => 0..=2,
        _ => 0..=0,
    };
    if !option_count.contains(&options.len()) {
        return Err(MathDateError::ArgumentCount);
    }
    if is_null(value) || (name != "DTOC" && options.iter().any(is_null)) {
        return Ok(Null);
    }

    let date = at_midnight(value)?.date;
    let result = match name {
        "YEAR" => Number(f64::from(date.year)),
        "MONTH" => Number(f64::from(date.month)),
        "DAY" => Number(f64::from(date.day)),
        "DOW" => {
            let start = calendar_option(options.first(), context.first_day_of_week, 7)?;
            Number(f64::from(day_of_week(date, start)))
        }
        "CDOW" => Character(day_name(date).into()),
        "CMONTH" => Character(month_name(date).into()),
        "GOMONTH" => Date(go_month(date, integer(&options[0], i32::MIN, i32::MAX)?)),
        "DTOC" if options.is_empty() => Character(display_date(date, context).into()),
        "DTOC" | "DTOS" => Character(system_date(date).into()),
        "DMY" | "MDY" => Character(named_date(name, date, context.century).into()),
        "WEEK" => {
            let rule = calendar_option(options.first(), context.first_week_of_year, 3)?;
            let start = calendar_option(options.get(1), context.first_day_of_week, 7)?;
            Number(f64::from(week_number(date, rule, start)))
        }
        "QUARTER" => {
            let month = match options.first() {
                Some(month) => integer(month, 1, 12)?,
                None => 1,
            };
            let quarter = if date.is_blank() {
                0
            } else {
                (i32::from(date.month) - month).rem_euclid(12) / 3 + 1
            };
            Number(f64::from(quarter))
        }
        _ => unreachable!("date function dispatch"),
    };
    Ok(result)
}

fn calendar_option(
    option: Option<&MathDateValue>,
    configured: u8,
    max: u8,
) -> Result<i32, MathDateError> {
    match option
        .map(|arg| integer(arg, 0, i32::from(max)))
        .transpose()?
    {
        None => Ok(1),
        Some(0) if (1..=max).contains(&configured) => Ok(i32::from(configured)),
        Some(0) => Err(MathDateError::ArgumentValue),
        Some(value) => Ok(value),
    }
}

fn day_of_week(date: VfpDate, first_day: i32) -> i32 {
    if date.is_blank() {
        return 0;
    }
    let julian = julian_day(date.year, date.month, date.day);
    (julian + 2 - first_day).rem_euclid(7) + 1
}

fn day_name(date: VfpDate) -> &'static str {
    match day_of_week(date, 1) {
        0 => "",
        day => DAY_NAMES[day as usize - 1],
    }
}

fn month_name(date: VfpDate) -> &'static str {
    match date.month {
        0 => "",
        month => MONTH_NAMES[usize::from(month - 1)],
    }
}

fn go_month(date: VfpDate, offset: i32) -> VfpDate {
    if date.is_blank() || date.year < 1753 {
        return VfpDate::BLANK;
    }
    let months = i64::from(date.year) * 12 + i64::from(date.month - 1) + i64::from(offset);
    let year = months.div_euclid(12);
    if !(1753..=9999).contains(&year) {
        return VfpDate::BLANK;
    }
    let year = year as i32;
    let month = (months.rem_euclid(12) + 1) as u8;
    VfpDate {
        year,
        month,
        day: date.day.min(days_in_month(year, month)),
    }
}

fn week_number(date: VfpDate, rule: i32, first_day: i32) -> i32 {
    if date.is_blank() {
        return 0;
    }
    let julian = julian_day(date.year, date.month, date.day);
    let week_start = |year| {
        let anchor = julian_day(year, 1, (3 * rule - 2) as u8);
        anchor - (anchor + 2 - first_day).rem_euclid(7)
    };

    let start = week_start(date.year);
    if julian < start {
        (julian - week_start(date.year - 1)) / 7 + 1
    } else if julian >= week_start(date.year + 1) {
        1
    } else {
        (julian - start) / 7 + 1
    }
}

fn display_year(year: i32, century: bool) -> String {
    if century {
        format!("{year:04}")
    } else {
        format!("{:02}", year % 100)
    }
}

fn display_date(date: VfpDate, context: &MathDateContext) -> String {
    let parts = if date.is_blank() {
        [
            if context.century { "    " } else { "  " }.to_owned(),
            "  ".to_owned(),
            "  ".to_owned(),
        ]
    } else {
        [
            display_year(date.year, context.century),
            format!("{:02}", date.month),
            format!("{:02}", date.day),
        ]
    };
    let mark = context
        .date_mark
        .unwrap_or_else(|| context.date_format.mark());
    let [first, second, third] = context.date_format.order();
    format!(
        "{}{mark}{}{mark}{}",
        parts[first], parts[second], parts[third]
    )
}

fn system_date(date: VfpDate) -> String {
    if date.is_blank() {
        "        ".to_owned()
    } else {
        format!("{:04}{:02}{:02}", date.year, date.month, date.day)
    }
}

fn named_date(name: &str, date: VfpDate, century: bool) -> String {
    if date.is_blank() {
        return String::new();
    }
    let year = display_year(date.year, century);
    let month = month_name(date);
    let day = date.day;
    if name == "DMY" {
        format!("{day:02} {month} {year}")
    } else {
        format!("{month} {day:02}, {year}")
    }
}

fn ctod([text]: &[MathDateValue; 1], context: &MathDateContext) -> EvalResult {
    match text {
        MathDateValue::Null => Ok(MathDateValue::Null),
        MathDateValue::Character(text) => Ok(MathDateValue::Date(
            parse_date(text, context)?.unwrap_or(VfpDate::BLANK),
        )),
        _ => Err(MathDateError::ArgumentType),
    }
}

fn parse_date(text: &str, context: &MathDateContext) -> Result<Option<VfpDate>, MathDateError> {
    let mut split = text.split(|c| matches!(c, '/' | '-' | '.') || context.date_mark == Some(c));
    let (Some(first), Some(second), Some(third), None) =
        (split.next(), split.next(), split.next(), split.next())
    else {
        return Ok(None);
    };
    let mut components = [""; 3];
    for (value, index) in [first, second, third]
        .into_iter()
        .zip(context.date_format.order())
    {
        let value = value.trim_ascii();
        let max_digits = if index == 0 { 4 } else { 2 };
        if value.is_empty()
            || value.len() > max_digits
            || !value.bytes().all(|b| b.is_ascii_digit())
        {
            return Ok(None);
        }
        components[index] = value;
    }

    let [year_text, month, day] = components;
    let mut year: i32 = year_text.parse().expect("validated date year digits");
    if year_text.len() <= 2 {
        let start = match context.two_digit_year_start {
            Some(start) if (1..=9900).contains(&start) => start,
            Some(_) => return Err(MathDateError::ArgumentValue),
            None => context.local_clock()?.0.date.year - 50,
        };
        year = start + (year - start).rem_euclid(100);
    }
    Ok(VfpDate::new(
        year,
        month.parse().expect("validated date month digits"),
        day.parse().expect("validated date day digits"),
    ))
}

fn ttoc(time: VfpDateTime, format: Option<&MathDateValue>, context: &MathDateContext) -> String {
    let date = time.date;
    let (hour, minute, second) = time.time_parts();
    match format {
        None => format!(
            "{} {}",
            display_date(date, context),
            display_time(time, context)
        ),
        Some(MathDateValue::Number(2.0)) => display_time(time, context),
        Some(MathDateValue::Number(3.0)) => {
            if date.is_blank() {
                return "    -  -  T  :  :  ".to_owned();
            }
            format!(
                "{:04}-{:02}-{:02}T{hour:02}:{minute:02}:{second:02}",
                date.year, date.month, date.day
            )
        }
        Some(_) if date.is_blank() => "              ".to_owned(),
        Some(_) => format!("{}{hour:02}{minute:02}{second:02}", system_date(date)),
    }
}

fn display_time(time: VfpDateTime, context: &MathDateContext) -> String {
    if time.date.is_blank() {
        return if context.show_seconds {
            "  :  :  "
        } else {
            "  :  "
        }
        .to_owned();
    }
    let (hour, minute, second) = time.time_parts();
    let shown_hour = if context.twenty_four_hour {
        hour
    } else {
        (hour + 11) % 12 + 1
    };
    let mut text = format!("{shown_hour:02}:{minute:02}");
    if context.show_seconds {
        use std::fmt::Write;
        write!(text, ":{second:02}").expect("writing to String");
    }
    if !context.twenty_four_hour {
        text.push_str(if hour < 12 { " AM" } else { " PM" });
    }
    text
}

#[cfg(test)]
mod tests {
    use std::f64::consts::{FRAC_PI_2, FRAC_PI_4, PI};
    use std::time::Duration;

    use super::*;
    use MathDateValue::{Character, Date, DateTime, Logical, Null, Number};

    fn fixture_clock() -> SystemTime {
        UNIX_EPOCH + Duration::new(1_771_245_296, 789_000_000)
    }

    fn context() -> MathDateContext {
        MathDateContext::default().with_clock(fixture_clock)
    }

    fn eval(name: &str, args: &[MathDateValue]) -> EvalResult {
        eval_math_date_function(name, args, &mut context())
    }

    fn n(result: EvalResult) -> f64 {
        let Number(n) = result.unwrap() else {
            panic!("expected numeric result");
        };
        n
    }

    fn date(year: i32, month: u8, day: u8) -> MathDateValue {
        Date(VfpDate::new(year, month, day).unwrap())
    }

    fn time(year: i32, month: u8, day: u8, seconds: u32) -> MathDateValue {
        DateTime(VfpDateTime::new(VfpDate::new(year, month, day).unwrap(), seconds).unwrap())
    }

    fn text(value: &str) -> MathDateValue {
        Character(value.into())
    }

    macro_rules! numeric_cases {
        ($($test:ident: $function:literal, [$($argument:expr),*] => $expected:expr;)*) => {
            $(
                #[test]
                fn $test() {
                    let actual = n(eval($function, &[$(Number($argument)),*]));
                    let expected: f64 = $expected;
                    assert!((actual - expected).abs() <= 1e-12 * expected.abs().max(1.0),
                        "expected {expected}, got {actual}");
                }
            )*
        };
    }

    numeric_cases! {
        abs_returns_magnitude: "abs", [-7.25] => 7.25;
        int_truncates_negative_numbers: "INT", [-7.75] => -7.0;
        floor_moves_toward_negative_infinity: "FLOOR", [-7.25] => -8.0;
        ceiling_moves_toward_positive_infinity: "CEILING", [-7.75] => -7.0;
        sqrt_takes_square_root: "SQRT", [81.0] => 9.0;
        exp_uses_natural_base: "EXP", [1.0] => std::f64::consts::E;
        log_uses_natural_base: "LOG", [std::f64::consts::E] => 1.0;
        log10_uses_decimal_base: "LOG10", [1000.0] => 3.0;
        sin_uses_radians: "SIN", [FRAC_PI_2] => 1.0;
        cos_uses_radians: "COS", [PI] => -1.0;
        tan_uses_radians: "TAN", [FRAC_PI_4] => 1.0;
        asin_returns_radians: "ASIN", [1.0] => FRAC_PI_2;
        acos_returns_radians: "ACOS", [-1.0] => PI;
        atan_returns_radians: "ATAN", [-1.0] => -FRAC_PI_4;
        atn2_takes_y_then_x: "ATN2", [1.0, -1.0] => 3.0 * FRAC_PI_4;
        pi_returns_constant: "PI", [] => PI;
        dtor_converts_degrees: "DTOR", [180.0] => PI;
        rtod_converts_radians: "RTOD", [FRAC_PI_4] => 45.0;
        max_finds_largest_number: "MAX", [4.0, 9.0, -3.0] => 9.0;
        min_finds_smallest_number: "MIN", [4.0, 9.0, -3.0] => -3.0;
        sign_reports_negative: "SIGN", [-0.125] => -1.0;
        sign_reports_positive: "SIGN", [0.125] => 1.0;
        sign_reports_zero: "SIGN", [-0.0] => 0.0;
        round_decimal_tie: "ROUND", [1.005, 2.0] => 1.01;
        round_negative_tie: "ROUND", [-2.5, 0.0] => -3.0;
        round_negative_precision: "ROUND", [1234.0, -2.0] => 1200.0;
        round_negative_precision_tie: "ROUND", [-1250.0, -2.0] => -1300.0;
        round_carries_into_whole_number: "ROUND", [9.995, 2.0] => 10.0;
        mod_with_negative_dividend: "MOD", [-7.0, 3.0] => 2.0;
        mod_with_negative_divisor: "MOD", [7.0, -3.0] => -2.0;
        mod_with_two_negative_operands: "MOD", [-7.0, -3.0] => -1.0;
        mod_works_with_fractions: "MOD", [-7.5, 3.0] => 1.5;
        payment_amortizes_principal: "PAYMENT", [10_000.0, 0.01, 12.0] => 888.4878867834161;
        payment_handles_zero_interest: "PAYMENT", [1200.0, 0.0, 12.0] => 100.0;
        pv_discounts_payments: "PV", [100.0, 0.01, 12.0] => 1125.5077473484644;
        fv_compounds_payments: "FV", [100.0, 0.01, 12.0] => 1268.2503013196979;
        finance_uses_absolute_rate_and_periods: "FV", [-100.0, -0.01, -12.0] => -1268.2503013196979;
        bitand_accepts_variadic_arguments: "BITAND", [15.0, 7.0, 5.0] => 5.0;
        bitor_accepts_variadic_arguments: "BITOR", [1.0, 2.0, 8.0] => 11.0;
        bitxor_clears_shared_bits: "BITXOR", [5.0, 6.0] => 3.0;
        bitxor_retains_bits_that_occur_once: "BITXOR", [3.0, 5.0, 9.0] => 14.0;
        bitnot_complements_a_signed_word: "BITNOT", [5.0] => -6.0;
        bitlshift_can_set_sign_bit: "BITLSHIFT", [1.0, 31.0] => -2147483648.0;
        bitrshift_zero_fills: "BITRSHIFT", [-1.0, 1.0] => 2147483647.0;
        bitshift_handles_shift_past_word: "BITLSHIFT", [-1.0, 32.0] => 0.0;
        bitshift_reverses_negative_count: "BITRSHIFT", [5.0, -1.0] => 10.0;
        bitset_sets_sign_bit: "BITSET", [0.0, 31.0] => -2147483648.0;
        bitclear_clears_sign_bit: "BITCLEAR", [-1.0, 31.0] => 2147483647.0;
        bitwise_uses_low_32_bits: "BITOR", [4294967295.0, 0.0] => -1.0;
        bitwise_truncates_numeric_input: "BITAND", [3.9, 1.0] => 1.0;
        seconds_has_subsecond_resolution: "SECONDS", [] => 45_296.78;
    }

    #[test]
    fn round_handles_extreme_and_adjacent_values() {
        let below_tie = 2.5_f64.next_down();
        assert_eq!(
            eval("ROUND", &[Number(below_tie), Number(0.0)]),
            Ok(Number(2.0))
        );
        assert_eq!(
            eval("ROUND", &[Number(f64::MAX), Number(1000.0)]),
            Ok(Number(f64::MAX))
        );
        assert_eq!(
            eval("ROUND", &[Number(0.5), Number(-1000.0)]),
            Ok(Number(0.0))
        );
        let tiny = f64::from_bits(1);
        assert_eq!(
            eval("ROUND", &[Number(tiny), Number(324.0)]),
            Ok(Number(tiny))
        );
    }

    #[test]
    fn numeric_domain_and_range_errors() {
        for (function, arg) in [
            ("SQRT", -1.0),
            ("LOG", 0.0),
            ("LOG10", -1.0),
            ("ASIN", 2.0),
            ("ACOS", -2.0),
            ("EXP", 1000.0),
        ] {
            assert_eq!(
                eval(function, &[Number(arg)]),
                Err(MathDateError::NumericRange)
            );
        }
        assert_eq!(
            eval("MOD", &[Number(1.0), Number(0.0)]),
            Err(MathDateError::DivisionByZero)
        );
        assert_eq!(
            eval("ABS", &[Number(f64::NAN)]),
            Err(MathDateError::ArgumentValue)
        );
    }

    #[test]
    fn financial_functions_handle_zero_periods_and_small_rates() {
        let args = [Number(100.0), Number(0.05), Number(0.0)];
        assert_eq!(eval("PAYMENT", &args), Err(MathDateError::DivisionByZero));
        assert_eq!(eval("PV", &args), Ok(Number(0.0)));
        assert_eq!(eval("FV", &args), Ok(Number(0.0)));
        let args = [Number(100.0), Number(1e-20), Number(12.0)];
        assert!((n(eval("PV", &args)) - 1200.0).abs() < 1e-10);
        assert!((n(eval("FV", &args)) - 1200.0).abs() < 1e-10);
    }

    #[test]
    fn invalid_name_type_and_argument_count_are_distinct() {
        assert_eq!(
            eval("INTERPOLATE", &[]),
            Err(MathDateError::UnknownFunction)
        );
        assert_eq!(eval("ABS", &[]), Err(MathDateError::ArgumentCount));
        assert_eq!(eval("ABS", &[text("1")]), Err(MathDateError::ArgumentType));
        assert_eq!(eval("PI", &[Null]), Err(MathDateError::ArgumentCount));
    }

    #[test]
    fn max_and_min_compare_supported_types_and_promote_dates() {
        assert_eq!(eval("MAX", &[text("a"), text("z")]), Ok(text("z")));
        assert_eq!(eval("MIN", &[text("Š"), text("Œ")]), Ok(text("Š")));
        let earlier = date(1995, 1, 1);
        let later = time(1995, 1, 1, 1);
        assert_eq!(
            eval("MIN", &[later.clone(), earlier.clone()]),
            Ok(time(1995, 1, 1, 0))
        );
        assert_eq!(eval("MAX", &[earlier, later.clone()]), Ok(later));
        assert_eq!(
            eval("MAX", &[Number(1.0), text("1")]),
            Err(MathDateError::ArgumentType)
        );
    }

    #[test]
    fn variadic_functions_enforce_26_argument_limit() {
        for function in ["MIN", "MAX", "BITAND", "BITOR", "BITXOR"] {
            assert!(eval(function, &vec![Number(1.0); 26]).is_ok());
            assert_eq!(
                eval(function, &vec![Number(1.0); 27]),
                Err(MathDateError::ArgumentCount)
            );
            assert_eq!(
                eval(function, &[Number(1.0)]),
                Err(MathDateError::ArgumentCount)
            );
        }
    }

    #[test]
    fn between_includes_endpoints_and_preserves_boundary_order() {
        assert_eq!(
            eval("BETWEEN", &[Number(-0.0), Number(0.0), Number(1.0)]),
            Ok(Logical(true))
        );
        assert_eq!(
            eval("BETWEEN", &[Number(2.0), Number(2.0), Number(3.0)]),
            Ok(Logical(true))
        );
        assert_eq!(
            eval("BETWEEN", &[Number(3.0), Number(2.0), Number(3.0)]),
            Ok(Logical(true))
        );
        assert_eq!(
            eval("BETWEEN", &[Number(2.0), Number(3.0), Number(1.0)]),
            Ok(Logical(false))
        );
        assert_eq!(
            eval("BETWEEN", &[Logical(false), Logical(false), Logical(true)]),
            Ok(Logical(true))
        );
    }

    #[test]
    fn between_promotes_dates_to_midnight() {
        assert_eq!(
            eval(
                "BETWEEN",
                &[date(1995, 7, 4), time(1995, 7, 4, 1), date(1995, 7, 5)]
            ),
            Ok(Logical(false))
        );
    }

    #[test]
    fn between_handles_unknown_bounds() {
        assert_eq!(
            eval("BETWEEN", &[Number(3.0), Null, Number(2.0)]),
            Ok(Logical(false))
        );
        assert_eq!(
            eval("BETWEEN", &[Number(1.0), Number(2.0), Null]),
            Ok(Logical(false))
        );
        assert_eq!(eval("BETWEEN", &[Number(1.0), Null, Number(2.0)]), Ok(Null));
        assert_eq!(eval("BETWEEN", &[Null, Number(0.0), Number(1.0)]), Ok(Null));
    }

    #[test]
    fn null_propagates_through_most_functions() {
        for (name, args) in [
            ("ABS", &[Null][..]),
            ("MAX", &[Number(1.0), Null]),
            ("ATN2", &[Number(1.0), Null]),
            ("FV", &[Number(1.0), Null, Number(3.0)]),
            ("YEAR", &[Null]),
            ("CTOD", &[Null]),
            ("TTOD", &[Null]),
            ("DTOT", &[Null]),
        ] {
            assert_eq!(eval(name, args), Ok(Null), "{name}");
        }
    }

    #[test]
    fn rand_restarts_the_sequence_on_explicit_positive_seed() {
        let mut first = context();
        let first_value = eval_math_date_function("RAND", &[Number(7.0)], &mut first);
        let next_value = eval_math_date_function("RAND", &[], &mut first);
        assert_ne!(first_value, next_value);
        assert_eq!(
            eval_math_date_function("RAND", &[Number(7.0)], &mut first),
            first_value
        );
        assert_eq!(eval_math_date_function("RAND", &[], &mut first), next_value);
        assert_eq!(eval("RAND", &[Number(7.0)]), first_value);
    }

    #[test]
    fn rand_has_deterministic_default_and_clock_seeding() {
        assert_eq!(eval("RAND", &[]), eval("RAND", &[]));
        assert_eq!(eval("RAND", &[Number(0.0)]), eval("RAND", &[Number(-1.0)]));
        let mut context = context();
        for _ in 0..1000 {
            let value = n(eval_math_date_function("RAND", &[], &mut context));
            assert!((0.0..1.0).contains(&value));
        }
    }

    #[test]
    fn bit_test_reads_sign_bit_and_reports_invalid_positions() {
        assert_eq!(
            eval("BITTEST", &[Number(-2147483648.0), Number(31.0)]),
            Ok(Logical(true))
        );
        assert_eq!(
            eval("BITTEST", &[Number(-2147483648.0), Number(0.0)]),
            Ok(Logical(false))
        );
        assert_eq!(
            eval("BITTEST", &[Number(0.0), Number(32.0)]),
            Err(MathDateError::ArgumentValue)
        );
        assert_eq!(
            eval("BITSET", &[Number(0.0), Null]),
            Err(MathDateError::ArgumentValue)
        );
    }

    #[test]
    fn julian_conversion_matches_known_days() {
        for (year, month, day, julian) in [
            (1, 1, 1, 1_721_426),
            (1582, 10, 15, 2_299_161),
            (1970, 1, 1, 2_440_588),
            (2000, 1, 1, 2_451_545),
            (9999, 12, 31, 5_373_484),
        ] {
            let date = VfpDate::new(year, month, day).unwrap();
            assert_eq!(date.to_julian_day(), Some(julian));
            assert_eq!(VfpDate::from_julian_day(julian), Some(date));
        }
        assert_eq!(VfpDate::from_julian_day(1), None);
        assert_eq!(VfpDate::from_julian_day(i32::MAX), None);
    }

    #[test]
    fn julian_conversion_round_trips_a_gregorian_cycle() {
        for julian in 2_451_545..2_451_545 + 146_097 {
            assert_eq!(
                VfpDate::from_julian_day(julian).unwrap().to_julian_day(),
                Some(julian)
            );
        }
    }

    #[test]
    fn leap_year_rules_include_century_exceptions() {
        assert!(VfpDate::new(1900, 2, 29).is_none());
        assert!(VfpDate::new(2000, 2, 29).is_some());
        assert!(VfpDate::new(2024, 2, 29).is_some());
        assert!(VfpDate::new(2100, 2, 29).is_none());
    }

    #[test]
    fn blank_dates_round_trip_through_julian_and_prg_encodings() {
        assert_eq!(VfpDate::BLANK.to_julian_day(), Some(0));
        assert_eq!(VfpDate::from_julian_day(0), Some(VfpDate::BLANK));
        assert_eq!(VfpDate::BLANK.to_prg_bytes(), Some(*b"        "));
        assert_eq!(VfpDate::from_prg_bytes(*b"        "), Some(VfpDate::BLANK));
    }

    #[test]
    fn prg_scalar_adapter_round_trips_date_and_preserves_character_data() {
        let value = MathDateValue::try_from(Value::Date(*b"20240229")).unwrap();
        assert_eq!(value, date(2024, 2, 29));
        assert!(matches!(Value::try_from(value), Ok(Value::Date(bytes)) if bytes == *b"20240229"));
        assert_eq!(
            MathDateValue::try_from(Value::Character("sample".into())),
            Ok(text("sample"))
        );
        assert_eq!(
            MathDateValue::try_from(Value::Date(*b"20240230")),
            Err(MathDateError::ArgumentValue)
        );
    }

    #[test]
    fn date_constructs_explicit_dates_or_reads_the_clock() {
        assert_eq!(eval("DATE", &[]), Ok(date(2026, 2, 16)));
        assert_eq!(
            eval("DATE", &[Number(2024.0), Number(2.0), Number(29.0)]),
            Ok(date(2024, 2, 29))
        );
        assert_eq!(
            eval("DATE", &[Number(2024.0), Null, Null]),
            Ok(date(2024, 2, 16))
        );
        assert_eq!(
            eval("DATE", &[Number(2023.0), Number(2.0), Number(29.0)]),
            Err(MathDateError::ArgumentValue)
        );
        assert_eq!(
            eval("DATE", &[Number(99.0), Number(1.0), Number(1.0)]),
            Err(MathDateError::ArgumentValue)
        );
    }

    #[test]
    fn datetime_supports_partial_time_arguments_and_validates_limits() {
        let mut args = vec![Number(2024.0), Number(2.0), Number(29.0)];
        assert_eq!(eval("DATETIME", &[]), Ok(time(2026, 2, 16, 45_296)));
        assert_eq!(eval("DATETIME", &args), Ok(time(2024, 2, 29, 0)));
        args.push(Number(23.0));
        assert_eq!(eval("DATETIME", &args), Ok(time(2024, 2, 29, 82_800)));
        args.push(Number(59.0));
        assert_eq!(eval("DATETIME", &args), Ok(time(2024, 2, 29, 86_340)));
        args.push(Number(59.0));
        assert_eq!(eval("DATETIME", &args), Ok(time(2024, 2, 29, 86_399)));
        args[5] = Number(60.0);
        assert_eq!(eval("DATETIME", &args), Err(MathDateError::ArgumentValue));
    }

    #[test]
    fn time_functions_use_local_offset_and_roll_over_midnight() {
        let mut local = context();
        local.utc_offset_seconds = 12 * 3600;
        assert_eq!(
            eval_math_date_function("DATE", &[], &mut local),
            Ok(date(2026, 2, 17))
        );
        assert_eq!(
            eval_math_date_function("DATETIME", &[], &mut local),
            Ok(time(2026, 2, 17, 2096))
        );
        assert_eq!(
            eval_math_date_function("SECONDS", &[], &mut local),
            Ok(Number(2096.78))
        );
    }

    #[test]
    fn clock_handles_instants_before_unix_epoch() {
        let mut context = context().with_clock(|| UNIX_EPOCH - Duration::from_millis(250));
        assert_eq!(
            eval_math_date_function("DATE", &[], &mut context),
            Ok(date(1969, 12, 31))
        );
        assert_eq!(
            eval_math_date_function("SECONDS", &[], &mut context),
            Ok(Number(86_399.75))
        );
    }

    #[test]
    fn year_month_and_day_extract_both_date_types() {
        let day = date(2024, 2, 29);
        let datetime = time(2024, 2, 29, 23_456);
        for (function, expected) in [("YEAR", 2024.0), ("MONTH", 2.0), ("DAY", 29.0)] {
            assert_eq!(
                eval(function, std::slice::from_ref(&day)),
                Ok(Number(expected))
            );
            assert_eq!(
                eval(function, std::slice::from_ref(&datetime)),
                Ok(Number(expected))
            );
        }
    }

    #[test]
    fn dow_accepts_explicit_and_configured_week_starts() {
        let sunday = date(1982, 4, 11);
        let mut context = context();
        context.first_day_of_week = 2;
        assert_eq!(
            eval_math_date_function("DOW", std::slice::from_ref(&sunday), &mut context),
            Ok(Number(1.0))
        );
        assert_eq!(eval("DOW", &[sunday.clone(), Number(2.0)]), Ok(Number(7.0)));
        assert_eq!(
            eval_math_date_function("DOW", &[sunday, Number(0.0)], &mut context),
            Ok(Number(7.0))
        );
    }

    #[test]
    fn cdow_uses_full_english_day_name() {
        assert_eq!(eval("CDOW", &[date(1998, 2, 16)]), Ok(text("Monday")));
    }

    #[test]
    fn cmonth_uses_full_english_month_name() {
        assert_eq!(
            eval("CMONTH", &[time(1998, 9, 16, 42)]),
            Ok(text("September"))
        );
    }

    #[test]
    fn gomonth_clamps_day_and_returns_date_for_datetime_input() {
        assert_eq!(
            eval("GOMONTH", &[date(2023, 1, 31), Number(1.0)]),
            Ok(date(2023, 2, 28))
        );
        assert_eq!(
            eval("GOMONTH", &[time(2024, 1, 31, 42), Number(1.0)]),
            Ok(date(2024, 2, 29))
        );
        assert_eq!(
            eval("GOMONTH", &[date(2024, 1, 31), Number(-2.0)]),
            Ok(date(2023, 11, 30))
        );
    }

    #[test]
    fn gomonth_returns_blank_outside_its_range() {
        for (input, offset) in [
            (date(1753, 1, 1), -1.0),
            (date(9999, 12, 1), 1.0),
            (date(2024, 1, 1), f64::from(i32::MAX)),
        ] {
            assert_eq!(
                eval("GOMONTH", &[input, Number(offset)]),
                Ok(Date(VfpDate::BLANK))
            );
        }
    }

    #[test]
    fn hour_minute_and_sec_extract_24_hour_time_parts() {
        let value = time(2001, 3, 4, 23 * 3600 + 58 * 60 + 57);
        for (function, expected) in [("HOUR", 23.0), ("MINUTE", 58.0), ("SEC", 57.0)] {
            assert_eq!(
                eval(function, std::slice::from_ref(&value)),
                Ok(Number(expected))
            );
            assert_eq!(
                eval(function, &[date(2001, 3, 4)]),
                Err(MathDateError::ArgumentType)
            );
        }
    }

    #[test]
    fn date_conversions_accept_all_supported_date_formats() {
        for (format, four_digits, two_digits) in [
            (DateFormat::American, "02/09/2024", "02/09/24"),
            (DateFormat::British, "09/02/2024", "09/02/24"),
            (DateFormat::Ansi, "2024.02.09", "24.02.09"),
            (DateFormat::Dmy, "09/02/2024", "09/02/24"),
            (DateFormat::Mdy, "02/09/2024", "02/09/24"),
            (DateFormat::Ymd, "2024/02/09", "24/02/09"),
        ] {
            let mut context = context();
            context.date_format = format;
            let day = date(2024, 2, 9);
            for (century, expected) in [(false, two_digits), (true, four_digits)] {
                context.century = century;
                assert_eq!(
                    eval_math_date_function("DTOC", std::slice::from_ref(&day), &mut context),
                    Ok(text(expected))
                );
                assert_eq!(
                    eval_math_date_function("CTOD", &[text(expected)], &mut context),
                    Ok(day.clone())
                );
            }
        }
    }

    #[test]
    fn dtoc_and_dtos_index_formats_keep_full_year() {
        let day = time(2024, 2, 9, 42);
        assert_eq!(
            eval("DTOC", &[day.clone(), Number(1.0)]),
            Ok(text("20240209"))
        );
        assert_eq!(eval("DTOC", &[day.clone(), Null]), Ok(text("20240209")));
        assert_eq!(eval("DTOS", &[day]), Ok(text("20240209")));
    }

    #[test]
    fn ctod_parses_common_marks_and_single_digit_components() {
        for input in [" 2/9/2024 ", "2-9-2024", "2.9.2024"] {
            assert_eq!(eval("CTOD", &[text(input)]), Ok(date(2024, 2, 9)));
        }
        let mut context = context();
        context.date_mark = Some('|');
        assert_eq!(
            eval_math_date_function("CTOD", &[text("2|9|2024")], &mut context),
            Ok(date(2024, 2, 9))
        );
    }

    #[test]
    fn ctod_applies_rollover_to_short_years_under_either_century_setting() {
        let mut context = context();
        context.two_digit_year_start = Some(1950);
        for century in [false, true] {
            context.century = century;
            assert_eq!(
                eval_math_date_function("CTOD", &[text("12/31/49")], &mut context),
                Ok(date(2049, 12, 31))
            );
            assert_eq!(
                eval_math_date_function("CTOD", &[text("1/1/50")], &mut context),
                Ok(date(1950, 1, 1))
            );
        }
        assert_eq!(eval("CTOD", &[text("1/1/75")]), Ok(date(2075, 1, 1)));
        assert_eq!(eval("CTOD", &[text("1/1/76")]), Ok(date(1976, 1, 1)));
    }

    #[test]
    fn ctod_returns_blank_for_invalid_calendar_text() {
        for input in [
            "",
            "  /  /  ",
            "x/2/2024",
            "2/29/1900",
            "0/1/2024",
            "2/9/2024/x",
        ] {
            assert_eq!(eval("CTOD", &[text(input)]), Ok(Date(VfpDate::BLANK)));
        }
    }

    #[test]
    fn ttoc_formats_all_display_and_neutral_modes() {
        let value = time(2024, 2, 9, 18 * 3600 + 2 * 60 + 3);
        assert_eq!(
            eval("TTOC", std::slice::from_ref(&value)),
            Ok(text("02/09/24 06:02:03 PM"))
        );
        for (option, output) in [
            (Number(1.0), "20240209180203"),
            (Number(2.0), "06:02:03 PM"),
            (Number(3.0), "2024-02-09T18:02:03"),
            (Number(99.0), "20240209180203"),
        ] {
            assert_eq!(eval("TTOC", &[value.clone(), option]), Ok(text(output)));
        }
    }

    #[test]
    fn ttoc_respects_display_settings_and_keeps_index_independent() {
        let mut context = context();
        context.century = true;
        context.date_format = DateFormat::British;
        context.twenty_four_hour = true;
        context.show_seconds = false;
        let value = time(2024, 2, 9, 18 * 3600 + 2 * 60 + 3);
        assert_eq!(
            eval_math_date_function("TTOC", std::slice::from_ref(&value), &mut context),
            Ok(text("09/02/2024 18:02"))
        );
        assert_eq!(
            eval_math_date_function("TTOC", &[value.clone(), Number(2.0)], &mut context),
            Ok(text("18:02"))
        );
        assert_eq!(
            eval_math_date_function("TTOC", &[value, Number(1.0)], &mut context),
            Ok(text("20240209180203"))
        );
    }

    #[test]
    fn ttod_discards_time() {
        assert_eq!(
            eval("TTOD", &[time(2024, 2, 9, 45_296)]),
            Ok(date(2024, 2, 9))
        );
    }

    #[test]
    fn dtot_adds_midnight() {
        assert_eq!(eval("DTOT", &[date(2024, 2, 9)]), Ok(time(2024, 2, 9, 0)));
    }

    #[test]
    fn dmy_and_mdy_keep_leading_zero_and_follow_century() {
        let value = date(2004, 3, 9);
        assert_eq!(
            eval("DMY", std::slice::from_ref(&value)),
            Ok(text("09 March 04"))
        );
        assert_eq!(
            eval("MDY", std::slice::from_ref(&value)),
            Ok(text("March 09, 04"))
        );
        let mut context = context();
        context.century = true;
        assert_eq!(
            eval_math_date_function("DMY", std::slice::from_ref(&value), &mut context),
            Ok(text("09 March 2004"))
        );
        assert_eq!(
            eval_math_date_function("MDY", &[value], &mut context),
            Ok(text("March 09, 2004"))
        );
    }

    #[test]
    fn week_supports_all_first_week_rules() {
        let value = date(1998, 1, 1);
        assert_eq!(eval("WEEK", std::slice::from_ref(&value)), Ok(Number(1.0)));
        assert_eq!(
            eval("WEEK", &[value.clone(), Number(2.0)]),
            Ok(Number(53.0))
        );
        assert_eq!(eval("WEEK", &[value, Number(3.0)]), Ok(Number(52.0)));
        assert_eq!(eval("WEEK", &[date(1998, 2, 16)]), Ok(Number(8.0)));
    }

    #[test]
    fn week_supports_monday_first_and_wraps_at_year_boundary() {
        assert_eq!(
            eval("WEEK", &[date(2021, 1, 1), Number(2.0), Number(2.0)]),
            Ok(Number(53.0))
        );
        assert_eq!(
            eval("WEEK", &[date(2018, 12, 31), Number(2.0), Number(2.0)]),
            Ok(Number(1.0))
        );
        let mut context = context();
        context.first_day_of_week = 2;
        context.first_week_of_year = 2;
        assert_eq!(
            eval_math_date_function(
                "WEEK",
                &[date(2021, 1, 4), Number(0.0), Number(0.0)],
                &mut context
            ),
            Ok(Number(1.0))
        );
    }

    #[test]
    fn quarter_supports_fiscal_year_and_rejects_invalid_start() {
        let value = date(1995, 6, 15);
        assert_eq!(
            eval("QUARTER", std::slice::from_ref(&value)),
            Ok(Number(2.0))
        );
        assert_eq!(
            eval("QUARTER", &[value.clone(), Number(7.0)]),
            Ok(Number(4.0))
        );
        assert_eq!(
            eval("QUARTER", &[value, Number(13.0)]),
            Err(MathDateError::ArgumentValue)
        );
    }

    #[test]
    fn blank_dates_have_empty_names_and_zero_components() {
        let blank = Date(VfpDate::BLANK);
        for function in ["YEAR", "MONTH", "DAY", "DOW", "WEEK", "QUARTER"] {
            assert_eq!(
                eval(function, std::slice::from_ref(&blank)),
                Ok(Number(0.0))
            );
        }
        for function in ["CDOW", "CMONTH", "DMY", "MDY"] {
            assert_eq!(eval(function, std::slice::from_ref(&blank)), Ok(text("")));
        }
        assert_eq!(
            eval("DTOC", std::slice::from_ref(&blank)),
            Ok(text("  /  /  "))
        );
        assert_eq!(
            eval("DTOS", std::slice::from_ref(&blank)),
            Ok(text("        "))
        );
        assert_eq!(
            eval("DTOT", std::slice::from_ref(&blank)),
            Ok(DateTime(VfpDateTime::BLANK))
        );
        assert_eq!(eval("TTOD", &[DateTime(VfpDateTime::BLANK)]), Ok(blank));
    }

    #[test]
    fn invalid_struct_values_are_rejected_before_calendar_operations() {
        let invalid = Date(VfpDate {
            year: 2024,
            month: 13,
            day: 1,
        });
        assert_eq!(
            eval("CMONTH", &[invalid]),
            Err(MathDateError::ArgumentValue)
        );
        let invalid = DateTime(VfpDateTime {
            date: VfpDate::BLANK,
            seconds: 1,
        });
        assert_eq!(eval("TTOC", &[invalid]), Err(MathDateError::ArgumentValue));
    }
}
