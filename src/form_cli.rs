use std::collections::HashMap;
use std::error::Error;
use std::ffi::{OsStr, OsString};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use heritage_foxpro::{
    dbf,
    forms::{self, Object},
};

use crate::{
    form_output,
    form_runtime::{self, Action, Move},
    read_input, write_escaped,
};

const MAX_LIBRARY_COUNT: usize = 16;
const MAX_FORM_BYTES: usize = 32 * 1024 * 1024;
const MAX_CLASS_DEPTH: usize = 16;

pub struct Args {
    source: PathBuf,
    libraries: Vec<PathBuf>,
    html: bool,
    run: bool,
    table: Option<(String, PathBuf)>,
    initializers: Vec<String>,
    actions: Vec<Action>,
    web_port: Option<u16>,
    pub(crate) project_root: Option<PathBuf>,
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
                    table = Some((alias.to_owned(), PathBuf::from(path)));
                }
                "--init" if run && initializers.len() < 16 => {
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
        Some(Self {
            source: PathBuf::from(path),
            libraries,
            html: html.unwrap_or(true),
            run,
            table,
            initializers,
            actions,
            web_port: serve.then_some(port.unwrap_or(0)),
            project_root: None,
        })
    }
}

pub fn identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

pub fn control_path(value: &str) -> bool {
    value.len() <= 128 && value.split('.').all(identifier)
}

pub fn execute(args: Args, output: &mut impl Write) -> Result<(), Box<dyn Error>> {
    execute_with_session(args, output, None)
}

pub(crate) fn execute_with_session(
    args: Args,
    output: &mut impl Write,
    stop: Option<&std::sync::atomic::AtomicBool>,
) -> Result<(), Box<dyn Error>> {
    let mut libraries = HashMap::new();
    for path in &args.libraries {
        let library = load_pair(path, "vcx", "vct", args.run, args.project_root.as_deref())?;
        let name = library_key(
            path.file_name()
                .and_then(OsStr::to_str)
                .ok_or("expected a UTF-8 class library filename")?,
        );
        if libraries.insert(name.clone(), library).is_some() {
            return Err(format!("duplicate class library {name}").into());
        }
    }
    let mut objects = load_pair(
        &args.source,
        "scx",
        "sct",
        args.run,
        args.project_root.as_deref(),
    )?;
    let mut roots = objects.iter().enumerate().filter(|(_, object)| {
        object.parent.is_empty() && object.base_class.eq_ignore_ascii_case("form")
    });
    let (index, _) = roots.next().ok_or("form has no top-level Form record")?;
    if roots.next().is_some() {
        return Err("multiple top-level forms are outside the preview profile".into());
    }
    let mut form = objects.remove(index);
    inherit(&mut form, &libraries, 0)?;
    let mut controls = Vec::new();
    for mut object in objects {
        if object.parent.eq_ignore_ascii_case(&form.name) && visual_class(&object.base_class) {
            let children = if args.run && object.base_class.eq_ignore_ascii_case("container") {
                inherited_buttons(&object, &libraries)?
            } else {
                Vec::new()
            };
            inherit(&mut object, &libraries, 0)?;
            let mut children = children;
            for child in &mut children {
                place_child(&object, child)?;
            }
            controls.push(object);
            controls.extend(children);
        }
    }
    if args.run {
        let bytes = args
            .table
            .as_ref()
            .map(|(_, path)| {
                read_input(
                    &crate::scoped_path(path, args.project_root.as_deref())?,
                    MAX_FORM_BYTES,
                )
            })
            .transpose()?;
        let bound = bytes.as_deref().map(dbf::Table::parse).transpose()?;
        if let Some(table) = &bound
            && table.code_page_mark != 0
            && table.code_page() != Some(1252)
        {
            return Err("form binding requires Windows-1252 or an unmarked table".into());
        }
        let table = args
            .table
            .as_ref()
            .zip(bound.as_ref())
            .map(|((alias, _), table)| (alias.as_str(), table));
        if let Some(port) = args.web_port {
            let session = form_runtime::Session::open(&mut controls, table, &args.initializers)?;
            return crate::form_web::serve(port, &form, session, output, stop);
        }
        let trace = (!args.html).then_some(output as &mut dyn Write);
        let result = form_runtime::run(
            &mut controls,
            table,
            &args.initializers,
            &args.actions,
            trace,
        )?;
        if args.html {
            if result.closed {
                form_output::html_closed(0, output)?;
            } else {
                let controls: Vec<_> = controls.iter().collect();
                form_output::html_with_lists(&form, &controls, &result.lists, output)?;
            }
        }
    } else {
        let controls: Vec<_> = controls.iter().collect();
        if args.html {
            form_output::html(&form, &controls, output)?;
        } else {
            tsv(&form, &controls, output)?;
        }
    }
    Ok(())
}

pub(crate) fn load_pair(
    path: &Path,
    primary: &str,
    extension: &str,
    methods: bool,
    root: Option<&Path>,
) -> Result<Vec<Object>, Box<dyn Error>> {
    if !path
        .extension()
        .and_then(OsStr::to_str)
        .is_some_and(|ext| ext.eq_ignore_ascii_case(primary))
    {
        return Err(format!("expected a .{primary} file: {}", path.display()).into());
    }
    let mut sidecar = path.with_extension(extension);
    if !sidecar.try_exists()? {
        sidecar = path.with_extension(extension.to_ascii_uppercase());
    }
    if let Some(root) = root {
        sidecar = crate::ide::sidecar(root, path, extension)
            .ok_or_else(|| format!("missing .{extension} sidecar for {}", path.display()))?;
    }
    let table = read_input(&crate::scoped_path(path, root)?, MAX_FORM_BYTES)?;
    let memo = read_input(&crate::scoped_path(&sidecar, root)?, MAX_FORM_BYTES)?;
    let result = if methods {
        forms::parse_with_methods(&table, &memo)
    } else {
        forms::parse(&table, &memo)
    };
    result.map_err(|error| format!("{}: {error}", path.display()).into())
}

fn library_key(path: &str) -> String {
    path.rsplit(['\\', '/'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase()
}

fn inherit(
    object: &mut Object,
    libraries: &HashMap<String, Vec<Object>>,
    depth: usize,
) -> Result<(), String> {
    if object.class_location.is_empty() {
        if !object.class.eq_ignore_ascii_case(&object.base_class) {
            return Err(format!("unsupported inline class {}", object.class));
        }
        return Ok(());
    }
    if depth == MAX_CLASS_DEPTH {
        return Err("form class inheritance limit exceeded".into());
    }
    let library = library_key(&object.class_location);
    let definitions = libraries
        .get(&library)
        .ok_or_else(|| format!("supply class library {library} with --library"))?;
    let mut matches = definitions.iter().filter(|definition| {
        definition.parent.is_empty()
            && definition.name.eq_ignore_ascii_case(&object.class)
            && definition
                .base_class
                .eq_ignore_ascii_case(&object.base_class)
    });
    let mut definition = matches
        .next()
        .ok_or_else(|| format!("class {} was not found in library {library}", object.class))?
        .clone();
    if matches.next().is_some() {
        return Err(format!(
            "ambiguous class {} in library {library}",
            object.class
        ));
    }
    inherit(&mut definition, libraries, depth + 1)?;
    if !definition.methods.is_empty() {
        object.inherited_methods.push(definition.methods);
    }
    object
        .inherited_methods
        .extend(definition.inherited_methods);
    definition.properties.append(&mut object.properties);
    object.properties = definition.properties;
    Ok(())
}

fn inherited_buttons(
    container: &Object,
    libraries: &HashMap<String, Vec<Object>>,
) -> Result<Vec<Object>, String> {
    let library = library_key(&container.class_location);
    let Some(definitions) = libraries.get(&library) else {
        return Ok(Vec::new());
    };
    let mut buttons = Vec::new();
    for child in definitions.iter().filter(|object| {
        object.parent.eq_ignore_ascii_case(&container.class)
            && object.base_class.eq_ignore_ascii_case("commandbutton")
    }) {
        let mut child = child.clone();
        inherit(&mut child, libraries, 0)?;
        buttons.push(child);
    }
    Ok(buttons)
}

fn place_child(container: &Object, child: &mut Object) -> Result<(), String> {
    for key in ["left", "top"] {
        let read = |object: &Object| {
            object
                .properties
                .get(key)
                .map_or("0", String::as_str)
                .parse::<i32>()
                .map_err(|_| format!("unsupported {key} coordinate for {}", object.name))
        };
        let position = read(container)?
            .checked_add(read(child)?)
            .ok_or("control coordinate overflow")?;
        child.properties.insert(key.into(), position.to_string());
    }
    child.name = format!("{}.{}", container.name, child.name);
    child.parent = container.name.clone();
    Ok(())
}

pub(crate) fn visual_class(class: &str) -> bool {
    [
        "label",
        "shape",
        "textbox",
        "editbox",
        "listbox",
        "checkbox",
        "combobox",
        "commandbutton",
        "container",
    ]
    .iter()
    .any(|supported| class.eq_ignore_ascii_case(supported))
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
