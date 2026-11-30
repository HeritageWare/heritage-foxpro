//! A bounded, independent subset of Visual FoxPro 9.0 SP2 PRG source.
//!
//! Supports memory variables and arrays, expression output, control blocks,
//! and scalar standard-library functions. Procedures and functions support
//! parameters, LOCAL scopes and nested calls. A caller can supply a
//! read-only work area for metadata, record counts, and relative navigation.
//! Source character literals
//! and identifiers are ASCII. Numeric expressions use finite f64 values and
//! the writer receives Rust's decimal rendering, without Visual FoxPro's
//! display-width and decimal settings. Language behavior is specification-derived
//! from the [VFP 9 SP2 Help] and the [Hacker's Guide to Visual FoxPro], with
//! synthetic tests.
//!
//! A project host may provide bounded DO, DO FORM, READ EVENTS, text
//! includes and scoped table access. A data session shares SET DELETED and
//! SET ENGINEBEHAVIOR across work areas and retains each record pointer.
//! Scoped PRGs can edit supported free tables, use indexes and materialize
//! SELECT results. The preprocessor and dynamic expressions are bounded.
//! Array declarations support LOCAL, PRIVATE and PUBLIC scope. A session
//! retains SET options, along with procedure and class libraries it has loaded.
//!
//! A routine accepts untyped signature parameters or a leading [LPARAMETERS]
//! declaration. Missing parameters default to false. Routine expressions pass
//! scalars by value unless SET UDFPARMS TO REFERENCE applies to a bare variable.
//! [DO] WITH passes bare memory variables by reference and expressions,
//! including parenthesized variables, by value. An explicit `@` binds a
//! memory variable by reference. Low-level file functions
//! require an explicitly supplied file directory.
//! FOR accepts a scalar counter and a nonzero numeric STEP. Its bounds and
//! increment are evaluated once. ENDFOR and NEXT both terminate the loop.
//! [ASC] and [CHR] use the runtime's Windows-1252 byte projection. ASC
//! requires a first character, and CHR accepts integer byte values.
//! [CPCONVERT] supports exact CP437, CP850, and Windows-1252 conversion.
//! Unsupported pages and bytes without an exact mapping report errors.
//!
//! [VFP 9 SP2 Help]: https://www.vfphelp.com/vfp9/index.htm
//! [Hacker's Guide to Visual FoxPro]: https://hackfox.github.io/section4/s4g038.html
//! [LPARAMETERS]: https://www.vfphelp.com/vfp9/_5wn12pdvw.htm
//! [DO]: https://www.vfphelp.com/vfp9/_5wn12pdii.htm
//! [ASC]: https://www.vfphelp.com/vfp9/_5wn12pph7.htm
//! [CHR]: https://www.vfphelp.com/vfp9/_5wn12ppum.htm
//! [CPCONVERT]: https://www.vfphelp.com/vfp9/_5wn12ppyw.htm

use std::cell::{Cell, RefCell};
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, OnceLock};

use super::data_session::{MAX_TABLE_INPUT_BYTES, State, WorkArea, file_alias};
use crate::data_session::{DataSession, WorkAreaInfo};
use crate::dbf::Table;
use crate::text::{CodePage, decode_windows_1252, encode_windows_1252};

mod browse;
mod data_commands;
#[cfg(test)]
mod data_tests;
pub mod debugger;
mod report;
mod session_commands;
pub(crate) mod sql_mutation;
pub use report::{ReportPreview, render_report};
mod diagnostic;
mod dynamic;
mod file_io;
mod form_method;
mod handlers;
mod indexing;
#[path = "../ir.rs"]
pub mod ir;
mod objects;
mod preprocessor;
mod standard_commands;
mod standard_functions;
#[cfg(test)]
mod standard_tests;
pub mod stdlib;
mod syntax;

use data_commands::{Edit, ScanRow, date_literal};
use diagnostic::{
    ALIAS_NOT_FOUND, DATA_TYPE_MISMATCH, DIVIDE_BY_ZERO, NO_OPEN_TABLE, USER_ERROR,
    VARIABLE_NOT_FOUND,
};
pub(super) use diagnostic::{BEGINNING_OF_FILE, END_OF_FILE, RECORD_OUT_OF_RANGE};
pub use diagnostic::{
    ERROR_INDEX_URL, Error, ErrorKind, ErrorReference, error_catalog, error_reference,
};
use file_io::FileIo;
use form_method::FormContext;
pub use form_method::{
    FormErrorEvent, FormHost, FormMethod, FormMethodSession, FormObject, FormProperty,
    FormReference, FormValue,
};
use handlers::Handlers;
use ir::HeritageIrV1;
pub use objects::ClassLibrary;
use objects::{MethodContext, Objects};

use syntax::{
    AreaSelector, Argument, Command, Expr, ExprKind, ForLoop, Function, Op, Routine, Statement,
    TableFunction, Value, numeric_prefix,
};

const MAX_STEPS: usize = 100_000;
const MAX_CALL_DEPTH: usize = 24;
const MAX_EXECUTION_NESTING: usize = 192;
const MAX_STRING_WORK_BYTES: usize = 8 * 1024 * 1024;

/// Parses and runs a single PRG, writing the results of ? and ?? to `output`.
///
/// The entire program is parsed before execution. A runtime error can leave
/// partial output. The writer remains owned by the caller.
pub fn run(source: &str, output: &mut impl Write) -> Result<(), Error> {
    CommandSession::default().execute(source, output)
}

/// Runs a PRG with the supplied table in its current work area.
///
/// Each run starts with `SET DELETED OFF`. `RECCOUNT()` counts physical
/// records, `FCOUNT()` counts user fields, and `CPDBF()` returns the numeric
/// code page or 0 when the mark is absent or unrecognized. `COUNT TO` stores a
/// count across the whole table, with deletion visibility applied and talk
/// output disabled, and leaves the record pointer at EOF.
///
/// Navigation starts at the first physical record. `GO TOP` and `GO BOTTOM`
/// select the first and last visible records in physical order. `SKIP`
/// accepts a numeric expression for a signed relative offset in visible
/// records, defaulting to one. Fractional offsets truncate toward zero.
/// Both a zero offset and changing `SET DELETED` preserve the cursor state.
/// If no visible record is found, `EOF()` is true, `RECNO()` is one past the
/// physical record count (1 for an empty table), and `DELETED()` is false.
/// `BOF()` is true for a physically empty table, after moving backward past
/// the first visible record, or after `GO BOTTOM` finds no visible record.
/// Positive offsets at EOF and negative offsets at BOF report execution errors.
pub fn run_with_table(
    source: &str,
    table: &Table<'_>,
    output: &mut impl Write,
) -> Result<(), Error> {
    let mut session = CommandSession::default();
    session
        .data
        .lock()
        .areas
        .insert(1, WorkArea::new(None, table.to_owned_table(), false));
    session.execute(source, output)
}

/// Operations that require a project workspace rather than a standalone PRG.
#[derive(Debug, PartialEq, Eq)]
pub enum ProjectCommand<'a> {
    Do(&'a str),
    DoForm(&'a str),
    ReadEvents,
    ClearEvents,
}

/// A scoped PRG resolved by a project host.
pub struct ProjectSource {
    pub name: String,
    pub source: String,
}

/// The host resolves project-relative paths and supplies the form event loop.
pub trait ProjectHost {
    fn execute(
        &mut self,
        command: ProjectCommand<'_>,
        output: &mut dyn Write,
    ) -> Result<(), String>;

    /// Runs a project command and preserves diagnostics from nested programs.
    fn execute_with_diagnostic(
        &mut self,
        command: ProjectCommand<'_>,
        output: &mut dyn Write,
        line: usize,
    ) -> Result<(), Error> {
        self.execute(command, output)
            .map_err(|error| Error::host(line, error))
    }

    /// Open a PRG for execution in the current runtime and error-handler scope.
    /// Returning a source must be paired with a call to `leave_program`.
    fn enter_program(
        &mut self,
        _target: &str,
        _line: usize,
    ) -> Result<Option<ProjectSource>, Error> {
        Ok(None)
    }

    /// Open a PRG relative to the executing source when the host tracks source paths.
    fn enter_program_from(
        &mut self,
        target: &str,
        _source: &str,
        line: usize,
    ) -> Result<Option<ProjectSource>, Error> {
        self.enter_program(target, line)
    }

    /// Open a compiled module in the current runtime and error-handler scope.
    /// A returned module must be paired with a call to `leave_program`.
    fn enter_compiled_program_from(
        &mut self,
        _target: &str,
        _source: &str,
        _line: usize,
    ) -> Result<Option<(String, HeritageIrV1)>, Error> {
        Ok(None)
    }

    /// Restore the calling program's workspace location.
    fn leave_program(&mut self) {}

    /// Open a form, allowing the host to suspend the caller for a modal session.
    fn open_form(
        &mut self,
        target: &str,
        _state: &mut ProceduralState,
        output: &mut dyn Write,
        line: usize,
    ) -> Result<(), Error> {
        self.execute_with_diagnostic(ProjectCommand::DoForm(target), output, line)
    }

    /// Pump events while the calling PRG is suspended, then return its updated state.
    fn read_events(
        &mut self,
        _state: &mut ProceduralState,
        output: &mut dyn Write,
        line: usize,
    ) -> Result<(), Error> {
        self.execute_with_diagnostic(ProjectCommand::ReadEvents, output, line)
    }

    /// Read the bounded contents of a DBF resolved within the host's workspace.
    fn read_table(&mut self, _path: &str) -> Result<Vec<u8>, String> {
        Err("opening a table requires a scoped table loader".into())
    }

    /// Read a table relative to the executing source when available.
    fn read_table_from(&mut self, path: &str, _source: &str) -> Result<Vec<u8>, String> {
        self.read_table(path)
    }

    /// Read a PRG or visual class library from the scoped workspace.
    fn read_class_library(&mut self, _path: &str, _source: &str) -> Result<ClassLibrary, String> {
        Err("opening a class library requires a scoped workspace".into())
    }

    /// Read a text include relative to its declaring PRG or include file.
    fn read_include(&mut self, _name: &str, _source: &str) -> Result<ProjectSource, String> {
        Err("#INCLUDE requires a scoped project workspace".into())
    }

    /// Directory authorized for standard-library file access.
    fn file_workspace(&self) -> Option<&Path> {
        None
    }

    /// Resolve a table or index within a workspace that allows data commands.
    fn data_path(
        &mut self,
        _name: &str,
        _extension: &str,
        _source: &str,
        _create: bool,
    ) -> Result<Option<PathBuf>, String> {
        Ok(None)
    }

    /// Return table bytes and their display path within the host's workspace.
    fn read_table_asset(&mut self, path: &str, source: &str) -> Result<(String, Vec<u8>), String> {
        self.read_table_from(path, source)
            .map(|bytes| (path.to_owned(), bytes))
    }
}

/// Run a program with project commands enabled and a fresh memory scope.
pub fn run_in_project(
    source: &str,
    host: &mut dyn ProjectHost,
    output: &mut dyn Write,
) -> Result<(), Error> {
    run_named_project(source, "", host, output)
}

/// Run a project entry PRG with a workspace-relative name for diagnostics.
pub fn run_named_project(
    source: &str,
    name: &str,
    host: &mut dyn ProjectHost,
    output: &mut dyn Write,
) -> Result<(), Error> {
    run_project_startup(source, name, host, output).map(drop)
}

/// Run project startup and return the procedural handler state for its event loop.
pub fn run_project_startup(
    source: &str,
    name: &str,
    host: &mut dyn ProjectHost,
    output: &mut dyn Write,
) -> Result<ProceduralState, Error> {
    run_project_startup_in_session(source, name, host, output, DataSession::default())
}

/// Run project startup with an existing data session.
pub fn run_project_startup_in_session(
    source: &str,
    name: &str,
    host: &mut dyn ProjectHost,
    output: &mut dyn Write,
    data: DataSession,
) -> Result<ProceduralState, Error> {
    let mut session = CommandSession {
        program_name: name.into(),
        data,
        ..CommandSession::default()
    };
    session
        .run_program(source, Some(host), None, output)
        .map_err(Error::into_unhandled)?;
    Ok(session.into_procedural())
}

/// Execute an already lowered module with the same project runtime as PRG source.
pub fn run_compiled_startup(
    ir: &HeritageIrV1,
    name: &str,
    host: &mut dyn ProjectHost,
    output: &mut dyn Write,
    data: DataSession,
) -> Result<ProceduralState, Error> {
    let mut session = CommandSession {
        program_name: name.into(),
        data,
        ..CommandSession::default()
    };
    session
        .run_parsed(&ir.diagnostics, &ir.program, Some(host), None, output, None)
        .map_err(Error::into_unhandled)?;
    Ok(session.into_procedural())
}

/// Runs a project call and preserves structured errors for the caller's handlers.
///
/// Use [run_in_project] at the outermost project boundary.
pub fn run_project_call(
    source: &str,
    host: &mut dyn ProjectHost,
    output: &mut dyn Write,
) -> Result<(), Error> {
    CommandSession::default().run_program(source, Some(host), None, output)
}

/// Runs a PRG with low-level file functions scoped to an explicitly supplied directory.
pub fn run_with_files(source: &str, root: &Path, output: &mut impl Write) -> Result<(), Error> {
    let files = FileIo::new(root).map_err(|error| Error::host(1, error.to_string()))?;
    CommandSession::default()
        .run_program(source, None, Some(files), output)
        .map_err(Error::into_unhandled)
}

/// Procedural diagnostics shared by startup code and a form's event loop.
#[derive(Clone, Default)]
pub struct ProceduralState {
    on_error: Option<handlers::RegisteredHandler>,
    last_message: Option<Arc<str>>,
    inherited: HashMap<String, Value>,
    startup_work_left: Option<usize>,
    objects: Objects,
    standard: standard_functions::StandardState,
    data: DataSession,
}

impl ProceduralState {
    pub fn with_data_session(data: DataSession) -> Self {
        Self {
            data,
            ..Self::default()
        }
    }

    pub fn data_session(&self) -> DataSession {
        self.data.clone()
    }
}

/// A bounded Command Window data session. Memory variables, arrays and SET
/// options persist between commands. Each command has a fresh step budget.
pub struct CommandSession {
    data: DataSession,
    variables: HashMap<String, Variable>,
    string_work_left: usize,
    procedural: ProceduralState,
    program_name: Arc<str>,
    argument_count: usize,
}

impl Default for CommandSession {
    fn default() -> Self {
        Self {
            data: DataSession::default(),
            variables: HashMap::new(),
            string_work_left: MAX_STRING_WORK_BYTES,
            procedural: ProceduralState::default(),
            program_name: Arc::from(""),
            argument_count: 0,
        }
    }
}

impl CommandSession {
    pub fn execute(&mut self, source: &str, output: &mut impl Write) -> Result<(), Error> {
        self.run_program(source, None, None, output)
            .map_err(Error::into_unhandled)
    }

    /// Execute a command using a scoped project host for table access.
    pub fn execute_with_host(
        &mut self,
        source: &str,
        host: &mut dyn ProjectHost,
        output: &mut impl Write,
    ) -> Result<(), Error> {
        self.run_program(source, Some(host), None, output)
            .map_err(Error::into_unhandled)
    }

    /// Use the same data session as another runtime entry point.
    pub fn with_data_session(data: DataSession) -> Self {
        Self {
            data,
            ..Self::default()
        }
    }

    /// Share this Command Window's work areas and data settings.
    pub fn data_session(&self) -> DataSession {
        self.data.clone()
    }

    /// Snapshot the selected work area and descriptors of open tables.
    pub fn open_work_areas(&self) -> Vec<WorkAreaInfo> {
        self.data.open_work_areas()
    }

    fn into_procedural(mut self) -> ProceduralState {
        self.procedural.inherited = self
            .variables
            .into_iter()
            .filter(|(_, variable)| !variable.local && variable.is_defined())
            .map(|(name, variable)| (name, variable.value.borrow().clone()))
            .collect();
        self.procedural.startup_work_left = Some(self.string_work_left);
        self.procedural.data = self.data;
        self.procedural
    }

    fn run_program<'run>(
        &mut self,
        source: &str,
        host: Option<&'run mut dyn ProjectHost>,
        files: Option<FileIo>,
        output: &'run mut dyn Write,
    ) -> Result<(), Error> {
        let mut host = host;
        let expanded = match &mut host {
            Some(host) => preprocessor::preprocess(source, &self.program_name, Some(&mut **host))?,
            None => preprocessor::preprocess(source, &self.program_name, None)?,
        };
        let external = self.data.database().is_some()
            || !self.procedural.standard.procedures.is_empty()
            || !self.procedural.standard.dll_stubs.is_empty();
        let program = syntax::parse_for_session(&expanded, external)?;
        self.run_parsed(&expanded, &program, host, files, output, None)
            .map(drop)
    }

    fn run_parsed(
        &mut self,
        source: &str,
        program: &syntax::Program,
        host: Option<&mut dyn ProjectHost>,
        files: Option<FileIo>,
        output: &mut dyn Write,
        form_method: Option<FormContext<'_>>,
    ) -> Result<Value, Error> {
        self.with_runtime(
            source,
            program,
            host,
            files,
            output,
            form_method,
            |runtime| {
                runtime.block(&program.main).and_then(|flow| match flow {
                    Flow::Return(value) => Ok(value),
                    Flow::Next => Ok(Value::Logical(true)),
                    Flow::Loop | Flow::Exit => Err(Error::new(1, "loop control outside a loop")),
                })
            },
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn with_runtime<T>(
        &mut self,
        source: &str,
        program: &syntax::Program,
        host: Option<&mut dyn ProjectHost>,
        files: Option<FileIo>,
        output: &mut dyn Write,
        form_method: Option<FormContext<'_>>,
        execute: impl FnOnce(&mut Runtime<'_, '_, '_>) -> Result<T, Error>,
    ) -> Result<T, Error> {
        let suppress_on_error = form_method
            .as_ref()
            .is_some_and(|form| form.suppress_on_error);
        let frame = Arc::new(ProgramFrame {
            form_method: form_method.is_some(),
            ..ProgramFrame::new(
                source,
                Arc::clone(&self.program_name),
                program.routines.clone(),
            )
        });
        self.procedural
            .objects
            .register(&frame, program.classes.clone(), true, 1)?;
        let mut runtime = Runtime {
            output,
            host,
            files,
            file_handles: HashSet::new(),
            execution_stack: vec![(Arc::clone(&self.program_name), Arc::clone(&frame))],
            program: frame,
            objects: std::mem::take(&mut self.procedural.objects),
            object_method: None,
            procedure: Arc::clone(&self.program_name),
            procedure_line: 0,
            argument_count: self.argument_count,
            handlers: Handlers::new(
                self.procedural.on_error.take(),
                self.procedural.last_message.take(),
            ),
            form_method,
            suppress_on_error,
            variables: std::mem::take(&mut self.variables),
            inherited: std::mem::take(&mut self.procedural.inherited)
                .into_iter()
                .map(|(name, value)| (name, Variable::new(false, value)))
                .collect(),
            callers: Vec::new(),
            data: self.data.clone(),
            exact: self.procedural.standard.settings.exact,
            standard: std::mem::take(&mut self.procedural.standard),
            with_receivers: Vec::new(),
            transfer_row: None,
            steps_left: MAX_STEPS,
            nesting: 0,
            scan: None,
            debug: None,
            string_work_left: self.string_work_left,
        };
        for name in &program.parameters {
            runtime
                .variables
                .entry(name.clone())
                .or_insert_with(|| Variable::new(program.parameters_local, Value::Logical(false)));
        }
        let result = execute(&mut runtime);
        self.variables = runtime.variables;
        self.procedural.inherited = runtime
            .inherited
            .into_iter()
            .map(|(name, variable)| (name, variable.value.borrow().clone()))
            .collect();
        runtime.standard.settings.exact = runtime.exact;
        self.procedural.standard = runtime.standard;
        self.string_work_left = runtime.string_work_left;
        self.procedural.on_error = runtime.handlers.on_error;
        self.procedural.last_message = runtime.handlers.last_message;
        self.procedural.objects = runtime.objects;
        result
    }
}

struct Variable {
    local: bool,
    reservation: Option<Cell<bool>>,
    value: Rc<RefCell<Value>>,
}

impl Variable {
    fn new(local: bool, value: Value) -> Self {
        Self {
            local,
            reservation: None,
            value: Rc::new(RefCell::new(value)),
        }
    }
    fn is_defined(&self) -> bool {
        !self.reservation.as_ref().is_some_and(Cell::get)
    }
}

struct ProgramFrame {
    name: Arc<str>,
    source: Arc<str>,
    source_offsets: OnceLock<Vec<usize>>,
    routines: HashMap<String, Arc<Routine>>,
    form_method: bool,
}

impl ProgramFrame {
    fn new(
        source: impl Into<Arc<str>>,
        name: Arc<str>,
        routines: HashMap<String, Arc<Routine>>,
    ) -> Self {
        Self {
            name,
            source: source.into(),
            source_offsets: OnceLock::new(),
            routines,
            form_method: false,
        }
    }

    fn line_contents(&self, line: usize) -> Option<Arc<str>> {
        let offsets = self.source_offsets.get_or_init(|| {
            let mut starts = vec![0];
            let mut bytes = self.source.bytes().enumerate().peekable();
            while let Some((index, byte)) = bytes.next() {
                match byte {
                    b'\r' if bytes.peek().is_some_and(|(_, next)| *next == b'\n') => {}
                    b'\r' | b'\n' => starts.push(index + 1),
                    _ => {}
                }
            }
            starts
        });
        let index = line.checked_sub(1)?;
        let start = *offsets.get(index)?;
        let end = offsets.get(index + 1).copied().unwrap_or(self.source.len());
        let text = self.source.get(start..end)?.trim_end_matches(['\r', '\n']);
        (text.len() <= 4096).then(|| Arc::from(text))
    }
}

struct Runtime<'out, 'host, 'form> {
    output: &'out mut dyn Write,
    host: Option<&'host mut dyn ProjectHost>,
    files: Option<FileIo>,
    variables: HashMap<String, Variable>,
    inherited: HashMap<String, Variable>,
    file_handles: HashSet<i64>,
    callers: Vec<HashMap<String, Variable>>,
    execution_stack: Vec<(Arc<str>, Arc<ProgramFrame>)>,
    program: Arc<ProgramFrame>,
    objects: Objects,
    object_method: Option<MethodContext>,
    procedure: Arc<str>,
    procedure_line: usize,
    argument_count: usize,
    handlers: Handlers,
    form_method: Option<FormContext<'form>>,
    suppress_on_error: bool,
    data: DataSession,
    exact: bool,
    standard: standard_functions::StandardState,
    with_receivers: Vec<Value>,
    transfer_row: Option<HashMap<String, Value>>,
    steps_left: usize,
    nesting: usize,
    string_work_left: usize,
    scan: Option<ScanRow>,
    debug: Option<debugger::Control>,
}

fn is_form_collection(name: &str) -> bool {
    matches!(name, "PAGES" | "COLUMNS" | "CONTROLS" | "BUTTONS")
}

fn windows_drive_tail(path: &str) -> Option<&str> {
    match path.as_bytes() {
        [b'A'..=b'Z' | b'a'..=b'z', b':', b'/' | b'\\', ..] => Some(&path[3..]),
        [b'A'..=b'Z' | b'a'..=b'z', b':'] => Some(""),
        _ => None,
    }
}

enum Flow {
    Next,
    Loop,
    Exit,
    Return(Value),
}

impl<'form> Runtime<'_, '_, 'form> {
    fn work_area<'a>(
        data: &'a mut State,
        line: usize,
        operation: &str,
    ) -> Result<&'a mut WorkArea, Error> {
        data.areas.get_mut(&data.active).ok_or_else(|| {
            let message = format!("{operation} requires an open table in the current work area");
            if matches!(operation, "GO TOP" | "GO BOTTOM" | "GO" | "SKIP") {
                Error::vfp(line, NO_OPEN_TABLE, message)
            } else {
                Error::new(line, message)
            }
        })
    }

    fn area_number(data: &State, area: &AreaSelector, line: usize) -> Result<u16, Error> {
        match area {
            AreaSelector::Number(0) => Ok(data.free_number()),
            AreaSelector::Number(number) => Ok(*number),
            AreaSelector::Alias(alias) => data
                .alias_number(alias)
                .or_else(|| match alias.as_bytes() {
                    [letter @ b'A'..=b'J'] => Some(u16::from(letter - b'A') + 1),
                    _ => None,
                })
                .ok_or_else(|| {
                    Error::vfp(
                        line,
                        ALIAS_NOT_FOUND,
                        format!("unknown table alias {alias}"),
                    )
                }),
        }
    }

    pub(super) fn use_table(
        &mut self,
        path: Option<&Expr>,
        area: Option<&AreaSelector>,
        alias: Option<&str>,
        options: &syntax::UseOptions,
        line: usize,
    ) -> Result<(), Error> {
        if self.scan.is_some() {
            return Err(Error::new(
                line,
                "a record expression cannot open or close a table",
            ));
        }
        let number = {
            let data = self.data.lock();
            area.map_or(Ok(data.active), |area| Self::area_number(&data, area, line))?
        };
        if number != 0 {
            self.flush_row(number, line)?;
            let mut data = self.data.lock();
            if data
                .areas
                .get(&number)
                .is_some_and(|area| area.buffered.is_some())
            {
                return Err(Error::new(line, "work area has pending buffered edits"));
            }
            if path.is_none() {
                data.areas.remove(&number);
                return Ok(());
            }
        }
        let Some(path) = path else {
            return Ok(());
        };
        let Value::Character(path) = self.eval(path)? else {
            return Err(Error::new(line, "USE file name must be character data"));
        };
        let default_alias = file_alias(path.rsplit('!').next().unwrap_or(&path));
        let data_commands::TablePath {
            database,
            file: disk_path,
        } = self.table_path(&path, line)?;
        let pending = disk_path
            .as_ref()
            .and_then(|path| self.data.lock().pending_disk(path));
        let (path, bytes) = if let Some(disk) = &pending {
            (path.to_string(), disk.bytes.to_vec())
        } else if let Some(disk_path) = disk_path.as_ref().filter(|_| database.is_some()) {
            let bytes = super::data_session::storage::read(disk_path)
                .map_err(|message| Error::new(line, message))?;
            (path.to_string(), bytes)
        } else if let Some(host) = self.host.as_deref_mut() {
            host.read_table_asset(&path, &self.program.name)
                .map_err(|message| Error::new(line, message))?
        } else if let Some(disk_path) = &disk_path {
            let bytes = super::data_session::storage::read(disk_path)
                .map_err(|message| Error::new(line, message))?;
            (path.to_string(), bytes)
        } else {
            return Err(Error::new(
                line,
                "opening a table requires a scoped table loader",
            ));
        };
        if bytes.len() > MAX_TABLE_INPUT_BYTES {
            return Err(Error::new(line, "table input limit exceeded"));
        }
        let table = Table::parse(&bytes)
            .map_err(|error| Error::new(line, format!("invalid DBF: {error}")))?
            .into_owned();
        let disk = match pending {
            Some(disk) => Some(super::data_session::storage::DiskTable {
                writable: !options.noupdate,
                ..disk
            }),
            None => disk_path
                .map(|path| {
                    super::data_session::storage::DiskTable::open(path, bytes, !options.noupdate)
                })
                .transpose()
                .map_err(|message| Error::new(line, message))?,
        };
        let number = {
            let data = self.data.lock();
            if matches!(area, Some(AreaSelector::Number(0))) {
                data.free_number()
            } else {
                number
            }
        };
        let mut image = WorkArea::new(
            Some(alias.unwrap_or(&default_alias).to_owned()),
            table.clone(),
            self.data.deleted(),
        );
        image.disk = disk.clone();
        let image = Arc::new(image);
        let indexes = self.open_indexes(number, Arc::clone(&image), line)?;
        let cached_indexes = disk.as_ref().and_then(|disk| {
            let data = self.data.lock();
            data.areas
                .values()
                .find(|area| {
                    area.disk
                        .as_ref()
                        .is_some_and(|open| open.path == disk.path && open.bytes == disk.bytes)
                })
                .map(|area| Arc::clone(&area.indexes))
        });
        let indexes = cached_indexes.unwrap_or(indexes);
        let (indexes, order, descending) = match &options.order {
            Some(spec) if let Some(name) = &spec.name => {
                let (indexes, order) =
                    self.resolve_order(number, image, indexes, name, spec.file.as_deref(), line)?;
                (indexes, Some(order), spec.descending)
            }
            _ => (indexes, None, false),
        };
        let mut data = self.data.lock();
        let alias = alias.map(str::to_owned).unwrap_or_else(|| {
            if options.again
                && data
                    .alias_number(&default_alias)
                    .is_some_and(|open| open != number)
            {
                let mut suffix = u32::from(number);
                loop {
                    let candidate = match suffix {
                        1..=10 => char::from(b'A' + suffix as u8 - 1).to_string(),
                        _ => format!("W{suffix}"),
                    };
                    if data
                        .alias_number(&candidate)
                        .is_none_or(|open| open == number)
                    {
                        break candidate;
                    }
                    suffix += 1;
                }
            } else {
                default_alias
            }
        });
        data.insert(number, Some(alias), table, Some(path))
            .map_err(|message| Error::new(line, message))?;
        let opened = data.areas.get_mut(&number).expect("open table");
        opened.disk = disk;
        opened.database = database;
        opened.indexes = indexes;
        opened.order = order.clone();
        if descending && order.is_some() {
            self.standard.area_options.insert(
                number,
                standard_functions::AreaOptions {
                    open_order: opened.open_order,
                    descending_order: order,
                    ..Default::default()
                },
            );
        } else {
            self.standard.area_options.remove(&number);
        }
        Ok(())
    }

    fn variable(&self, name: &str) -> Option<&Variable> {
        self.variable_binding(name)
            .filter(|variable| variable.is_defined())
    }

    fn variable_binding(&self, name: &str) -> Option<&Variable> {
        self.variables
            .get(name)
            .or_else(|| {
                self.callers
                    .iter()
                    .rev()
                    .find_map(|caller| caller.get(name).filter(|variable| !variable.local))
            })
            .or_else(|| self.inherited.get(name))
    }

    fn store(&mut self, name: &str, value: Value) {
        let system = matches!(name, "_TALLY" | "_PAGENO" | "_MLINE");
        if system {
            self.standard
                .system_variables
                .insert(name.to_owned(), value.clone());
        }
        if let Some(variable) = self.variable_binding(name) {
            if let Some(reservation) = &variable.reservation {
                reservation.set(false);
            }
            *variable.value.borrow_mut() = value;
        } else if system {
            self.callers
                .first_mut()
                .unwrap_or(&mut self.variables)
                .insert(name.to_owned(), Variable::new(false, value));
        } else {
            self.variables
                .insert(name.to_owned(), Variable::new(false, value));
        }
    }

    fn enter(&mut self, line: usize) -> Result<(), Error> {
        if self.nesting == MAX_EXECUTION_NESTING {
            return Err(Error::new(line, "execution nesting limit exceeded"));
        }
        self.nesting += 1;
        Ok(())
    }

    fn step(&mut self, line: usize) -> Result<(), Error> {
        self.steps_left = self
            .steps_left
            .checked_sub(1)
            .ok_or_else(|| Error::new(line, "execution step limit exceeded"))?;
        Ok(())
    }

    fn string_work(&mut self, bytes: usize, line: usize) -> Result<(), Error> {
        self.string_work_left = self
            .string_work_left
            .checked_sub(bytes)
            .ok_or_else(|| Error::new(line, "string work or output limit exceeded"))?;
        Ok(())
    }

    fn write(&mut self, text: &str, line: usize) -> Result<(), Error> {
        self.string_work(text.len(), line)?;
        self.output
            .write_all(text.as_bytes())
            .map_err(|err| Error::host(line, format!("output error: {err}")))
    }

    fn block(&mut self, statements: &[Statement]) -> Result<Flow, Error> {
        self.enter(statements.first().map_or(1, |statement| statement.line))?;
        let result = self.run_block(statements);
        self.nesting -= 1;
        result
    }

    fn run_block(&mut self, statements: &[Statement]) -> Result<Flow, Error> {
        for statement in statements {
            if self
                .form_method
                .as_ref()
                .is_some_and(|form| form.host.released())
            {
                return Ok(Flow::Return(Value::Logical(true)));
            }
            loop {
                self.debug_before(statement.line)?;
                self.step(statement.line)?;
                match self.run_statement(statement) {
                    Ok(Flow::Next) => break,
                    Ok(flow) => return Ok(flow),
                    Err(error) => {
                        let error = self.capture_error(error);
                        self.standard.last_error = Some(error.clone());
                        if !self.dispatch_error(error)? {
                            break;
                        }
                    }
                }
            }
        }
        Ok(Flow::Next)
    }

    fn run_statement(&mut self, statement: &Statement) -> Result<Flow, Error> {
        let line = statement.line;
        match &statement.value {
            Command::Local(names) => {
                for name in names {
                    let var = self
                        .variables
                        .entry(name.clone())
                        .or_insert_with(|| Variable::new(true, Value::Logical(false)));
                    if !var.local {
                        return Err(Error::new(
                            line,
                            format!("LOCAL follows assignment to {name}"),
                        ));
                    }
                }
            }
            Command::Store(names, expr) => {
                let value = self.eval(expr)?;
                for name in names {
                    self.store(name, value.clone());
                }
            }
            Command::StoreTargets(targets, expr) => {
                let value = self.eval(expr)?;
                for target in targets {
                    self.store_target(target, value.clone(), line)?;
                }
            }
            Command::Dimension(scope, targets) => self.dimension(*scope, targets, line)?,
            Command::Standard(statement) => self.standard_command(statement, line)?,
            Command::Scan(scope, body) => return self.scan_block(scope, body, line),
            Command::Text(options, body) => self.text_block(options, body, line)?,
            Command::With(expression, body) => {
                let receiver = self.eval(expression)?;
                if !matches!(receiver, Value::Object(_) | Value::FormObject(..)) {
                    return Err(Error::new(line, "WITH requires an object"));
                }
                self.with_receivers.push(receiver);
                let result = self.block(body);
                self.with_receivers.pop();
                return result;
            }
            Command::ForEach(name, collection, body) => {
                return self.for_each(name, collection, body, line);
            }
            Command::SetProperty(object, name, expression) => {
                let receiver = self.eval(object)?;
                let value = self.eval(expression)?;
                self.set_object_property(receiver, name, value, line)?;
            }
            Command::CallMember(object, name, arguments) => {
                self.call_member(object, name, arguments, line)?;
            }
            Command::Evaluate(expr) => {
                self.eval(expr)?;
            }
            Command::Print(newline, expressions) => {
                if *newline && self.standard.settings.console {
                    self.write("\r\n", line)?;
                }
                for (index, expr) in expressions.iter().enumerate() {
                    let value = self.eval(expr)?;
                    if self.standard.settings.console {
                        if index > 0 {
                            self.write(" ", line)?;
                        }
                        let mut text = report::display_value(&value);
                        let point = self.standard.settings.point;
                        if point != '.'
                            && matches!(value, Value::Number(_) | Value::Currency(_))
                            && let Some(decimal) = text.find('.')
                        {
                            let mut separator = [0; 4];
                            text.replace_range(
                                decimal..decimal + 1,
                                point.encode_utf8(&mut separator),
                            );
                        }
                        self.write(&text, line)?;
                    }
                }
            }
            Command::If(condition, yes, no) => {
                let branch = if truth(&self.eval(condition)?, condition.line)? {
                    yes
                } else {
                    no
                };
                match self.block(branch)? {
                    Flow::Next => {}
                    flow => return Ok(flow),
                }
            }
            Command::While(condition, body) => {
                while truth(&self.eval(condition)?, condition.line)? {
                    match self.block(body)? {
                        Flow::Next | Flow::Loop => {}
                        Flow::Exit => break,
                        flow @ Flow::Return(_) => return Ok(flow),
                    }
                }
            }
            Command::For(spec) => match self.for_loop(spec, line)? {
                Flow::Next => {}
                flow => return Ok(flow),
            },
            Command::Case(cases, otherwise) => match self.case(cases, otherwise)? {
                Flow::Next => {}
                flow => return Ok(flow),
            },
            Command::Loop => return Ok(Flow::Loop),
            Command::Exit => return Ok(Flow::Exit),
            Command::Return(value) => {
                let value = value
                    .as_ref()
                    .map_or(Ok(Value::Logical(true)), |expr| self.eval(expr))?;
                return Ok(Flow::Return(value));
            }
            Command::Raise(value, detail) => return self.raise(value, detail.as_ref(), line),
            Command::OnError(handler) => {
                self.register_handler(handler.as_ref(), line);
            }
            Command::Retry => return self.retry(line),
            Command::Try {
                body,
                catches,
                finally,
            } => return self.try_block(body, catches, finally),
            Command::Throw(value) => return self.throw(value.as_ref(), line),
            Command::CallRoutine(name, args) => {
                let routine = self.resolve_routine(name, args.len(), line)?;
                let bound = self.bind_arguments(args)?;
                self.run_routine(name, &routine, bound)?;
            }
            Command::Launch {
                form,
                path,
                arguments,
            } => {
                let Value::Character(path) = self.eval(path)? else {
                    return Err(Error::new(line, "project file name must be character data"));
                };
                if *form {
                    self.form_events(Some(&path), line)?;
                } else {
                    let bound = self.bind_arguments(arguments)?;
                    self.call_program(&path, bound, line)?;
                }
            }
            Command::ReadEvents => self.form_events(None, line)?,
            Command::ClearEvents => self.project_command(ProjectCommand::ClearEvents, line)?,
            Command::Exact(on) => {
                self.exact = *on;
                self.standard.settings.exact = *on;
            }
            Command::Deleted(on) => {
                self.data.set_deleted(*on);
            }
            Command::EngineBehavior(behavior) => self.data.set_engine_behavior(*behavior),
            Command::MultiLocks(on) => self.set_multilocks(*on, line)?,
            Command::Transaction(action) => self.transaction(action, line)?,
            Command::CreateDatabase(name) => self.use_database(name, true, line)?,
            Command::OpenDatabase(path) => {
                let Value::Character(path) = self.eval(path)? else {
                    return Err(Error::new(line, "database path must be character data"));
                };
                self.use_database(&path, false, line)?;
            }
            Command::SetDatabase(name) => self.set_database(name.as_deref(), line)?,
            Command::CloseDatabases => self.close_databases(line)?,
            Command::Mutation(target, mutation) => self.mutate_sql(target, mutation, line)?,
            Command::Report(name, output, preview) => {
                self.report_form(name, output.as_deref(), *preview, line)?
            }
            Command::CreateTable(path, fields) => self.create_table(path, fields, line)?,
            Command::AppendBlank => self.edit_table(Edit::Append, line)?,
            Command::Replace(fields, condition) => {
                self.edit_table(Edit::Replace(fields, condition.as_ref()), line)?
            }
            Command::Mark(deleted, condition) => {
                self.edit_table(Edit::Mark(*deleted, condition.as_ref()), line)?
            }
            Command::Pack => self.edit_table(Edit::Pack, line)?,
            Command::Sql(source) => self.select_sql(source, line)?,
            Command::Dynamic(source) => return self.dynamic_command(source, line),
            Command::Index(expr, source, target) => {
                let data = self.data.lock();
                let in_memory = data
                    .areas
                    .get(&data.active)
                    .and_then(|area| area.disk.as_ref())
                    .is_some_and(|disk| disk.path.as_os_str().is_empty());
                drop(data);
                if in_memory {
                    return Err(Error::new(line, "INDEX ON requires a disk-backed table"));
                }
                self.index_on(expr, source, target, line)?;
            }
            Command::SetOrder(name) => self.set_area_order(name.as_deref(), false, line)?,
            Command::Seek(expr) => {
                self.flush_selected_row(line)?;
                self.seek(expr, line)?;
            }
            Command::Use {
                path,
                area,
                alias,
                noupdate,
            } => {
                let options = syntax::UseOptions {
                    noupdate: *noupdate,
                    ..Default::default()
                };
                self.use_table(
                    path.as_ref(),
                    area.as_ref(),
                    alias.as_deref(),
                    &options,
                    line,
                )?;
            }
            Command::SelectArea(area) => {
                let mut data = self.data.lock();
                data.active = Self::area_number(&data, area, line)?;
            }
            Command::SelectAlias(expression) => {
                let Value::Character(alias) = self.eval(expression)? else {
                    return Err(Error::vfp(
                        line,
                        DATA_TYPE_MISMATCH,
                        "SELECT requires a character alias",
                    ));
                };
                let mut data = self.data.lock();
                data.active = Self::area_number(
                    &data,
                    &AreaSelector::Alias(alias.trim().to_ascii_uppercase()),
                    line,
                )?;
            }
            Command::Count(name) => {
                let count = self.navigate_records(data_commands::Navigation::Count, line)?;
                self.store(name, Value::Number(count as f64));
            }
            Command::GoTop => {
                self.flush_selected_row(line)?;
                self.navigate_records(data_commands::Navigation::First, line)?;
            }
            Command::GoBottom => {
                self.flush_selected_row(line)?;
                self.navigate_records(data_commands::Navigation::Last, line)?;
            }
            Command::GoRecord(expression) => {
                self.flush_selected_row(line)?;
                let Value::Number(record) = self.eval(expression)? else {
                    return Err(Error::vfp(
                        line,
                        DATA_TYPE_MISMATCH,
                        "GO record must be numeric",
                    ));
                };
                if record.fract() != 0.0 || record < 1.0 || record > u32::MAX as f64 {
                    return Err(Error::vfp(
                        line,
                        RECORD_OUT_OF_RANGE,
                        "record is out of range",
                    ));
                }
                Self::work_area(&mut self.data.lock(), line, "GO")?.go(record as usize, line)?;
            }
            Command::Skip(offset) => {
                self.flush_selected_row(line)?;
                let offset = if let Some(expr) = offset {
                    let Value::Number(value) = self.eval(expr)? else {
                        return Err(Error::new(line, "SKIP offset must be numeric"));
                    };
                    let value = value.trunc();
                    if !(f64::from(i32::MIN)..=f64::from(i32::MAX)).contains(&value) {
                        return Err(Error::new(
                            line,
                            "SKIP offset is outside the signed 32-bit range",
                        ));
                    }
                    value as i32
                } else {
                    1
                };
                self.navigate_records(data_commands::Navigation::Skip(offset), line)?;
            }
        }
        Ok(Flow::Next)
    }

    fn flush_selected_row(&mut self, line: usize) -> Result<(), Error> {
        let number = self.data.lock().active;
        self.flush_row(number, line)
    }

    fn for_loop(&mut self, spec: &ForLoop, line: usize) -> Result<Flow, Error> {
        let mut value = self.for_number(&spec.initial)?;
        let limit = self.for_number(&spec.limit)?;
        let step = spec
            .step
            .as_ref()
            .map_or(Ok(1.0), |expr| self.for_number(expr))?;
        if step == 0.0 {
            return Err(Error::new(line, "the FOR profile requires a nonzero STEP"));
        }
        self.store(&spec.counter, Value::Number(value));
        while if step > 0.0 {
            value <= limit
        } else {
            value >= limit
        } {
            self.step(line)?;
            match self.block(&spec.body)? {
                Flow::Next | Flow::Loop => {}
                Flow::Exit => break,
                flow @ Flow::Return(_) => return Ok(flow),
            }
            let counter = self
                .variable(&spec.counter)
                .and_then(|variable| match *variable.value.borrow() {
                    Value::Number(value) => Some(value),
                    _ => None,
                })
                .ok_or_else(|| Error::new(line, "FOR counter must remain numeric"))?;
            value = counter + step;
            self.store(&spec.counter, finite(value, line)?);
        }
        Ok(Flow::Next)
    }

    fn for_number(&mut self, expr: &Expr) -> Result<f64, Error> {
        match self.eval(expr)? {
            Value::Number(number) => Ok(number),
            _ => Err(Error::new(expr.line, "FOR bounds and STEP must be numeric")),
        }
    }

    fn case(
        &mut self,
        cases: &[(Expr, Vec<Statement>)],
        otherwise: &[Statement],
    ) -> Result<Flow, Error> {
        for (condition, body) in cases {
            if truth(&self.eval(condition)?, condition.line)? {
                return self.block(body);
            }
        }
        self.block(otherwise)
    }

    fn form_events(&mut self, form: Option<&str>, line: usize) -> Result<(), Error> {
        let host = self
            .host
            .as_deref_mut()
            .ok_or_else(|| Error::new(line, "form events require a project workspace"))?;
        let visible: HashMap<_, _> = self
            .inherited
            .iter()
            .chain(
                self.callers
                    .iter()
                    .flat_map(|frame| frame.iter())
                    .filter(|(_, variable)| !variable.local && variable.is_defined()),
            )
            .chain(&self.variables)
            .collect();
        let mut state = ProceduralState {
            on_error: self.handlers.on_error.take(),
            last_message: self.handlers.last_message.take(),
            inherited: visible
                .iter()
                .filter(|(_, variable)| !variable.local && variable.is_defined())
                .map(|(name, variable)| ((*name).clone(), variable.value.borrow().clone()))
                .collect(),
            startup_work_left: Some(self.string_work_left),
            objects: std::mem::take(&mut self.objects),
            standard: std::mem::take(&mut self.standard),
            data: self.data.clone(),
        };
        let result = match form {
            Some(path) => host.open_form(path, &mut state, self.output, line),
            None => host.read_events(&mut state, self.output, line),
        };
        self.objects = state.objects;
        self.standard = state.standard;
        self.exact = self.standard.settings.exact;
        self.handlers.on_error = state.on_error;
        self.handlers.last_message = state.last_message;
        self.string_work_left = state.startup_work_left.unwrap_or(self.string_work_left);
        for (name, value) in state.inherited {
            if let Some(variable) = visible.get(&name) {
                *variable.value.borrow_mut() = value;
            }
        }
        result
    }

    fn project_command(&mut self, command: ProjectCommand<'_>, line: usize) -> Result<(), Error> {
        self.host
            .as_deref_mut()
            .ok_or_else(|| Error::new(line, "command requires a project workspace"))?
            .execute_with_diagnostic(command, self.output, line)
    }

    fn reference_argument(&self, name: &str, line: usize) -> Result<Variable, Error> {
        self.variable(name)
            .map(|var| Variable {
                reservation: None,
                local: true,
                value: Rc::clone(&var.value),
            })
            .ok_or_else(|| {
                Error::vfp(
                    line,
                    VARIABLE_NOT_FOUND,
                    format!("undefined memory variable {name}"),
                )
            })
    }

    fn bind_arguments(&mut self, args: &[Argument]) -> Result<Vec<Variable>, Error> {
        args.iter()
            .map(|arg| match arg {
                Argument::Value(expr) => Ok(Variable::new(true, self.eval(expr)?)),
                Argument::Reference(name, line) => self.reference_argument(name, *line),
            })
            .collect()
    }

    fn bind_call_arguments(
        &mut self,
        args: &[Expr],
        implicit_reference: bool,
    ) -> Result<Vec<Variable>, Error> {
        args.iter()
            .map(|expr| {
                if let Some(name) = expr.explicit_reference() {
                    return self.reference_argument(name, expr.line);
                }
                let name = match &expr.kind {
                    ExprKind::MemoryVariable(name) if implicit_reference => Some(name),
                    ExprKind::Variable(name)
                        if implicit_reference && self.field(None, name, expr.line)?.is_none() =>
                    {
                        Some(name)
                    }
                    _ => None,
                };
                if let Some(name) = name
                    && self.variable(name).is_some()
                {
                    return self.reference_argument(name, expr.line);
                }
                Ok(Variable::new(true, self.eval(expr)?))
            })
            .collect()
    }

    fn call_program(
        &mut self,
        path: &str,
        arguments: Vec<Variable>,
        line: usize,
    ) -> Result<(), Error> {
        if self.callers.len() >= MAX_CALL_DEPTH {
            return Err(Error::new(line, "routine call depth limit exceeded"));
        }
        let procedure = path.to_ascii_uppercase();
        if let Some(frame) = self.procedure_frame(&procedure) {
            self.run_database_routine(frame, &procedure, arguments, line)?;
            return Ok(());
        }
        if let Some(frame) = self.database_routine(path, line)? {
            self.run_database_routine(frame, &path.to_ascii_uppercase(), arguments, line)?;
            return Ok(());
        }
        let host = self
            .host
            .as_deref_mut()
            .ok_or_else(|| Error::new(line, "command requires a project workspace"))?;
        if let Some((name, ir)) =
            host.enter_compiled_program_from(path, &self.program.name, line)?
        {
            let result =
                self.run_external_program(name.into(), ir.diagnostics, ir.program, arguments, line);
            self.host
                .as_deref_mut()
                .expect("external module has a host")
                .leave_program();
            return result;
        }
        let source = self
            .host
            .as_deref_mut()
            .ok_or_else(|| Error::new(line, "command requires a project workspace"))?
            .enter_program_from(path, &self.program.name, line)?;
        let Some(source) = source else {
            if !arguments.is_empty() {
                return Err(Error::new(
                    line,
                    "project host does not support external PRG parameters",
                ));
            }
            return self.project_command(ProjectCommand::Do(path), line);
        };
        let result = self.run_external(source, arguments, line);
        self.host
            .as_deref_mut()
            .expect("external PRG has a host")
            .leave_program();
        result
    }

    fn run_external(
        &mut self,
        source: ProjectSource,
        arguments: Vec<Variable>,
        line: usize,
    ) -> Result<(), Error> {
        let name: Arc<str> = source.name.into();
        let expanded = match &mut self.host {
            Some(host) => preprocessor::preprocess(&source.source, &name, Some(&mut **host)),
            None => preprocessor::preprocess(&source.source, &name, None),
        }
        .map_err(|error| error.with_program(name.to_string()))?;
        let program =
            syntax::parse(&expanded).map_err(|error| error.with_program(name.to_string()))?;
        self.run_external_program(name, expanded, program, arguments, line)
    }

    fn run_external_program(
        &mut self,
        name: Arc<str>,
        expanded: String,
        program: syntax::Program,
        arguments: Vec<Variable>,
        line: usize,
    ) -> Result<(), Error> {
        if arguments.len() > program.parameters.len() {
            return Err(Error::new(line, format!("too many arguments to {name}")));
        }
        let frame = Arc::new(ProgramFrame::new(
            expanded,
            Arc::clone(&name),
            program.routines,
        ));
        self.objects.register(&frame, program.classes, true, line)?;
        let previous = std::mem::replace(&mut self.program, frame);
        let result = self.run_frame(
            &name,
            0,
            &program.parameters,
            program.parameters_local,
            &program.main,
            arguments,
        );
        self.program = previous;
        result.map(|_| ())
    }

    fn database_routine(
        &self,
        name: &str,
        line: usize,
    ) -> Result<Option<Arc<ProgramFrame>>, Error> {
        if name.contains(['.', '/', '\\']) {
            return Ok(None);
        }
        let Some((file, database)) = self.data.database() else {
            return Ok(None);
        };
        let source = &database.stored_procedures;
        if source.trim().is_empty() {
            return Ok(None);
        }
        let program = syntax::parse_for_session(source, true).map_err(|err| {
            Error::new(
                line,
                format!("database procedure source: {}", err.message()),
            )
        })?;
        if !program.routines.contains_key(&name.to_ascii_uppercase()) {
            return Ok(None);
        }
        Ok(Some(Arc::new(ProgramFrame::new(
            source.as_str(),
            file.into(),
            program.routines,
        ))))
    }

    fn run_database_routine(
        &mut self,
        frame: Arc<ProgramFrame>,
        name: &str,
        arguments: Vec<Variable>,
        line: usize,
    ) -> Result<Value, Error> {
        let previous = std::mem::replace(&mut self.program, frame);
        let result = self
            .resolve_routine(name, arguments.len(), line)
            .and_then(|routine| self.run_routine(name, &routine, arguments));
        self.program = previous;
        result
    }

    fn call_named_routine(
        &mut self,
        name: &str,
        arguments: Vec<Variable>,
        line: usize,
    ) -> Result<Value, Error> {
        if !self.program.routines.contains_key(name) {
            let frame = match self.procedure_frame(name) {
                Some(frame) => Some(frame),
                None => self.database_routine(name, line)?,
            };
            if let Some(frame) = frame {
                return self.run_database_routine(frame, name, arguments, line);
            }
        }
        if !self.program.routines.contains_key(name) && self.standard.dll_stubs.contains(name) {
            return Ok(Value::Number(0.0));
        }
        let routine = self.resolve_routine(name, arguments.len(), line)?;
        self.run_routine(name, &routine, arguments)
    }

    fn procedure_frame(&self, name: &str) -> Option<Arc<ProgramFrame>> {
        self.standard
            .procedures
            .iter()
            .rev()
            .find_map(|(_, frame)| frame.routines.contains_key(name).then(|| Arc::clone(frame)))
    }

    fn resolve_routine(
        &self,
        name: &str,
        arguments: usize,
        line: usize,
    ) -> Result<Arc<Routine>, Error> {
        let routine = self
            .program
            .routines
            .get(name)
            .ok_or_else(|| Error::new(line, format!("undefined routine {name}")))?;
        if arguments > routine.parameters.len() {
            return Err(Error::new(line, format!("too many arguments to {name}")));
        }
        if self.callers.len() == MAX_CALL_DEPTH {
            return Err(Error::new(line, "routine call depth limit exceeded"));
        }
        Ok(Arc::clone(routine))
    }

    fn run_routine(
        &mut self,
        name: &str,
        routine: &Routine,
        arguments: Vec<Variable>,
    ) -> Result<Value, Error> {
        self.run_frame(
            name,
            routine.line,
            &routine.parameters,
            true,
            &routine.body,
            arguments,
        )
    }

    fn run_frame(
        &mut self,
        name: &str,
        declaration_line: usize,
        parameters: &[String],
        parameters_local: bool,
        body: &[Statement],
        arguments: Vec<Variable>,
    ) -> Result<Value, Error> {
        let argument_count = arguments.len();
        let mut arguments = arguments.into_iter();
        let frame = parameters
            .iter()
            .map(|name| {
                let mut variable = arguments
                    .next()
                    .unwrap_or_else(|| Variable::new(parameters_local, Value::Logical(false)));
                variable.local = parameters_local;
                (name.clone(), variable)
            })
            .collect();
        self.callers
            .push(std::mem::replace(&mut self.variables, frame));
        self.execution_stack
            .push((Arc::from(name), Arc::clone(&self.program)));
        let previous_name = std::mem::replace(&mut self.procedure, Arc::from(name));
        let previous_line = std::mem::replace(&mut self.procedure_line, declaration_line);
        let previous_count = std::mem::replace(&mut self.argument_count, argument_count);
        if let Some(debug) = &mut self.debug {
            debug.enter();
        }
        let result = self.block(body);
        if let Some(debug) = &mut self.debug {
            debug.leave();
        }
        self.procedure = previous_name;
        self.procedure_line = previous_line;
        self.argument_count = previous_count;
        self.variables = self.callers.pop().expect("routine has a caller");
        self.execution_stack.pop();
        match result? {
            Flow::Return(value) => Ok(value),
            Flow::Next => Ok(Value::Logical(true)),
            Flow::Loop | Flow::Exit => {
                Err(Error::new(declaration_line, "loop control outside a loop"))
            }
        }
    }

    fn form_host(&mut self, line: usize) -> Result<&mut FormContext<'form>, Error> {
        self.form_method
            .as_mut()
            .ok_or_else(|| Error::new(line, "object access requires a form method"))
    }

    fn form_receiver(&mut self, receiver: Value, line: usize) -> Result<FormObject, Error> {
        match receiver {
            Value::FormObject(object, identity) => self.check_receiver(object, &identity, line),
            _ => Err(Error::vfp(line, DATA_TYPE_MISMATCH, "expected an object")),
        }
    }

    fn check_receiver(
        &mut self,
        object: FormObject,
        identity: &Arc<()>,
        line: usize,
    ) -> Result<FormObject, Error> {
        if !Arc::ptr_eq(identity, self.form_host(line)?.host.identity()) {
            return Err(Error::new(line, "object belongs to a different form"));
        }
        Ok(object)
    }

    fn set_object_property(
        &mut self,
        receiver: Value,
        name: &str,
        value: Value,
        line: usize,
    ) -> Result<(), Error> {
        if let Value::Object(id) = receiver {
            return self.objects.set(id, name, value, line);
        }
        let object = self.form_receiver(receiver, line)?;
        if name == "CAPTION" && !matches!(value, Value::Character(_)) {
            return Err(Error::vfp(
                line,
                DATA_TYPE_MISMATCH,
                "Caption requires character data",
            ));
        }
        if let Value::Character(value) = &value {
            self.string_work(value.len(), line)?;
        }
        if self.set_ole_property(object, name, &value, line)? {
            return Ok(());
        }
        self.set_form_property(object, name, value, line)
    }

    fn call_member(
        &mut self,
        receiver: &Expr,
        name: &str,
        expressions: &[Expr],
        line: usize,
    ) -> Result<Value, Error> {
        if let Some(method) = name.strip_prefix("::")
            && let ExprKind::Variable(class) = &receiver.kind
        {
            return self.call_scoped_method(class, method, expressions, line);
        }
        let value = self.eval(receiver)?;
        if let Some(name) = name.strip_prefix(syntax::MEMBER_INDEX_PREFIX) {
            return self.member_index(value, name, expressions, line);
        }
        if let Value::Object(id) = value {
            if matches!(self.objects.get(id, name, line), Ok(Value::Array(_))) {
                return self.member_index(Value::Object(id), name, expressions, line);
            }
            let arguments = self.bind_call_arguments(expressions, false)?;
            return self.invoke_object(id, name, arguments, line);
        }
        let receiver = self.form_receiver(value, receiver.line)?;
        let reference = self.form_reference(receiver, line)?;
        if self.form_array(&reference, name).is_some()
            || is_form_collection(name) && expressions.len() == 1
        {
            return self.member_index(
                Value::FormObject(reference.0, reference.1),
                name,
                expressions,
                line,
            );
        }
        if self.callers.len() >= MAX_CALL_DEPTH {
            return Err(Error::new(line, "form method call depth limit exceeded"));
        }
        let arguments = self.bind_call_arguments(expressions, false)?;
        if let Some(method) = self
            .form_host(line)?
            .host
            .method(receiver, name)
            .map_err(|message| Error::new(line, message))?
        {
            let method = method.resolve(&mut self.host)?.unwrap_or(method);
            let program = method.program.expect("resolved form method");
            let previous = std::mem::replace(&mut self.form_host(line)?.receiver, receiver);
            let caller = std::mem::replace(
                &mut self.program,
                Arc::new(ProgramFrame {
                    form_method: true,
                    ..ProgramFrame::new(method.source.as_str(), Arc::from(name), program.routines)
                }),
            );
            let result = self.run_frame(
                name,
                0,
                &program.parameters,
                program.parameters_local,
                &program.main,
                arguments,
            );
            self.program = caller;
            self.form_host(line)?.receiver = previous;
            return result;
        }
        let native_arguments = arguments
            .iter()
            .map(|argument| FormValue::from_value(argument.value.borrow().clone()))
            .collect::<Vec<_>>();
        match self
            .form_host(line)?
            .host
            .native_method(receiver, name, &native_arguments)
        {
            Ok(true) => return Ok(Value::Logical(true)),
            Ok(false) => {}
            Err(message) => {
                if name == "ADDOBJECT"
                    && message.starts_with("unknown control class")
                    && let Some(value) =
                        self.add_prg_form_child(reference, &native_arguments, line)?
                {
                    return Ok(value);
                }
                return Err(Error::new(line, message));
            }
        }
        // Parentheses can introduce either a method call or a property subscript.
        if let [index] = arguments.as_slice()
            && let Value::Number(index) = *index.value.borrow()
            && index.fract() == 0.0
            && (1.0..i64::MAX as f64).contains(&index)
            && let Ok(index) = usize::try_from(index as i64)
            && let Some(value) = self.read_form_indexed_property(receiver, name, index, line)?
        {
            return Ok(value);
        }
        Err(Error::new(line, format!("missing form method {name}")))
    }

    fn form_collection_item(
        &mut self,
        object: FormObject,
        name: &str,
        value: Value,
        line: usize,
    ) -> Result<Value, Error> {
        let Value::Number(index) = value else {
            return Err(Error::vfp(
                line,
                DATA_TYPE_MISMATCH,
                "collection index must be numeric",
            ));
        };
        if index.fract() != 0.0 || !(1.0..=f64::from(u32::MAX)).contains(&index) {
            return Err(Error::new(line, "invalid form collection index"));
        }
        let host = &self.form_host(line)?.host;
        let key = format!("__index_{}_{index}", name.to_ascii_lowercase());
        let child = host.child(object, &key).or_else(|| {
            let prefixes: &[_] = match name {
                "PAGES" => &["Page"],
                "COLUMNS" => &["Column"],
                "BUTTONS" => &["Option", "Command"],
                _ => &["Control", "Command"],
            };
            prefixes
                .iter()
                .find_map(|prefix| host.child(object, &format!("{prefix}{index}")))
        });
        child
            .map(|child| Value::FormObject(child, Arc::clone(host.identity())))
            .ok_or_else(|| Error::new(line, format!("no {name} item at index {index}")))
    }

    fn field(&self, alias: Option<&str>, name: &str, line: usize) -> Result<Option<Value>, Error> {
        if alias.is_none()
            && let Some(value) = self.transfer_row.as_ref().and_then(|row| row.get(name))
        {
            return Ok(Some(value.clone()));
        }
        let data = self.data.lock();
        let number = match alias {
            Some(alias) => {
                let Some(number) = data.alias_number(alias) else {
                    return Ok(None);
                };
                number
            }
            None => self.scan.as_ref().map_or(data.active, |scan| scan.area),
        };
        let scan = self.scan.as_ref().filter(|scan| scan.area == number);
        let Some(area) = scan
            .map(|scan| scan.image.as_ref())
            .or_else(|| data.areas.get(&number))
        else {
            return Ok(None);
        };
        let Some(field) = area
            .table
            .fields
            .iter()
            .find(|field| field.name.eq_ignore_ascii_case(name))
        else {
            return Ok(None);
        };
        let position = scan.map_or(area.position, |scan| scan.position);
        data_commands::field_value(area, position, field, line).map(Some)
    }

    fn object_property(
        &mut self,
        object: FormObject,
        name: &str,
        line: usize,
    ) -> Result<Value, Error> {
        let reference = self.form_reference(object, line)?;
        if let Some(value) = self.live_form_property(&reference, name) {
            return Ok(value);
        }
        let host = &self.form_host(line)?.host;
        if name == "PARENT" {
            return Ok(host
                .parent(object)
                .map_or(Value::Null, |parent| Value::FormObject(parent, reference.1)));
        }
        let child = host.child(object, name);
        if let Some(member) = self.ole_member(&reference, name, child, line)? {
            return Ok(member);
        }
        if let Some(child) = child {
            return Ok(Value::FormObject(child, reference.1));
        }
        self.form_host(line)?
            .host
            .typed_property(object, name)
            .map_err(|message| Error::new(line, message))?
            .into_value(line)
    }

    fn member_index(
        &mut self,
        receiver: Value,
        name: &str,
        indices: &[Expr],
        line: usize,
    ) -> Result<Value, Error> {
        if is_form_collection(name)
            && matches!(receiver, Value::FormObject(..))
            && let [index] = indices
        {
            let object = self.form_receiver(receiver, line)?;
            let value = self.eval(index)?;
            return self.form_collection_item(object, name, value, line);
        }
        let (row, column) = self.indices(indices, line)?;
        if let Value::Object(id) = receiver {
            let Value::Array(array) = self.objects.get(id, name, line)? else {
                return Err(Error::new(line, format!("{name} is not an array property")));
            };
            return standard_functions::array_cell(&array, row, column, line);
        }
        let object = self.form_receiver(receiver, line)?;
        self.form_array_element(object, name, row, column, line)
    }

    fn eval(&mut self, expr: &Expr) -> Result<Value, Error> {
        self.step(expr.line)?;
        self.enter(expr.line)?;
        let result = self.eval_inner(expr);
        self.nesting -= 1;
        result
    }

    fn eval_inner(&mut self, expr: &Expr) -> Result<Value, Error> {
        let line = expr.line;
        match &expr.kind {
            ExprKind::Literal(value) => Ok(value.clone()),
            ExprKind::Grouped(expression) => self.eval(expression),
            ExprKind::Macro(name) => {
                let source = self.macro_value(name, line)?;
                self.evaluate_text(&source, line)
            }
            ExprKind::Variable(name) | ExprKind::MemoryVariable(name)
                if name == "THIS" && self.object_method.is_some() =>
            {
                Ok(Value::Object(
                    self.object_method.as_ref().expect("object method").receiver,
                ))
            }
            ExprKind::Variable(name) | ExprKind::MemoryVariable(name)
                if self.form_method.is_some()
                    && matches!(name.as_str(), "THIS" | "THISFORM" | "THISFORMSET") =>
            {
                let form = self.form_host(line)?;
                let receiver = match name.as_str() {
                    "THIS" => form.receiver,
                    "THISFORMSET" => form
                        .host
                        .parent(FormObject::ROOT)
                        .unwrap_or(FormObject::ROOT),
                    _ => FormObject::ROOT,
                };
                Ok(Value::FormObject(
                    receiver,
                    Arc::clone(form.host.identity()),
                ))
            }
            ExprKind::Variable(name) | ExprKind::MemoryVariable(name) => {
                let name = expr.explicit_reference().unwrap_or(name);
                if matches!(expr.kind, ExprKind::Variable(_))
                    && let Some(value) = self.field(None, name, line)?
                {
                    return Ok(value);
                }
                if let Some(variable) = self.variable(name) {
                    return Ok(variable.value.borrow().clone());
                }
                self.system_variable(name, line)?.ok_or_else(|| {
                    Error::vfp(
                        line,
                        VARIABLE_NOT_FOUND,
                        format!("undefined memory variable {name}"),
                    )
                })
            }
            ExprKind::Unary(op, arg) => match (op, self.eval(arg)?) {
                (_, Value::Null) => Ok(Value::Null),
                (Op::Not, Value::Logical(value)) => Ok(Value::Logical(!value)),
                (Op::Add, Value::Currency(amount)) => Ok(Value::Currency(amount)),
                (Op::Subtract, Value::Currency(amount)) => amount
                    .checked_neg()
                    .map(Value::Currency)
                    .ok_or_else(|| Error::new(line, "currency result out of range")),
                (Op::Add, Value::Number(number)) => Ok(Value::Number(number)),
                (Op::Subtract, Value::Number(number)) => finite(-number, line),
                _ => Err(Error::new(line, "invalid type for unary operator")),
            },
            ExprKind::Binary(op, left, right) => {
                let left = self.eval(left)?;
                match (op, &left) {
                    (Op::And, Value::Logical(false)) | (Op::Or, Value::Logical(true)) => {
                        return Ok(left);
                    }
                    _ => {}
                }
                let right = self.eval(right)?;
                self.binary(*op, left, right, line)
            }
            ExprKind::Property(object, name) => {
                let root = match &object.kind {
                    ExprKind::Grouped(root) => root,
                    _ => object,
                };
                if let ExprKind::Variable(alias) = &root.kind {
                    if matches!(alias.as_str(), "_VFP" | "APPLICATION")
                        && name == "ACTIVEFORM"
                        && self.form_method.is_some()
                    {
                        return Ok(if self.form_host(line)?.host.released() {
                            Value::Null
                        } else {
                            Value::FormObject(
                                FormObject::ROOT,
                                Arc::clone(self.form_host(line)?.host.identity()),
                            )
                        });
                    }
                    if !matches!(alias.as_str(), "THIS" | "THISFORM" | "THISFORMSET")
                        && let Some(value) = self.field(Some(alias), name, line)?
                    {
                        return Ok(value);
                    }
                }
                match self.eval(object)? {
                    Value::FormObject(object, identity) => {
                        let object = self.check_receiver(object, &identity, line)?;
                        self.object_property(object, name, line)
                    }
                    Value::Object(id) => self.objects.get(id, name, line),
                    exception => self.exception_property(exception, name, line),
                }
            }
            ExprKind::MemberCall(object, name, args) => self.call_member(object, name, args, line),
            ExprKind::Call(function, args) => self.call(*function, args, line),
            ExprKind::Builtin(name, args) => self.standard_function(name, args, line),
            ExprKind::Cast(expr, kind) => self.cast_value(expr, *kind, line),
            ExprKind::ArrayIndex(name, args) => self.array_element(name, args, line),
            ExprKind::WithReceiver => self
                .with_receivers
                .last()
                .cloned()
                .ok_or_else(|| Error::new(line, "object member requires a WITH block")),
            ExprKind::RoutineCall(name, args) => {
                if self.has_array(name) {
                    return self.array_element(name, args, line);
                }
                let routine = self
                    .program
                    .routines
                    .contains_key(name)
                    .then(|| self.resolve_routine(name, args.len(), line))
                    .transpose()?;
                let implicit_reference =
                    self.standard.settings.udf_parms == stdlib::commands::UdfParms::Reference;
                let bound = self.bind_call_arguments(args, implicit_reference)?;
                if let Some(routine) = routine {
                    self.run_routine(name, &routine, bound)
                } else {
                    self.call_named_routine(name, bound, line)
                }
            }
        }
    }

    fn binary(&mut self, op: Op, left: Value, right: Value, line: usize) -> Result<Value, Error> {
        if matches!(op, Op::And | Op::Or) {
            return logic(op, left, right, line);
        }
        match (left, right) {
            (Value::Null, _) | (_, Value::Null) => Ok(Value::Null),
            (Value::Currency(left), Value::Currency(right))
                if matches!(op, Op::Add | Op::Subtract) =>
            {
                let result = if op == Op::Add {
                    left.checked_add(right)
                } else {
                    left.checked_sub(right)
                };
                result
                    .map(Value::Currency)
                    .ok_or_else(|| Error::new(line, "currency result out of range"))
            }
            (Value::Currency(left), Value::Currency(right))
                if matches!(
                    op,
                    Op::Equal
                        | Op::ExactEqual
                        | Op::NotEqual
                        | Op::Less
                        | Op::LessEqual
                        | Op::Greater
                        | Op::GreaterEqual
                ) =>
            {
                comparison(op, left.cmp(&right), line)
            }
            (Value::Currency(left), right) => {
                self.binary(op, Value::Number(left as f64 / 10_000.0), right, line)
            }
            (left, Value::Currency(right)) => {
                self.binary(op, left, Value::Number(right as f64 / 10_000.0), line)
            }
            (Value::Number(left), Value::Number(right)) => {
                let number = match op {
                    Op::Add => left + right,
                    Op::Subtract => left - right,
                    Op::Multiply => left * right,
                    Op::Divide | Op::Modulo if right == 0.0 => {
                        return Err(Error::vfp(line, DIVIDE_BY_ZERO, "division by zero"));
                    }
                    Op::Divide => left / right,
                    Op::Modulo => {
                        let remainder = left % right;
                        if remainder != 0.0
                            && remainder.is_sign_negative() != right.is_sign_negative()
                        {
                            remainder + right
                        } else {
                            remainder
                        }
                    }
                    Op::Power => left.powf(right),
                    _ => {
                        let order = left.partial_cmp(&right).expect("finite numeric operands");
                        return comparison(op, order, line);
                    }
                };
                finite(number, line)
            }
            (Value::Character(left), Value::Character(right)) => {
                self.string_work(left.len() + right.len(), line)?;
                let order = match op {
                    Op::Add | Op::Subtract => {
                        let split = if op == Op::Subtract {
                            left.trim_end_matches(' ').len()
                        } else {
                            left.len()
                        };
                        let mut text = String::with_capacity(left.len() + right.len());
                        text.push_str(&left[..split]);
                        text.push_str(&right);
                        text.push_str(&left[split..]);
                        return Ok(Value::Character(text.into()));
                    }
                    Op::Contains => return Ok(Value::Logical(right.contains(left.as_ref()))),
                    Op::ExactEqual => left.cmp(&right),
                    _ if self.exact => left.trim_end_matches(' ').cmp(right.trim_end_matches(' ')),
                    _ if left.starts_with(right.as_ref()) => Ordering::Equal,
                    _ => left.cmp(&right),
                };
                comparison(op, order, line)
            }
            (Value::Object(left), Value::Object(right))
                if matches!(op, Op::Equal | Op::ExactEqual | Op::NotEqual) =>
            {
                Ok(Value::Logical((left == right) != (op == Op::NotEqual)))
            }
            (Value::Logical(left), Value::Logical(right)) => comparison(op, left.cmp(&right), line),
            (Value::Date(left), Value::Date(right)) => comparison(op, left.cmp(&right), line),
            (Value::DateTime(left), Value::DateTime(right)) => {
                comparison(op, left.cmp(&right), line)
            }
            (Value::Binary(left), Value::Binary(right)) => comparison(op, left.cmp(&right), line),
            _ => Err(Error::vfp(
                line,
                DATA_TYPE_MISMATCH,
                "operands have incompatible types",
            )),
        }
    }

    fn call(&mut self, function: Function, args: &[Expr], line: usize) -> Result<Value, Error> {
        if !function.arity().contains(&args.len()) {
            return Err(Error::new(line, "invalid function argument count"));
        }
        match function {
            Function::CreateObject | Function::NewObject => {
                return self.new_object(matches!(function, Function::NewObject), args, line);
            }
            Function::DoDefault => return self.do_default(args, line),
            Function::Session(function) => return self.session_function(function, args, line),
            Function::File(function) => {
                if self.files.is_none() {
                    return Err(Error::new(
                        line,
                        "file functions require an explicit file directory",
                    ));
                }
                let values = args
                    .iter()
                    .map(|arg| self.eval(arg))
                    .collect::<Result<Vec<_>, _>>()?;
                let files = self.files.as_mut().expect("checked above");
                let result = files.call(function, &values, line)?;
                match (function, &result) {
                    (
                        syntax::FileFunction::Open | syntax::FileFunction::Create,
                        Value::Number(handle),
                    ) if *handle >= 0.0 => {
                        self.file_handles.insert(*handle as i64);
                    }
                    (syntax::FileFunction::Close, Value::Logical(true)) => {
                        if let Value::Number(handle) = values[0] {
                            self.file_handles.remove(&(handle as i64));
                        }
                    }
                    _ => {}
                }
                return Ok(result);
            }
            Function::Alias => {
                let values = self.evaluate_arguments(args)?;
                let args = standard_functions::Args {
                    values: &values,
                    line,
                };
                let number = args.optional::<u16>(0)?;
                let data = self.data.lock();
                let name = data
                    .areas
                    .get(&number.unwrap_or(data.active))
                    .and_then(|area| area.alias.as_deref())
                    .unwrap_or("");
                return Ok(Value::Character(name.into()));
            }
            Function::Used => {
                let data = self.data.lock();
                return Ok(Value::Logical(data.areas.contains_key(&data.active)));
            }
            Function::SelectedArea => {
                let selector = args.first().map(|arg| self.eval(arg)).transpose()?;
                let data = self.data.lock();
                let number = match selector {
                    None | Some(Value::Number(0.0)) => data.active,
                    Some(Value::Number(1.0)) => (1..=syntax::MAX_AREA_NUMBER)
                        .rev()
                        .find(|number| !data.areas.contains_key(number))
                        .expect("bounded work areas always leave a free number"),
                    Some(Value::Character(alias)) => {
                        data.alias_number(alias.trim_ascii()).unwrap_or(0)
                    }
                    _ => return Err(Error::new(line, "SELECT requires 0, 1 or a table alias")),
                };
                return Ok(Value::Number(f64::from(number)));
            }
            Function::ErrorNumber
            | Function::Message
            | Function::LineNumber
            | Function::ProgramName => {
                return self.error_function(function, args, line);
            }
            _ => {}
        }
        if let Function::Table(function) = function {
            let operation = match function {
                TableFunction::Reccount => "RECCOUNT()",
                TableFunction::Fcount => "FCOUNT()",
                TableFunction::Cpdbf => "CPDBF()",
                TableFunction::Recno => "RECNO()",
                TableFunction::Deleted => "DELETED()",
                TableFunction::Eof => "EOF()",
                TableFunction::Bof => "BOF()",
                TableFunction::Found => "FOUND()",
            };
            let values = self.evaluate_arguments(args)?;
            let args = standard_functions::Args {
                values: &values,
                line,
            };
            let mut data = self.data.lock();
            let number = args.area(&data)?.ok_or_else(|| {
                Error::vfp(
                    line,
                    ALIAS_NOT_FOUND,
                    format!("{operation} requires an open table alias"),
                )
            })?;
            let scan = self.scan.as_ref().filter(|scan| scan.area == number);
            let area = match scan {
                Some(scan) => scan.image.as_ref(),
                None if values.is_empty() => Self::work_area(&mut data, line, operation)?,
                None => data.areas.get(&number).ok_or_else(|| {
                    Error::vfp(
                        line,
                        NO_OPEN_TABLE,
                        format!("{operation} requires an open table in work area {number}"),
                    )
                })?,
            };
            let position = scan.map_or(area.position, |scan| scan.position);
            return Ok(match function {
                TableFunction::Reccount => Value::Number(area.table.record_count as f64),
                TableFunction::Fcount => Value::Number(area.table.fields.len() as f64),
                TableFunction::Cpdbf => {
                    Value::Number(f64::from(area.table.code_page().unwrap_or(0)))
                }
                TableFunction::Recno => Value::Number((position + 1) as f64),
                TableFunction::Deleted => Value::Logical(area.table.deleted_at(position)),
                TableFunction::Eof => Value::Logical(position == area.table.record_count),
                TableFunction::Bof => Value::Logical(scan.is_none() && area.before_first),
                TableFunction::Found => Value::Logical(area.found),
            });
        }
        let first = self.eval(&args[0])?;
        match function {
            Function::Empty => {
                return Ok(Value::Logical(match first {
                    Value::Character(text) => text.trim_ascii().is_empty(),
                    Value::Number(number) => number == 0.0,
                    Value::Logical(logical) => !logical,
                    Value::Date(date) => date == *b"        ",
                    Value::DateTime(date) => date.date.is_blank(),
                    Value::Currency(amount) => amount == 0,
                    Value::Binary(bytes) => bytes.is_empty(),
                    Value::Array(_) => false,
                    Value::Null
                    | Value::Object(_)
                    | Value::FormObject(..)
                    | Value::Exception(_) => false,
                }));
            }
            Function::Type => {
                let Value::Character(expression) = first else {
                    return Err(Error::vfp(
                        line,
                        DATA_TYPE_MISMATCH,
                        "TYPE requires character data",
                    ));
                };
                let kind = self.expression_type(&expression, line);
                return Ok(Value::Character(kind.into()));
            }
            Function::Evaluate => {
                let Value::Character(expression) = first else {
                    return Err(Error::vfp(
                        line,
                        DATA_TYPE_MISMATCH,
                        "EVALUATE requires character data",
                    ));
                };
                return self.evaluate_text(&expression, line);
            }
            Function::EvalLiteral => {
                let Value::Character(text) = first else {
                    return Err(Error::vfp(
                        line,
                        DATA_TYPE_MISMATCH,
                        "EVAL requires character data",
                    ));
                };
                return match text.trim_ascii().to_ascii_uppercase().as_str() {
                    ".T." => Ok(Value::Logical(true)),
                    ".F." => Ok(Value::Logical(false)),
                    ".NULL." => Ok(Value::Null),
                    "0" => Ok(Value::Number(0.0)),
                    "1" => Ok(Value::Number(1.0)),
                    "2" => Ok(Value::Number(2.0)),
                    _ => Err(Error::new(
                        line,
                        "EVAL requires a logical, null, or checkbox integer literal",
                    )),
                };
            }
            Function::Iif => {
                let index = if truth(&first, args[0].line)? { 1 } else { 2 };
                return self.eval(&args[index]);
            }
            Function::Nvl => {
                let fallback = self.eval(&args[1])?;
                return Ok(if matches!(first, Value::Null) {
                    fallback
                } else {
                    first
                });
            }
            Function::Isnull => return Ok(Value::Logical(matches!(first, Value::Null))),
            Function::Cpconvert => {
                let second = self.eval(&args[1])?;
                let text = self.eval(&args[2])?;
                return self.cpconvert(first, second, text, line);
            }
            _ => {}
        }
        match (function, first) {
            (_, Value::Null) => Ok(Value::Null),
            (Function::Abs, Value::Number(number)) => finite(number.abs(), line),
            (Function::Int, Value::Number(number)) => finite(number.trunc(), line),
            (Function::Asc, Value::Character(text)) => {
                let first = text
                    .chars()
                    .next()
                    .ok_or_else(|| Error::new(line, "ASC requires a nonempty character value"))?;
                let mut utf8 = [0; 4];
                let byte = encode_windows_1252(first.encode_utf8(&mut utf8))
                    .ok_or_else(|| Error::new(line, "ASC requires a Windows-1252 character"))?[0];
                Ok(Value::Number(f64::from(byte)))
            }
            (Function::Chr, Value::Number(byte))
                if (0.0..=255.0).contains(&byte) && byte.fract() == 0.0 =>
            {
                Ok(Value::Character(decode_windows_1252(&[byte as u8]).into()))
            }
            (Function::Chr, _) => Err(Error::new(line, "CHR requires an integer from 0 to 255")),
            (function, Value::Character(text)) => {
                self.string_work(text.len(), line)?;
                match function {
                    Function::Len => Ok(Value::Number(text.chars().count() as f64)),
                    Function::Upper => Ok(Value::Character(text.to_ascii_uppercase().into())),
                    Function::Lower => Ok(Value::Character(text.to_ascii_lowercase().into())),
                    Function::Alltrim => Ok(Value::Character(text.trim_matches(' ').into())),
                    Function::Ltrim => Ok(Value::Character(text.trim_start_matches(' ').into())),
                    Function::Rtrim => Ok(Value::Character(text.trim_end_matches(' ').into())),
                    Function::Val => val(&text, line),
                    _ => Err(Error::new(line, "function requires a numeric argument")),
                }
            }
            _ => Err(Error::new(line, "function requires a character argument")),
        }
    }

    fn cpconvert(
        &mut self,
        from: Value,
        to: Value,
        text: Value,
        line: usize,
    ) -> Result<Value, Error> {
        if matches!(from, Value::Null) || matches!(to, Value::Null) || matches!(text, Value::Null) {
            return Ok(Value::Null);
        }
        let (Value::Number(from), Value::Number(to), Value::Character(text)) = (from, to, text)
        else {
            return Err(Error::new(
                line,
                "CPCONVERT requires two code pages and character text",
            ));
        };
        let from = conversion_page(from, line)?;
        let to = conversion_page(to, line)?;
        self.string_work(text.len(), line)?;
        let bytes = encode_windows_1252(&text)
            .ok_or_else(|| Error::new(line, "CPCONVERT requires Windows-1252 byte storage"))?;
        let decoded = from
            .decode(&bytes)
            .map_err(|error| Error::new(line, error.to_string()))?;
        self.string_work(decoded.len(), line)?;
        let bytes = to
            .encode(&decoded)
            .map_err(|error| Error::new(line, error.to_string()))?;
        // Project the converted bytes back into the runtime representation so
        // subsequent ASC, CPCONVERT and file writes recover those exact bytes.
        Ok(Value::Character(decode_windows_1252(&bytes).into()))
    }
}

fn conversion_page(number: f64, line: usize) -> Result<CodePage, Error> {
    if !(0.0..=f64::from(u16::MAX)).contains(&number) || number.fract() != 0.0 {
        return Err(Error::new(
            line,
            "CPCONVERT requires integer code page identifiers",
        ));
    }
    CodePage::try_from(number as u16).map_err(|error| Error::new(line, error.to_string()))
}

fn val(text: &str, line: usize) -> Result<Value, Error> {
    let text = text.trim_start_matches(' ');
    if text.starts_with('$') {
        return Err(Error::new(line, "VAL currency conversion is unsupported"));
    }
    let sign = usize::from(text.starts_with(['+', '-']));
    let length = sign + numeric_prefix(&text.as_bytes()[sign..]);
    if length == sign || &text[sign..length] == "." {
        return Ok(Value::Number(0.0));
    }
    let number = text[..length]
        .parse::<f64>()
        .map_err(|_| Error::new(line, "invalid numeric value in VAL"))?;
    finite(number, line)
}

fn finite(number: f64, line: usize) -> Result<Value, Error> {
    if !number.is_finite() {
        return Err(Error::new(
            line,
            "numeric result is out of range or undefined",
        ));
    }
    Ok(Value::Number(if number == 0.0 { 0.0 } else { number }))
}

fn truth(value: &Value, line: usize) -> Result<bool, Error> {
    match value {
        Value::Logical(value) => Ok(*value),
        Value::Null => Ok(false),
        _ => Err(Error::new(line, "condition requires a logical value")),
    }
}

fn logic(op: Op, left: Value, right: Value, line: usize) -> Result<Value, Error> {
    if !matches!(left, Value::Logical(_) | Value::Null)
        || !matches!(right, Value::Logical(_) | Value::Null)
    {
        return Err(Error::new(
            line,
            "logical operator requires logical operands",
        ));
    }
    let dominant = op == Op::Or;
    match (left, right) {
        (Value::Logical(value), _) | (_, Value::Logical(value)) if value == dominant => {
            Ok(Value::Logical(dominant))
        }
        (Value::Null, _) | (_, Value::Null) => Ok(Value::Null),
        _ => Ok(Value::Logical(!dominant)),
    }
}

fn comparison(op: Op, order: Ordering, line: usize) -> Result<Value, Error> {
    Ok(Value::Logical(match op {
        Op::Equal | Op::ExactEqual => order == Ordering::Equal,
        Op::NotEqual => order != Ordering::Equal,
        Op::Less => order == Ordering::Less,
        Op::LessEqual => order != Ordering::Greater,
        Op::Greater => order == Ordering::Greater,
        Op::GreaterEqual => order != Ordering::Less,
        _ => return Err(Error::new(line, "unsupported operator for these operands")),
    }))
}

#[cfg(test)]
mod tests {
    use super::syntax::{MAX_LINE_TOKENS, MAX_NESTING, MAX_SOURCE_BYTES};

    #[test]
    fn project_commands_follow_control_flow_and_resume_after_read_events() {
        #[derive(Default)]
        struct Host(Vec<String>);
        impl ProjectHost for Host {
            fn execute(
                &mut self,
                command: ProjectCommand<'_>,
                _: &mut dyn Write,
            ) -> Result<(), String> {
                self.0.push(format!("{command:?}"));
                Ok(())
            }
        }

        let mut host = Host::default();
        let mut output = Vec::new();
        let program = r#"DO support\prepare.prg && a comment
IF .F.
  DO other
ENDIF
target = "forms\sample form.scx"
DO FORM (target)
READ EVENTS
"#;
        run_in_project(program, &mut host, &mut output).unwrap();
        assert_eq!(
            host.0,
            [
                format!("{:?}", ProjectCommand::Do(r"support\prepare.prg")),
                format!("{:?}", ProjectCommand::DoForm(r"forms\sample form.scx")),
                "ReadEvents".to_owned(),
            ]
        );
        host.0.clear();
        run_in_project("DO helper\nREAD EVENTS\n? 1", &mut host, &mut output).unwrap();
        assert_eq!(output, b"\r\n1");
        assert_eq!(host.0, ["Do(\"helper\")", "ReadEvents"]);
        assert!(
            run("DO helper", &mut output)
                .unwrap_err()
                .to_string()
                .contains("project workspace")
        );
    }

    use super::*;

    fn output(source: &str) -> String {
        let mut bytes = Vec::new();
        run(source, &mut bytes).unwrap();
        String::from_utf8(bytes).unwrap()
    }

    #[test]
    fn routines_return_values_and_isolate_locals_across_nested_calls() {
        let source = r#"LOCAL temp
temp = 10
shared = 3
? Outer(temp), temp, shared
? Missing(.T.), DefaultResult()
FUNCTION Outer
  LPARAMETERS input
  LOCAL temp
  temp = Inner(input)
  shared = shared + 1
  RETURN temp
ENDFUNC
PROCEDURE Inner(input)
  input = input * 2
  RETURN input + shared
ENDPROC
FUNCTION Missing(first, second)
  RETURN first AND NOT second
FUNCTION DefaultResult()
  RETURN
"#;
        assert_eq!(output(source), "\r\n23 10 4\r\n.T. .T.");
    }

    #[test]
    fn named_do_binds_bare_variables_by_reference() {
        let source = r#"LOCAL counter
counter = 5
DO Increase WITH counter, 2
DO Increase WITH (counter), 20
DO Increase WITH counter + 1, 50
? counter, ChangeCopy(counter), counter
PROCEDURE Increase
  LPARAMETERS destination, amount
  destination = destination + amount
ENDPROC
FUNCTION ChangeCopy(value)
  value = value + 10
  RETURN value
ENDFUNC
"#;
        assert_eq!(output(source), "\r\n7 17 7");
    }

    #[test]
    fn routine_errors_restore_the_calling_frame() {
        let mut session = CommandSession::default();
        let mut bytes = Vec::new();
        let error = session
            .execute(
                "LOCAL kept\nkept = 8\nDO Fails\nPROCEDURE Fails\nLOCAL kept\nkept = 2\n? 1 / 0",
                &mut bytes,
            )
            .unwrap_err();
        assert_eq!(error.line(), 7);
        bytes.clear();
        session.execute("? kept", &mut bytes).unwrap();
        assert_eq!(bytes, b"\r\n8");
    }

    #[test]
    fn routine_recursion_is_bounded_and_malformed_bodies_prevent_output() {
        assert_eq!(
            output(
                "? Twice(4)\nFUNCTION Twice(n)\nIF n = 0\nRETURN 0\nENDIF\nRETURN 2 + Twice(n - 1)"
            ),
            "\r\n8"
        );
        let mut bytes = Vec::new();
        let error = run("? 1\nPROCEDURE Unused\nIF .T.\nRETURN", &mut bytes).unwrap_err();
        assert_eq!(error.line(), 3);
        assert!(bytes.is_empty());
        let error = run("? Recur()\nFUNCTION Recur\nRETURN Recur()", &mut bytes).unwrap_err();
        assert!(error.to_string().contains("routine call depth limit"));
        assert_eq!(error.line(), 3);
    }

    // Independently constructed fixed-width VFP table with two user fields,
    // the hidden null bitmap, and one deletion marker per physical row.
    fn table_bytes(code_page_mark: u8, deletions: &[bool]) -> Vec<u8> {
        const HEADER_LEN: u16 = 32 + 3 * 32 + 1 + 263;
        let mut bytes = vec![0; usize::from(HEADER_LEN)];
        bytes[0] = 0x30;
        bytes[4..8].copy_from_slice(&(deletions.len() as u32).to_le_bytes());
        bytes[8..10].copy_from_slice(&HEADER_LEN.to_le_bytes());
        bytes[10..12].copy_from_slice(&4_u16.to_le_bytes());
        bytes[29] = code_page_mark;
        for (index, (name, kind, flags)) in [
            ("LABEL", b'C', 0),
            ("READY", b'L', 0x02),
            ("_NullFlags", b'0', 0x01),
        ]
        .into_iter()
        .enumerate()
        {
            let offset = 32 + 32 * index;
            bytes[offset..offset + name.len()].copy_from_slice(name.as_bytes());
            bytes[offset + 11] = kind;
            bytes[offset + 12..offset + 16].copy_from_slice(&(index as u32 + 1).to_le_bytes());
            bytes[offset + 16] = 1;
            bytes[offset + 18] = flags;
        }
        bytes[32 + 3 * 32] = 0x0D;
        for &deleted in deletions {
            bytes.extend([if deleted { b'*' } else { b' ' }, b'X', b'T', 0]);
        }
        bytes
    }

    fn table_output(source: &str, code_page_mark: u8, deletions: &[bool]) -> String {
        let bytes = table_bytes(code_page_mark, deletions);
        let table = Table::parse(&bytes).unwrap();
        let mut output = Vec::new();
        run_with_table(source, &table, &mut output).unwrap();
        String::from_utf8(output).unwrap()
    }

    #[test]
    fn use_and_select_keep_independent_record_pointers() {
        struct Tables;
        impl ProjectHost for Tables {
            fn execute(&mut self, _: ProjectCommand<'_>, _: &mut dyn Write) -> Result<(), String> {
                panic!("unexpected project command");
            }

            fn read_table(&mut self, path: &str) -> Result<Vec<u8>, String> {
                match path {
                    "orders.dbf" => Ok(table_bytes(0x03, &[false, true, false])),
                    "inventory.dbf" => Ok(table_bytes(0x01, &[true, false])),
                    _ => Err("unknown table fixture".into()),
                }
            }
        }

        let source = r#"USE orders.dbf NOUPDATE
SKIP
USE inventory.dbf IN 0 ALIAS stock
? SELECT(), ALIAS(), RECNO(), CPDBF()
SELECT stock
? SELECT(), ALIAS(), RECNO(), RECCOUNT(), DELETED()
SET DELETED ON
GO TOP
? RECNO()
SELECT orders
? RECNO()
GO TOP
SKIP
? RECNO()
USE IN orders
? SELECT(), USED()
SELECT 0
? SELECT()
SELECT B
? RECNO()
USE
? USED()
"#;
        let mut bytes = Vec::new();
        run_in_project(source, &mut Tables, &mut bytes).unwrap();
        assert_eq!(
            bytes,
            b"\r\n1 ORDERS 2 1252\r\n2 STOCK 1 2 .T.\r\n2\r\n2\r\n3\r\n1 .F.\r\n1\r\n2\r\n.F."
        );
    }

    #[test]
    fn failed_use_does_not_replace_the_existing_area() {
        struct InvalidTable;
        impl ProjectHost for InvalidTable {
            fn execute(&mut self, _: ProjectCommand<'_>, _: &mut dyn Write) -> Result<(), String> {
                panic!("unexpected project command");
            }

            fn read_table(&mut self, _: &str) -> Result<Vec<u8>, String> {
                Ok(b"invalid".to_vec())
            }
        }

        let table_bytes = table_bytes(0, &[false, true]);
        let table = Table::parse(&table_bytes).unwrap();
        let mut runtime = Runtime {
            output: &mut Vec::new(),
            host: Some(&mut InvalidTable),
            files: None,
            file_handles: HashSet::new(),
            variables: HashMap::new(),
            inherited: HashMap::new(),
            callers: Vec::new(),
            execution_stack: Vec::new(),
            program: Arc::new(ProgramFrame::new("", Arc::from(""), HashMap::new())),
            objects: Objects::default(),
            object_method: None,
            procedure: Arc::from(""),
            procedure_line: 0,
            argument_count: 0,
            handlers: Handlers::default(),
            form_method: None,
            suppress_on_error: false,
            data: DataSession::default(),
            exact: false,
            standard: Default::default(),
            with_receivers: Vec::new(),
            transfer_row: None,
            steps_left: MAX_STEPS,
            nesting: 0,
            scan: None,
            debug: None,
            string_work_left: MAX_STRING_WORK_BYTES,
        };
        runtime.data.lock().insert(1, None, table, None).unwrap();
        let program = syntax::parse("SKIP\nUSE broken.dbf").unwrap();
        let error = runtime.block(&program.main).err().unwrap();
        assert_eq!(error.line(), 2);
        assert!(error.to_string().contains("invalid DBF"));
        let data = runtime.data.lock();
        assert_eq!(data.active, 1);
        assert_eq!(data.areas[&1].position, 1);
        assert_eq!(data.areas[&1].table.record_count, 2);
    }

    #[test]
    fn metadata_and_count_use_the_current_work_area() {
        let source = "
LOCAL total
COUNT TO m.total
? RECCOUNT(), FCOUNT(), CPDBF(), total
SET DELETED ON
COUNT TO m.total
COUNT TO visible
? RECCOUNT(), total, visible
SET DELETED OFF
COUNT TO total
? total";
        assert_eq!(
            table_output(source, 0x03, &[true, false, true, false, true]),
            "\r\n5 2 1252 5\r\n5 2 2\r\n5"
        );
        assert_eq!(table_output("? CPDBF()", 0, &[]), "\r\n0");
    }

    #[test]
    fn navigation_uses_physical_record_numbers_and_visibility() {
        let source = "
? RECNO(), DELETED(), EOF()
SET DELETED ON
? RECNO(), DELETED()
GOTO TOP
DO WHILE NOT EOF()
    ? RECNO(), DELETED()
    SKIP
ENDDO
? RECNO(), DELETED(), EOF()
SET DELETED OFF
GO TOP
SKIP
SKIP
? RECNO(), DELETED()
COUNT TO n
? n, RECNO(), EOF()";
        assert_eq!(
            table_output(source, 0, &[true, false, true, false, true]),
            "\r\n1 .T. .F.\r\n1 .T.\r\n2 .F.\r\n4 .F.\r\n6 .F. .T.\r\n3 .T.\r\n5 6 .T."
        );
    }

    #[test]
    fn go_bottom_respects_deletion_visibility_in_physical_order() {
        let source = "
GO BOTTOM
? RECNO(), DELETED(), EOF()
SET DELETED ON
GOTO BOTTOM
? RECNO(), DELETED(), EOF()
SKIP
? RECNO(), DELETED(), EOF()
GO BOTTOM
? RECNO(), DELETED(), EOF()";
        assert_eq!(
            table_output(source, 0, &[true, false, true, false, true]),
            "\r\n5 .T. .F.\r\n4 .F. .F.\r\n6 .F. .T.\r\n4 .F. .F."
        );
        for deletions in [&[][..], &[true, true][..]] {
            assert_eq!(
                table_output("SET DELETED ON\nGO BOTTOM\n? RECNO(), EOF()", 0, deletions),
                format!("\r\n{} .T.", deletions.len() + 1)
            );
        }
        let bytes = table_bytes(0, &[true, false, true, false, true]);
        let table = Table::parse(&bytes).unwrap();
        let error = run_with_table(
            "SET DELETED ON\nGO BOTTOM\nSKIP\nSKIP",
            &table,
            &mut Vec::new(),
        )
        .unwrap_err();
        assert_eq!(error.to_string(), "line 4: end of file encountered");
        assert_eq!(error.code(), Some(4));
    }

    #[test]
    fn backward_navigation_retains_the_first_visible_record_at_bof() {
        let flags = &[true, false, true, false, true];
        let source = "
SET DELETED ON
GO TOP
SKIP -1
? RECNO(), BOF(), EOF()
SKIP
? RECNO(), BOF(), EOF()
SKIP
? RECNO(), BOF(), EOF()
SKIP -1
? RECNO(), BOF(), EOF()
SKIP -1
? RECNO(), BOF(), EOF()";
        assert_eq!(
            table_output(source, 0, flags),
            "\r\n2 .T. .F.\r\n4 .F. .F.\r\n6 .F. .T.\r\n4 .F. .F.\r\n2 .F. .F."
        );
        let bytes = table_bytes(0, flags);
        let table = Table::parse(&bytes).unwrap();
        let error = run_with_table(
            "SET DELETED ON\nGO TOP\nSKIP -1\nSKIP -1",
            &table,
            &mut Vec::new(),
        )
        .unwrap_err();
        assert_eq!(error.to_string(), "line 4: beginning of file encountered");
        assert_eq!(error.code(), Some(38));
    }

    #[test]
    fn skip_evaluates_signed_offsets_and_preserves_the_cursor_at_zero() {
        let flags = &[true, false, true, false, true, false, true];
        let source = "
SET DELETED ON
GO TOP
n = 2
SKIP n
? RECNO()
SKIP -n
? RECNO()
SKIP 8
SKIP 0
? RECNO(), BOF(), EOF()
SKIP -n
? RECNO()
SKIP -8
SKIP 0
? RECNO(), BOF(), EOF()
SET DELETED OFF
GO TOP
SKIP 2
SET DELETED ON
SKIP 0
? RECNO(), DELETED()
GO TOP
SKIP 1.5
? RECNO()
GO BOTTOM
SKIP -1.5
? RECNO()
GO TOP
SKIP 0.5
? RECNO()";
        assert_eq!(
            table_output(source, 0, flags),
            "\r\n6\r\n2\r\n8 .F. .T.\r\n4\r\n2 .T. .F.\r\n3 .T.\r\n4\r\n4\r\n2"
        );
    }

    #[test]
    fn skip_scan_budget_bounds_filtered_work_without_moving_the_cursor() {
        let bytes = table_bytes(0, &[false, true, true, false]);
        let table = Table::parse(&bytes).unwrap();
        let mut area = WorkArea::new(None, table.into_owned(), false);
        area.skip_scan_left = 2;
        let error = area.skip(1, true, 1).unwrap_err();
        assert_eq!(error.message(), "record navigation work limit exceeded");
        assert_eq!(error.code(), None);
        assert_eq!(area.position, 0);
        assert!(!area.before_first);
    }

    #[test]
    fn empty_and_fully_hidden_tables_report_eof_after_go_top() {
        let source = "
SET DELETED ON
GO TOP
? RECCOUNT(), RECNO(), EOF(), DELETED()
COUNT TO visible
? visible, RECNO(), EOF()";
        assert_eq!(table_output(source, 0, &[]), "\r\n0 1 .T. .F.\r\n0 1 .T.");
        assert_eq!(
            table_output(source, 0, &[true, true]),
            "\r\n2 3 .T. .F.\r\n0 3 .T."
        );
        let edges = "SET DELETED ON\nGO TOP\n? BOF(), EOF()\nGO BOTTOM\n? BOF(), EOF()";
        assert_eq!(table_output(edges, 0, &[]), "\r\n.T. .T.\r\n.T. .T.");
        assert_eq!(
            table_output(edges, 0, &[true, true]),
            "\r\n.F. .T.\r\n.T. .T."
        );
    }

    #[test]
    fn table_operations_report_the_source_line_without_a_work_area() {
        for (source, operation) in [
            ("? RECCOUNT()", "RECCOUNT()"),
            ("? FCOUNT()", "FCOUNT()"),
            ("? CPDBF()", "CPDBF()"),
            ("? RECNO()", "RECNO()"),
            ("? DELETED()", "DELETED()"),
            ("? EOF()", "EOF()"),
            ("? BOF()", "BOF()"),
            ("COUNT TO n", "COUNT"),
            ("GO TOP", "GO TOP"),
            ("GO BOTTOM", "GO BOTTOM"),
            ("SKIP", "SKIP"),
            ("SKIP -1", "SKIP"),
        ] {
            let error = run(&format!("* comment\n{source}"), &mut Vec::new()).unwrap_err();
            assert_eq!(
                error.to_string(),
                format!("line 2: {operation} requires an open table in the current work area")
            );
        }
        assert_eq!(
            output("count = 1\ngo = 2\nskip = 3\n? count, go, skip"),
            "\r\n1 2 3"
        );
    }

    #[test]
    fn source_is_case_insensitive_and_output_precedes_values_with_crlf() {
        let source = "\u{feff}  * comment\r\n\
                      NoTe continued comment;\r\n\
                      ? 'ignored'\r\n\
                      lOcAl lcText, llInitial\r\n\
                      m.lcTEXT = ['quoted' \"words\"] && comment\r\n\
                      ? m.lctext, llInitial\r\n\
                      ?? '!', '!'\r\n\
                      ?\r\n\
                      ?? 'x; && y'\r\n";
        assert_eq!(output(source), "\r\n'quoted' \"words\" .F.! !\r\nx; && y");
    }

    #[test]
    fn arithmetic_precedence_and_continuation() {
        assert_eq!(
            output(
                "? 2 + 3 * ; && continued\n 4, (2 + 3) * 4, 3 ** 2, -2 ^ 2\n? 20 % 3 * 2, -5 % 3, 5 % -3, 7 / 2, +.5, 1.25e2"
            ),
            "\r\n14 20 9 -4\r\n2 1 -1 3.5 0.5 125"
        );
    }

    #[test]
    fn character_equality_and_concatenation() {
        let source = "
? 'abc' = 'ab', 'ab' = 'abc', 'abc' == 'ab', 'ab ' # 'ab'
SET EXACT ON
? 'ab' = 'ab ', 'ab' == 'ab ', 'ab' != 'ab '
SET EXACT OFF
? 'ab' <= 'abc', 'ab' <> 'abc', 'ab' > 'aa', 'ab' $ 'cabc'
? '[' + ('a ' + 'b') + ']', '[' + ('a ' - 'b') + ']'
? '[' + ('a  ' - ' b ') + ']', '[' + ('  ' - 'b') + ']'
? '[' + ('' - '  b ') + ']', '[' + ('a  ' - '') + ']', '[' + ('a' - 'b') + ']'
? '[' + ('a \t' - 'b') + ']'";
        assert_eq!(
            output(source),
            concat!(
                "\r\n.T. .F. .F. .F.\r\n.T. .F. .F.\r\n.T. .T. .T. .T.",
                "\r\n[a b] [ab ]\r\n[a b   ] [b  ]",
                "\r\n[  b ] [a  ] [ab]\r\n[a \tb]"
            )
        );
    }

    #[test]
    fn functions_and_three_valued_logic() {
        let source = "
? len('abc '), upper('aBc'), lower('A--B'), '[' + alltrim(' x ') + ']'
? '[' + ltrim(' x ') + ']', '[' + rtrim(' x ') + ']', trim('y ')
? val('  -1.25e2end'), val('xyz'), val('+.8'), abs(-2), int(-2.8)
? isnull(.null.), isnull(.F.), nvl(.NULL., 'nvl'), nvl(8, 9), len(.NULL.)
? .F. and (1 / 0 = 0), .T. .OR. undefined, iif(.NULL., 1 / 0, 'else')
? .NULL. AND .F., .F. AND .NULL., .NULL. AND .T., .NULL. OR .F.
? .NULL. OR .T., .T. OR .NULL., .NOT. .NULL., 2 + .NULL., .NULL. = .NULL.
? NOT 1 = 2 AND .t., !.F., .F. .OR. .F. .AND. .T.";
        assert_eq!(
            output(source),
            concat!(
                "\r\n4 ABC a--b [x]\r\n[x ] [ x] y\r\n-125 0 0.8 2 -2",
                "\r\n.T. .F. nvl 8 .NULL.\r\n.F. .T. else",
                "\r\n.F. .F. .NULL. .NULL.\r\n.T. .T. .NULL. .NULL. .NULL.",
                "\r\n.T. .T. .F."
            )
        );
    }

    #[test]
    fn asc_and_chr_preserve_all_projected_bytes() {
        let source = r#"
FOR i = 0 TO 255
   IF ASC(CHR(i)) <> i
      ? 'byte mismatch', i
   ENDIF
ENDFOR
? ASC('AZ'), ASC(CHR(0)), ASC(CHR(130)), ASC(CHR(129)), ASC(CHR(255)), LEN(CHR(0))
? ASC(.NULL.), CHR(.NULL.)
"#;
        assert_eq!(output(source), "\r\n65 0 130 129 255 1\r\n.NULL. .NULL.");
    }

    #[test]
    fn cpconvert_projects_destination_bytes_for_subsequent_operations() {
        let source = r#"
? ASC(CPCONVERT(437, 1252, CHR(130))), ASC(CPCONVERT(1252, 437, CHR(233)))
? ASC(CPCONVERT(850, 1252, CHR(155))), ASC(CPCONVERT(437, 1252, CHR(155)))
? ASC(CPCONVERT(850, 850, CHR(155))), LEN(CPCONVERT(437, 1252, CHR(0) + CHR(130)))
? 'Jos' + CPCONVERT(437, 1252, CHR(130)), CPCONVERT(437, 1252, .NULL.)
"#;
        assert_eq!(
            output(source),
            "\r\n233 130\r\n248 162\r\n155 2\r\nJosé .NULL."
        );
    }

    #[test]
    fn code_page_functions_report_unsupported_inputs_at_the_call_line() {
        for (expression, message) in [
            ("ASC('')", "ASC requires a nonempty character value"),
            ("CHR(-1)", "CHR requires an integer from 0 to 255"),
            ("CHR(65.5)", "CHR requires an integer from 0 to 255"),
            ("CHR(256)", "CHR requires an integer from 0 to 255"),
            (
                "CPCONVERT(437.5, 1252, 'A')",
                "integer code page identifiers",
            ),
            ("CPCONVERT(65535, 1252, 'A')", "unsupported code page 65535"),
            ("CPCONVERT(1252, 850, CHR(129))", "undefined byte 0x81"),
            (
                "CPCONVERT(437, 1252, CHR(179))",
                "unrepresentable in code page 1252",
            ),
        ] {
            let source = format!("* comment\nx = {expression}");
            let error = run(&source, &mut Vec::new()).unwrap_err();
            assert_eq!(error.line(), 2, "{expression}");
            assert!(error.to_string().contains(message), "{expression}: {error}");
        }
    }

    #[test]
    fn bounded_control_and_memory_variables() {
        let source = "
LOCAL lnIndex, lcLetter
STORE 0 TO m.lnIndex, lnSum
DO WHILE lnIndex < 20
    m.lnIndex = lnIndex + 1
    IF lnIndex = 2 THEN
        LOOP
    ENDIF
    IF lnIndex = 5
        EXIT
    ENDIF
    lnSum = lnSum + lnIndex
ENDDO
IF .NULL.
    ? 'unreached'
ELSE
    IF lnSum = 8
        lcLetter = 'ok'
    ENDIF
    ? lcLetter, lnIndex, lnSum
ENDIf
RETURN 123
? 'unreached'";
        assert_eq!(output(source), "\r\nok 5 8");
    }

    #[test]
    fn for_and_do_case_follow_control_flow_and_hold_initial_bounds() {
        let source = r#"
LOCAL out, i, j, k, n, lim, delta
out = ""
lim = 4
delta = 1
FOR i = 1 TO lim STEP delta
   lim = 1
   delta = 9
   DO CASE
   CASE i = 1
      out = out + "A"
   CASE i = 2
      out = out + "B"
      LOOP
   OTHERWISE
      out = out + "C"
   ENDCASE
   out = out + "D"
NEXT
FOR j = 4 TO 0 STEP -2
   IF j = 0
      EXIT
   ENDIF
   out = out + "E"
ENDFOR
FOR k = 5 TO 3
   out = out + "wrong"
ENDFOR
FOR n = 1 TO 5
   n = n + 1
   EXIT
ENDFOR
DO CASE
CASE .T.
   out = out + "F"
CASE 1 / 0 > 0
   out = out + "wrong"
ENDCASE
? out, i, j, k, n
"#;
        assert_eq!(output(source), "\r\nADBCDCDEEF 5 0 5 2");
    }

    #[test]
    fn for_observes_counter_changes_and_propagates_routine_return() {
        let source = r#"
FOR i = 1 TO 5
   ?? i
   i = i + 1
ENDFOR
? i, firstMatch()
FUNCTION firstMatch
LOCAL i
FOR m.i = 1 TO 3
   DO CASE
   CASE i = 2
      RETURN i
   ENDCASE
ENDFOR
RETURN -1
ENDFUNC
"#;
        assert_eq!(output(source), "135\r\n7 2");
    }

    #[test]
    fn invalid_for_and_case_blocks_are_rejected_before_execution() {
        for (source, message) in [
            ("? 1\nFOR i = 1\nNEXT", "expected TO"),
            ("? 1\nFOR i = 1 TO 3\nNEXT i", "unexpected token"),
            ("? 1\nFOR i = 1 TO 3\nENDDO", "expected ENDFOR"),
            ("? 1\nDO CASE\nOTHERWISE\nENDCASE", "expected CASE"),
            (
                "? 1\nDO CASE\nCASE .T.\nOTHERWISE\nCASE .F.\nENDCASE",
                "expected ENDCASE",
            ),
            ("? 1\nCASE .T.", "unexpected block terminator"),
        ] {
            let mut bytes = Vec::new();
            assert!(
                run(source, &mut bytes)
                    .unwrap_err()
                    .to_string()
                    .contains(message)
            );
            assert!(bytes.is_empty());
        }
    }

    #[test]
    fn empty_for_loops_are_bounded_and_invalid_numeric_controls_report_lines() {
        let error = run("FOR i = 1 TO 1e6\nNEXT", &mut Vec::new()).unwrap_err();
        assert_eq!(error.line(), 1);
        assert!(error.to_string().contains("step limit"));
        let error = run("FOR i = 1 TO 3 STEP 0\nNEXT", &mut Vec::new()).unwrap_err();
        assert!(error.to_string().contains("nonzero STEP"));
        let error = run("FOR i = 1 TO 3\ni = 'text'\nNEXT", &mut Vec::new()).unwrap_err();
        assert!(error.to_string().contains("counter must remain numeric"));
        let error = run("FOR i = 1 TO .T.\nNEXT", &mut Vec::new()).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("bounds and STEP must be numeric")
        );
    }

    #[test]
    fn validates_all_syntax_before_output() {
        let mut bytes = Vec::new();
        for (source, line, message) in [
            (
                "? 1\r\nIF .F.\r\n? fopen()\r\nENDIF",
                3,
                "requires 1 or 2 argument",
            ),
            ("? 1\r? 2\rRUN hostname", 3, "unsupported statement"),
            ("IF .T.\nENDDO", 2, "expected ENDIF"),
            ("DO WHILE .T.\nEXIT", 1, "missing ENDDO"),
            ("? 1\nEXIT", 2, "enclosing DO WHILE"),
            ("? 1\n? 2 ;", 2, "unfinished line continuation"),
            ("? 1 ; ? 2", 1, "continuation marker"),
            ("? 1 ;\n + ~", 2, "unsupported character"),
            ("? 1 ;\n + @", 2, "expected expression"),
            ("LOCAL var AS Character", 1, "unexpected token"),
            ("? LEN('a', 'b')", 1, "requires 1 argument"),
            ("? 'café'", 1, "must use ASCII"),
        ] {
            let error = run(source, &mut bytes).unwrap_err();
            assert_eq!(error.line(), line, "{source}");
            assert!(error.to_string().contains(message), "{error}");
            assert!(bytes.is_empty(), "{source}");
        }
    }

    #[test]
    fn reports_documented_numbers_and_unhandled_error_statements() {
        let mut session = CommandSession::default();
        for (source, code, message) in [
            ("? absent", Some(12), "undefined memory variable ABSENT"),
            ("SELECT missing", Some(13), "unknown table alias MISSING"),
            ("? 1 + 'a'", Some(9), "operands have incompatible types"),
            ("ERROR 1307", Some(1307), "Cannot divide by 0."),
            (
                "ERROR 2202",
                Some(2202),
                "Buffer manager internal consistency error",
            ),
            ("ERROR '<sample>'", Some(1098), "<sample>"),
            (
                "ERROR 65535",
                None,
                "ERROR number 65535 is outside the documented profile",
            ),
            (
                "ERROR 1.5",
                None,
                "ERROR requires a documented integer code or a character message",
            ),
            ("? unsupported()", None, "unsupported function UNSUPPORTED"),
        ] {
            let error = session.execute(source, &mut Vec::new()).unwrap_err();
            assert_eq!(error.code(), code, "{source}");
            assert_eq!(error.message(), message, "{source}");
        }
        let mut bytes = Vec::new();
        let error = session
            .execute("? 'before'\nERROR 'stop'\n? 'after'", &mut bytes)
            .unwrap_err();
        assert_eq!(error.line(), 2);
        session.execute("? ERROR()", &mut bytes).unwrap();
        assert_eq!(bytes, b"\r\nbefore\r\n0");
    }

    #[test]
    fn documents_each_error_number_once() {
        let entries = error_catalog().collect::<Vec<_>>();
        assert_eq!(entries.len(), 853);
        assert!(entries.windows(2).all(|pair| pair[0].code < pair[1].code));
        assert_eq!(
            entries
                .iter()
                .filter(|entry| entry.runtime_condition().is_some())
                .count(),
            11
        );
        assert_eq!(
            error_reference(2087).unwrap().url(),
            "https://www.vfphelp.com/vfp9/html/35ad7206-ca40-43e7-82fd-19e9f64e1782.htm"
        );
    }

    #[test]
    fn reports_runtime_and_output_errors_with_lines() {
        let error = run("? 1\r\n? (;\r\n  1 / 0)", &mut Vec::new()).unwrap_err();
        assert_eq!(error.to_string(), "line 3: division by zero");
        assert_eq!(error.code(), Some(1307));
        let error = run("testValue = 4\nLOCAL testValue", &mut Vec::new()).unwrap_err();
        assert_eq!(
            error.to_string(),
            "line 2: LOCAL follows assignment to TESTVALUE"
        );

        struct Broken;
        impl Write for Broken {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                Err(std::io::Error::other("unwritable"))
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let error = run("* comment\n?? 'text'", &mut Broken).unwrap_err();
        assert_eq!(error.to_string(), "line 2: output error: unwritable");
    }

    #[test]
    fn enforces_execution_limit_even_for_an_empty_loop() {
        let error = run("DO WHILE .T.\nENDDO", &mut Vec::new()).unwrap_err();
        assert_eq!(error.to_string(), "line 1: execution step limit exceeded");
    }

    #[test]
    fn bounds_lexing_and_evaluation() {
        let cases = [
            (" ".repeat(MAX_SOURCE_BYTES + 1), "source size"),
            (
                format!("? {}", "1+".repeat(MAX_LINE_TOKENS)),
                "statement token",
            ),
            (
                format!(
                    "{}{}",
                    "IF .T.\n".repeat(MAX_NESTING + 1),
                    "ENDIF\n".repeat(MAX_NESTING + 1)
                ),
                "block nesting",
            ),
            (
                "cText = 'x'\nDO WHILE .T.\ncText = cText + cText\nENDDO".to_owned(),
                "string work",
            ),
        ];
        for (source, message) in cases {
            let error = run(&source, &mut Vec::new()).unwrap_err();
            assert!(error.to_string().contains(message), "{error}");
        }
    }
}
