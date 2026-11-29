//! Execute a PRG with the bounded project host used by the IDE.

use std::borrow::Cow;
use std::error::Error;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use super::source_editor::decode_source;
use heritage_foxpro::{data_session::DataSession, prg};

use super::paths::{MAX_DBF_BYTES, has_extension, read_input, resolve, sidecar};

pub(crate) const MAX_PRG_BYTES: usize = 1024 * 1024;
const MAX_INVOCATIONS: usize = 64;
const MAX_SOURCE_BYTES: usize = 4 * MAX_PRG_BYTES;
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
            project.invocations_left = MAX_INVOCATIONS;
            project.source_bytes_left = MAX_SOURCE_BYTES;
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
) -> Result<Option<LaunchedForms>, Box<dyn Error>> {
    run_with_events(root, directory, path, output, None, DataSession::default())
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
    let procedural = program.run(path, output)?;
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
    fn execute(&mut self, _: prg::ProjectCommand<'_>, _: &mut dyn Write) -> Result<(), String> {
        Err("Project execution is unavailable in the Command Window.".into())
    }

    fn read_table(&mut self, operand: &str) -> Result<Vec<u8>, String> {
        self.0.read_table_from(operand, "")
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

struct ProjectProgram {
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
    data: DataSession,
}

impl ProjectProgram {
    fn new(root: &Path, directory: &Path) -> Self {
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
            data: DataSession::default(),
        }
    }

    fn form_execution(&self, procedural: prg::ProceduralState) -> FormExecution {
        let mut project = Self::new(&self.root, &self.directory);
        project.interactive = true;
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
        let entry = self.open(path)?;
        let data = self.data.clone();
        let result =
            prg::run_project_startup_in_session(&entry.source, &entry.name, self, output, data)
                .map_err(|error| error.with_program(entry.name));
        self.stack.pop();
        Ok(result?)
    }

    fn open(&mut self, path: PathBuf) -> Result<prg::ProjectSource, Box<dyn Error>> {
        if self.stack.len() == 8 || self.stack.contains(&path) {
            return Err("Recursive project program or call depth limit reached.".into());
        }
        self.invocations_left = self
            .invocations_left
            .checked_sub(1)
            .ok_or("Project program invocation limit reached.")?;
        let source = read_input(&path, self.source_bytes_left.min(MAX_PRG_BYTES))?;
        let name = path
            .strip_prefix(&self.root)
            .unwrap_or_else(|_| Path::new(path.file_name().unwrap_or_default()))
            .to_string_lossy()
            .into_owned();
        let text = decode_source(&source)?;
        self.source_bytes_left -= source.len();
        self.stack.push(path);
        Ok(prg::ProjectSource { name, source: text })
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
        let name = operand.rsplit(['\\', '/']).next().unwrap_or("");
        if name.is_empty() || matches!(name, "." | "..") || operand.len() > 1024 {
            return Err("Invalid project file name.".into());
        }
        let mut file = operand.to_owned();
        if Path::new(name).extension().is_none() {
            file.push('.');
            file.push_str(extension);
        } else if !has_extension(Path::new(name), extension) {
            return Err(format!("Expected a .{extension} project file."));
        }
        let caller = self
            .stack
            .last()
            .and_then(|path| path.parent())
            .unwrap_or(&self.directory);
        let source = Path::new(source);
        let source_path = self.root.join(source);
        let declaring = source_path
            .parent()
            .filter(|_| has_extension(source, "prg") || has_extension(source, "vcx"));
        [
            self.directory.as_path(),
            declaring.unwrap_or(caller),
            caller,
        ]
        .into_iter()
        .find_map(|directory| resolve(&self.root, directory, &file).filter(|path| path.is_file()))
        .ok_or_else(|| format!("Project file {file} was not found inside the selected folder."))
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
            prg::ProjectCommand::Do(target) => {
                self.run(self.resolve(target, "prg")?, output).map(drop)
            }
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
    fn read_events(
        &mut self,
        state: &mut prg::ProceduralState,
        output: &mut dyn Write,
        line: usize,
    ) -> Result<(), prg::Error> {
        if self.interactive {
            return Ok(());
        }
        if self.pump.is_none() || self.forms.is_empty() && !self.pumped {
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
            .resolve_from(target, "prg", source)
            .map_err(|error| prg::Error::host(line, error))?;
        self.open(path)
            .map(Some)
            .map_err(|error| prg::Error::host(line, error.to_string()))
    }

    fn leave_program(&mut self) {
        self.stack.pop();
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
        let path = match Path::new(operand)
            .extension()
            .and_then(|value| value.to_str())
        {
            Some(extension) if extension.eq_ignore_ascii_case("vcx") => {
                self.resolve_from(operand, "vcx", source)?
            }
            Some(extension) if extension.eq_ignore_ascii_case("prg") => {
                self.resolve_from(operand, "prg", source)?
            }
            None => self
                .resolve_from(operand, "prg", source)
                .or_else(|_| self.resolve_from(operand, "vcx", source))?,
            _ => return Err("Expected a .prg or .vcx class library.".into()),
        };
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
