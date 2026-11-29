//! Execute a PRG with the bounded project host used by the IDE.

use std::borrow::Cow;
use std::cell::RefCell;
use std::error::Error;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use super::source_editor::decode_source;
use heritage_foxpro::{
    data_session::DataSession,
    prg::{self, ir::HeritageIrV1},
};

use super::paths::{MAX_DBF_BYTES, has_extension, read_input, resolve, scoped_path, sidecar};

pub(crate) const MAX_PRG_BYTES: usize = 1024 * 1024;
const MAX_INVOCATIONS: usize = 64;
const MAX_SOURCE_BYTES: usize = 4 * MAX_PRG_BYTES;
const PROGRAM_EXTENSIONS: &[&str] = &["prg", "mpr", "qpr"];
const LIBRARY_EXTENSIONS: &[&str] = &["prg", "vcx", "mpr"];
pub(crate) const MAX_ACTIVE_FORMS: usize = 16;

pub(crate) struct LaunchedForms {
    pub(crate) paths: Vec<PathBuf>,
    pub(crate) execution: FormExecution,
}

#[derive(Default)]
pub(crate) struct FormExecution {
    procedural: prg::ProceduralState,
    project: Option<ProjectProgram>,
    output: EventOutput,
}

impl FormExecution {
    pub(crate) fn with_data_session(data: DataSession) -> Self {
        Self {
            procedural: prg::ProceduralState::with_data_session(data),
            ..Self::default()
        }
    }

    pub(crate) fn with_workspace(data: DataSession, root: &Path, directory: &Path) -> Self {
        let mut project = ProjectProgram::new(root, directory);
        project.interactive = true;
        project.reset_budget();
        project.data = data.clone();
        Self {
            procedural: prg::ProceduralState::with_data_session(data),
            project: Some(project),
            output: EventOutput::default(),
        }
    }

    pub(crate) fn data_session(&self) -> DataSession {
        self.procedural.data_session()
    }

    pub(crate) fn run_method(
        &mut self,
        program: &prg::FormMethod,
        method: &str,
        event: Option<prg::FormErrorEvent<'_>>,
        object_handler: bool,
        receiver: prg::FormObject,
        objects: &mut dyn prg::FormHost,
    ) -> Result<bool, prg::Error> {
        program.run_event(
            method,
            event,
            object_handler,
            receiver,
            prg::FormMethodSession {
                procedural: &mut self.procedural,
                host: self
                    .project
                    .as_mut()
                    .map(|project| project as &mut dyn prg::ProjectHost),
                output: &mut self.output,
                objects,
            },
        )
    }

    pub(crate) fn into_procedural(self) -> prg::ProceduralState {
        self.procedural
    }

    pub(crate) fn take_forms(&mut self) -> Vec<PathBuf> {
        self.project
            .as_mut()
            .map_or_else(Vec::new, |project| std::mem::take(&mut project.forms))
    }

    pub(crate) fn set_available_forms(&mut self, slots: usize) {
        if let Some(project) = &mut self.project {
            project.form_slots = slots;
        }
    }

    pub(crate) fn begin_action(&mut self) {
        self.output.bytes.clear();
        self.output.truncated = false;
        if let Some(project) = &mut self.project {
            project.reset_budget();
        }
    }

    pub(crate) fn output(&self) -> Cow<'_, str> {
        let text = String::from_utf8_lossy(&self.output.bytes);
        if self.output.truncated {
            Cow::Owned(format!("{text}\n[Form output limit reached.]"))
        } else {
            text
        }
    }
}

pub(crate) type PumpForms =
    Box<dyn FnMut(Vec<PathBuf>, FormExecution, bool) -> Result<prg::ProceduralState, String>>;

type ModalLookup = Box<dyn Fn(&Path) -> Result<bool, String>>;

pub(crate) struct ProjectEvents {
    pub pump: PumpForms,
    pub clear: Arc<AtomicBool>,
    pub is_modal: ModalLookup,
}

pub(crate) fn run(
    root: &Path,
    directory: &Path,
    path: PathBuf,
    output: &mut dyn Write,
) -> Result<(), Box<dyn Error>> {
    run_headless(root, directory, path, false, &[], output)
}

pub(crate) fn run_headless(
    root: &Path,
    directory: &Path,
    path: PathBuf,
    compiled: bool,
    members: &[PathBuf],
    output: &mut dyn Write,
) -> Result<(), Box<dyn Error>> {
    let shared = Rc::new(RefCell::new(EventOutput::default()));
    let mut writer = SharedOutput(Rc::clone(&shared));
    let event_writer = Rc::clone(&shared);
    let event_root = root.to_owned();
    let event_members = members.to_vec();
    let mut startup = ProjectProgram::new(root, directory);
    startup.compiled = compiled;
    startup.pump = Some(Box::new(move |paths, execution, _modal| {
        open_headless_forms(
            &event_root,
            &event_members,
            paths,
            execution,
            &mut SharedOutput(Rc::clone(&event_writer)),
        )
        .map_err(|error| error.to_string())
    }));
    let result = (|| -> Result<(), Box<dyn Error>> {
        let (paths, procedural) = if has_extension(&path, "scx") {
            (
                vec![path],
                prg::ProceduralState::with_data_session(startup.data.clone()),
            )
        } else {
            let procedural = startup.run(path, &mut writer)?;
            (std::mem::take(&mut startup.forms), procedural)
        };
        open_headless_forms(
            root,
            members,
            paths,
            startup.form_execution(procedural),
            &mut writer,
        )?;
        Ok(())
    })();
    let shared = shared.borrow();
    output.write_all(&shared.bytes)?;
    if shared.truncated {
        return Err("Command output limit reached.".into());
    }
    result
}

struct SharedOutput(Rc<RefCell<EventOutput>>);

impl Write for SharedOutput {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        // PRG execution bounds its output independently.
        const LIMIT: usize = 16 * 1024 * 1024;
        let mut sink = self.0.borrow_mut();
        let take = (LIMIT - sink.bytes.len()).min(bytes.len());
        sink.bytes.extend_from_slice(&bytes[..take]);
        sink.truncated |= take != bytes.len();
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn open_headless_forms(
    root: &Path,
    members: &[PathBuf],
    paths: Vec<PathBuf>,
    execution: FormExecution,
    output: &mut dyn Write,
) -> Result<prg::ProceduralState, Box<dyn Error>> {
    let execution = Rc::new(RefCell::new(execution));
    let members: Vec<_> = members.iter().map(PathBuf::as_path).collect();
    let mut paths = std::collections::VecDeque::from(paths);
    let mut slots = MAX_ACTIVE_FORMS;
    while let Some(path) = paths.pop_front() {
        slots = slots
            .checked_sub(1)
            .ok_or("Project supports up to 16 startup forms.")?;
        execution.borrow_mut().set_available_forms(slots);
        let source = super::forms::project_source(root, &path, true, &members)?;
        let prepared = super::forms::load(source, true)?;
        let form = crate::form_engine::runtime::Session::open(prepared, Rc::clone(&execution))?;
        output.write_all(form.output().as_bytes())?;
        paths.extend(execution.borrow_mut().take_forms());
    }
    Ok(Rc::into_inner(execution)
        .expect("headless forms have closed")
        .into_inner()
        .into_procedural())
}

pub(crate) fn run_with_events(
    root: &Path,
    directory: &Path,
    path: PathBuf,
    output: &mut dyn Write,
    events: Option<ProjectEvents>,
    data: DataSession,
) -> Result<Option<LaunchedForms>, Box<dyn Error>> {
    let mut program = ProjectProgram::new(root, directory);
    program.data = data;
    if let Some(events) = events {
        program.clear = Some(events.clear);
        program.pump = Some(events.pump);
        program.is_modal = Some(events.is_modal);
    }
    let procedural = program.run(scoped_path(&path, Some(root))?, output)?;
    let paths = std::mem::take(&mut program.forms);
    Ok(
        (!paths.is_empty() || program.keep_modal_group).then(|| LaunchedForms {
            paths,
            execution: program.form_execution(procedural),
        }),
    )
}

const MAX_EVENT_OUTPUT: usize = 64 * 1024;

#[derive(Default)]
struct EventOutput {
    bytes: Vec<u8>,
    truncated: bool,
}

impl Write for EventOutput {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let take = (MAX_EVENT_OUTPUT - self.bytes.len()).min(bytes.len());
        self.bytes.extend_from_slice(&bytes[..take]);
        self.truncated |= take != bytes.len();
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub(crate) struct CommandTables(ProjectProgram);

impl CommandTables {
    pub(crate) fn new(root: &Path, directory: &Path) -> Self {
        Self(ProjectProgram::new(root, directory))
    }
}

impl prg::ProjectHost for CommandTables {
    fn file_workspace(&self) -> Option<&Path> {
        Some(&self.0.directory)
    }

    fn execute(&mut self, _: prg::ProjectCommand<'_>, _: &mut dyn Write) -> Result<(), String> {
        Err("Project execution is unavailable in the Command Window.".into())
    }

    fn read_table(&mut self, operand: &str) -> Result<Vec<u8>, String> {
        self.0.read_table_from(operand, "")
    }

    fn read_include(&mut self, name: &str, source: &str) -> Result<prg::ProjectSource, String> {
        self.0.read_include(name, source)
    }

    fn data_path(
        &mut self,
        name: &str,
        extension: &str,
        source: &str,
        create: bool,
    ) -> Result<Option<PathBuf>, String> {
        self.0.data_path(name, extension, source, create)
    }

    fn read_class_library(
        &mut self,
        operand: &str,
        source: &str,
    ) -> Result<prg::ClassLibrary, String> {
        self.0.read_class_library(operand, source)
    }

    fn read_table_asset(
        &mut self,
        operand: &str,
        source: &str,
    ) -> Result<(String, Vec<u8>), String> {
        self.0.read_table_asset(operand, source)
    }
}

pub(crate) fn debugger_host(root: &Path, directory: &Path) -> Box<dyn prg::ProjectHost> {
    Box::new(ProjectProgram::new(root, directory))
}

pub(super) struct ProjectProgram {
    root: PathBuf,
    directory: PathBuf,
    stack: Vec<PathBuf>,
    invocations_left: usize,
    source_bytes_left: usize,
    forms: Vec<PathBuf>,
    form_slots: usize,
    pump: Option<PumpForms>,
    is_modal: Option<ModalLookup>,
    clear: Option<Arc<AtomicBool>>,
    pumped: bool,
    keep_modal_group: bool,
    interactive: bool,
    compiled: bool,
    data: DataSession,
}

impl ProjectProgram {
    pub(super) fn new(root: &Path, directory: &Path) -> Self {
        Self {
            root: root.to_owned(),
            directory: directory.to_owned(),
            stack: Vec::new(),
            invocations_left: MAX_INVOCATIONS,
            source_bytes_left: MAX_SOURCE_BYTES,
            forms: Vec::new(),
            form_slots: MAX_ACTIVE_FORMS,
            pump: None,
            is_modal: None,
            clear: None,
            pumped: false,
            keep_modal_group: false,
            interactive: false,
            compiled: false,
            data: DataSession::default(),
        }
    }

    fn reset_budget(&mut self) {
        self.invocations_left = MAX_INVOCATIONS;
        self.source_bytes_left = if self.compiled {
            4 * super::bundle::MAX_IR_BYTES
        } else {
            MAX_SOURCE_BYTES
        };
    }

    fn form_execution(&self, procedural: prg::ProceduralState) -> FormExecution {
        let mut project = Self::new(&self.root, &self.directory);
        project.interactive = true;
        project.compiled = self.compiled;
        project.reset_budget();
        project.clear = self.clear.clone();
        project.data = self.data.clone();
        FormExecution {
            procedural,
            project: Some(project),
            output: EventOutput::default(),
        }
    }

    fn run(
        &mut self,
        path: PathBuf,
        output: &mut dyn Write,
    ) -> Result<prg::ProceduralState, Box<dyn Error>> {
        let data = self.data.clone();
        let result = if self.compiled {
            let (name, ir) = self.open_compiled(path)?;
            prg::run_compiled_startup(&ir, &name, self, output, data)
                .map_err(|error| error.with_program(name))
        } else {
            let entry = self.open(path)?;
            prg::run_project_startup_in_session(&entry.source, &entry.name, self, output, data)
                .map_err(|error| error.with_program(entry.name))
        };
        self.stack.pop();
        Ok(result?)
    }

    fn open(&mut self, path: PathBuf) -> Result<prg::ProjectSource, Box<dyn Error>> {
        if !PROGRAM_EXTENSIONS
            .iter()
            .any(|extension| has_extension(&path, extension))
        {
            return Err("Expected a .prg, .mpr, or .qpr project file.".into());
        }
        let (name, source) = self.open_input(&path, MAX_PRG_BYTES)?;
        let source = decode_source(&source)?;
        self.stack.push(path);
        Ok(prg::ProjectSource { name, source })
    }

    fn open_compiled(&mut self, path: PathBuf) -> Result<(String, HeritageIrV1), Box<dyn Error>> {
        let (name, bytes) = self.open_input(&path, super::bundle::MAX_IR_BYTES)?;
        let name = name
            .strip_suffix(".hwir")
            .ok_or("Invalid compiled module name.")?;
        let ir = HeritageIrV1::from_bytes(&bytes)?;
        self.stack.push(path);
        Ok((name.to_owned(), ir))
    }

    fn open_input(
        &mut self,
        path: &Path,
        max_bytes: usize,
    ) -> Result<(String, Vec<u8>), Box<dyn Error>> {
        if self.stack.len() == 8 || self.stack.iter().any(|entry| entry == path) {
            return Err("Recursive project program or call depth limit reached.".into());
        }
        self.invocations_left = self
            .invocations_left
            .checked_sub(1)
            .ok_or("Project program invocation limit reached.")?;
        let source = read_input(path, self.source_bytes_left.min(max_bytes))?;
        let name = path
            .strip_prefix(&self.root)
            .unwrap_or_else(|_| Path::new(path.file_name().unwrap_or_default()))
            .to_string_lossy()
            .into_owned();
        self.source_bytes_left -= source.len();
        Ok((name, source))
    }

    fn resolve(&self, operand: &str, extension: &str) -> Result<PathBuf, String> {
        self.resolve_from(operand, extension, "")
    }

    fn resolve_from(
        &self,
        operand: &str,
        extension: &str,
        source: &str,
    ) -> Result<PathBuf, String> {
        self.resolve_asset(operand, source, &[extension], &[extension], false)
    }

    fn resolve_program(&self, operand: &str, source: &str) -> Result<PathBuf, String> {
        self.resolve_asset(operand, source, PROGRAM_EXTENSIONS, &["prg"], true)
    }

    fn resolve_asset(
        &self,
        operand: &str,
        source: &str,
        allowed: &[&str],
        defaults: &[&str],
        search_root: bool,
    ) -> Result<PathBuf, String> {
        let name = operand.rsplit(['\\', '/']).next().unwrap_or("");
        if name.is_empty() || matches!(name, "." | "..") || operand.len() > 1024 {
            return Err("Invalid project file name.".into());
        }
        let name = Path::new(name);
        let lookup = |mut file: String, extension| {
            if self.compiled && PROGRAM_EXTENSIONS.contains(&extension) {
                file.push_str(".hwir");
            }
            self.find_file(&file, source, search_root)
        };
        let path = if name.extension().is_some() {
            let extension = allowed
                .iter()
                .copied()
                .find(|extension| has_extension(name, extension))
                .ok_or_else(|| match allowed {
                    [extension] => format!("Expected a .{extension} project file."),
                    _ => format!(
                        "Expected a project file ending in .{}.",
                        allowed.join(", .")
                    ),
                })?;
            lookup(operand.to_owned(), extension)
        } else {
            defaults
                .iter()
                .find_map(|extension| lookup(format!("{operand}.{extension}"), extension))
        };
        path.ok_or_else(|| {
            format!("Project file {operand} was not found inside the selected folder.")
        })
    }

    fn find_file(&self, file: &str, source: &str, search_root: bool) -> Option<PathBuf> {
        let caller = self
            .stack
            .last()
            .and_then(|path| path.parent())
            .unwrap_or(&self.directory);
        let source = Path::new(source);
        let source_path = self.root.join(source);
        let declaring = source_path.parent().filter(|_| {
            has_extension(source, "vcx")
                || PROGRAM_EXTENSIONS
                    .iter()
                    .any(|extension| has_extension(source, extension))
        });
        [
            self.directory.as_path(),
            declaring.unwrap_or(caller),
            caller,
        ]
        .into_iter()
        .chain(search_root.then_some(self.root.as_path()))
        .find_map(|directory| resolve(&self.root, directory, file).filter(|path| path.is_file()))
    }

    fn pump_events(
        &mut self,
        state: &mut prg::ProceduralState,
        modal: bool,
        line: usize,
    ) -> Result<(), prg::Error> {
        let paths = std::mem::take(&mut self.forms);
        let execution = self.form_execution(state.clone());
        let pump = self.pump.as_mut().expect("project event callback");
        self.pumped = true;
        self.keep_modal_group = modal;
        *state = pump(paths, execution, modal).map_err(|error| prg::Error::host(line, error))?;
        Ok(())
    }

    fn execute_command(
        &mut self,
        command: prg::ProjectCommand<'_>,
        output: &mut dyn Write,
    ) -> Result<(), Box<dyn Error>> {
        match command {
            prg::ProjectCommand::Do(target) => self
                .run(self.resolve_program(target, "")?, output)
                .map(drop),
            prg::ProjectCommand::DoForm(target) => {
                if self.forms.len() >= self.form_slots {
                    return Err("Project supports up to 16 simultaneous forms.".into());
                }
                self.forms.push(self.resolve(target, "scx")?);
                Ok(())
            }
            prg::ProjectCommand::ReadEvents if self.interactive || !self.forms.is_empty() => Ok(()),
            prg::ProjectCommand::ReadEvents => {
                Err("READ EVENTS requires at least one opened form.".into())
            }
            prg::ProjectCommand::ClearEvents => {
                if self.interactive
                    && let Some(clear) = &self.clear
                {
                    clear.store(true, Ordering::Release);
                }
                Ok(())
            }
        }
    }
}

impl prg::ProjectHost for ProjectProgram {
    fn file_workspace(&self) -> Option<&Path> {
        Some(&self.directory)
    }

    fn read_events(
        &mut self,
        state: &mut prg::ProceduralState,
        output: &mut dyn Write,
        line: usize,
    ) -> Result<(), prg::Error> {
        if self.interactive {
            return Ok(());
        }
        if self.pump.is_none() || self.forms.is_empty() && !self.pumped && self.clear.is_none() {
            return self.execute_with_diagnostic(prg::ProjectCommand::ReadEvents, output, line);
        }
        self.pump_events(state, false, line)
    }

    fn open_form(
        &mut self,
        target: &str,
        state: &mut prg::ProceduralState,
        _output: &mut dyn Write,
        line: usize,
    ) -> Result<(), prg::Error> {
        let fail = |error| prg::Error::host(line, error);
        if self.forms.len() >= self.form_slots {
            return Err(fail("Project supports up to 16 simultaneous forms.".into()));
        }
        let path = self.resolve(target, "scx").map_err(fail)?;
        let modal = self
            .is_modal
            .as_ref()
            .map_or(Ok(false), |lookup| lookup(&path))
            .map_err(fail)?;
        self.forms.push(path);
        if modal {
            self.pump_events(state, true, line)?;
        }
        Ok(())
    }

    fn enter_program_from(
        &mut self,
        target: &str,
        source: &str,
        line: usize,
    ) -> Result<Option<prg::ProjectSource>, prg::Error> {
        let path = self
            .resolve_program(target, source)
            .map_err(|error| prg::Error::host(line, error))?;
        self.open(path)
            .map(Some)
            .map_err(|error| prg::Error::host(line, error.to_string()))
    }

    fn enter_compiled_program_from(
        &mut self,
        target: &str,
        source: &str,
        line: usize,
    ) -> Result<Option<(String, HeritageIrV1)>, prg::Error> {
        if !self.compiled {
            return Ok(None);
        }
        let path = self
            .resolve_program(target, source)
            .map_err(|error| prg::Error::host(line, error))?;
        self.open_compiled(path)
            .map(Some)
            .map_err(|error| prg::Error::host(line, error.to_string()))
    }

    fn leave_program(&mut self) {
        self.stack.pop();
    }

    fn read_include(&mut self, name: &str, source: &str) -> Result<prg::ProjectSource, String> {
        let caller = self.root.join(source);
        let directory = caller
            .parent()
            .filter(|_| !source.is_empty())
            .unwrap_or(&self.directory);
        let path = resolve(&self.root, directory, name)
            .or_else(|| resolve(&self.root, &self.directory, name))
            .filter(|path| path.is_file())
            .ok_or("Include file was not found in the workspace.")?;
        let bytes = read_input(&path, MAX_PRG_BYTES).map_err(|error| error.to_string())?;
        let source = decode_source(&bytes).map_err(|error| error.to_string())?;
        let name = path
            .strip_prefix(&self.root)
            .map_err(|error| error.to_string())?
            .to_string_lossy()
            .into_owned();
        Ok(prg::ProjectSource { name, source })
    }

    fn data_path(
        &mut self,
        name: &str,
        extension: &str,
        source: &str,
        create: bool,
    ) -> Result<Option<PathBuf>, String> {
        if !create {
            return self.resolve_from(name, extension, source).map(Some);
        }
        let file = if Path::new(name).extension().is_none() {
            format!("{name}.{extension}")
        } else if has_extension(Path::new(name), extension) {
            name.to_owned()
        } else {
            return Err(format!("Expected a .{extension} file."));
        };
        super::paths::new_path(&self.root, &self.directory, &file)
            .map(Some)
            .ok_or_else(|| "Data file must be inside the selected workspace.".into())
    }

    fn read_table_from(&mut self, operand: &str, source: &str) -> Result<Vec<u8>, String> {
        self.read_table_asset(operand, source)
            .map(|(_, bytes)| bytes)
    }

    fn read_class_library(
        &mut self,
        operand: &str,
        source: &str,
    ) -> Result<prg::ClassLibrary, String> {
        const MAX_CLASS_FILE: usize = 32 * 1024 * 1024;
        let path = self.resolve_asset(
            operand,
            source,
            LIBRARY_EXTENSIONS,
            LIBRARY_EXTENSIONS,
            true,
        )?;
        let name = path
            .strip_prefix(&self.root)
            .map_err(|error| error.to_string())?
            .to_string_lossy()
            .into_owned();
        let read = |path: &Path, limit| read_input(path, limit).map_err(|error| error.to_string());
        if has_extension(&path, "vcx") {
            let memo = sidecar(&self.root, &path, "vct")
                .ok_or("Missing visual class memo file (.vct).")?;
            Ok(prg::ClassLibrary::Visual {
                name,
                table: read(&path, MAX_CLASS_FILE)?,
                memo: read(&memo, MAX_CLASS_FILE)?,
            })
        } else if self.compiled {
            let bytes = read(&path, super::bundle::MAX_IR_BYTES)?;
            let ir = HeritageIrV1::from_bytes(&bytes).map_err(|error| error.to_string())?;
            let name = name
                .strip_suffix(".hwir")
                .ok_or("Invalid compiled class library name.")?;
            Ok(prg::ClassLibrary::Compiled {
                name: name.to_owned(),
                ir,
            })
        } else {
            let bytes = read(&path, MAX_PRG_BYTES)?;
            let source = decode_source(&bytes).map_err(|error| error.to_string())?;
            Ok(prg::ClassLibrary::Program(prg::ProjectSource {
                name,
                source,
            }))
        }
    }

    fn read_table_asset(
        &mut self,
        operand: &str,
        source: &str,
    ) -> Result<(String, Vec<u8>), String> {
        let path = self.resolve_from(operand, "dbf", source)?;
        let bytes = read_input(&path, MAX_DBF_BYTES).map_err(|error| error.to_string())?;
        let relative = path
            .strip_prefix(&self.root)
            .map_err(|error| error.to_string())?;
        Ok((relative.to_string_lossy().into_owned(), bytes))
    }

    fn execute(
        &mut self,
        command: prg::ProjectCommand<'_>,
        output: &mut dyn Write,
    ) -> Result<(), String> {
        self.execute_command(command, output)
            .map_err(|error| error.to_string())
    }

    fn execute_with_diagnostic(
        &mut self,
        command: prg::ProjectCommand<'_>,
        output: &mut dyn Write,
        line: usize,
    ) -> Result<(), prg::Error> {
        self.execute_command(command, output).map_err(|error| {
            match error.downcast::<prg::Error>() {
                Ok(diagnostic) => *diagnostic,
                Err(other) => prg::Error::host(line, other.to_string()),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use heritage_foxpro::dbf;
    use std::fs;
    use std::sync::atomic::AtomicUsize;

    struct Workspace(PathBuf);

    impl Workspace {
        fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let root = std::env::temp_dir().canonicalize().unwrap().join(format!(
                "heritage-foxpro-program-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&root).unwrap();
            Self(root)
        }

        fn write(&self, name: &str, bytes: &[u8]) {
            fs::write(self.0.join(name), bytes).unwrap();
        }

        fn run(&self, source: &str) -> Result<Vec<u8>, prg::Error> {
            let mut host = ProjectProgram::new(&self.0, &self.0);
            let mut output = Vec::new();
            prg::run_in_project(source, &mut host, &mut output)?;
            Ok(output)
        }
    }

    impl Drop for Workspace {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    // Independently authored binary inputs for the Visual FoxPro 9.0 SP2 profile.
    #[test]
    fn project_loads_binary_class_libraries_by_stem_and_explicit_extension() {
        let workspace = Workspace::new();
        let (table, memo) = dbf::create(&[
            ("PLATFORM", b'C', 8, 0),
            ("CLASS", b'M', 4, 0),
            ("CLASSLOC", b'M', 4, 0),
            ("BASECLASS", b'M', 4, 0),
            ("OBJNAME", b'M', 4, 0),
            ("PARENT", b'M', 4, 0),
            ("PROPERTIES", b'M', 4, 0),
        ])
        .unwrap();
        let mut memo = memo.unwrap();
        let mut editor = dbf::Editor::new(table).unwrap();
        let row = editor.append_blank().unwrap();
        editor.set(row, "PLATFORM", b"WINDOWS", false).unwrap();
        for (field, text) in [
            ("CLASS", "custom"),
            ("BASECLASS", "custom"),
            ("OBJNAME", "Widget"),
            ("PROPERTIES", "Width = 42"),
        ] {
            let pointer = dbf::append_memo(&mut memo, text.as_bytes()).unwrap();
            editor.set(row, field, &pointer, false).unwrap();
        }
        workspace.write("Controls.VCX", &editor.finish());
        workspace.write("CONTROLS.VcT", &memo);

        for library in ["controls", "controls.vcx"] {
            let output = workspace
                .run(&format!(
                    "SET CLASSLIB TO {library}\nobj = CREATEOBJECT('Widget')\n? obj.Width"
                ))
                .unwrap();
            assert_eq!(output, b"\r\n42", "{library}");
        }
        let error = workspace.run("SET PROCEDURE TO controls.vcx").unwrap_err();
        assert!(
            error
                .to_string()
                .contains("SET PROCEDURE requires a program library")
        );
    }

    #[test]
    fn project_use_reads_mixed_case_fpt_and_empty_memo_pointers() {
        let workspace = Workspace::new();
        let (table, memo) = dbf::create(&[("notes", b'M', 4, 0)]).unwrap();
        let mut memo = memo.unwrap();
        let mut editor = dbf::Editor::new(table).unwrap();
        let row = editor.append_blank().unwrap();
        let pointer = dbf::append_memo(&mut memo, b"caf\xe9").unwrap();
        editor.set(row, "notes", &pointer, false).unwrap();
        editor.append_blank().unwrap();
        workspace.write("Notes.DBF", &editor.finish());
        workspace.write("NOTES.FPT", &memo);

        let output = workspace
            .run("USE notes NOUPDATE\n? notes.notes\nSKIP\n? EMPTY(notes.notes)")
            .unwrap();
        assert_eq!(output, "\r\ncafé\r\n.T.".as_bytes());

        workspace.write("NOTES.FPT", &[0; 8]);
        let error = workspace
            .run("USE notes NOUPDATE\n? notes.notes")
            .unwrap_err();
        assert!(error.to_string().contains("truncated file header"));
    }

    #[test]
    fn project_use_accepts_an_empty_fpt_when_all_memos_are_empty() {
        let workspace = Workspace::new();
        let (table, _) = dbf::create(&[("notes", b'M', 4, 0), ("picture", b'G', 4, 0)]).unwrap();
        let mut editor = dbf::Editor::new(table).unwrap();
        editor.append_blank().unwrap();
        workspace.write("Notes.DBF", &editor.finish());
        workspace.write("NOTES.FPT", &[]);

        let output = workspace
            .run("USE notes NOUPDATE\n? EMPTY(notes.notes)")
            .unwrap();
        assert_eq!(output, b"\r\n.T.");

        workspace.write("NOTES.FPT", &[0; 8]);
        let error = workspace
            .run("USE notes NOUPDATE\n? EMPTY(notes.notes)")
            .unwrap_err();
        assert!(error.to_string().contains("truncated file header"));
    }
}
