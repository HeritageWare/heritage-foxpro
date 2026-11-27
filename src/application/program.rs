//! Execute a PRG with the bounded project host used by the IDE.

use std::io::Write;
use std::path::{Path, PathBuf};

use heritage_foxpro::{prg, text::decode_windows_1252};

use super::paths::{has_extension, read_input, resolve};

pub(crate) const MAX_PRG_BYTES: usize = 1024 * 1024;

pub(crate) fn run(
    root: &Path,
    directory: &Path,
    path: PathBuf,
    output: &mut dyn Write,
) -> Result<Option<PathBuf>, String> {
    let mut program = ProjectProgram {
        root,
        directory,
        stack: Vec::new(),
        invocations_left: 64,
        source_bytes_left: 4 * MAX_PRG_BYTES,
        form: None,
    };
    program.run(path, output)?;
    Ok(program.form)
}

struct ProjectProgram<'a> {
    root: &'a Path,
    directory: &'a Path,
    stack: Vec<PathBuf>,
    invocations_left: usize,
    source_bytes_left: usize,
    form: Option<PathBuf>,
}

impl ProjectProgram<'_> {
    fn run(&mut self, path: PathBuf, output: &mut dyn Write) -> Result<(), String> {
        if self.stack.len() == 8 || self.stack.contains(&path) {
            return Err("Recursive project program or call depth limit reached.".into());
        }
        self.invocations_left = self
            .invocations_left
            .checked_sub(1)
            .ok_or("Project program invocation limit reached.")?;
        let source = read_input(&path, self.source_bytes_left.min(MAX_PRG_BYTES))
            .map_err(|error| error.to_string())?;
        self.source_bytes_left -= source.len();
        self.stack.push(path);
        let result = prg::run_in_project(&decode_windows_1252(&source), self, output)
            .map_err(|error| error.to_string());
        self.stack.pop();
        result
    }

    fn resolve(&self, operand: &str, extension: &str) -> Result<PathBuf, String> {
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
            .unwrap_or(self.directory);
        [self.directory, caller]
            .into_iter()
            .find_map(|directory| {
                resolve(self.root, directory, &file).filter(|path| path.is_file())
            })
            .ok_or_else(|| format!("Project file {file} was not found inside the selected folder."))
    }
}

impl prg::ProjectHost for ProjectProgram<'_> {
    fn execute(
        &mut self,
        command: prg::ProjectCommand<'_>,
        output: &mut dyn Write,
    ) -> Result<(), String> {
        match command {
            prg::ProjectCommand::Do(target) => self.run(self.resolve(target, "prg")?, output),
            prg::ProjectCommand::DoForm(target) => {
                if self.form.is_some() {
                    return Err("Project startup supports one form.".into());
                }
                self.form = Some(self.resolve(target, "scx")?);
                Ok(())
            }
            prg::ProjectCommand::ReadEvents if self.stack.len() == 1 && self.form.is_some() => {
                Ok(())
            }
            prg::ProjectCommand::ReadEvents => {
                Err("READ EVENTS requires a form launched by the entry program.".into())
            }
        }
    }
}
