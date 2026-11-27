//! Command-line arguments and output selection for form operations.

use std::error::Error;
use std::ffi::{OsStr, OsString};
use std::io::{self, Write};
use std::path::PathBuf;

use heritage_foxpro::forms::Object;

use super::{form_output, form_web};
use crate::application::forms::{
    self, FormSource, MAX_INITIALIZERS, MAX_LIBRARY_COUNT, TableBinding, control_path, identifier,
};
use crate::form_engine::runtime::{self, Action, Move};
use crate::output::write_escaped;

enum Mode {
    Render,
    Layout,
    Run,
    Trace,
    Serve(u16),
}

pub struct Args {
    source: FormSource,
    mode: Mode,
    actions: Vec<Action>,
}

impl Args {
    pub fn parse(path: &OsStr, options: &[OsString], mode: &str) -> Option<Self> {
        let serve = mode == "serve";
        let run = match mode {
            "render" => false,
            "run" | "serve" => true,
            _ => return None,
        };
        let mut libraries = Vec::new();
        let mut html = None;
        let mut table = None;
        let mut initializers = Vec::new();
        let mut actions = Vec::new();
        let mut port = None;
        let (pairs, remainder) = options.as_chunks::<2>();
        if !remainder.is_empty() {
            return None;
        }
        for [option, value] in pairs {
            match option.to_str()? {
                "--table" if run && table.is_none() => {
                    let (alias, path) = value.to_str()?.split_once('=')?;
                    if !identifier(alias) || path.is_empty() {
                        return None;
                    }
                    table = Some(TableBinding {
                        alias: alias.to_owned(),
                        path: PathBuf::from(path),
                    });
                }
                "--init" if run && initializers.len() < MAX_INITIALIZERS => {
                    let name = value.to_str()?;
                    if !identifier(name) {
                        return None;
                    }
                    initializers.push(name.to_owned());
                }
                "--port" if serve && port.is_none() => port = Some(value.to_str()?.parse().ok()?),
                "--select" if mode == "run" && actions.len() < 128 => {
                    let (control, index) = value.to_str()?.split_once(':')?;
                    if !identifier(control) {
                        return None;
                    }
                    actions.push(Action::Select(control.to_owned(), index.parse().ok()?));
                }
                "--click" if mode == "run" && actions.len() < 128 => {
                    let control = value.to_str()?;
                    if !control_path(control) {
                        return None;
                    }
                    actions.push(Action::Click(control.to_owned()));
                }
                "--move" if mode == "run" && actions.len() < 128 => {
                    actions.push(Action::Move(Move::parse(value.to_str()?)?))
                }
                "--library" if libraries.len() < MAX_LIBRARY_COUNT => {
                    libraries.push(PathBuf::from(value))
                }
                "--format" if !serve && html.is_none() => {
                    html = Some(match value.to_str()? {
                        "html" => true,
                        "tsv" if !run => false,
                        "trace" if run => false,
                        _ => return None,
                    })
                }
                _ => return None,
            }
        }
        let mode = if serve {
            Mode::Serve(port.unwrap_or(0))
        } else {
            match (run, html.unwrap_or(true)) {
                (false, true) => Mode::Render,
                (false, false) => Mode::Layout,
                (true, true) => Mode::Run,
                (true, false) => Mode::Trace,
            }
        };
        Some(Self {
            source: FormSource {
                path: PathBuf::from(path),
                libraries,
                binding: table,
                initializers,
                project_root: None,
            },
            mode,
            actions,
        })
    }
}

pub fn execute(args: Args, output: &mut impl Write) -> Result<(), Box<dyn Error>> {
    let Args {
        source,
        mode,
        actions,
    } = args;
    match mode {
        Mode::Serve(port) => form_web::serve_form(source, port, output, None),
        Mode::Render => form_output::preview(source, output),
        Mode::Layout => {
            let prepared = forms::load(source, false)?;
            let controls: Vec<_> = prepared.controls.iter().collect();
            tsv(&prepared.form, &controls, output)?;
            Ok(())
        }
        Mode::Run | Mode::Trace => {
            let mut prepared = forms::load(source, true)?;
            let table = prepared
                .binding
                .as_ref()
                .map(|binding| binding.table())
                .transpose()?;
            let input = prepared
                .binding
                .as_ref()
                .zip(table.as_ref())
                .map(|(binding, table)| (binding.alias.as_str(), table));
            let trace = matches!(mode, Mode::Trace).then_some(output as &mut dyn Write);
            let result = runtime::run(
                &mut prepared.controls,
                input,
                &prepared.initializers,
                &actions,
                trace,
            )?;
            if matches!(mode, Mode::Run) {
                if result.closed {
                    form_output::html_closed(0, output)?;
                } else {
                    let controls: Vec<_> = prepared.controls.iter().collect();
                    form_output::html_with_lists(&prepared.form, &controls, &result.lists, output)?;
                }
            }
            Ok(())
        }
    }
}

fn tsv(form: &Object, controls: &[&Object], output: &mut impl Write) -> io::Result<()> {
    writeln!(
        output,
        "name\tparent\tclass\tbase-class\tleft\ttop\twidth\theight\tcaption\tvalue"
    )?;
    for object in std::iter::once(form).chain(controls.iter().copied()) {
        let fields = [
            &object.name,
            &object.parent,
            &object.class,
            &object.base_class,
        ];
        for field in fields {
            write_escaped(field.as_bytes(), output)?;
            write!(output, "\t")?;
        }
        for key in ["left", "top", "width", "height", "caption"] {
            if let Some(value) = object.properties.get(key) {
                write_escaped(value.as_bytes(), output)?;
            }
            write!(output, "\t")?;
        }
        if let Some(value) = object.properties.get("value") {
            write_escaped(value.as_bytes(), output)?;
        }
        writeln!(output)?;
    }
    Ok(())
}
