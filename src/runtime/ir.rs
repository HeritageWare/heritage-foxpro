//! Version 1 of the portable Heritage instruction format.
//!
//! The versioned wire tables assign opcodes in their declared order. Maps
//! have canonical key order. Loading reconstructs executable instructions;
//! diagnostic text is never passed to the PRG parser.

use std::collections::HashMap;
use std::sync::Arc;

use crate::data_session::EngineBehavior;

use super::stdlib::commands::{Pretext, TextOptions};
use super::stdlib::filesys::CastType;
use super::syntax::*;
use super::{Error, ProjectHost};

const MAGIC: &[u8; 8] = b"HWIR\x01\0\0\0";
const MAX_BYTES: usize = 16 * 1024 * 1024;
const MAX_DEPTH: usize = 320;

/// A compiled PRG module for Heritage Native Build.
pub struct HeritageIrV1 {
    pub(super) diagnostics: String,
    pub(super) program: Program,
}

impl HeritageIrV1 {
    /// Parse and lower a PRG, resolving active includes through the project host.
    pub fn compile(
        source: &str,
        name: &str,
        host: Option<&mut dyn ProjectHost>,
    ) -> Result<Self, Error> {
        let diagnostics = super::preprocessor::preprocess(source, name, host)
            .map_err(|error| error.with_program(name.to_owned()))?;
        let program = parse(&diagnostics).map_err(|error| error.with_program(name.to_owned()))?;
        Ok(Self {
            diagnostics,
            program,
        })
    }

    /// Serialize an instruction stream with a stable version and byte order.
    pub fn to_bytes(&self) -> Result<Vec<u8>, Error> {
        let mut bytes = MAGIC.to_vec();
        self.diagnostics.encode(&mut bytes)?;
        self.program.encode(&mut bytes)?;
        if bytes.len() > MAX_BYTES {
            return Err(invalid());
        }
        Ok(bytes)
    }

    /// Decode one complete module, rejecting unknown versions and malformed frames.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, Error> {
        let bytes = bytes
            .strip_prefix(MAGIC)
            .filter(|bytes| bytes.len() <= MAX_BYTES)
            .ok_or_else(|| Error::new(1, "invalid or unsupported Heritage IR version"))?;
        let mut input = Input { bytes, depth: 0 };
        let diagnostics = String::decode(&mut input)?;
        let program = Program::decode(&mut input)?;
        if !input.bytes.is_empty() {
            return Err(invalid());
        }
        Ok(Self {
            diagnostics,
            program,
        })
    }
}

fn invalid() -> Error {
    Error::new(1, "invalid Heritage IR instruction frame")
}

struct Input<'a> {
    bytes: &'a [u8],
    depth: usize,
}

impl<'a> Input<'a> {
    fn take(&mut self, count: usize) -> Result<&'a [u8], Error> {
        let (value, rest) = self.bytes.split_at_checked(count).ok_or_else(invalid)?;
        self.bytes = rest;
        Ok(value)
    }

    fn nested<T>(&mut self, f: impl FnOnce(&mut Self) -> Result<T, Error>) -> Result<T, Error> {
        if self.depth == MAX_DEPTH {
            return Err(invalid());
        }
        self.depth += 1;
        let value = f(self);
        self.depth -= 1;
        value
    }

    fn length(&mut self) -> Result<usize, Error> {
        let count = usize::decode(self)?;
        if count > self.bytes.len() || count > 1024 * 1024 {
            return Err(invalid());
        }
        Ok(count)
    }
}

trait Wire: Sized {
    fn encode(&self, output: &mut Vec<u8>) -> Result<(), Error>;
    fn decode(input: &mut Input<'_>) -> Result<Self, Error>;
}

macro_rules! integer {
    ($($type:ty),+ $(,)?) => {$(
        impl Wire for $type {
            fn encode(&self, out: &mut Vec<u8>) -> Result<(), Error> {
                out.extend(self.to_le_bytes());
                Ok(())
            }
            fn decode(input: &mut Input<'_>) -> Result<Self, Error> {
                Ok(Self::from_le_bytes(input.take(std::mem::size_of::<Self>())?
                    .try_into().expect("fixed width")))
            }
        }
    )+};
}

integer!(u8, u16, u32, u64);

impl Wire for usize {
    fn encode(&self, out: &mut Vec<u8>) -> Result<(), Error> {
        u32::try_from(*self).map_err(|_| invalid())?.encode(out)
    }

    fn decode(input: &mut Input<'_>) -> Result<Self, Error> {
        Ok(u32::decode(input)? as Self)
    }
}

impl Wire for bool {
    fn encode(&self, out: &mut Vec<u8>) -> Result<(), Error> {
        u8::from(*self).encode(out)
    }

    fn decode(input: &mut Input<'_>) -> Result<Self, Error> {
        match u8::decode(input)? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(invalid()),
        }
    }
}

impl Wire for String {
    fn encode(&self, out: &mut Vec<u8>) -> Result<(), Error> {
        self.len().encode(out)?;
        out.extend_from_slice(self.as_bytes());
        Ok(())
    }

    fn decode(input: &mut Input<'_>) -> Result<Self, Error> {
        let count = input.length()?;
        std::str::from_utf8(input.take(count)?)
            .map(str::to_owned)
            .map_err(|_| invalid())
    }
}

impl<T: Wire> Wire for Vec<T> {
    fn encode(&self, out: &mut Vec<u8>) -> Result<(), Error> {
        self.len().encode(out)?;
        for value in self {
            value.encode(out)?;
        }
        Ok(())
    }

    fn decode(input: &mut Input<'_>) -> Result<Self, Error> {
        let count = input.length()?;
        let mut values = Vec::with_capacity(count.min(1024));
        for _ in 0..count {
            values.push(T::decode(input)?);
        }
        Ok(values)
    }
}

impl<T: Wire> Wire for HashMap<String, T> {
    fn encode(&self, out: &mut Vec<u8>) -> Result<(), Error> {
        self.len().encode(out)?;
        let mut entries: Vec<_> = self.iter().collect();
        entries.sort_unstable_by_key(|(key, _)| *key);
        for (key, value) in entries {
            key.encode(out)?;
            value.encode(out)?;
        }
        Ok(())
    }

    fn decode(input: &mut Input<'_>) -> Result<Self, Error> {
        let count = input.length()?;
        let mut entries = HashMap::with_capacity(count.min(1024));
        for _ in 0..count {
            if entries
                .insert(String::decode(input)?, T::decode(input)?)
                .is_some()
            {
                return Err(invalid());
            }
        }
        Ok(entries)
    }
}

impl<T: Wire> Wire for Option<T> {
    fn encode(&self, out: &mut Vec<u8>) -> Result<(), Error> {
        self.is_some().encode(out)?;
        if let Some(value) = self {
            value.encode(out)?;
        }
        Ok(())
    }

    fn decode(input: &mut Input<'_>) -> Result<Self, Error> {
        bool::decode(input)?.then(|| T::decode(input)).transpose()
    }
}

impl<T: Wire, U: Wire> Wire for (T, U) {
    fn encode(&self, out: &mut Vec<u8>) -> Result<(), Error> {
        self.0.encode(out)?;
        self.1.encode(out)
    }
    fn decode(input: &mut Input<'_>) -> Result<Self, Error> {
        Ok((T::decode(input)?, U::decode(input)?))
    }
}

impl<T: Wire> Wire for Result<T, Error> {
    fn encode(&self, out: &mut Vec<u8>) -> Result<(), Error> {
        self.is_ok().encode(out)?;
        match self {
            Ok(value) => value.encode(out),
            Err(error) => {
                error.line().encode(out)?;
                error.message().to_owned().encode(out)?;
                error.code().encode(out)
            }
        }
    }
    fn decode(input: &mut Input<'_>) -> Result<Self, Error> {
        if bool::decode(input)? {
            return Ok(Ok(T::decode(input)?));
        }
        let line = usize::decode(input)?;
        let message = String::decode(input)?;
        Ok(Err(match Option::<u16>::decode(input)? {
            Some(code) => Error::vfp(line, code, message),
            None => Error::new(line, message),
        }))
    }
}

macro_rules! pointer {
    ($($ptr:ident),+ $(,)?) => {$(
        impl<T: Wire> Wire for $ptr<T> {
            fn encode(&self, out: &mut Vec<u8>) -> Result<(), Error> { (**self).encode(out) }
            fn decode(input: &mut Input<'_>) -> Result<Self, Error> {
                T::decode(input).map(Self::new)
            }
        }
    )+}
}

pointer!(Arc, Box);

impl Wire for Value {
    fn encode(&self, out: &mut Vec<u8>) -> Result<(), Error> {
        match self {
            Self::Character(value) => {
                0_u8.encode(out)?;
                value.to_string().encode(out)
            }
            Self::Number(value) => {
                1_u8.encode(out)?;
                value.to_bits().encode(out)
            }
            Self::Logical(value) => {
                2_u8.encode(out)?;
                value.encode(out)
            }
            Self::Null => 3_u8.encode(out),
            Self::Date(value) => {
                4_u8.encode(out)?;
                out.extend(value);
                Ok(())
            }
            _ => Err(invalid()),
        }
    }

    fn decode(input: &mut Input<'_>) -> Result<Self, Error> {
        Ok(match u8::decode(input)? {
            0 => Self::Character(String::decode(input)?.into()),
            1 => {
                let value = f64::from_bits(u64::decode(input)?);
                if !value.is_finite() {
                    return Err(invalid());
                }
                Self::Number(value)
            }
            2 => Self::Logical(bool::decode(input)?),
            3 => Self::Null,
            4 => Self::Date(input.take(8)?.try_into().expect("fixed date width")),
            _ => return Err(invalid()),
        })
    }
}

macro_rules! structure {
    ($type:ty { $($field:ident),+ $(,)? }) => {
        impl Wire for $type {
            fn encode(&self, out: &mut Vec<u8>) -> Result<(), Error> {
                $(self.$field.encode(out)?;)+
                Ok(())
            }
            fn decode(input: &mut Input<'_>) -> Result<Self, Error> {
                input.nested(|input| Ok(Self { $($field: Wire::decode(input)?),+ }))
            }
        }
    };
}

// Opcode values are part of the v1 file format. Keep them explicit.
macro_rules! opcodes {
    ($type:ty { $($tag:literal => $variant:ident $(($($arg:ident),+))? $({$($field:ident),+})?),+ $(,)? }) => {
        impl Wire for $type {
            fn encode(&self, out: &mut Vec<u8>) -> Result<(), Error> {
                match self {
                    $(Self::$variant $(($($arg),+))? $({$($field),+})? => {
                        ($tag as u8).encode(out)?;
                        $($($arg.encode(out)?;)+)?
                        $($($field.encode(out)?;)+)?
                    },)+
                }
                Ok(())
            }

            fn decode(input: &mut Input<'_>) -> Result<Self, Error> {
                input.nested(|input| Ok(match u8::decode(input)? {
                    $($tag => Self::$variant $(($(decode_argument!(input, $arg)?),+))?
                        $({$($field: Wire::decode(input)?),+})?,)+
                    _ => return Err(invalid()),
                }))
            }
        }
    };
}

macro_rules! decode_argument {
    ($input:ident, $arg:ident) => {
        Wire::decode($input)
    };
}

structure!(Statement { line, value });
structure!(Program {
    main,
    parameters,
    parameters_local,
    routines,
    classes
});
structure!(Expr { line, kind });
structure!(Class {
    line,
    parent,
    library,
    properties,
    children,
    methods
});
structure!(Property { path, value });
structure!(Child {
    name,
    class,
    initialize,
    properties,
    definition
});
structure!(Routine {
    line,
    parameters,
    body
});
structure!(ForLoop {
    counter,
    initial,
    limit,
    step,
    body
});
structure!(Catch {
    binding,
    condition,
    body
});
structure!(FieldDefinition {
    name,
    kind,
    width,
    decimals
});

structure!(Target { name, indices });
structure!(TextOptions {
    target,
    additive,
    merge,
    no_show,
    flags,
    pretext
});
impl Wire for StandardStatement {
    fn encode(&self, out: &mut Vec<u8>) -> Result<(), Error> {
        self.source.encode(out)
    }

    fn decode(input: &mut Input<'_>) -> Result<Self, Error> {
        let source = String::decode(input)?;
        let command = parse_standard_command(&source).map_err(|_| invalid())?;
        Ok(Self { source, command })
    }
}

opcodes!(ArrayScope { 0 => Existing, 1 => Local, 2 => Private, 3 => Public });
opcodes!(Pretext { 0 => Flags(flags), 1 => Prefix(prefix), 2 => Expression(source) });
opcodes!(CastType {
    0 => Character { width }, 1 => Numeric { width, decimals }, 2 => Integer,
    3 => Logical, 4 => Currency, 5 => Date, 6 => Blob,
});

opcodes!(ExprKind {
    0 => Literal(value), 1 => Variable(name), 2 => MemoryVariable(name), 3 => Macro(name),
    4 => Unary(op, arg), 5 => Binary(op, left, right), 6 => Call(function, args),
    7 => RoutineCall(name, args), 8 => Property(object, name), 9 => MemberCall(object, name, args),
    10 => Builtin(name, args), 11 => ArrayIndex(name, args), 12 => Cast(expr, kind), 13 => WithReceiver, 14 => Grouped(expr),
});
opcodes!(Argument { 0 => Value(expr), 1 => Reference(name, line) });
opcodes!(AreaSelector { 0 => Number(number), 1 => Alias(name) });
opcodes!(IndexTarget { 0 => File(name), 1 => Tag(name) });
opcodes!(EngineBehavior { 0 => V70, 1 => V80, 2 => V90 });
opcodes!(Op {
    0 => Add, 1 => Subtract, 2 => Multiply, 3 => Divide, 4 => Modulo, 5 => Power,
    6 => Contains, 7 => Equal, 8 => ExactEqual, 9 => NotEqual, 10 => Less, 11 => LessEqual,
    12 => Greater, 13 => GreaterEqual, 14 => Not, 15 => And, 16 => Or,
});
opcodes!(Function {
    0 => Len, 1 => Asc, 2 => Chr, 3 => Cpconvert, 4 => Upper, 5 => Lower, 6 => Alltrim,
    7 => Ltrim, 8 => Rtrim, 9 => Val, 10 => Isnull, 11 => Nvl, 12 => Iif, 13 => Abs,
    14 => Int, 15 => Empty, 16 => Type, 17 => EvalLiteral, 18 => Evaluate, 19 => Alias,
    20 => Used, 21 => SelectedArea, 22 => ErrorNumber, 23 => Message, 24 => LineNumber,
    25 => ProgramName, 26 => CreateObject, 27 => NewObject, 28 => DoDefault, 29 => File(function),
    30 => Table(function), 31 => Session(function),
});
opcodes!(FileFunction {
    0 => Open, 1 => Create, 2 => Read, 3 => Write, 4 => Seek, 5 => Close, 6 => Error,
});
opcodes!(TableFunction {
    0 => Reccount, 1 => Fcount, 2 => Cpdbf, 3 => Recno, 4 => Deleted, 5 => Eof, 6 => Bof, 7 => Found,
});
opcodes!(SessionFunction {
    0 => Dbc, 1 => TxnLevel, 2 => CursorSetProp, 3 => CursorGetProp,
    4 => GetFldState, 5 => OldVal, 6 => TableUpdate, 7 => TableRevert,
});
opcodes!(Transaction { 0 => Begin, 1 => End, 2 => Rollback });
opcodes!(Mutation {
    0 => Insert(columns, values), 1 => Update(fields, condition),
    2 => Delete(condition), 3 => AddColumn(field),
});
opcodes!(Command {
    0 => Local(names), 1 => Store(names, expr), 2 => SetProperty(object, name, expr),
    3 => CallMember(object, name, args), 4 => Evaluate(expr), 5 => Print(newline, args),
    6 => If(expr, yes, no), 7 => While(expr, body), 8 => For(spec), 9 => Case(arms, otherwise),
    10 => Loop, 11 => Exit, 12 => Return(expr), 13 => Raise(expr, detail), 14 => OnError(handler),
    15 => Retry, 16 => Try { body, catches, finally }, 17 => Throw(expr), 18 => Exact(on),
    19 => Deleted(on), 20 => EngineBehavior(behavior), 21 => CreateTable(path, fields),
    22 => AppendBlank, 23 => Replace(fields, condition), 24 => Mark(deleted, condition), 25 => Pack,
    26 => Index(expr, source, target), 27 => SetOrder(name), 28 => Seek(expr), 29 => Sql(source),
    30 => Dynamic(source), 31 => Count(name), 32 => GoTop, 33 => GoBottom, 34 => GoRecord(expr),
    35 => Skip(expr), 36 => Use { path, area, alias, noupdate }, 37 => SelectArea(area),
    38 => SelectAlias(expr), 39 => CallRoutine(name, args), 40 => Launch { form, path, arguments },
    41 => ReadEvents, 42 => ClearEvents, 43 => MultiLocks(on),
    44 => Transaction(action), 45 => OpenDatabase(path), 46 => SetDatabase(name),
    47 => CloseDatabases, 48 => Mutation(table, mutation), 49 => Report(name, output, preview),
    50 => StoreTargets(targets, expr), 51 => Dimension(scope, targets), 52 => Standard(command),
    53 => Scan(scope, body), 54 => Text(options, body), 55 => With(expr, body),
    56 => ForEach(name, collection, body),
    57 => CreateDatabase(name),
});

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;
    use crate::data_session::DataSession;
    use crate::prg::{ProjectCommand, run, run_compiled_startup};

    struct NoAssets;

    impl ProjectHost for NoAssets {
        fn execute(&mut self, _: ProjectCommand<'_>, _: &mut dyn Write) -> Result<(), String> {
            Err("no project assets".into())
        }
    }

    #[test]
    fn compiled_wire_is_deterministic_and_executes_routines_and_objects() {
        let source = r#"
#DEFINE DEFAULT 3
LOCAL score
score = twice(DEFAULT)
DO tweak WITH score
? score, EVALUATE("score + 2")
o = CREATEOBJECT("counter")
? o.Next()
RETURN
PROCEDURE tweak(n)
n = n + 1
ENDPROC
FUNCTION twice(n)
RETURN n * 2
ENDFUNC
DEFINE CLASS counter AS Custom
    n = 10
    PROCEDURE Next
        THIS.n = THIS.n + 1
        RETURN THIS.n
    ENDPROC
ENDDEFINE
"#;
        let compiled = HeritageIrV1::compile(source, "main.prg", None).unwrap();
        let bytes = compiled.to_bytes().unwrap();
        assert_eq!(
            bytes,
            HeritageIrV1::compile(source, "main.prg", None)
                .unwrap()
                .to_bytes()
                .unwrap()
        );

        let mut loaded = HeritageIrV1::from_bytes(&bytes).unwrap();
        assert_eq!(bytes, loaded.to_bytes().unwrap());
        loaded.diagnostics = "intentionally invalid PRG diagnostic text".into();
        let mut compiled_output = Vec::new();
        run_compiled_startup(
            &loaded,
            "main.prg",
            &mut NoAssets,
            &mut compiled_output,
            DataSession::default(),
        )
        .unwrap();
        let mut source_output = Vec::new();
        run(source, &mut source_output).unwrap();
        assert_eq!(source_output, b"\r\n7 9\r\n11");
        assert_eq!(compiled_output, source_output);
    }

    #[test]
    fn rejects_unknown_versions_truncated_frames_and_trailing_bytes() {
        let bytes = HeritageIrV1::compile("? 42", "sample.prg", None)
            .unwrap()
            .to_bytes()
            .unwrap();
        for length in 0..bytes.len() {
            assert!(
                HeritageIrV1::from_bytes(&bytes[..length]).is_err(),
                "{length}"
            );
        }
        let mut unknown = bytes.clone();
        unknown[4] += 1;
        assert!(HeritageIrV1::from_bytes(&unknown).is_err());
        let mut trailing = bytes;
        trailing.push(0);
        assert!(HeritageIrV1::from_bytes(&trailing).is_err());
    }
}
