//! Load and prepare a form for either desktop or command-line use.

use std::collections::HashMap;
use std::error::Error;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use heritage_foxpro::{
    dbf,
    forms::{self, Object},
};

use super::paths::{has_extension, read_input, resolve, scoped_path, sidecar as scoped_sidecar};
use crate::form_engine::events;

pub(crate) const MAX_LIBRARY_COUNT: usize = 16;
pub(crate) const MAX_INITIALIZERS: usize = 16;
const MAX_FORM_BYTES: usize = 32 * 1024 * 1024;
const MAX_CLASS_DEPTH: usize = 16;

pub(crate) struct FormSource {
    pub path: PathBuf,
    pub libraries: Vec<PathBuf>,
    pub binding: Option<TableBinding>,
    pub initializers: Vec<String>,
    pub project_root: Option<PathBuf>,
}

pub(crate) struct TableBinding {
    pub alias: String,
    pub path: PathBuf,
}

pub(crate) struct LoadedForm {
    pub form: Object,
    pub controls: Vec<Object>,
    pub binding: Option<LoadedBinding>,
    pub initializers: Vec<String>,
}

pub(crate) struct LoadedBinding {
    pub alias: String,
    pub path: Option<String>,
    bytes: Vec<u8>,
}

impl LoadedBinding {
    pub fn table(&self) -> Result<dbf::Table<'_>, Box<dyn Error>> {
        let table = dbf::Table::parse(&self.bytes)?;
        if table.code_page_mark != 0 && table.code_page() != Some(1252) {
            return Err("form binding requires Windows-1252 or an unmarked table".into());
        }
        Ok(table)
    }
}

pub(crate) fn load(input: FormSource, live: bool) -> Result<LoadedForm, Box<dyn Error>> {
    let mut libraries = HashMap::new();
    for path in &input.libraries {
        let library = load_pair(path, "vcx", "vct", live, input.project_root.as_deref())?;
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
        &input.path,
        "scx",
        "sct",
        live,
        input.project_root.as_deref(),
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
    let mut by_parent: HashMap<String, Vec<Object>> = HashMap::new();
    for object in objects
        .into_iter()
        .filter(|object| visual_class(&object.base_class))
    {
        by_parent
            .entry(object.parent.to_ascii_lowercase())
            .or_default()
            .push(object);
    }
    let mut controls = Vec::new();
    collect_controls(
        &form,
        &form.name,
        0,
        live,
        &mut by_parent,
        &libraries,
        &mut controls,
    )?;
    let binding = input
        .binding
        .map(|binding| {
            let path = scoped_path(&binding.path, input.project_root.as_deref())?;
            let bytes = read_input(&path, MAX_FORM_BYTES)?;
            Ok::<_, std::io::Error>(LoadedBinding {
                alias: binding.alias,
                path: input
                    .project_root
                    .as_deref()
                    .and_then(|root| path.strip_prefix(root).ok())
                    .or_else(|| path.file_name().map(Path::new))
                    .map(|path| path.to_string_lossy().into_owned()),
                bytes,
            })
        })
        .transpose()?;
    Ok(LoadedForm {
        form,
        controls,
        binding,
        initializers: input.initializers,
    })
}

fn collect_controls(
    parent: &Object,
    path: &str,
    depth: usize,
    live: bool,
    by_parent: &mut HashMap<String, Vec<Object>>,
    libraries: &HashMap<String, Vec<Object>>,
    controls: &mut Vec<Object>,
) -> Result<(), String> {
    if depth == MAX_CLASS_DEPTH {
        return Err("form control nesting limit exceeded".into());
    }
    let children = by_parent
        .remove(&path.to_ascii_lowercase())
        .unwrap_or_default();
    for mut object in children {
        let path = format!("{path}.{}", object.name);
        let is_container = object.base_class.eq_ignore_ascii_case("container");
        let mut inherited = if live && is_container {
            inherited_buttons(&object, libraries)?
        } else {
            Vec::new()
        };
        inherit(&mut object, libraries, 0)?;
        if depth > 0 {
            place_child(parent, &mut object)?;
        }
        for child in &mut inherited {
            place_child(&object, child)?;
        }
        controls.push(object.clone());
        if is_container {
            controls.append(&mut inherited);
            collect_controls(
                &object,
                &path,
                depth + 1,
                live,
                by_parent,
                libraries,
                controls,
            )?;
        }
    }
    Ok(())
}

pub(crate) fn window_type(form: &Object) -> u8 {
    u8::from(
        form.properties
            .get("windowtype")
            .and_then(|value| value.trim_ascii().parse::<f64>().ok())
            == Some(1.0),
    )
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

pub(crate) fn load_pair(
    path: &Path,
    primary: &str,
    extension: &str,
    methods: bool,
    root: Option<&Path>,
) -> Result<Vec<Object>, Box<dyn Error>> {
    let mut budget = 2 * MAX_FORM_BYTES;
    load_pair_bounded(path, primary, extension, methods, root, &mut budget)
}

pub(super) fn load_pair_bounded(
    path: &Path,
    primary: &str,
    extension: &str,
    methods: bool,
    root: Option<&Path>,
    budget: &mut usize,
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
        sidecar = scoped_sidecar(root, path, extension)
            .ok_or_else(|| format!("missing .{extension} sidecar for {}", path.display()))?;
    }
    let table = read_input(&scoped_path(path, root)?, MAX_FORM_BYTES.min(*budget))?;
    *budget -= table.len();
    let memo = read_input(&scoped_path(&sidecar, root)?, MAX_FORM_BYTES.min(*budget))?;
    *budget -= memo.len();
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

pub(crate) fn project_source(
    root: &Path,
    path: &Path,
    live: bool,
    members: &[&Path],
) -> Result<FormSource, Box<dyn Error>> {
    let objects = load_pair(path, "scx", "sct", live, Some(root))?;
    let mut libraries = Vec::new();
    form_libraries(root, path, &objects, &mut libraries, members)?;
    let mut initializers = Vec::new();
    let binding = if live {
        let binding = form_binding(root, path, &objects)?;
        for object in objects
            .iter()
            .filter(|object| object.base_class.eq_ignore_ascii_case("combobox"))
        {
            if events::method(&object.methods, "init")
                .is_ok_and(|body| body.is_some_and(|method| method.compile().is_ok()))
            {
                if !identifier(&object.name) || initializers.len() == MAX_INITIALIZERS {
                    return Err("Unsupported form options.".into());
                }
                initializers.push(object.name.clone());
            }
        }
        binding
    } else {
        None
    };
    Ok(FormSource {
        path: path.to_owned(),
        libraries,
        binding,
        initializers,
        project_root: Some(root.to_owned()),
    })
}

fn form_libraries(
    root: &Path,
    owner: &Path,
    objects: &[heritage_foxpro::forms::Object],
    libraries: &mut Vec<PathBuf>,
    members: &[&Path],
) -> Result<(), Box<dyn Error>> {
    for location in objects
        .iter()
        .map(|object| object.class_location.as_str())
        .filter(|location| !location.is_empty())
    {
        let name = location.rsplit(['\\', '/']).next().unwrap_or(location);
        let library = resolve_class_library(root, owner, location, members)
            .ok_or_else(|| format!("Missing class library {name}."))?;
        if libraries.contains(&library) {
            continue;
        }
        if libraries.len() == MAX_LIBRARY_COUNT {
            return Err("Form class library limit exceeded.".into());
        }
        let definitions = load_pair(&library, "vcx", "vct", false, Some(root))?;
        libraries.push(library.clone());
        form_libraries(root, &library, &definitions, libraries, members)?;
    }
    Ok(())
}
pub(super) fn resolve_class_library(
    root: &Path,
    owner: &Path,
    location: &str,
    members: &[&Path],
) -> Option<PathBuf> {
    let name = location.rsplit(['\\', '/']).next()?;
    resolve(root, owner.parent()?, location).or_else(|| {
        let mut matches = members.iter().copied().filter(|path| {
            path.file_name()
                .and_then(|file| file.to_str())
                .is_some_and(|file| file.eq_ignore_ascii_case(name))
        });
        let first = matches.next()?;
        matches.all(|path| path == first).then(|| first.to_owned())
    })
}

fn form_binding(
    root: &Path,
    form: &Path,
    objects: &[heritage_foxpro::forms::Object],
) -> Result<Option<TableBinding>, Box<dyn Error>> {
    let mut cursors = objects
        .iter()
        .filter(|object| object.base_class.eq_ignore_ascii_case("cursor"));
    let Some(cursor) = cursors.next() else {
        return Ok(None);
    };
    if cursors.next().is_some() {
        return Err("This runtime supports one form data cursor.".into());
    }
    let property = |key: &str| {
        cursor.properties.get(key).and_then(|value| {
            let value = value.trim();
            value
                .strip_prefix('"')
                .and_then(|value| value.strip_suffix('"'))
                .or_else(|| {
                    value
                        .strip_prefix('\'')
                        .and_then(|value| value.strip_suffix('\''))
                })
        })
    };
    let alias = property("alias").ok_or("Expected a literal data cursor alias.")?;
    let source = property("cursorsource").ok_or("Expected a literal data cursor source.")?;
    if !identifier(alias) {
        return Err("Unsupported alias for the form data cursor.".into());
    }
    let directory = form.parent().ok_or("Missing form folder.")?;
    let database = cursor
        .properties
        .get("database")
        .map(|value| property("database").unwrap_or_else(|| value.trim()));
    let table_directory = if let Some(database) = database.filter(|database| !database.is_empty()) {
        let database = resolve(root, directory, database)
            .filter(|path| path.is_file())
            .ok_or("Missing form database.")?;
        database
            .parent()
            .ok_or("Missing form database folder.")?
            .to_owned()
    } else {
        directory.to_owned()
    };
    let filename = if has_extension(Path::new(source), "dbf") {
        source.to_owned()
    } else {
        format!("{source}.dbf")
    };
    let table = resolve(root, &table_directory, &filename)
        .filter(|path| path.is_file())
        .ok_or("Missing DBF for the form data cursor.")?;
    table.to_str().ok_or("Expected a UTF-8 DBF path.")?;
    Ok(Some(TableBinding {
        alias: alias.to_owned(),
        path: table,
    }))
}
