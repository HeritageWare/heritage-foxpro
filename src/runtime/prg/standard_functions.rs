//! Bridges between PRG expressions and the standalone standard library.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::form_method::FormReference;
use super::objects::ObjectId;
use super::stdlib::arrays::{self, ArrayError, ArrayValue, VfpArray};
use super::stdlib::commands::{DateFormat, Hours, SetEnvironment, TextDelimiters, TextMergeEngine};
use super::stdlib::filesys::{self, CastType, FileSearch, Value as FileValue};
use super::stdlib::math_date::{self, MathDateContext, MathDateValue, VfpDate, VfpDateTime};
use super::stdlib::strings::{self, StdVal};
use super::syntax::{self, ArrayScope, Expr, ExprKind, Function, Target, Value};
use super::{Error, Runtime, decode_windows_1252, encode_windows_1252};

pub(super) const MAX_LIVE_CELLS: usize = 1_000_000;

type Library = (usize, usize);

#[derive(PartialEq)]
pub(super) enum ArrayOperand<'a> {
    Memory(&'a str),
    Object(ObjectId, &'a str),
    Form(FormReference, &'a str),
}

fn math_arity(name: &str) -> Option<Library> {
    Some(match name {
        "PI" | "SECONDS" => (0, 0),
        "DATE" => (0, 3),
        "DATETIME" => (0, 6),
        "RAND" => (0, 1),
        "ABS" | "INT" | "FLOOR" | "CEILING" | "SQRT" | "EXP" | "LOG" | "LOG10" | "SIN" | "COS"
        | "TAN" | "ASIN" | "ACOS" | "ATAN" | "DTOR" | "RTOD" | "SIGN" | "BITNOT" | "CTOD"
        | "HOUR" | "MINUTE" | "SEC" | "TTOD" | "DTOT" | "YEAR" | "MONTH" | "DAY" | "CDOW"
        | "CMONTH" | "DTOS" | "DMY" | "MDY" | "QUARTER" => (1, 1),
        "DTOC" | "TTOC" | "DOW" => (1, 2),
        "WEEK" => (1, 3),
        "ATN2" | "ROUND" | "MOD" | "BITLSHIFT" | "BITRSHIFT" | "BITSET" | "BITCLEAR"
        | "BITTEST" | "GOMONTH" => (2, 2),
        "MAX" | "MIN" | "BITAND" | "BITOR" | "BITXOR" => (2, 26),
        "BETWEEN" | "PAYMENT" | "PV" | "FV" => (3, 3),
        _ => return None,
    })
}

fn array_arity(name: &str) -> Option<Library> {
    Some(match name {
        "ALEN" | "AFIELDS" | "AUSED" | "AERROR" => (1, 2),
        "AELEMENT" | "ADEL" | "AINS" => (2, 3),
        "ASUBSCRIPT" => (3, 3),
        "ASCAN" => (2, 6),
        "ASORT" => (1, 5),
        "ACOPY" | "AMEMBERS" => (2, 5),
        "ALINES" => (2, 26),
        "ADIR" | "AFONT" => (1, 4),
        _ => return None,
    })
}

fn string_function(name: &str) -> &str {
    match name {
        "TRANS" => "TRANSFORM",
        "LEFTC" => "LEFT",
        "RIGHTC" => "RIGHT",
        "SUBSTRC" => "SUBSTR",
        "AT_C" => "AT",
        "RATC" => "RAT",
        "STUFFC" => "STUFF",
        "CHRTRANC" => "CHRTRAN",
        _ => name,
    }
}

pub(super) fn arity(name: &str) -> Option<Library> {
    strings::arity(string_function(name))
        .or_else(|| math_arity(name))
        .or_else(|| array_arity(name))
        .or_else(|| {
            Some(match name {
                "PARAMETERS" | "PCOUNT" => (0, 0),
                "DBF" | "GETCOLOR" => (0, 1),
                "INKEY" => (0, 2),
                "BINDEVENT" => (4, 5),
                "ISBLANK" | "FILETOSTR" | "FSIZE" | "SYSMETRIC" | "GETENV" | "WEXIST"
                | "WVISIBLE" => (1, 1),
                "ON" | "WFONT" => (1, 2),
                "HOME" | "WCOLS" | "WROWS" | "WTITLE" | "WOUTPUT" | "WONTOP" | "WCHILD" => (0, 1),
                "FONTMETRIC" | "MESSAGEBOX" => (1, 4),
                "ADDPROPERTY" => (2, 3),
                "REMOVEPROPERTY" => (2, 2),
                "PEMSTATUS" => (3, 3),
                "CURSORTOXML" => (2, 8),
                "XMLTOCURSOR" => (1, 3),
                "VARTYPE" | "FILE" | "DIRECTORY" | "FULLPATH" | "FIELD" | "SET" => (1, 2),
                "EVL" => (2, 2),
                "ICASE" => (2, 201),
                "RGB" => (3, 3),
                "STRTOFILE" => (2, 3),
                "CURDIR" | "VERSION" | "OS" => (0, 1),
                "SYS" | "TEXTMERGE" => (1, 4),
                _ => return None,
            })
        })
}

pub(super) fn read_only(name: &str) -> bool {
    (strings::arity(string_function(name)).is_some() && name != "MLINE")
        || (math_arity(name).is_some() && name != "RAND")
        || matches!(
            name,
            "ISBLANK"
                | "VARTYPE"
                | "EVL"
                | "ICASE"
                | "RGB"
                | "SET"
                | "VERSION"
                | "FIELD"
                | "DBF"
                | "PARAMETERS"
                | "PCOUNT"
                | "ALEN"
                | "AELEMENT"
                | "ASUBSCRIPT"
                | "ASCAN"
        )
}

#[derive(Clone, Default)]
pub(super) struct StandardState {
    pub(super) settings: SetEnvironment,
    pub(super) system_variables: std::collections::HashMap<String, Value>,
    pub(super) extra_settings: std::collections::HashMap<String, String>,
    pub(super) key_labels: std::collections::HashMap<String, String>,
    pub(super) key_stack: Vec<std::collections::HashMap<String, String>>,
    pub(super) menu_stack: Vec<String>,
    pub(super) last_error: Option<Error>,
    pub(super) class_libraries: Vec<(String, Arc<str>)>,
    pub(super) procedures: Vec<(String, Arc<super::ProgramFrame>)>,
    pub(super) dll_stubs: std::collections::HashSet<String>,
    pub(super) windows: std::collections::HashMap<String, bool>,
    pub(super) area_options: std::collections::HashMap<u16, AreaOptions>,
    calendar: MathDateContext,
    search: Option<(PathBuf, FileSearch)>,
}

#[derive(Clone, Default)]
pub(super) struct AreaOptions {
    pub(super) open_order: u64,
    pub(super) filter: Option<(Arc<str>, Arc<Expr>)>,
    pub(super) descending_order: Option<String>,
}

impl AreaOptions {
    pub(super) fn descending(&self, area: &super::WorkArea) -> bool {
        self.descending_order
            .as_ref()
            .is_some_and(|order| area.order.as_ref() == Some(order))
    }
}

impl Runtime<'_, '_, '_> {
    pub(super) fn workspace_root(&self) -> Option<&Path> {
        self.files
            .as_ref()
            .map(|files| files.root())
            .or_else(|| self.host.as_deref().and_then(|host| host.file_workspace()))
    }

    fn home(&self, location: i32) -> Value {
        let root = self.workspace_root().unwrap_or_else(|| Path::new("."));
        let path = match location {
            2 => root.join("samples"),
            4 => root.join("graphics"),
            7 => root.join("appdata"),
            _ => root.to_path_buf(),
        };
        let mut path = path.to_string_lossy().into_owned();
        if !path.ends_with(std::path::MAIN_SEPARATOR) {
            path.push(std::path::MAIN_SEPARATOR);
        }
        character(path)
    }

    pub(super) fn file_workspace(&self, line: usize) -> Result<PathBuf, Error> {
        let root = self
            .workspace_root()
            .ok_or_else(|| Error::new(line, "file access requires a scoped directory"))?;
        let default = &self.standard.settings.default_directory;
        if default.is_empty() {
            Ok(root.to_path_buf())
        } else {
            filesys::fullpath(root, default, None).map_err(|err| Error::new(line, err.to_string()))
        }
    }

    pub(super) fn expression_type(&mut self, expression: &str, line: usize) -> &'static str {
        if expression.len() > 64 * 1024 || self.string_work(expression.len(), line).is_err() {
            return "U";
        }
        let Ok(parsed) = syntax::parse_expression(expression, &Default::default()) else {
            return "U";
        };
        if !self.type_expression_is_read_only(&parsed) {
            return "U";
        }
        match self.eval(&parsed) {
            Ok(Value::Character(_)) => "C",
            Ok(Value::Number(_)) => "N",
            Ok(Value::Date(_)) => "D",
            Ok(Value::DateTime(_)) => "T",
            Ok(Value::Currency(_)) => "Y",
            Ok(Value::Binary(_)) => "Q",
            Ok(Value::Array(_)) => "A",
            Ok(Value::Logical(_)) => "L",
            Ok(Value::Object(_) | Value::FormObject(..) | Value::Exception(_)) => "O",
            Ok(Value::Null)
                if !matches!(
                    expression.trim_ascii().to_ascii_uppercase().as_str(),
                    "_VFP.ACTIVEFORM" | "THISFORM.PARENT"
                ) =>
            {
                "X"
            }
            Ok(Value::Null) | Err(_) => "U",
        }
    }

    fn type_expression_is_read_only(&self, expression: &Expr) -> bool {
        let args_are_read_only = |args: &[Expr]| {
            args.iter()
                .all(|arg| self.type_expression_is_read_only(arg))
        };
        match &expression.kind {
            ExprKind::Literal(_)
            | ExprKind::Variable(_)
            | ExprKind::MemoryVariable(_)
            | ExprKind::WithReceiver => true,
            ExprKind::Unary(_, value)
            | ExprKind::Grouped(value)
            | ExprKind::Property(value, _)
            | ExprKind::Cast(value, _) => self.type_expression_is_read_only(value),
            ExprKind::Binary(_, left, right) => {
                self.type_expression_is_read_only(left) && self.type_expression_is_read_only(right)
            }
            ExprKind::Call(
                Function::CreateObject
                | Function::NewObject
                | Function::DoDefault
                | Function::Evaluate
                | Function::File(_)
                | Function::Session(_),
                _,
            ) => false,
            ExprKind::Call(_, args) | ExprKind::ArrayIndex(_, args) => args_are_read_only(args),
            ExprKind::Builtin(name, args) => read_only(name) && args_are_read_only(args),
            ExprKind::RoutineCall(name, args) => self.has_array(name) && args_are_read_only(args),
            ExprKind::MemberCall(object, name, args)
                if name.starts_with(syntax::MEMBER_INDEX_PREFIX) =>
            {
                self.type_expression_is_read_only(object) && args_are_read_only(args)
            }
            ExprKind::Macro(_) | ExprKind::MemberCall(..) => false,
        }
    }

    pub(super) fn standard_function(
        &mut self,
        name: &str,
        args: &[Expr],
        line: usize,
    ) -> Result<Value, Error> {
        if !arity(name).is_some_and(|(min, max)| (min..=max).contains(&args.len())) {
            return Err(Error::new(
                line,
                "invalid standard function name or argument count",
            ));
        }
        if array_arity(name).is_some() {
            return self.array_function(name, args, line);
        }
        if name == "ICASE" {
            let (pairs, remainder) = args.as_chunks::<2>();
            for [condition, result] in pairs {
                if super::truth(&self.eval(condition)?, line)? {
                    return self.eval(result);
                }
            }
            return match remainder {
                [otherwise] => self.eval(otherwise),
                _ => Ok(Value::Null),
            };
        }
        let values = args
            .iter()
            .enumerate()
            .map(|(index, arg)| match self.eval(arg) {
                Err(error)
                    if index == 0
                        && name == "VARTYPE"
                        && error.code() == Some(super::VARIABLE_NOT_FOUND) =>
                {
                    Ok(None)
                }
                result => result.map(Some),
            })
            .collect::<Result<Vec<_>, _>>()?;
        if name == "VARTYPE" && values[0].is_none() {
            return Ok(character("U"));
        }
        let values = values.into_iter().flatten().collect::<Vec<_>>();
        let string_function = string_function(name);
        if strings::arity(string_function).is_some() {
            let args = values
                .iter()
                .map(|value| string_value(value, line))
                .collect::<Result<Vec<_>, _>>()?;
            let result = strings::eval_with_memo_width(
                string_function,
                &args,
                usize::from(self.standard.settings.memo_width),
            )
            .expect("registered function")
            .map_err(|err| Error::new(line, err))?;
            if name == "MLINE" {
                let offset =
                    memo_line_offset(&args, usize::from(self.standard.settings.memo_width));
                self.store("_MLINE", Value::Number(offset as f64));
            }
            let value = match result {
                StdVal::Character(value) => {
                    self.string_work(value.len(), line)?;
                    character(value)
                }
                StdVal::Varbinary(value) => Value::Binary(value.into()),
                StdVal::Number(value) => Value::Number(value),
                StdVal::Currency(value) => Value::Currency(value),
                StdVal::Date(value) => Value::Date(value),
                StdVal::Logical(value) => Value::Logical(value),
                StdVal::Null => Value::Null,
            };
            return Ok(value);
        }
        if math_arity(name).is_some() {
            let fail =
                |error: math_date::MathDateError| Error::new(line, format!("{name}: {error}"));
            let mut args = values
                .into_iter()
                .map(MathDateValue::try_from)
                .collect::<Result<Vec<_>, _>>()
                .map_err(fail)?;
            if name == "DTOC" {
                let blank = MathDateValue::Date(VfpDate::BLANK);
                match &args[0] {
                    MathDateValue::Logical(false) => args[0] = blank,
                    MathDateValue::Character(text) => match text.trim_ascii() {
                        "" | "{}" => args[0] = blank,
                        text if let Some(date) = text
                            .strip_prefix("{^")
                            .and_then(|text| text.strip_suffix('}')) =>
                        {
                            let date = super::date_literal(date)
                                .and_then(VfpDate::from_prg_bytes)
                                .ok_or_else(|| fail(math_date::MathDateError::ArgumentValue))?;
                            args[0] = MathDateValue::Date(date);
                        }
                        _ => {}
                    },
                    _ => {}
                }
            }
            self.update_calendar();
            return math_date::eval_math_date_function(name, &args, &mut self.standard.calendar)
                .and_then(Value::try_from)
                .map_err(fail);
        }
        match name {
            "INKEY" => Ok(Value::Number(0.0)),
            "ADDPROPERTY" | "REMOVEPROPERTY" | "PEMSTATUS" => {
                self.object_function(name, &values, line)
            }
            "CURSORTOXML" | "XMLTOCURSOR" => self.xml_function(name, &values, line),
            _ => self.file_function(name, &values, line),
        }
    }

    fn update_calendar(&mut self) {
        use math_date::DateFormat as Format;
        let settings = &self.standard.settings;
        let calendar = &mut self.standard.calendar;
        calendar.date_format = match settings.date {
            DateFormat::Ansi | DateFormat::Japan | DateFormat::Taiwan => Format::Ansi,
            DateFormat::British | DateFormat::German | DateFormat::Italian | DateFormat::Dmy => {
                Format::Dmy
            }
            DateFormat::Ymd => Format::Ymd,
            _ => Format::Mdy,
        };
        calendar.century = settings.century;
        calendar.date_mark = settings.mark.or(match settings.date {
            DateFormat::German => Some('.'),
            DateFormat::Italian | DateFormat::Usa => Some('-'),
            _ => None,
        });
        calendar.two_digit_year_start = settings.century_window();
        calendar.twenty_four_hour = settings.hours == Hours::TwentyFour;
        calendar.show_seconds = settings.seconds;
    }

    pub(super) fn cast_value(
        &mut self,
        expr: &Expr,
        target: CastType,
        line: usize,
    ) -> Result<Value, Error> {
        let value = self.eval(expr)?;
        filesys::cast(&file_value(&value), target)
            .map_err(|error| Error::new(line, error.to_string()))
            .map(from_file_value)
    }

    fn file_function(&mut self, name: &str, values: &[Value], line: usize) -> Result<Value, Error> {
        let args = Args { values, line };
        let io = |error: std::io::Error| Error::new(line, format!("{name}: {error}"));
        let invalid = || args.invalid();
        Ok(match name {
            "PARAMETERS" | "PCOUNT" => Value::Number(self.argument_count as f64),
            "DBF" => {
                let data = self.data.lock();
                let number = args.area_at(&data, 0)?;
                let Some(area) = number.and_then(|number| data.areas.get(&number)) else {
                    return Ok(character(""));
                };
                let path = area
                    .disk
                    .as_ref()
                    .filter(|disk| !disk.path.as_os_str().is_empty())
                    .map(|disk| disk.path.to_string_lossy());
                character(path.as_deref().or(area.path.as_deref()).unwrap_or(""))
            }
            "HOME" => self.home(args.optional(0)?.unwrap_or_default()),
            "GETENV" => character(std::env::var(args.text(0)?).unwrap_or_default()),
            "ON" => {
                let key = values.get(1).map(|_| args.text(1)).transpose()?;
                match args.text(0)?.trim_ascii().to_ascii_uppercase().as_str() {
                    "ERROR" => character(
                        self.handlers
                            .on_error
                            .as_ref()
                            .map(|handler| Arc::clone(&handler.source))
                            .unwrap_or_default(),
                    ),
                    "KEY" => character(
                        key.and_then(|key| self.standard.key_labels.get(&key.to_ascii_uppercase()))
                            .map_or("", String::as_str),
                    ),
                    _ => character(""),
                }
            }
            "FONTMETRIC" => return self.font_metric(args),
            "GETCOLOR" => match values.first() {
                Some(Value::Number(value)) => Value::Number(*value),
                Some(Value::Currency(value)) => Value::Number(*value as f64 / 10_000.0),
                _ => Value::Number(0.0),
            },
            "BINDEVENT" => {
                let valid_source = matches!(
                    (&values[0], &values[1]),
                    (
                        Value::Object(_) | Value::FormObject(..),
                        Value::Character(_)
                    ) | (Value::Number(_), Value::Number(_))
                );
                if !valid_source || !matches!(values[2], Value::Object(_) | Value::FormObject(..)) {
                    return Err(args.invalid());
                }
                args.text(3)?;
                args.optional::<u8>(4)?;
                Value::Number(0.0)
            }
            "SYSMETRIC" => {
                const METRICS: [u16; 34] = [
                    1280, 800, 4, 4, 17, 17, 17, 17, 22, 1, 1, 4, 4, 17, 17, 1280, 778, 0, 1, 19,
                    1280, 800, 0, 0, 0, 0, 0, 0, 22, 1, 1, 0, 0, 22,
                ];
                let index = args.integer::<i32>(0)?.saturating_sub(1) as usize;
                Value::Number(f64::from(METRICS.get(index).copied().unwrap_or_default()))
            }
            "MESSAGEBOX" => {
                let mode = args.optional::<u32>(1)?.unwrap_or_default();
                if values.len() >= 3 {
                    args.text(2)?;
                }
                if values.len() == 4 {
                    args.integer::<u32>(3)?;
                }
                let buttons: &[u8] = match mode & 15 {
                    1 => &[1, 2],
                    2 => &[3, 4, 5],
                    3 => &[6, 7, 2],
                    4 => &[6, 7],
                    5 => &[4, 2],
                    6 => &[2, 10, 11],
                    _ => &[1],
                };
                let index = ((mode >> 8) & 3) as usize;
                Value::Number(f64::from(*buttons.get(index).unwrap_or(&buttons[0])))
            }
            "WCOLS" | "WROWS" | "WTITLE" | "WEXIST" | "WVISIBLE" | "WOUTPUT" | "WONTOP"
            | "WCHILD" | "WFONT" => {
                return self.window_function(name, args);
            }
            "VARTYPE" => {
                let kind = args.values[0].clone();
                let null_type = args.values.get(1).map(|_| args.flag(1)).transpose()?;
                character(filesys::vartype(&file_value(&kind), null_type))
            }
            "ISBLANK" => Value::Logical(filesys::isblank(&file_value(&values[0]))),
            "EVL" => {
                filesys::evl(file_value(&values[0]), file_value(&values[1]))
                    .map_err(|error| Error::new(line, error.to_string()))?;
                let index = usize::from(filesys::empty(&file_value(&values[0])));
                values[index].clone()
            }
            "RGB" => Value::Number(f64::from(filesys::rgb(
                args.integer(0)?,
                args.integer(1)?,
                args.integer(2)?,
            ))),
            "VERSION" => from_file_value(
                filesys::version(args.optional(0)?)
                    .map_err(|err| Error::new(line, err.to_string()))?,
            ),
            "OS" => character(
                filesys::os(args.optional(0)?).map_err(|err| Error::new(line, err.to_string()))?,
            ),
            "SET" => self.set_query(args.text(0)?, args.optional(1)?.unwrap_or(0)),
            "FIELD" => {
                let index: usize = args.integer(0)?;
                let data = self.data.lock();
                let number = args.area_at(&data, 1)?;
                character(
                    number
                        .and_then(|area| data.areas.get(&area))
                        .and_then(|area| area.table.fields.get(index.checked_sub(1)?))
                        .map_or("", |field| field.name.as_str()),
                )
            }
            "TEXTMERGE" => {
                let recursive = if values.len() >= 2 {
                    args.flag(1)?
                } else {
                    false
                };
                let delimiters = match values.len() {
                    3 => return Err(invalid()),
                    4 => Some(
                        TextDelimiters::new(args.text(2)?, args.text(3)?)
                            .map_err(|err| Error::new(line, err))?,
                    ),
                    _ => None,
                };
                let engine = TextMergeEngine::from_environment(&self.standard.settings);
                let result = engine
                    .textmerge(args.text(0)?, recursive, delimiters.as_ref(), |expr| {
                        self.evaluate_text(expr, line)
                            .map(|value| super::report::display_value(&value))
                            .map_err(|err| err.to_string())
                    })
                    .map_err(|err| Error::new(line, err))?;
                self.string_work(result.len(), line)?;
                character(result)
            }
            "SYS" => return self.sys_function(args),
            "FILE" | "DIRECTORY" => {
                let root = self.file_workspace(line)?;
                let test = if name == "FILE" {
                    filesys::file
                } else {
                    filesys::directory
                };
                let operand = args.text(0)?;
                let flag = args.optional(1)?;
                let mut found = test(&root, operand, flag).map_err(io)?;
                if !found
                    && name == "FILE"
                    && Path::new(operand)
                        .parent()
                        .is_some_and(|path| path.as_os_str().is_empty())
                {
                    for directory in self
                        .standard
                        .settings
                        .path
                        .split(';')
                        .filter(|path| !path.is_empty())
                    {
                        if test(&root, &format!("{directory}/{operand}"), flag).map_err(io)? {
                            found = true;
                            break;
                        }
                    }
                }
                Value::Logical(found)
            }
            "FILETOSTR" => {
                let bytes =
                    filesys::filetostr(&self.file_workspace(line)?, args.text(0)?).map_err(io)?;
                let text = decode_windows_1252(&bytes);
                self.string_work(text.len(), line)?;
                character(text)
            }
            "STRTOFILE" => {
                let mode = match values.get(2) {
                    None => false.into(),
                    Some(Value::Logical(flag)) => (*flag).into(),
                    Some(_) => filesys::WriteMode::try_from(args.integer::<u8>(2)?).map_err(io)?,
                };
                let bytes = args.bytes(0)?;
                Value::Number(
                    filesys::strtofile(&self.file_workspace(line)?, &bytes, args.text(1)?, mode)
                        .map_err(io)? as f64,
                )
            }
            "FULLPATH" => {
                let relative = values.get(1).map(|_| args.text(1)).transpose()?;
                path_value(
                    filesys::fullpath(&self.file_workspace(line)?, args.text(0)?, relative)
                        .map_err(io)?,
                )
            }
            "CURDIR" => path_value(filesys::curdir(&self.file_workspace(line)?).map_err(io)?),
            "FSIZE" => Value::Number(
                filesys::fsize(&self.file_workspace(line)?, args.text(0)?).map_err(io)? as f64,
            ),
            _ => unreachable!("registered file function"),
        })
    }

    fn window_function(&mut self, name: &str, args: Args<'_>) -> Result<Value, Error> {
        let index = usize::from(name == "WFONT");
        let window = args
            .values
            .get(index)
            .map(|_| args.text(index))
            .transpose()?;
        let exists = window.is_some_and(|name| {
            name.trim_ascii().eq_ignore_ascii_case("SCREEN")
                || name.trim_ascii().eq_ignore_ascii_case("_SCREEN")
        });
        let is_screen = exists || window.is_none_or(|name| name.trim_ascii().is_empty());
        let named = window.and_then(|name| {
            self.standard
                .windows
                .get(&name.trim_ascii().to_ascii_uppercase())
        });
        if name == "WEXIST" {
            return Ok(Value::Logical(exists || named.is_some()));
        }
        if name == "WVISIBLE"
            && let Some(&visible) = named
        {
            return Ok(Value::Logical(visible));
        }
        let property = |this: &mut Self, property: &str| {
            let Some(Value::Object(id)) = this.system_variable("_SCREEN", args.line)? else {
                unreachable!("screen object");
            };
            this.objects.get(id, property, args.line)
        };
        Ok(match name {
            "WCOLS" => Value::Number(if is_screen { 120.0 } else { 0.0 }),
            "WROWS" => Value::Number(if is_screen { 40.0 } else { 0.0 }),
            "WTITLE" if is_screen => property(self, "CAPTION")?,
            "WTITLE" | "WCHILD" => character(""),
            "WVISIBLE" => Value::Logical(
                is_screen && matches!(property(self, "VISIBLE")?, Value::Logical(true)),
            ),
            "WOUTPUT" | "WONTOP" if window.is_none() => character("_SCREEN"),
            "WOUTPUT" | "WONTOP" => Value::Logical(is_screen),
            "WFONT" => match args.integer::<u8>(0)? {
                1 => property(self, "FONTNAME")?,
                2 => property(self, "FONTSIZE")?,
                3 => character("N"),
                _ => return Err(args.invalid()),
            },
            _ => unreachable!("registered window function"),
        })
    }

    fn font_metric(&self, args: Args<'_>) -> Result<Value, Error> {
        let attribute = args.integer::<u8>(0)?;
        if args.values.len() >= 2 {
            args.text(1)?;
        }
        let size = match args.values.get(2) {
            Some(Value::Number(size)) if (1.0..=512.0).contains(size) => *size,
            None => 8.0,
            _ => return Err(args.invalid()),
        };
        let style = if args.values.len() == 4 {
            args.text(3)?.to_ascii_uppercase()
        } else {
            String::new()
        };
        // Attribute ordering follows the VFP 9 SP2 Help FONTMETRIC table.
        // The headless 96-DPI profile uses one baseline face.
        let scale = |metric: f64| (metric * size / 8.0).round();
        let ascent = scale(11.0);
        let descent = scale(2.0).max(1.0);
        Ok(Value::Number(match attribute {
            1 => ascent + descent,
            2 => ascent,
            3 => descent,
            4 => scale(2.0),
            5 => 0.0,
            6 => scale(6.0),
            7 => scale(12.0),
            8 => {
                if style.contains('B') {
                    700.0
                } else {
                    400.0
                }
            }
            9 => f64::from(u8::from(style.contains('I'))),
            10 => f64::from(u8::from(style.contains('U'))),
            11 => f64::from(u8::from(style.contains(['-', '–']))),
            12 => 32.0,
            13 => 255.0,
            14 => 63.0,
            15 => 32.0,
            16 => 39.0,
            17 | 18 => 0.0,
            19 | 20 => 96.0,
            _ => return Err(args.invalid()),
        }))
    }

    fn set_query(&self, name: &str, mode: u8) -> Value {
        let name = name.trim().to_ascii_uppercase();
        let data = self.data.lock();
        let settings = &self.standard.settings;
        let value = match (name.as_str(), mode) {
            ("EXACT", 0) => on_off(self.exact).into(),
            ("DELETED", 0) => on_off(data.deleted).into(),
            ("MULTILOCKS", 0) => on_off(data.multilocks).into(),
            ("ENGINEBEHAVIOR", 0) => match data.engine_behavior {
                crate::data_session::EngineBehavior::V70 => "70",
                crate::data_session::EngineBehavior::V80 => "80",
                crate::data_session::EngineBehavior::V90 => "90",
            }
            .into(),
            ("ORDER", 0) => data
                .areas
                .get(&data.active)
                .and_then(|area| area.order.clone())
                .unwrap_or_default(),
            ("DATABASE", 0) => data.active_database.clone().unwrap_or_default(),
            ("FILTER", 0) => data
                .areas
                .get(&data.active)
                .and_then(|area| self.area_options(data.active, area))
                .and_then(|options| options.filter.as_ref().map(|(source, _)| source.as_ref()))
                .unwrap_or_default()
                .into(),
            ("MESSAGE" | "LIBRARY", 0) => self
                .standard
                .extra_settings
                .get(&name)
                .cloned()
                .unwrap_or_default(),
            ("CLASSLIB", 0) => self
                .standard
                .class_libraries
                .iter()
                .map(|(path, _)| path.as_str())
                .collect::<Vec<_>>()
                .join(","),
            ("PROCEDURE", 0) => self
                .standard
                .procedures
                .iter()
                .map(|(path, _)| path.as_str())
                .collect::<Vec<_>>()
                .join(","),
            (
                "STATUS" | "STATUS BAR" | "RESOURCE" | "NOTIFY" | "SYSMENU" | "HEADINGS" | "CURSOR",
                0,
            ) => {
                let name = if name == "STATUS" {
                    "STATUS BAR"
                } else {
                    &name
                };
                self.standard
                    .extra_settings
                    .get(name)
                    .cloned()
                    .unwrap_or_else(|| "ON".to_owned())
            }
            _ => settings.query_set(&name, mode),
        };
        character(value)
    }

    pub(super) fn form_procedure_path(
        &self,
        method: &str,
        frame: &super::ProgramFrame,
    ) -> Option<Arc<str>> {
        if !frame.form_method {
            return None;
        }
        let source = self.form_method.as_ref()?.host.source_path()?;
        let drive = super::windows_drive_tail(source).map_or("C:", |_| &source[..2]);
        let canonical_relative = self.workspace_root().and_then(|root| {
            let canonical_root = root.canonicalize().ok()?;
            let canonical_source = Path::new(source).canonicalize().ok()?;
            canonical_source
                .strip_prefix(&canonical_root)
                .ok()
                .map(|path| path.to_string_lossy().into_owned())
        });
        let relative = self
            .workspace_root()
            .and_then(|root| Path::new(source).strip_prefix(root).ok())
            .and_then(Path::to_str)
            .or(canonical_relative.as_deref())
            .or_else(|| super::windows_drive_tail(source))
            .unwrap_or_else(|| source.trim_start_matches(['/', '\\']));
        Some(
            format!(
                "PROCEDURE {} {drive}\\{}",
                method.to_ascii_uppercase(),
                relative.replace('/', "\\")
            )
            .into(),
        )
    }

    fn sys_function(&mut self, args: Args<'_>) -> Result<Value, Error> {
        let io = |error: std::io::Error| Error::new(args.line, error.to_string());
        let len = args.values.len();
        Ok(match args.integer::<u32>(0)? {
            0 if len == 1 => {
                let machine = std::env::var("COMPUTERNAME")
                    .or_else(|_| std::env::var("HOSTNAME"))
                    .unwrap_or_default();
                let user = std::env::var("USERNAME")
                    .or_else(|_| std::env::var("USER"))
                    .unwrap_or_default();
                character(format!("{machine} # {user}"))
            }
            5 if len == 1 => match self.workspace_root() {
                Some(root) => path_value(filesys::sys_5(root).map_err(io)?),
                None => character("."),
            },
            16 if len <= 2 => self.program_info(true, args.optional(1)?),
            1271 if len == 2 => match (&args.values[1], &self.form_method) {
                (Value::FormObject(_, identity), Some(form))
                    if Arc::ptr_eq(identity, form.host.identity()) =>
                {
                    form.host
                        .source_path()
                        .map_or(Value::Logical(false), character)
                }
                _ => Value::Logical(false),
            },
            1272 if len == 2 => character(""),
            2004 if len == 1 => self.home(1),
            15 if len == 3 => character(decode_windows_1252(&filesys::sys_15(
                &args.bytes(1)?,
                &args.bytes(2)?,
            ))),
            2000 if (2..=3).contains(&len) => {
                let root = self.file_workspace(args.line)?;
                if self
                    .standard
                    .search
                    .as_ref()
                    .is_none_or(|(path, _)| *path != root)
                {
                    self.standard.search =
                        Some((root.clone(), FileSearch::new(&root).map_err(io)?));
                }
                let (_, search) = self.standard.search.as_mut().expect("initialized search");
                character(
                    search
                        .sys_2000(args.text(1)?, args.optional(2)?)
                        .map_err(io)?,
                )
            }
            2002 if len <= 2 => character(""),
            2003 if len == 1 => {
                if self.workspace_root().is_some() {
                    path_value(filesys::sys_2003(&self.file_workspace(args.line)?).map_err(io)?)
                } else {
                    character(".")
                }
            }
            2007 if len >= 2 => character(filesys::sys_2007(
                &args.bytes(1)?,
                args.optional(2)?,
                args.optional(3)?,
            )),
            2015 if len == 1 => character(filesys::sys_2015()),
            2023 if len == 1 => {
                if self.workspace_root().is_some() {
                    path_value(filesys::sys_2023(&self.file_workspace(args.line)?).map_err(io)?)
                } else {
                    path_value(std::env::temp_dir())
                }
            }
            2333 if len <= 2 => {
                let key = "SYS(2333)";
                if let Some(value) = args.optional::<u32>(1)? {
                    self.standard
                        .extra_settings
                        .insert(key.into(), value.to_string());
                }
                character(
                    self.standard
                        .extra_settings
                        .get(key)
                        .map_or("0", String::as_str),
                )
            }
            2029 if len == 1 => {
                let data = self.data.lock();
                character(filesys::sys_2029(
                    data.areas.get(&data.active).map(|area| area.table.marker),
                ))
            }
            _ => return Err(args.invalid()),
        })
    }

    pub(super) fn has_array(&self, name: &str) -> bool {
        self.variable(name)
            .is_some_and(|variable| matches!(*variable.value.borrow(), Value::Array(_)))
    }

    pub(super) fn array(&self, name: &str, line: usize) -> Result<Arc<VfpArray>, Error> {
        if let Some(variable) = self.variable(name)
            && let Value::Array(array) = &*variable.value.borrow()
        {
            return Ok(Arc::clone(array));
        }
        Err(Error::new(line, format!("{name} is not an array")))
    }

    fn with_array_mut<T>(
        &mut self,
        name: &str,
        line: usize,
        apply: impl FnOnce(&mut VfpArray) -> Result<T, ArrayError>,
    ) -> Result<T, Error> {
        let variable = self
            .variable(name)
            .ok_or_else(|| Error::new(line, format!("unknown array {name}")))?;
        let mut value = variable.value.borrow_mut();
        let Value::Array(array) = &mut *value else {
            return Err(Error::new(line, format!("{name} is not an array")));
        };
        apply(Arc::make_mut(array)).map_err(|error| array_error(line, error))
    }

    pub(super) fn array_operand<'a>(
        &mut self,
        expr: &'a Expr,
        line: usize,
    ) -> Result<ArrayOperand<'a>, Error> {
        match &expr.kind {
            ExprKind::Variable(name) | ExprKind::MemoryVariable(name) => Ok(ArrayOperand::Memory(
                expr.explicit_reference().unwrap_or(name),
            )),
            ExprKind::Property(receiver, name) => match self.eval(receiver)? {
                Value::Object(id) => Ok(ArrayOperand::Object(id, name)),
                Value::FormObject(object, identity) => {
                    self.check_receiver(object, &identity, line)?;
                    Ok(ArrayOperand::Form(FormReference(object, identity), name))
                }
                _ => Err(array_error(line, ArrayError::InvalidArgument)),
            },
            _ => Err(array_error(line, ArrayError::InvalidArgument)),
        }
    }

    fn read_array_operand(
        &mut self,
        operand: &ArrayOperand<'_>,
        line: usize,
    ) -> Result<Arc<VfpArray>, Error> {
        match operand {
            ArrayOperand::Memory(name) => self.array(name, line),
            ArrayOperand::Form(reference, name) => self.form_array_operand(reference, name, line),
            ArrayOperand::Object(id, name) => match self.objects.get(*id, name, line)? {
                Value::Array(array) => Ok(array),
                _ => Err(array_error(line, ArrayError::InvalidArgument)),
            },
        }
    }

    fn mutate_array_operand<T>(
        &mut self,
        operand: &ArrayOperand<'_>,
        line: usize,
        apply: impl FnOnce(&mut VfpArray) -> Result<T, ArrayError>,
    ) -> Result<T, Error> {
        let array = match operand {
            ArrayOperand::Memory(name) => return self.with_array_mut(name, line, apply),
            ArrayOperand::Form(reference, name) => self.form_array_mut(reference, name, line)?,
            ArrayOperand::Object(id, name) => self.objects.object_array_mut(*id, name, line)?,
        };
        apply(Arc::make_mut(array)).map_err(|error| array_error(line, error))
    }

    pub(super) fn store_array_operand(
        &mut self,
        operand: ArrayOperand<'_>,
        values: Arc<VfpArray>,
        line: usize,
    ) -> Result<(), Error> {
        match operand {
            ArrayOperand::Memory(name) => self.store(name, Value::Array(values)),
            ArrayOperand::Form(reference, name) => {
                self.store_form_array(reference, name, values, false, line)?;
            }
            ArrayOperand::Object(id, name) => {
                self.objects.set(id, name, Value::Array(values), line)?
            }
        }
        Ok(())
    }

    pub(super) fn indices(
        &mut self,
        indices: &[Expr],
        line: usize,
    ) -> Result<(usize, Option<usize>), Error> {
        let values = self.evaluate_arguments(indices)?;
        let args = Args {
            values: &values,
            line,
        };
        if !(1..=2).contains(&values.len()) {
            return Err(array_error(line, ArrayError::InvalidSubscript));
        }
        Ok((args.integer(0)?, args.optional(1)?))
    }

    pub(super) fn array_element(
        &mut self,
        name: &str,
        indices: &[Expr],
        line: usize,
    ) -> Result<Value, Error> {
        let (row, column) = self.indices(indices, line)?;
        let array = self.array(name, line)?;
        array_cell(&array, row, column, line)
    }

    pub(super) fn store_target(
        &mut self,
        target: &Target,
        value: Value,
        line: usize,
    ) -> Result<(), Error> {
        if let Some((receiver, name, indices)) = target.member() {
            let receiver = self.eval(receiver)?;
            if indices.is_empty() {
                return self.set_object_property(receiver, name, value, line);
            }
            let (row, column) = self.indices(indices, line)?;
            if let Value::Object(id) = receiver {
                let value = array_value(value, line)?;
                let array = Arc::make_mut(self.objects.object_array_mut(id, name, line)?);
                return set_array_cell(array, row, column, value)
                    .map_err(|error| array_error(line, error));
            }
            let object = self.form_receiver(receiver, line)?;
            let reference = self.form_reference(object, line)?;
            return self.store_form_array_element(reference, name, row, column, value, line);
        }
        if target.indices.is_empty() {
            self.store(&target.name, value);
            return Ok(());
        }
        let (row, column) = self.indices(&target.indices, line)?;
        let value = array_value(value, line)?;
        self.with_array_mut(&target.name, line, |array| {
            set_array_cell(array, row, column, value)
        })
    }

    pub(super) fn dimension(
        &mut self,
        scope: ArrayScope,
        targets: &[Target],
        line: usize,
    ) -> Result<(), Error> {
        for target in targets {
            let member = target.member();
            let indices = member.map_or(&target.indices[..], |(_, _, indices)| indices);
            let (rows, cols) = if indices.is_empty() {
                (1, None)
            } else {
                self.indices(indices, line)?
            };
            if cols == Some(0) || rows.saturating_mul(cols.unwrap_or(1)) > MAX_LIVE_CELLS {
                return Err(array_error(line, ArrayError::InvalidDimensions));
            }
            let cols = cols.unwrap_or(0);
            if let Some((receiver, name, _)) = member {
                let receiver = self.eval(receiver)?;
                if let Value::Object(id) = receiver {
                    if let Ok(array) = self.objects.object_array_mut(id, name, line) {
                        Arc::make_mut(array)
                            .redimension(rows, cols)
                            .map_err(|error| array_error(line, error))?;
                    } else {
                        self.objects
                            .set(id, name, make_array(rows, cols, line)?, line)?;
                    }
                } else {
                    let object = self.form_receiver(receiver, line)?;
                    let reference = self.form_reference(object, line)?;
                    self.dimension_form_array(reference, name, rows, cols, line)?;
                }
                continue;
            }
            let variable = match scope {
                ArrayScope::Existing => self.variable_binding(&target.name),
                ArrayScope::Local => self
                    .variables
                    .get(&target.name)
                    .filter(|variable| variable.local),
                ArrayScope::Private => self
                    .variables
                    .get(&target.name)
                    .filter(|variable| !variable.local),
                ArrayScope::Public => self.inherited.get(&target.name),
            };
            if let Some(variable) = variable {
                if let Some(reservation) = &variable.reservation {
                    reservation.set(false);
                }
                let mut value = variable.value.borrow_mut();
                if let Value::Array(array) = &mut *value {
                    if target.indices.is_empty() {
                        continue;
                    }
                    Arc::make_mut(array)
                        .redimension(rows, cols)
                        .map_err(|error| array_error(line, error))?;
                } else {
                    *value = make_array(rows, cols, line)?;
                }
            } else {
                let value = make_array(rows, cols, line)?;
                let local = matches!(scope, ArrayScope::Local);
                let variables = if matches!(scope, ArrayScope::Public) {
                    &mut self.inherited
                } else {
                    &mut self.variables
                };
                variables.insert(target.name.clone(), super::Variable::new(local, value));
            }
        }
        Ok(())
    }

    pub(super) fn evaluate_arguments(&mut self, args: &[Expr]) -> Result<Vec<Value>, Error> {
        args.iter().map(|arg| self.eval(arg)).collect()
    }

    fn array_function(
        &mut self,
        name: &str,
        expressions: &[Expr],
        line: usize,
    ) -> Result<Value, Error> {
        if name == "ALEN"
            && !matches!(
                expressions[0].kind,
                ExprKind::Variable(_) | ExprKind::MemoryVariable(_) | ExprKind::Property(..)
            )
        {
            let Value::Array(array) = self.eval(&expressions[0])? else {
                return Err(array_error(line, ArrayError::InvalidArgument));
            };
            let values = self.evaluate_arguments(&expressions[1..])?;
            let args = Args {
                values: &values,
                line,
            };
            let len = arrays::alen(&array, args.optional(0)?)
                .map_err(|error| array_error(line, error))?;
            return Ok(Value::Number(len as f64));
        }
        let operand = self.array_operand(&expressions[0], line)?;
        if name == "ACOPY" {
            let destination = self.array_operand(&expressions[1], line)?;
            let values = self.evaluate_arguments(&expressions[2..])?;
            let args = Args {
                values: &values,
                line,
            };
            let first = args.optional(0)?;
            let count = args.optional(1)?;
            let to = args.optional(2)?;
            let result = if operand == destination {
                self.mutate_array_operand(&operand, line, |array| {
                    arrays::acopy_within(array, first, count, to)
                })?
            } else {
                let array = self.read_array_operand(&operand, line)?;
                let existing = match &destination {
                    ArrayOperand::Form(reference, name) => {
                        self.form_array(reference, name).cloned()
                    }
                    _ => self.read_array_operand(&destination, line).ok(),
                };
                let mut output = existing.map(Arc::unwrap_or_clone);
                let result = arrays::acopy(&array, &mut output, first, count, to);
                if let Some(output) = output {
                    self.store_array_operand(destination, output.into(), line)?;
                }
                result.map_err(|err| array_error(line, err))?
            };
            return Ok(Value::Number(result as f64));
        }
        let values = self.evaluate_arguments(&expressions[1..])?;
        let args = Args {
            values: &values,
            line,
        };
        let error = |err| array_error(line, err);
        let metadata = match name {
            "ALINES" => {
                let text = if matches!(values[0], Value::Null) {
                    None
                } else {
                    Some(args.text(0)?)
                };
                let flags = match values.get(1) {
                    Some(Value::Logical(flag)) => Some(u8::from(*flag)),
                    _ => args.optional(1)?,
                };
                let delimiters = (2..values.len())
                    .map(|index| args.text(index))
                    .collect::<Result<Vec<_>, _>>()?;
                arrays::alines(text, flags, &delimiters).map_err(error)?
            }
            "AFIELDS" => self.field_metadata(&args)?,
            "AFONT" => font_metadata(&args)?,
            "AUSED" => {
                let data = self.data.lock();
                let mut areas = data
                    .areas
                    .iter()
                    .filter_map(|(&number, area)| {
                        Some((
                            area.open_order,
                            arrays::WorkAreaDescriptor {
                                alias: area.alias.as_deref()?,
                                number,
                            },
                        ))
                    })
                    .collect::<Vec<_>>();
                areas.sort_unstable_by_key(|(order, _)| *order);
                let areas = areas.into_iter().map(|(_, area)| area).collect::<Vec<_>>();
                arrays::aused(&areas).map_err(error)?
            }
            "ADIR" => self.directory_metadata(&args)?,
            "AMEMBERS" => self.member_metadata(&args)?,
            "AERROR" => arrays::aerror(self.standard.last_error.as_ref().and_then(|error| {
                Some(arrays::ErrorDescriptor::FoxPro {
                    code: error.code()?,
                    message: error.message(),
                    parameter: None,
                    work_area: None,
                    trigger: None,
                })
            }))
            .map_err(error)?,
            _ => return self.array_operation(name, &operand, args),
        };
        let rows = if let Some(array) = metadata {
            let rows = arrays::alen(&array, Some(1)).map_err(error)?;
            if arrays::alen(&array, None).map_err(error)? > MAX_LIVE_CELLS {
                return Err(array_error(line, ArrayError::OutOfMemory));
            }
            self.store_array_operand(operand, array.into(), line)?;
            rows
        } else {
            0
        };
        Ok(if name == "AFONT" {
            Value::Logical(rows > 0)
        } else {
            Value::Number(rows as f64)
        })
    }

    fn array_operation(
        &mut self,
        name: &str,
        operand: &ArrayOperand<'_>,
        args: Args<'_>,
    ) -> Result<Value, Error> {
        let line = args.line;
        let error = |err| array_error(line, err);
        let result = match name {
            "ASORT" => {
                let (start, count, order, flags) = (
                    args.optional(0)?,
                    args.optional(1)?,
                    args.optional(2)?,
                    args.optional(3)?,
                );
                return self
                    .mutate_array_operand(operand, line, |array| {
                        arrays::asort(array, start, count, order, flags)
                    })
                    .map(|result| Value::Number(f64::from(result)));
            }
            "ADEL" | "AINS" => {
                let operation = if name == "ADEL" {
                    arrays::adel
                } else {
                    arrays::ains
                };
                let (index, axis) = (args.integer(0)?, args.optional(1)?);
                return self
                    .mutate_array_operand(operand, line, |array| operation(array, index, axis))
                    .map(|result| Value::Number(f64::from(result)));
            }
            _ => {
                let array = self.read_array_operand(operand, line)?;
                match name {
                    "ALEN" => arrays::alen(&array, args.optional(0)?),
                    "AELEMENT" => arrays::aelement(&array, args.integer(0)?, args.optional(1)?),
                    "ASUBSCRIPT" => arrays::asubscript(&array, args.integer(0)?, args.integer(1)?),
                    "ASCAN" => arrays::ascan(
                        &array,
                        &array_value(args.values[0].clone(), line)?,
                        arrays::ScanOptions {
                            start: args.optional(1)?,
                            count: args.optional(2)?,
                            column: args.optional(3)?,
                            flags: args.optional(4)?.unwrap_or(0),
                            exact: self.exact,
                        },
                    ),
                    _ => unreachable!("registered array operation"),
                }
                .map_err(error)?
            }
        };
        Ok(Value::Number(result as f64))
    }

    fn field_metadata(&self, args: &Args<'_>) -> Result<Option<VfpArray>, Error> {
        let data = self.data.lock();
        let area = args.area(&data)?;
        let Some(area) = area.and_then(|number| data.areas.get(&number)) else {
            return Ok(None);
        };
        let kinds = area
            .table
            .fields
            .iter()
            .map(|field| char::from(field.kind).to_string())
            .collect::<Vec<_>>();
        let fields = area
            .table
            .fields
            .iter()
            .zip(&kinds)
            .map(|(field, kind)| arrays::FieldDescriptor {
                name: &field.name,
                kind,
                width: field.width as u32,
                decimals: u32::from(field.decimals),
                nullable: field.nullable(),
                no_code_page_translation: field.flags() & 4 != 0,
                autoincrement: field.autoincrement(),
                ..Default::default()
            })
            .collect::<Vec<_>>();
        arrays::afields(&fields, Default::default()).map_err(|error| array_error(args.line, error))
    }

    fn directory_metadata(&self, args: &Args<'_>) -> Result<Option<VfpArray>, Error> {
        let pattern = if args.values.is_empty() {
            "*.*"
        } else {
            args.text(0)?
        };
        let attributes = if args.values.len() < 2 {
            String::new()
        } else {
            args.text(1)?.to_ascii_uppercase()
        };
        let flag: u8 = args.optional(2)?.unwrap_or(0);
        let entries = filesys::adir_entries(&self.file_workspace(args.line)?, pattern)
            .map_err(|error| Error::new(args.line, error.to_string()))?;
        let entries = entries
            .into_iter()
            .filter(|entry| {
                entry
                    .attributes
                    .chars()
                    .filter(|ch| matches!(ch, 'D' | 'H' | 'S'))
                    .all(|ch| attributes.contains(ch))
            })
            .map(|entry| {
                let name = if flag == 0 {
                    entry.name.to_ascii_uppercase()
                } else {
                    entry.name
                };
                let duration = entry
                    .modified
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default();
                let seconds = duration.as_secs();
                let date = i32::try_from(seconds / 86_400)
                    .ok()
                    .and_then(|days| days.checked_add(2_440_588))
                    .and_then(VfpDate::from_julian_day)
                    .and_then(VfpDate::to_prg_bytes)
                    .unwrap_or(*b"        ");
                let time = format!(
                    "{:02}:{:02}:{:02}",
                    seconds / 3600 % 24,
                    seconds / 60 % 60,
                    seconds % 60
                );
                (name, date, time, entry.size, entry.attributes)
            })
            .collect::<Vec<_>>();
        let entries = entries
            .iter()
            .map(
                |(name, date, time, size, attributes)| arrays::FileDescriptor {
                    name,
                    size: *size,
                    modified_date: *date,
                    modified_time: time,
                    attributes,
                },
            )
            .collect::<Vec<_>>();
        arrays::adir(&entries).map_err(|error| array_error(args.line, error))
    }

    fn member_metadata(&mut self, args: &Args<'_>) -> Result<Option<VfpArray>, Error> {
        let contents = match args.optional::<u8>(1)?.unwrap_or(0) {
            0 => arrays::MemberContents::Properties,
            1 => arrays::MemberContents::Typed,
            2 => arrays::MemberContents::ChildObjects,
            3 => arrays::MemberContents::Signatures,
            _ => return Err(args.invalid()),
        };
        let members = match &args.values[0] {
            Value::Object(id) => self.objects.members(*id, args.line)?,
            Value::FormObject(object, identity) => {
                self.form_member_metadata(&FormReference(*object, Arc::clone(identity)), args.line)?
            }
            _ => return Err(args.invalid()),
        };
        let metadata = members
            .iter()
            .map(|(name, kind)| arrays::MemberDescriptor {
                name,
                kind: *kind,
                invocation: "",
                signature: "",
                help: "",
            })
            .collect::<Vec<_>>();
        arrays::amembers(&metadata, contents).map_err(|error| array_error(args.line, error))
    }
}

pub(super) fn make_array(rows: usize, columns: usize, line: usize) -> Result<Value, Error> {
    if rows.saturating_mul(columns.max(1)) > MAX_LIVE_CELLS {
        return Err(array_error(line, ArrayError::OutOfMemory));
    }
    VfpArray::new(rows, columns)
        .map(|array| Value::Array(array.into()))
        .map_err(|error| array_error(line, error))
}

pub(super) fn array_error(line: usize, error: ArrayError) -> Error {
    Error::vfp(line, error.code(), error.message())
}

pub(super) fn array_cell(
    array: &VfpArray,
    row: usize,
    column: Option<usize>,
    line: usize,
) -> Result<Value, Error> {
    let value = match column {
        Some(column) => array.get_2d(row, column),
        None => array.get_1d(row),
    }
    .map_err(|error| array_error(line, error))?;
    Ok(from_array_value(value))
}

fn font_metadata(args: &Args<'_>) -> Result<Option<VfpArray>, Error> {
    const FONT_NAMES: [&str; 5] = [
        "Arial",
        "Courier New",
        "MS Sans Serif",
        "Tahoma",
        "Times New Roman",
    ];
    const FONT_SIZES: [f64; 9] = [8.0, 9.0, 10.0, 11.0, 12.0, 14.0, 16.0, 18.0, 24.0];

    let values = if args.values.is_empty() {
        FONT_NAMES
            .into_iter()
            .map(ArrayValue::from)
            .collect::<Vec<_>>()
    } else {
        if args.values[1..]
            .iter()
            .any(|value| !matches!(value, Value::Number(_)))
        {
            return Err(args.invalid());
        }
        if args.text(0)?.is_empty() {
            return Ok(None);
        }
        FONT_SIZES.into_iter().map(ArrayValue::Number).collect()
    };
    let fail = |error| array_error(args.line, error);
    let mut array = VfpArray::new(values.len(), 0).map_err(fail)?;
    for (index, value) in values.into_iter().enumerate() {
        array.set_1d(index + 1, value).map_err(fail)?;
    }
    Ok(Some(array))
}

pub(super) fn set_array_cell(
    array: &mut VfpArray,
    row: usize,
    column: Option<usize>,
    value: ArrayValue,
) -> Result<(), ArrayError> {
    match column {
        Some(column) => array.set_2d(row, column, value),
        None => array.set_1d(row, value),
    }
}

pub(super) fn array_value(value: Value, line: usize) -> Result<ArrayValue, Error> {
    Ok(match value {
        Value::Character(value) => ArrayValue::Character(value),
        Value::Date(value) => ArrayValue::Date(value),
        Value::DateTime(value) => {
            let mut bytes = [b' '; 14];
            if let Some(date) = value.date.to_prg_bytes().filter(|_| !value.date.is_blank()) {
                bytes[..8].copy_from_slice(&date);
                let seconds = value.seconds;
                let time = format!(
                    "{:02}{:02}{:02}",
                    seconds / 3600,
                    seconds / 60 % 60,
                    seconds % 60
                );
                bytes[8..].copy_from_slice(time.as_bytes());
            }
            ArrayValue::DateTime(bytes)
        }
        Value::Number(value) => ArrayValue::Number(value),
        Value::Logical(value) => ArrayValue::Logical(value),
        Value::Currency(value) => ArrayValue::Currency(value),
        Value::Binary(value) => ArrayValue::Binary(value),
        Value::FormObject(object, identity) => {
            ArrayValue::FormObject(super::FormReference(object, identity))
        }
        Value::Null => ArrayValue::Null,
        _ => return Err(array_error(line, ArrayError::InvalidArgument)),
    })
}

pub(super) fn from_array_value(value: &ArrayValue) -> Value {
    match value {
        ArrayValue::Character(value) => Value::Character(value.clone()),
        ArrayValue::Date(value) => Value::Date(*value),
        ArrayValue::DateTime(value) => {
            let date = VfpDate::from_prg_bytes(value[..8].try_into().expect("date width"));
            let parse = |range: std::ops::Range<usize>| {
                std::str::from_utf8(&value[range]).ok()?.parse::<u32>().ok()
            };
            let datetime = (|| {
                VfpDateTime::new(
                    date?,
                    parse(8..10)? * 3600 + parse(10..12)? * 60 + parse(12..14)?,
                )
            })();
            Value::DateTime(datetime.unwrap_or(VfpDateTime::BLANK))
        }
        ArrayValue::Number(value) => Value::Number(*value),
        ArrayValue::Logical(value) => Value::Logical(*value),
        ArrayValue::Currency(value) => Value::Currency(*value),
        ArrayValue::Binary(value) => Value::Binary(value.clone()),
        ArrayValue::FormObject(super::FormReference(object, identity)) => {
            Value::FormObject(*object, Arc::clone(identity))
        }
        ArrayValue::Null => Value::Null,
    }
}

fn string_value(value: &Value, line: usize) -> Result<StdVal, Error> {
    Ok(match value {
        Value::Character(value) => StdVal::Character(value.to_string()),
        Value::Date(value) => StdVal::Date(*value),
        Value::Number(value) => StdVal::Number(*value),
        Value::Logical(value) => StdVal::Logical(*value),
        Value::Currency(value) => StdVal::Currency(*value),
        Value::Binary(value) => StdVal::Varbinary(value.to_vec()),
        Value::Null => StdVal::Null,
        _ => return Err(Error::new(line, "invalid string function argument type")),
    })
}

fn file_value(value: &Value) -> FileValue {
    match value {
        Value::Character(value) => FileValue::Character(value.to_string()),
        Value::Date(value) => FileValue::Date((*value != *b"        ").then_some(*value)),
        Value::DateTime(value) => FileValue::DateTime(
            value
                .date
                .to_prg_bytes()
                .filter(|_| !value.date.is_blank())
                .map(|date| filesys::DateTime {
                    date,
                    seconds_since_midnight: value.seconds,
                }),
        ),
        Value::Number(value) => FileValue::Number(*value),
        Value::Logical(value) => FileValue::Logical(*value),
        Value::Currency(value) => FileValue::Currency(*value),
        Value::Binary(value) => FileValue::Blob(value.to_vec()),
        Value::Null => FileValue::Null(None),
        Value::Object(_) | Value::FormObject(..) | Value::Exception(_) => FileValue::Object(0),
        Value::Array(_) => FileValue::Unknown,
    }
}

fn from_file_value(value: FileValue) -> Value {
    match value {
        FileValue::Character(value) => character(value),
        FileValue::Date(value) => Value::Date(value.unwrap_or(*b"        ")),
        FileValue::Number(value) => Value::Number(value),
        FileValue::Integer(value) => Value::Number(f64::from(value)),
        FileValue::Logical(value) => Value::Logical(value),
        FileValue::Currency(value) => Value::Currency(value),
        FileValue::Blob(value) => Value::Binary(value.into()),
        _ => Value::Null,
    }
}

pub(super) fn character(text: impl Into<Arc<str>>) -> Value {
    Value::Character(text.into())
}

fn path_value(path: PathBuf) -> Value {
    character(path.to_string_lossy().into_owned())
}

fn memo_line_offset(arguments: &[StdVal], width: usize) -> usize {
    let [StdVal::Character(text), number, tail @ ..] = arguments else {
        return 0;
    };
    let integer = |argument: &StdVal| match argument {
        StdVal::Number(number) => (*number as i64).max(0) as usize,
        StdVal::Currency(amount) => (amount / 10_000).max(0) as usize,
        _ => 0,
    };
    let count = integer(number);
    let start = tail.first().map_or(0, integer);
    let byte_offset = |text: &str, characters| {
        text.char_indices()
            .nth(characters)
            .map_or(text.len(), |(offset, _)| offset)
    };
    let start_byte = byte_offset(text, start);
    let mut remaining = &text[start_byte..];
    for _ in 0..count {
        if remaining.is_empty() {
            break;
        }
        let limit = byte_offset(remaining, width);
        let next = if let Some(cr) = remaining[..limit].find('\r') {
            cr + 1 + usize::from(remaining[cr + 1..].starts_with('\n'))
        } else if let Some(tail) = remaining[limit..].strip_prefix('\r') {
            limit + 1 + usize::from(tail.starts_with('\n'))
        } else if limit == remaining.len() {
            limit
        } else if remaining[limit..].starts_with(' ') {
            limit + 1
        } else if let Some(space) = remaining[..limit].rfind(' ').filter(|&space| space != 0) {
            space + 1
        } else {
            limit
        };
        remaining = &remaining[next..];
    }
    text[..text.len() - remaining.len()].chars().count()
}

fn on_off(value: bool) -> &'static str {
    if value { "ON" } else { "OFF" }
}

pub(super) struct Args<'a> {
    pub(super) values: &'a [Value],
    pub(super) line: usize,
}

impl Args<'_> {
    pub(super) fn invalid(&self) -> Error {
        Error::new(self.line, "invalid function argument")
    }

    pub(super) fn text(&self, index: usize) -> Result<&str, Error> {
        match self.values.get(index) {
            Some(Value::Character(text)) => Ok(text),
            _ => Err(self.invalid()),
        }
    }

    fn bytes(&self, index: usize) -> Result<Vec<u8>, Error> {
        match self.values.get(index) {
            Some(Value::Binary(bytes)) => Ok(bytes.to_vec()),
            _ => encode_windows_1252(self.text(index)?).ok_or_else(|| self.invalid()),
        }
    }

    fn flag(&self, index: usize) -> Result<bool, Error> {
        match self.values.get(index) {
            Some(Value::Logical(flag)) => Ok(*flag),
            _ => Err(self.invalid()),
        }
    }

    pub(super) fn integer<T: TryFrom<i64>>(&self, index: usize) -> Result<T, Error> {
        match self.values.get(index) {
            Some(Value::Number(value))
                if value.fract() == 0.0 && (i64::MIN as f64..i64::MAX as f64).contains(value) =>
            {
                T::try_from(*value as i64).map_err(|_| self.invalid())
            }
            _ => Err(self.invalid()),
        }
    }

    pub(super) fn optional<T: TryFrom<i64>>(&self, index: usize) -> Result<Option<T>, Error> {
        self.values
            .get(index)
            .map(|_| self.integer(index))
            .transpose()
    }

    pub(super) fn area(&self, data: &super::State) -> Result<Option<u16>, Error> {
        self.area_at(data, 0)
    }

    fn area_at(&self, data: &super::State, index: usize) -> Result<Option<u16>, Error> {
        Ok(match self.values.get(index) {
            None => Some(data.active),
            Some(Value::Character(alias)) => data.alias_number(alias.trim_ascii()),
            Some(Value::Number(_)) => Some(self.integer(index)?),
            _ => return Err(self.invalid()),
        })
    }
}
