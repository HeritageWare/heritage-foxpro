//! Execute scoped standard-library commands against live PRG state.

use std::collections::HashMap;
use std::path::{Component, Path};
use std::sync::Arc;

use super::data_commands::{Edit, field_value, routine_names};
use super::report::display_value;
use super::standard_functions::{
    array_error, array_value, character, from_array_value, make_array,
};
use super::stdlib::arrays;
use super::stdlib::commands::{
    AggregateSpec, AggregateTarget, AppendFromSpec, AssertResponse, CommandValue, CopyFormat,
    CopySpec, GatherMode, GatherSpec, LoopControl, ScanBlock, ScatterMode, ScatterSpec,
    ScopeCommand, ScopeCursor, TextBlock, TextMergeEngine, TextOptions, TransferField,
    TransferMemory, WaitInput,
};
use super::stdlib::{commands, filesys};
use super::syntax::{self, DirectoryAction, Expr, StandardCommand, Statement, Target, Value};
use super::{
    DataSession, Error, Flow, Runtime, WorkArea, decode_windows_1252, encode_windows_1252, truth,
};

struct LiveCursor {
    data: DataSession,
    area: u16,
    line: usize,
    visits_left: usize,
    descending: bool,
}

impl LiveCursor {
    fn navigate<T>(
        &self,
        visit: impl FnOnce(&mut WorkArea, bool) -> Result<T, String>,
    ) -> Result<T, String> {
        let mut data = self.data.lock();
        let hide_deleted = data.deleted;
        let area = data
            .areas
            .get_mut(&self.area)
            .ok_or("work area was closed")?;
        visit(area, hide_deleted)
    }

    fn value(&self, index: usize) -> Result<CommandValue, String> {
        self.navigate(|area, _| {
            transfer_field_value(area, index, self.line).map_err(|err| err.to_string())
        })
    }
}

impl ScopeCursor for LiveCursor {
    fn record_number(&self) -> Option<usize> {
        self.navigate(|area, _| Ok((!area.eof()).then_some(area.position + 1)))
            .ok()
            .flatten()
    }

    fn go_top(&mut self) -> Result<(), String> {
        self.navigate(|area, deleted| {
            if self.descending && area.active_index().is_some() {
                area.go_bottom(deleted);
            } else {
                area.go_top(deleted);
            }
            Ok(())
        })
    }

    fn go_record(&mut self, record: usize) -> Result<(), String> {
        self.navigate(|area, _| {
            area.go(record, self.line)
                .map_err(|error| error.to_string())
        })
    }

    fn skip_visible(&mut self) -> Result<(), String> {
        self.visits_left = self
            .visits_left
            .checked_sub(1)
            .ok_or("record scope limit exceeded")?;
        self.navigate(|area, deleted| {
            let descending = self.descending && area.active_index().is_some();
            if descending && area.eof() {
                return Err("end of file encountered".into());
            }
            area.skip(if descending { -1 } else { 1 }, deleted, self.line)
                .map_err(|err| err.to_string())?;
            if descending && area.before_first {
                area.before_first = false;
                area.position = area.table.record_count;
            }
            Ok(())
        })
    }

    fn current_is_visible(&mut self) -> Result<bool, String> {
        self.navigate(|area, deleted| Ok(!deleted || !area.deleted()))
    }

    fn reselect(&mut self) -> Result<(), String> {
        let mut data = self.data.lock();
        if !data.areas.contains_key(&self.area) {
            return Err("SCAN work area was closed".into());
        }
        data.active = self.area;
        Ok(())
    }
}

impl Runtime<'_, '_, '_> {
    pub(super) fn standard_command(
        &mut self,
        statement: &syntax::StandardStatement,
        line: usize,
    ) -> Result<(), Error> {
        let error = |message: String| Error::new(line, message);
        match &statement.command {
            StandardCommand::Private(names) => self.private_variables(names),
            StandardCommand::Public(names) => self.public_variables(names, line)?,
            StandardCommand::ReleaseVariables(names) => self.release_variables(names),
            StandardCommand::ReleaseLibraries { class, paths } => {
                for path in paths {
                    let Value::Character(path) = self.eval(path)? else {
                        return Err(Error::new(line, "library path must be character data"));
                    };
                    self.release_library(*class, &path);
                }
            }
            StandardCommand::Session(command) => self.run_session_command(command, line)?,
            StandardCommand::CreateCursor => self.create_cursor(&statement.source, line)?,
            StandardCommand::Use {
                path,
                area,
                alias,
                options,
            } => {
                let area = area
                    .as_ref()
                    .map(|area| self.use_area(area, line))
                    .transpose()?;
                self.use_table(
                    path.as_ref(),
                    area.as_ref(),
                    alias.as_deref(),
                    options,
                    line,
                )?;
            }
            StandardCommand::ModifyDatabase(path) => {
                if let Some(path) = path {
                    let Value::Character(path) = self.eval(path)? else {
                        return Err(Error::new(line, "database path must be character data"));
                    };
                    self.use_database(&path, false, line)?;
                }
            }
            StandardCommand::SetText(setting, value) => {
                self.standard
                    .extra_settings
                    .insert(setting.clone(), value.clone());
            }
            StandardCommand::SetPoint(expression) => {
                let point = if let Some(expression) = expression {
                    let Value::Character(value) = self.eval(expression)? else {
                        return Err(Error::new(line, "SET POINT requires character data"));
                    };
                    let mut chars = value.chars();
                    let point = chars.next().unwrap_or('.');
                    if chars.next().is_some() {
                        return Err(Error::new(line, "expected exactly one character"));
                    }
                    point
                } else {
                    '.'
                };
                self.standard
                    .settings
                    .apply(commands::SetAction::Point(point))
                    .map_err(error)?;
            }
            StandardCommand::SetDirectory {
                path,
                expression,
                additive,
            } => {
                let Value::Character(value) = self.eval(expression)? else {
                    return Err(Error::new(
                        line,
                        "SET DEFAULT and SET PATH require character data",
                    ));
                };
                let action = if *path {
                    commands::SetAction::Path {
                        value: value.to_string(),
                        additive: *additive,
                    }
                } else {
                    commands::SetAction::DefaultDirectory(
                        super::windows_drive_tail(&value)
                            .unwrap_or(&value)
                            .to_owned(),
                    )
                };
                self.standard.settings.apply(action).map_err(error)?;
            }
            StandardCommand::Directory(action, expression) => {
                self.directory_command(*action, expression, line)?;
            }
            StandardCommand::SetFilter(source) => {
                self.set_area_filter(source.as_deref(), line)?;
            }
            StandardCommand::SetOrder(name, descending) => {
                self.set_area_order(name.as_deref(), *descending, line)?;
            }
            StandardCommand::SetExternalLibrary(path, additive) => {
                let current = self
                    .standard
                    .extra_settings
                    .entry("LIBRARY".into())
                    .or_default();
                if *additive && !current.is_empty() && !path.is_empty() {
                    if current.len().saturating_add(path.len()) >= 4096 {
                        return Err(Error::new(line, "SET LIBRARY exceeds the session limit"));
                    }
                    current.push(',');
                    current.push_str(path);
                } else {
                    if path.len() > 4096 {
                        return Err(Error::new(line, "SET LIBRARY exceeds the session limit"));
                    }
                    current.clone_from(path);
                }
            }
            StandardCommand::DeclareDll(name) => {
                let stubs = &mut self.standard.dll_stubs;
                if stubs.len() == 256 && !stubs.contains(name) {
                    return Err(Error::new(line, "DLL declaration limit exceeded"));
                }
                stubs.insert(name.clone());
            }
            StandardCommand::Set(commands::SetAction::DefaultDirectory(value)) => {
                let directory = super::windows_drive_tail(value).unwrap_or(value).to_owned();
                self.standard
                    .settings
                    .apply(commands::SetAction::DefaultDirectory(directory))
                    .map_err(error)?;
            }
            StandardCommand::Set(action) => {
                self.standard
                    .settings
                    .apply(action.clone())
                    .map_err(error)?;
            }
            StandardCommand::SetLibrary {
                class,
                path,
                additive,
            } => {
                let Value::Character(path) = self.eval(path)? else {
                    return Err(Error::new(line, "expected a character library path"));
                };
                self.set_library(*class, &path, *additive, line)?;
            }
            StandardCommand::Aggregate(spec) => self.aggregate(spec, line)?,
            StandardCommand::Scatter(spec) => self.scatter(spec, line)?,
            StandardCommand::Gather(spec) => self.gather(spec, line)?,
            StandardCommand::Copy(spec) => self.copy_to(spec, line)?,
            StandardCommand::AppendGeneral => {}
            StandardCommand::Append(spec) => self.append_from(spec, line)?,
            StandardCommand::Assert(spec) => {
                let mut settings = self.standard.settings.clone();
                let mut message = None;
                let response = spec
                    .execute(
                        &mut settings,
                        |expression| self.command_value(expression, line),
                        |value| {
                            message = value.map(decode_windows_1252);
                            Ok(AssertResponse::Cancel)
                        },
                    )
                    .map_err(error)?;
                if response == Some(AssertResponse::Cancel) {
                    return Err(Error::vfp(
                        line,
                        super::USER_ERROR,
                        message.unwrap_or_else(|| "Assertion failed.".into()),
                    ));
                }
            }
            StandardCommand::Wait(spec) => {
                let mut message = String::new();
                let result = spec
                    .execute(
                        |expression| self.command_value(expression, line),
                        |value| Ok(display_value(&from_command_value(value))),
                        |request| {
                            message.clone_from(&request.message);
                            Ok(WaitInput::Pending)
                        },
                    )
                    .map_err(error)?;
                if self.standard.settings.console && !message.is_empty() {
                    self.write(&format!("\r\n{message}"), line)?;
                }
                if let Some((target, text)) = result {
                    self.assign_command_target(&target, character(text), line)?;
                }
            }
            StandardCommand::Zap(spec) => {
                let number = self.command_area(spec.work_area.as_deref(), line)?;
                let count = self.edit_area(number, Edit::Zap(spec), line)?;
                self.store("_TALLY", Value::Number(count as f64));
            }
        }
        Ok(())
    }

    fn use_area(
        &mut self,
        area: &syntax::UseArea,
        line: usize,
    ) -> Result<super::AreaSelector, Error> {
        use super::AreaSelector;
        let value = match area {
            syntax::UseArea::Fixed(AreaSelector::Number(number)) => {
                return Ok(AreaSelector::Number(*number));
            }
            syntax::UseArea::Fixed(AreaSelector::Alias(alias)) => {
                if matches!(alias.as_bytes(), [b'A'..=b'J'])
                    || self.data.lock().alias_number(alias).is_some()
                {
                    return Ok(AreaSelector::Alias(alias.clone()));
                }
                let Some(variable) = self.variable(alias) else {
                    return Ok(AreaSelector::Alias(alias.clone()));
                };
                variable.value.borrow().clone()
            }
            syntax::UseArea::Expression(expression) => self.eval(expression)?,
        };
        match value {
            Value::Number(area)
                if area.fract() == 0.0
                    && (0.0..=f64::from(syntax::MAX_AREA_NUMBER)).contains(&area) =>
            {
                Ok(AreaSelector::Number(area as u16))
            }
            Value::Character(alias) => Ok(AreaSelector::Alias(alias.trim().to_ascii_uppercase())),
            _ => Err(Error::new(
                line,
                "USE IN requires a work area number or alias",
            )),
        }
    }

    fn directory_command(
        &mut self,
        action: DirectoryAction,
        expression: &Expr,
        line: usize,
    ) -> Result<(), Error> {
        let Value::Character(name) = self.eval(expression)? else {
            return Err(Error::new(line, "directory name must be character data"));
        };
        let name = name.trim_ascii();
        if name.is_empty() || name.len() > 4096 || name.contains('\0') {
            return Err(Error::new(line, "invalid directory name"));
        }
        let io = |error: std::io::Error| Error::new(line, error.to_string());
        let root = self
            .workspace_root()
            .ok_or_else(|| Error::new(line, "directory commands require a scoped workspace"))?;
        let root = filesys::curdir(root).map_err(io)?;
        let current = filesys::curdir(&self.file_workspace(line)?).map_err(io)?;
        let name = name.replace('\\', std::path::MAIN_SEPARATOR_STR);
        let path = Path::new(&name);
        let (mut directory, relative) = if path.is_absolute() {
            let relative = path
                .strip_prefix(&root)
                .map_err(|_| Error::new(line, "directory is outside the scoped workspace"))?;
            (root.clone(), relative)
        } else {
            (current.clone(), path)
        };
        if relative
            .components()
            .any(|part| part == Component::ParentDir)
            && !matches!(action, DirectoryAction::Change)
        {
            return Err(Error::new(
                line,
                "directory creation and removal require a path without parent components",
            ));
        }
        let mut parts = relative.components().peekable();
        while let Some(part) = parts.next() {
            match part {
                Component::CurDir => {}
                Component::ParentDir if directory != root => {
                    directory.pop();
                }
                Component::Normal(part) => {
                    if matches!(action, DirectoryAction::Remove)
                        && parts.peek().is_none()
                        && directory
                            .join(part)
                            .symlink_metadata()
                            .is_ok_and(|entry| entry.is_symlink())
                    {
                        return Err(Error::new(
                            line,
                            "cannot remove a directory through a symbolic link",
                        ));
                    }
                    let candidate = directory.join(part);
                    directory =
                        filesys::fullpath(&root, &candidate.to_string_lossy(), None).map_err(io)?;
                }
                _ => {
                    return Err(Error::new(
                        line,
                        "directory is outside the scoped workspace",
                    ));
                }
            }
        }
        match action {
            DirectoryAction::Change => {
                if !directory.is_dir() {
                    return Err(Error::new(line, "directory does not exist"));
                }
                self.standard
                    .settings
                    .apply(commands::SetAction::DefaultDirectory(
                        directory.to_string_lossy().into_owned(),
                    ))
                    .map_err(|message| Error::new(line, message))?;
            }
            DirectoryAction::Create => std::fs::create_dir(directory).map_err(io)?,
            DirectoryAction::Remove => {
                if current.starts_with(&directory) {
                    return Err(Error::new(
                        line,
                        "cannot remove the default directory or its parent",
                    ));
                }
                std::fs::remove_dir(directory).map_err(io)?;
            }
        }
        Ok(())
    }

    fn set_library(
        &mut self,
        class: bool,
        path: &str,
        additive: bool,
        line: usize,
    ) -> Result<(), Error> {
        if path.is_empty() {
            if class {
                self.standard.class_libraries.clear();
            } else {
                self.standard.procedures.clear();
            }
            return Ok(());
        }
        if class {
            let source = Arc::clone(&self.program.name);
            let library = self.load_library(path, &source, line)?;
            update_libraries(&mut self.standard.class_libraries, path, library, additive);
        } else {
            let source = Arc::clone(&self.program.name);
            let input = self.read_procedure_library(path, &source, line)?;
            let (name, source, program) = match input {
                super::ClassLibrary::Program(program) => {
                    let expanded = match &mut self.host {
                        Some(host) => super::preprocessor::preprocess(
                            &program.source,
                            &program.name,
                            Some(&mut **host),
                        ),
                        None => {
                            super::preprocessor::preprocess(&program.source, &program.name, None)
                        }
                    }?;
                    let parsed = syntax::parse_for_session(&expanded, true)?;
                    (program.name, expanded, parsed)
                }
                super::ClassLibrary::Compiled { name, ir } => (name, ir.diagnostics, ir.program),
                super::ClassLibrary::Visual { .. } => {
                    return Err(Error::new(line, "SET PROCEDURE requires a program library"));
                }
            };
            let frame = Arc::new(super::ProgramFrame::new(
                source,
                name.into(),
                program.routines,
            ));
            self.objects
                .register(&frame, program.classes, false, line)?;
            update_libraries(&mut self.standard.procedures, path, frame, additive);
        }
        Ok(())
    }

    fn release_library(&mut self, class: bool, requested: &str) {
        let requested = requested.replace('\\', "/");
        let keep = |path: &str, resolved: &str| {
            !library_matches(&requested, path) && !library_matches(&requested, resolved)
        };
        if class {
            self.standard
                .class_libraries
                .retain(|(path, resolved)| keep(path, resolved));
        } else {
            self.standard
                .procedures
                .retain(|(path, frame)| keep(path, &frame.name));
        }
    }

    fn read_procedure_library(
        &mut self,
        path: &str,
        source: &str,
        line: usize,
    ) -> Result<super::ClassLibrary, Error> {
        let normalized = path.replace('\\', "/");
        let operand = Path::new(&normalized);
        let relative = if operand.is_absolute() {
            self.workspace_root()
                .and_then(|root| operand.strip_prefix(root).ok())
                .and_then(Path::to_str)
        } else {
            Some(normalized.as_str())
        };
        let mut read = |path: &str| {
            if let Some(host) = self.host.as_deref_mut() {
                return host
                    .read_class_library(path, source)
                    .map_err(|err| Error::new(line, err));
            }
            let bytes = filesys::filetostr(&self.file_workspace(line)?, path)
                .map_err(|err| Error::new(line, err.to_string()))?;
            Ok(super::ClassLibrary::Program(super::ProjectSource {
                name: path.into(),
                source: decode_windows_1252(&bytes),
            }))
        };
        let original = match read(path) {
            Ok(library) => return Ok(library),
            Err(error) => error,
        };
        if let Some(relative) = relative {
            if relative != path
                && let Ok(library) = read(relative)
            {
                return Ok(library);
            }
            if let Some((prefix, suffix)) = relative.split_once('/')
                && prefix.eq_ignore_ascii_case("samples")
                && Path::new(suffix)
                    .components()
                    .all(|part| matches!(part, Component::Normal(_)))
                && let Ok(library) = read(suffix)
            {
                return Ok(library);
            }
        }
        Err(original)
    }

    pub(super) fn text_block(
        &mut self,
        options: &TextOptions,
        body: &str,
        line: usize,
    ) -> Result<(), Error> {
        let engine = TextMergeEngine::from_environment(&self.standard.settings);
        let block = TextBlock {
            options: options.clone(),
            body,
        };
        let error = |message: String| Error::new(line, message);
        let output = engine
            .render(&block, |expression| {
                self.evaluate_text(expression, line)
                    .map(|value| display_value(&value))
                    .map_err(|err| err.to_string())
            })
            .map_err(error)?;
        if let Some(name) = &output.target {
            let previous = self.command_target_value(name, line)?;
            let previous = match &previous {
                Some(Value::Character(value)) => Some(value.as_ref()),
                _ => None,
            };
            if let Some(value) = output.target_value(previous).map_err(error)? {
                self.string_work(value.len(), line)?;
                self.assign_command_target(name, character(value), line)?;
            }
        } else if output.write_file {
            let settings = &self.standard.settings;
            if let Some(file) = &settings.textmerge_file {
                let bytes = encode_windows_1252(&output.text)
                    .ok_or_else(|| Error::new(line, "TEXT requires Windows-1252 text"))?;
                filesys::strtofile(&self.file_workspace(line)?, &bytes, file, true.into())
                    .map_err(|err| Error::new(line, err.to_string()))?;
            }
            if let Some(name) = &settings.textmerge_memvar {
                let name = name.clone();
                let previous =
                    self.variable(&name)
                        .and_then(|variable| match &*variable.value.borrow() {
                            Value::Character(value) => Some(value.clone()),
                            _ => None,
                        });
                let result = format!("{}{}", previous.as_deref().unwrap_or(""), output.text);
                self.string_work(result.len(), line)?;
                self.store(&name, character(result));
            }
        }
        if output.show && self.standard.settings.console {
            self.write(&output.text, line)?;
        }
        Ok(())
    }

    pub(super) fn for_each(
        &mut self,
        name: &str,
        collection: &Expr,
        body: &[Statement],
        line: usize,
    ) -> Result<Flow, Error> {
        let collection = self.eval(collection)?;
        let values: Box<dyn Iterator<Item = Result<Value, Error>>> = match &collection {
            Value::Array(array) => {
                let count = arrays::alen(array, None).map_err(|error| array_error(line, error))?;
                Box::new((1..=count).map(|index| {
                    array
                        .get_1d(index)
                        .map(from_array_value)
                        .map_err(|error| array_error(line, error))
                }))
            }
            Value::Object(id) => Box::new(
                self.objects
                    .collection_items(*id, line)?
                    .into_iter()
                    .map(Ok),
            ),
            _ => return Err(Error::new(line, "FOR EACH requires an array or Collection")),
        };
        for value in values {
            self.step(line)?;
            self.store(name, value?);
            match self.block(body)? {
                Flow::Next | Flow::Loop => {}
                Flow::Exit => break,
                flow @ Flow::Return(_) => return Ok(flow),
            }
        }
        Ok(Flow::Next)
    }

    pub(super) fn scan_block(
        &mut self,
        scope: &str,
        statements: &[Statement],
        line: usize,
    ) -> Result<Flow, Error> {
        let mut cursor = self.live_cursor(None, line)?;
        self.flush_row(cursor.area, line)?;
        let scope = commands::parse_scope_with(scope, |expression| {
            match self
                .evaluate_text(expression, line)
                .map_err(|error| error.to_string())?
            {
                Value::Number(value)
                    if value.fract() == 0.0 && (0.0..=u32::MAX as f64).contains(&value) =>
                {
                    Ok(value as usize)
                }
                _ => Err("expected a nonnegative integer record scope".into()),
            }
        })
        .map_err(|error| Error::new(line, error))?;
        let filter = {
            let data = self.data.lock();
            data.areas
                .get(&cursor.area)
                .and_then(|area| self.area_options(cursor.area, area))
                .and_then(|options| options.filter.as_ref())
                .map(|(_, expression)| Arc::clone(expression))
        };
        let mut state = (self, Ok(Flow::Next));
        let block = ScanBlock { scope, body: "" };
        let result = block.execute(
            &mut cursor,
            &mut state,
            |_, (runtime, _), condition| runtime.command_condition(condition, line),
            |cursor, (runtime, control), _| {
                if let Some(filter) = &filter {
                    let image = cursor.navigate(|area, _| Ok(Arc::new(area.clone())))?;
                    if !runtime
                        .filter_record(cursor.area, &image, image.position, filter, line)
                        .map_err(|error| error.to_string())?
                    {
                        return Ok(LoopControl::Continue);
                    }
                }
                let run = runtime.step(line).and_then(|()| runtime.block(statements));
                match run {
                    Ok(Flow::Next | Flow::Loop) => {
                        runtime
                            .flush_row(cursor.area, line)
                            .map_err(|err| err.to_string())?;
                        Ok(LoopControl::Continue)
                    }
                    Ok(Flow::Exit) => Ok(LoopControl::Exit),
                    result => {
                        *control = result;
                        Ok(LoopControl::Exit)
                    }
                }
            },
        );
        result.map_err(|err| Error::new(line, err))?;
        state.1
    }

    fn aggregate(&mut self, spec: &AggregateSpec, line: usize) -> Result<(), Error> {
        let mut cursor = self.live_cursor(spec.work_area.as_deref(), line)?;
        self.flush_row(cursor.area, line)?;
        let fields = self.transfer_fields(cursor.area, line)?;
        let numeric = fields
            .iter()
            .filter(|field| matches!(field.kind, b'N' | b'F' | b'I' | b'Y'))
            .map(|field| field.name.as_str())
            .collect::<Vec<_>>();
        let output = spec
            .execute_with_collation(
                &mut cursor,
                &numeric,
                |cursor, expression| {
                    self.with_record_cursor(cursor, |runtime| {
                        runtime.command_value(expression, line)
                    })
                },
                |left, right| left.cmp(right),
            )
            .map_err(|err| Error::new(line, err))?;
        self.store("_TALLY", Value::Number(output.tally as f64));
        match &spec.target {
            AggregateTarget::Display => {
                if self.standard.settings.console {
                    let text = output
                        .values
                        .into_iter()
                        .map(from_command_value)
                        .map(|value| display_value(&value))
                        .collect::<Vec<_>>()
                        .join(" ");
                    self.write(&format!("\r\n{text}"), line)?;
                }
            }
            AggregateTarget::Variables(names) => {
                for (name, value) in names.iter().zip(output.values) {
                    self.assign_command_target(name, from_command_value(value), line)?;
                }
            }
            AggregateTarget::Array(name) => self.store_array_prefix(name, output.values, line)?,
        }
        Ok(())
    }

    fn scatter(&mut self, spec: &ScatterSpec, line: usize) -> Result<(), Error> {
        let cursor = self.live_cursor(None, line)?;
        let fields = self.transfer_fields(cursor.area, line)?;
        let mut row = vec![CommandValue::Null; fields.len()];
        if !spec.blank && cursor.record_number().is_none() {
            return Err(Error::vfp(
                line,
                super::END_OF_FILE,
                "SCATTER requires a current record",
            ));
        }
        if !spec.blank {
            for index in spec
                .fields
                .indices(&fields)
                .map_err(|err| Error::new(line, err))?
            {
                if spec.memo || !matches!(fields[index].kind, b'M' | b'W') {
                    row[index] = cursor.value(index).map_err(|err| Error::new(line, err))?;
                }
            }
        }
        let mut memory = TransferMemory::default();
        if let ScatterMode::Name {
            var,
            additive: true,
        } = &spec.mode
            && let Some(Value::Object(id)) = self
                .variable(var)
                .map(|variable| variable.value.borrow().clone())
        {
            let mut properties = commands::NamedValues::new();
            for field in &fields {
                let name = field.name.to_ascii_uppercase();
                if let Ok(value) = self.objects.get(id, &name, line)
                    && let Ok(value) = to_command_value(value)
                {
                    properties.insert(name, value);
                }
            }
            memory.objects.insert(var.clone(), properties);
        }
        spec.execute(&fields, Some(&row), &mut memory)
            .map_err(|err| Error::new(line, err))?;
        for (name, value) in memory.memvars {
            self.store(&name, from_command_value(value));
        }
        for (name, values) in memory.arrays {
            self.store_array_prefix(&name, values, line)?;
        }
        for (name, properties) in memory.objects {
            let id = if matches!(spec.mode, ScatterMode::Name { additive: true, .. })
                && let Some(Value::Object(id)) = self
                    .variable(&name)
                    .map(|variable| variable.value.borrow().clone())
            {
                id
            } else {
                self.objects.empty_object(line)?
            };
            for (property, value) in properties {
                self.objects
                    .set(id, &property, from_command_value(value), line)?;
            }
            self.store(&name, Value::Object(id));
        }
        Ok(())
    }

    fn gather(&mut self, spec: &GatherSpec, line: usize) -> Result<(), Error> {
        let area = self.command_area(None, line)?;
        let fields = self.transfer_fields(area, line)?;
        let error = |err: String| Error::new(line, err);
        let mut memory = TransferMemory::default();
        match &spec.mode {
            GatherMode::Memvar => {
                for field in &fields {
                    let name = field.name.to_ascii_uppercase();
                    if let Some(variable) = self.variable(&name) {
                        let value =
                            to_command_value(variable.value.borrow().clone()).map_err(error)?;
                        memory.memvars.insert(name, value);
                    }
                }
            }
            GatherMode::Array(name) => {
                let array = self.array(name, line)?;
                let len = arrays::alen(&array, None)
                    .map_err(|err| array_error(line, err))?
                    .min(fields.len());
                let values = (1..=len)
                    .map(|index| {
                        let value = array.get_1d(index).map_err(|err| array_error(line, err))?;
                        to_command_value(from_array_value(value)).map_err(error)
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                memory.arrays.insert(name.clone(), values);
            }
            GatherMode::Name(name) => {
                let Some(Value::Object(id)) = self
                    .variable(name)
                    .map(|variable| variable.value.borrow().clone())
                else {
                    return Err(Error::new(line, "GATHER NAME requires an object"));
                };
                let mut values = commands::NamedValues::new();
                for field in &fields {
                    let property = field.name.to_ascii_uppercase();
                    if let Ok(value) = self.objects.get(id, &property, line) {
                        values.insert(property, to_command_value(value).map_err(error)?);
                    }
                }
                memory.objects.insert(name.clone(), values);
            }
        }
        let replacements = spec.replacements(&fields, &memory).map_err(error)?;
        let replacements = replacements
            .into_iter()
            .map(|(index, value)| (fields[index].name.clone(), from_command_value(value)))
            .collect();
        self.edit_area(area, Edit::Gather(replacements), line)?;
        Ok(())
    }

    fn copy_to(&mut self, spec: &CopySpec, line: usize) -> Result<(), Error> {
        if spec.format == CopyFormat::Dbf {
            return self.copy_table(spec, line);
        }
        let mut cursor = self.live_cursor(None, line)?;
        self.flush_row(cursor.area, line)?;
        let fields = self.transfer_fields(cursor.area, line)?;
        let settings = self.standard.settings.clone();
        let output = spec
            .execute(
                &mut cursor,
                &fields,
                &settings,
                |cursor, expression| {
                    self.with_record_cursor(cursor, |runtime| {
                        runtime.command_condition(expression, line)
                    })
                },
                |cursor, index| cursor.value(index),
            )
            .map_err(|err| Error::new(line, err))?;
        let root = self.file_workspace(line)?;
        let name = transfer_path(&spec.file, spec.format);
        if output.memo.is_some() {
            return Err(Error::new(line, "COPY TO supports CSV, DELIMITED and SDF"));
        }
        filesys::strtofile(&root, &output.data, &name, false.into())
            .map_err(|err| Error::new(line, err.to_string()))?;
        Ok(())
    }

    fn append_from(&mut self, spec: &AppendFromSpec, line: usize) -> Result<(), Error> {
        if spec.format == CopyFormat::Dbf {
            return self.append_table(spec, line);
        }
        let number = self.command_area(None, line)?;
        let fields = self.transfer_fields(number, line)?;
        let root = self.file_workspace(line)?;
        let name = transfer_path(&spec.file, spec.format);
        let bytes =
            filesys::filetostr(&root, &name).map_err(|err| Error::new(line, err.to_string()))?;
        let settings = self.standard.settings.clone();
        let condition = self.parse_append_filter(spec, line)?;
        let rows = spec
            .decode(&bytes, &fields, &settings, |row, _| {
                let Some(condition) = &condition else {
                    return Ok(true);
                };
                let values = fields
                    .iter()
                    .zip(row)
                    .map(|(field, value)| {
                        (
                            field.name.to_ascii_uppercase(),
                            from_command_value(value.clone()),
                        )
                    })
                    .collect::<HashMap<_, _>>();
                let previous = self.transfer_row.replace(values);
                let result = self.eval(condition).and_then(|value| truth(&value, line));
                self.transfer_row = previous;
                result.map_err(|err| err.to_string())
            })
            .map_err(|err| Error::new(line, err))?;
        let selected = spec
            .fields
            .indices(&fields)
            .map_err(|err| Error::new(line, err))?
            .into_iter()
            .filter(|index| !matches!(fields[*index].kind, b'M' | b'W' | b'G' | b'P' | b'Q'))
            .collect::<Vec<_>>();
        let rows = rows
            .into_iter()
            .map(|row| {
                selected
                    .iter()
                    .map(|&index| (index, from_command_value(row[index].clone())))
                    .collect()
            })
            .collect();
        let count = self.edit_area(number, Edit::AppendRows(rows), line)?;
        self.store("_TALLY", Value::Number(count as f64));
        Ok(())
    }

    fn copy_table(&mut self, spec: &CopySpec, line: usize) -> Result<(), Error> {
        let mut cursor = self.live_cursor(None, line)?;
        self.flush_row(cursor.area, line)?;
        let (image, disk) = {
            let data = self.data.lock();
            let image = &data.areas[&cursor.area];
            let disk = image
                .disk
                .clone()
                .ok_or_else(|| Error::new(line, "COPY TO DBF requires an open disk table"))?;
            (Arc::clone(&image.table), disk)
        };
        let offset = usize::from(u16::from_le_bytes([disk.bytes[8], disk.bytes[9]]));
        let mut bytes = disk.bytes[..offset].to_vec();
        bytes[28] &= 2;
        bytes[offset - 263..].fill(0);
        let tally = spec
            .scope
            .walk(
                ScopeCommand::CopyTo,
                &mut cursor,
                &mut (&mut *self, &mut bytes),
                |cursor, (runtime, _), expression| {
                    runtime.with_record_cursor(cursor, |runtime| {
                        runtime.command_condition(expression, line)
                    })
                },
                |cursor, (_, bytes)| {
                    let record = cursor.record_number().ok_or("missing COPY TO record")?;
                    let start = offset + (record - 1) * image.record_width;
                    let row = disk
                        .bytes
                        .get(start..start + image.record_width)
                        .ok_or("COPY TO record changed")?;
                    if bytes.len() + row.len() >= super::MAX_TABLE_INPUT_BYTES {
                        return Err("COPY TO table size limit exceeded".into());
                    }
                    bytes.extend_from_slice(row);
                    Ok(LoopControl::Continue)
                },
            )
            .map_err(|err| Error::new(line, err))?;
        bytes[4..8].copy_from_slice(&(tally as u32).to_le_bytes());
        bytes.push(0x1a);
        let fields = image
            .fields
            .iter()
            .map(TransferField::from)
            .collect::<Vec<_>>();
        let selected = spec
            .fields
            .indices(&fields)
            .map_err(|err| Error::new(line, err))?;
        let mut memo = disk.memo.as_ref().map(|memo| memo.to_vec());
        if selected.iter().copied().ne(0..fields.len()) {
            let columns = selected
                .iter()
                .map(|&index| crate::dbf::ColumnSpec::from(&image.fields[index]))
                .collect::<Vec<_>>();
            let (projected, projected_memo) =
                crate::dbf::migrate(&bytes, &columns).map_err(|err| Error::new(line, err))?;
            bytes = projected;
            if projected_memo.is_none() {
                memo = None;
            }
        }
        let root = self.file_workspace(line)?;
        let name = transfer_path(&spec.file, spec.format);
        let path = filesys::fullpath(&root, &name, None)
            .map_err(|error| Error::new(line, error.to_string()))?;
        self.data
            .lock()
            .create_disk(path, bytes, memo)
            .map_err(|err| Error::new(line, err))?;
        self.store("_TALLY", Value::Number(tally as f64));
        Ok(())
    }

    fn append_table(&mut self, spec: &AppendFromSpec, line: usize) -> Result<(), Error> {
        let number = self.command_area(None, line)?;
        let fields = self.transfer_fields(number, line)?;
        let root = self.file_workspace(line)?;
        let name = transfer_path(&spec.file, spec.format);
        let path = filesys::fullpath(&root, &name, None)
            .map_err(|err| Error::new(line, err.to_string()))?;
        let bytes = filesys::filetostr(&root, &name)
            .map_err(|error| Error::new(line, error.to_string()))?;
        let error = |message: String| Error::new(line, message);
        let table = crate::dbf::Table::parse(&bytes).map_err(|err| error(err.to_string()))?;
        let hidden = self.data.lock().deleted;
        let mut source = WorkArea::new(None, table.into_owned(), hidden);
        let disk = super::super::data_session::storage::DiskTable::open(path, bytes, false)
            .map_err(error)?;
        source.disk = Some(disk);
        let fields = spec
            .fields
            .indices(&fields)
            .map_err(error)?
            .into_iter()
            .filter_map(|index| {
                let field = &fields[index];
                source
                    .table
                    .fields
                    .iter()
                    .find(|source| source.name.eq_ignore_ascii_case(&field.name))
                    .map(|source| (index, source))
            })
            .collect::<Vec<_>>();
        let condition = self.parse_append_filter(spec, line)?;
        let mut rows = Vec::new();
        let mut size = 0usize;
        for position in 0..source.table.record_count {
            self.step(line)?;
            if hidden && source.table.deleted_at(position) {
                continue;
            }
            if let Some(condition) = &condition {
                let previous = self.transfer_row.replace(
                    source
                        .table
                        .fields
                        .iter()
                        .map(|field| {
                            let value =
                                field_value(&source, position, field, line).unwrap_or(Value::Null);
                            (field.name.to_ascii_uppercase(), value)
                        })
                        .collect(),
                );
                let include = self.eval(condition).and_then(|value| truth(&value, line));
                self.transfer_row = previous;
                if !include? {
                    continue;
                }
            }
            let mut row = Vec::new();
            for &(index, field) in &fields {
                size = size.saturating_add(field.width);
                if size > super::MAX_TABLE_INPUT_BYTES {
                    return Err(Error::new(line, "APPEND FROM table size limit exceeded"));
                }
                row.push((index, field_value(&source, position, field, line)?));
            }
            rows.push(row);
        }
        let count = self.edit_area(number, Edit::AppendRows(rows), line)?;
        self.store("_TALLY", Value::Number(count as f64));
        Ok(())
    }

    fn parse_append_filter(
        &self,
        spec: &AppendFromSpec,
        line: usize,
    ) -> Result<Option<Expr>, Error> {
        let routines = routine_names(self);
        let condition = spec
            .for_expr
            .as_ref()
            .map(|expression| syntax::parse_expression(expression, &routines))
            .transpose()
            .map_err(|err| Error::new(line, err.message()))?;
        if condition
            .as_ref()
            .is_some_and(|expr| !super::debugger::read_only(expr))
        {
            return Err(Error::new(line, "APPEND FROM filters must be read-only"));
        }
        Ok(condition)
    }

    fn assign_command_target(
        &mut self,
        name: &str,
        value: Value,
        line: usize,
    ) -> Result<(), Error> {
        let target = syntax::parse_target(name, &routine_names(self))
            .map_err(|err| Error::new(line, err.message()))?;
        self.store_target(&target, value, line)
    }

    fn command_target_value(&mut self, name: &str, line: usize) -> Result<Option<Value>, Error> {
        let target = syntax::parse_target(name, &routine_names(self))
            .map_err(|err| Error::new(line, err.message()))?;
        if let Some((receiver, name, indices)) = target.member() {
            let object = self.eval(receiver)?;
            return if indices.is_empty() {
                match object {
                    Value::Object(id) => self.objects.get(id, name, line).map(Some),
                    object => {
                        let object = self.form_receiver(object, line)?;
                        self.object_property(object, name, line).map(Some)
                    }
                }
            } else {
                self.member_index(object, name, indices, line).map(Some)
            };
        }
        let Target { name, indices } = target;
        if indices.is_empty() {
            Ok(self.variable(&name).map(|var| var.value.borrow().clone()))
        } else {
            self.array_element(&name, &indices, line).map(Some)
        }
    }

    fn store_array_prefix(
        &mut self,
        name: &str,
        values: Vec<CommandValue>,
        line: usize,
    ) -> Result<(), Error> {
        if values.is_empty() {
            return Ok(());
        }
        let error = |err| array_error(line, err);
        let mut array = if self.has_array(name) {
            Arc::unwrap_or_clone(self.array(name, line)?)
        } else {
            let Value::Array(array) = make_array(values.len(), 0, line)? else {
                unreachable!()
            };
            Arc::unwrap_or_clone(array)
        };
        if arrays::alen(&array, None).map_err(error)? < values.len() {
            let columns = arrays::alen(&array, Some(2)).map_err(error)?;
            array
                .redimension(values.len().div_ceil(columns.max(1)), columns)
                .map_err(error)?;
        }
        for (index, value) in values.into_iter().enumerate() {
            array
                .set_1d(index + 1, array_value(from_command_value(value), line)?)
                .map_err(error)?;
        }
        self.store(name, Value::Array(array.into()));
        Ok(())
    }

    fn command_area(&self, selector: Option<&str>, line: usize) -> Result<u16, Error> {
        let data = self.data.lock();
        let number = match selector {
            None => Some(data.active),
            Some(selector) => selector
                .parse()
                .ok()
                .or_else(|| data.alias_number(selector)),
        };
        number
            .filter(|number| data.areas.contains_key(number))
            .ok_or_else(|| {
                Error::vfp(
                    line,
                    super::NO_OPEN_TABLE,
                    "command requires an open work area",
                )
            })
    }

    fn live_cursor(&self, selector: Option<&str>, line: usize) -> Result<LiveCursor, Error> {
        let number = self.command_area(selector, line)?;
        let data = self.data.lock();
        let descending = data.areas.get(&number).is_some_and(|area| {
            self.area_options(number, area)
                .is_some_and(|options| options.descending(area))
        });
        Ok(LiveCursor {
            area: number,
            data: self.data.clone(),
            line,
            visits_left: self.steps_left,
            descending,
        })
    }

    fn transfer_fields(&self, number: u16, line: usize) -> Result<Vec<TransferField>, Error> {
        let data = self.data.lock();
        let area = data
            .areas
            .get(&number)
            .ok_or_else(|| Error::new(line, "work area was closed"))?;
        Ok(area.table.fields.iter().map(TransferField::from).collect())
    }

    fn with_record_cursor<T>(
        &mut self,
        cursor: &LiveCursor,
        action: impl FnOnce(&mut Self) -> Result<T, String>,
    ) -> Result<T, String> {
        let (position, image) = {
            let data = self.data.lock();
            let area = data.areas.get(&cursor.area).ok_or("work area was closed")?;
            (area.position, Arc::new(area.clone()))
        };
        let previous = self.scan.replace(super::ScanRow {
            area: cursor.area,
            position,
            image,
        });
        let result = action(self);
        self.scan = previous;
        result
    }

    fn command_value(&mut self, source: &str, line: usize) -> Result<CommandValue, String> {
        to_command_value(
            self.evaluate_text(source, line)
                .map_err(|err| err.to_string())?,
        )
    }

    fn command_condition(&mut self, source: &str, line: usize) -> Result<bool, String> {
        self.evaluate_text(source, line)
            .and_then(|value| truth(&value, line))
            .map_err(|err| err.to_string())
    }
}

fn update_libraries<T>(libraries: &mut Vec<(String, T)>, path: &str, value: T, additive: bool) {
    if additive {
        libraries.retain(|(name, _)| !name.eq_ignore_ascii_case(path));
    } else {
        libraries.clear();
    }
    libraries.push((path.into(), value));
}

fn library_matches(requested: &str, path: &str) -> bool {
    let path = path.replace('\\', "/");
    let candidate = if requested.contains('/') {
        path.as_str()
    } else {
        path.rsplit('/').next().unwrap_or_default()
    };
    candidate.eq_ignore_ascii_case(requested)
        || Path::new(requested).extension().is_none()
            && Path::new(candidate)
                .with_extension("")
                .to_str()
                .is_some_and(|stem| stem.eq_ignore_ascii_case(requested))
}

fn transfer_path(name: &str, format: CopyFormat) -> String {
    if std::path::Path::new(name).extension().is_some() {
        return name.to_owned();
    }
    let extension = format.default_extension();
    format!("{name}.{extension}")
}

fn transfer_field_value(area: &WorkArea, index: usize, line: usize) -> Result<CommandValue, Error> {
    let field = &area.table.fields[index];
    if let Some(record) = area.table.record(area.position)
        && let Ok(crate::dbf::Value::Currency(value)) = record.value(field)
    {
        return Ok(CommandValue::Currency(value));
    }
    let value = field_value(area, area.position, field, line)?;
    let converted = to_command_value(value).map_err(|err| Error::new(line, err))?;
    Ok(match converted {
        CommandValue::Text(text) if field.kind == b'M' => CommandValue::Memo(text),
        value => value,
    })
}

fn to_command_value(value: Value) -> Result<CommandValue, String> {
    Ok(match value {
        Value::Character(text) => {
            CommandValue::Text(encode_windows_1252(&text).ok_or("text requires Windows-1252")?)
        }
        Value::Binary(bytes) => CommandValue::Binary(bytes.to_vec()),
        Value::Date(value) => CommandValue::Date(value),
        Value::DateTime(_) => CommandValue::DateTime(display_value(&value).replace(' ', "T")),
        Value::Currency(value) => CommandValue::Currency(value),
        Value::Number(value) => CommandValue::Number(value),
        Value::Logical(value) => CommandValue::Logical(value),
        Value::Null => CommandValue::Null,
        _ => return Err("expected a scalar command value".into()),
    })
}

fn from_command_value(value: CommandValue) -> Value {
    match value {
        CommandValue::Text(bytes) | CommandValue::Memo(bytes) => {
            character(decode_windows_1252(&bytes))
        }
        CommandValue::Binary(bytes) => Value::Binary(bytes.into()),
        CommandValue::Date(value) => Value::Date(value),
        CommandValue::DateTime(value) => {
            use super::stdlib::math_date::{VfpDate, VfpDateTime};
            let datetime = (|| {
                let (date, time) = value.split_once(['T', ' '])?;
                let date = VfpDate::from_prg_bytes(super::date_literal(date)?)?;
                let [hour, minute, second]: [&str; 3] =
                    time.split(':').collect::<Vec<_>>().try_into().ok()?;
                let seconds = hour
                    .parse::<u32>()
                    .ok()?
                    .checked_mul(3600)?
                    .checked_add(minute.parse::<u32>().ok()?.checked_mul(60)?)?
                    .checked_add(second.parse::<u32>().ok()?)?;
                VfpDateTime::new(date, seconds)
            })();
            Value::DateTime(datetime.unwrap_or(VfpDateTime::BLANK))
        }
        CommandValue::Currency(value) => Value::Currency(value),
        CommandValue::Number(value) => Value::Number(value),
        CommandValue::Logical(value) => Value::Logical(value),
        CommandValue::Null => Value::Null,
    }
}
