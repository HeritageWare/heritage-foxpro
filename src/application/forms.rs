//! Load and prepare a form for either desktop or command-line use.

use std::collections::{HashMap, HashSet, VecDeque};
use std::error::Error;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use heritage_foxpro::{
    dbf,
    forms::{self, Object},
};

use super::paths::{has_extension, read_input, resolve, scoped_path, sidecar as scoped_sidecar};
use crate::form_engine::controls_catalog::{BaseControlClass, is_ole_control};

pub(crate) const MAX_LIBRARY_COUNT: usize = 16;
pub(crate) const MAX_INITIALIZERS: usize = 16;
const MAX_FORM_BYTES: usize = 32 * 1024 * 1024;
const MAX_CLASS_DEPTH: usize = 16;
const MAX_FORM_CURSORS: usize = 32;
const MAX_LAYOUT_CONTROLS: usize = 4_096;
const MAX_WORKSPACE_ENTRIES: usize = 16_384;
const MAX_WORKSPACE_DEPTH: usize = 8;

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
    pub formset: Option<Object>,
    pub source_path: Option<String>,
    pub controls: Vec<Object>,
    pub bindings: Vec<LoadedBinding>,
    pub initial_alias: Option<String>,
    pub initializers: Vec<String>,
    pub classes: DynamicClasses,
}

pub(crate) struct LoadedBinding {
    pub alias: String,
    pub path: Option<String>,
    pub(crate) bytes: Vec<u8>,
    pub memo: Option<Arc<[u8]>>,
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
    let root = input.project_root.as_deref();
    let form_file = input.path.canonicalize()?;
    let mut entries = Vec::new();
    for path in &input.libraries {
        let path = scoped_path(&path.canonicalize()?, root)?;
        let definitions = load_pair(&path, "vcx", "vct", live, root)?;
        entries.push((path, definitions));
    }
    let libraries = Libraries {
        root,
        entries: &entries,
    };
    let mut objects = load_pair(&input.path, "scx", "sct", live, root)?;
    let (index, formset) = primary_form(objects.iter())?;
    let mut formset = formset.map(|index| objects[index].clone());
    let mut form = objects.remove(index);
    let layers = libraries.inherit(&mut form, &form_file)?;
    if let Some(formset) = &mut formset {
        libraries.inherit(formset, &form_file)?;
        for key in ["datasession", "windowtype"] {
            if let Some(value) = formset.properties.get(key) {
                form.properties
                    .entry(key.into())
                    .or_insert_with(|| value.clone());
            }
        }
    }

    let workspace = root.or_else(|| form_file.parent());
    let bindings = if live {
        workspace.map_or_else(
            || Ok(Vec::new()),
            |root| form_binding(root, &form_file, &objects),
        )?
    } else {
        Vec::new()
    };
    let initial_alias = objects
        .iter()
        .filter(|object| object.base_class.eq_ignore_ascii_case("dataenvironment"))
        .find_map(|environment| stored_text(environment, "initialselectedalias"))
        .or_else(|| stored_text(&form, "dataenvironment.initialselectedalias"))
        .map(str::to_owned);
    let bindings = load_bindings(bindings, input.binding, root)?;

    let form_path = object_path(&form);
    let formset_paths: HashMap<_, _> = formset
        .as_ref()
        .into_iter()
        .flat_map(|formset| {
            std::iter::once(&form).chain(
                objects
                    .iter()
                    .filter(move |object| live && formset_live_member(object, formset)),
            )
        })
        .map(|object| (object.name.to_ascii_lowercase(), object_path(object)))
        .collect();
    let mut tree = ControlTree {
        by_parent: HashMap::new(),
        libraries: &libraries,
        controls: Vec::new(),
    };
    let environment_roots: HashSet<_> = objects
        .iter()
        .filter(|object| standalone_environment(object))
        .map(|object| object.name.to_ascii_lowercase())
        .collect();
    for mut object in objects.into_iter().filter(|object| {
        runtime_class(&object.base_class)
            || live
                && formset
                    .as_ref()
                    .is_some_and(|set| formset_child(object, set))
    }) {
        if standalone_environment(&object) {
            object.parent.clone_from(&form_path);
        } else if under_environment(&object, &environment_roots) {
            object.parent = format!("{form_path}.{}", object.parent);
        }
        let head = object.parent.split('.').next().unwrap_or("");
        if let Some(full_path) = formset_paths.get(&head.to_ascii_lowercase())
            && !formset
                .as_ref()
                .is_some_and(|set| head.eq_ignore_ascii_case(&set.name))
        {
            object.parent = format!("{full_path}{}", &object.parent[head.len()..]);
        }
        tree.by_parent
            .entry(object.parent.to_ascii_lowercase())
            .or_default()
            .push((object, &form_file));
    }
    tree.add_class_children(&form_path, layers);
    tree.collect(&form_path, &form.name, None, 0)?;
    if live && let Some(set) = &formset {
        tree.collect(&set.name, &set.name, None, 0)?;
    }
    if let Some(root) = workspace {
        load_pictures(root, &form_file, &mut tree.controls);
    }
    Ok(LoadedForm {
        form,
        formset,
        source_path: Some(input.path.to_string_lossy().into_owned()),
        controls: tree.controls,
        bindings,
        initial_alias,
        initializers: input.initializers,
        classes: DynamicClasses {
            root: workspace.map(Path::to_owned),
            form_file,
            entries,
        },
    })
}

fn load_pictures(root: &Path, form: &Path, controls: &mut [Object]) {
    let Some(directory) = form.parent() else {
        return;
    };
    let mut remaining = 2 * 1024 * 1024;
    for image in controls
        .iter_mut()
        .filter(|object| object.base_class.eq_ignore_ascii_case("image"))
    {
        image.properties.remove("_picturedata");
        let Some(path) =
            stored_text(image, "picture").and_then(|picture| resolve(root, directory, picture))
        else {
            continue;
        };
        let Ok(bytes) = read_input(&path, remaining.min(256 * 1024)) else {
            continue;
        };
        let mime = if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
            "png"
        } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
            "gif"
        } else if bytes.starts_with(b"\xff\xd8\xff") {
            "jpeg"
        } else if bytes.starts_with(b"BM") {
            "bmp"
        } else {
            continue;
        };
        remaining -= bytes.len();
        let mut data = format!("data:image/{mime};base64,");
        const BASE64: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        for chunk in bytes.chunks(3) {
            let a = chunk[0];
            let b = chunk.get(1).copied().unwrap_or_default();
            let c = chunk.get(2).copied().unwrap_or_default();
            data.push(char::from(BASE64[usize::from(a >> 2)]));
            data.push(char::from(BASE64[usize::from((a & 3) << 4 | b >> 4)]));
            data.push(if chunk.len() > 1 {
                char::from(BASE64[usize::from((b & 15) << 2 | c >> 6)])
            } else {
                '='
            });
            data.push(if chunk.len() > 2 {
                char::from(BASE64[usize::from(c & 63)])
            } else {
                '='
            });
        }
        image.properties.insert("_picturedata".into(), data);
    }
}

fn load_bindings(
    mut bindings: Vec<TableBinding>,
    explicit: Option<TableBinding>,
    root: Option<&Path>,
) -> Result<Vec<LoadedBinding>, Box<dyn Error>> {
    let mut budget = 2 * MAX_FORM_BYTES;
    if let Some(explicit) = explicit {
        bindings.retain(|binding| !binding.alias.eq_ignore_ascii_case(&explicit.alias));
        bindings.insert(0, explicit);
    }
    bindings
        .into_iter()
        .map(|binding| {
            let path = scoped_path(&binding.path, root)?;
            let bytes = read_input(&path, MAX_FORM_BYTES.min(budget))?;
            budget -= bytes.len();
            let sidecar = |root: &Path, path: &Path| {
                scoped_sidecar(root, path, "fpt").or_else(|| scoped_sidecar(root, path, "dbt"))
            };
            let memo_path = if let Some(root) = root {
                sidecar(root, &path)
            } else {
                let path = path.canonicalize()?;
                path.parent().and_then(|root| sidecar(root, &path))
            };
            let memo = memo_path
                .map(|path| read_input(&path, MAX_FORM_BYTES.min(budget)))
                .transpose()?
                .map(Arc::<[u8]>::from);
            budget -= memo.as_ref().map_or(0, |memo| memo.len());
            Ok(LoadedBinding {
                alias: binding.alias,
                path: root
                    .and_then(|root| path.strip_prefix(root).ok())
                    .or_else(|| path.file_name().map(Path::new))
                    .map(|path| path.to_string_lossy().into_owned()),
                bytes,
                memo,
            })
        })
        .collect()
}

pub(super) fn primary_form<'a>(
    objects: impl Iterator<Item = &'a Object> + Clone,
) -> Result<(usize, Option<usize>), String> {
    let mut roots = objects.clone().enumerate().filter(|(_, object)| {
        object.parent.is_empty() && object.base_class.eq_ignore_ascii_case("form")
    });
    if let Some((index, _)) = roots.next() {
        if roots.next().is_some() {
            return Err("multiple top-level forms are outside the preview profile".into());
        }
        return Ok((index, None));
    }
    for (index, formset) in objects.clone().enumerate().filter(|(_, object)| {
        object.parent.is_empty() && object.base_class.eq_ignore_ascii_case("formset")
    }) {
        if let Some(child) = objects
            .clone()
            .position(|object| formset_child(object, formset))
        {
            return Ok((child, Some(index)));
        }
    }
    Err("form has no top-level Form or FormSet child Form record".into())
}

fn formset_child(object: &Object, formset: &Object) -> bool {
    object.parent.eq_ignore_ascii_case(&formset.name)
        && object.base_class.eq_ignore_ascii_case("form")
}

fn formset_live_member(object: &Object, formset: &Object) -> bool {
    formset_child(object, formset)
        || object.base_class.eq_ignore_ascii_case("toolbar")
            && object.parent.eq_ignore_ascii_case(&formset.name)
}

pub(super) fn object_path(object: &Object) -> String {
    if object.parent.is_empty() {
        object.name.clone()
    } else {
        format!("{}.{}", object.parent, object.name)
    }
}

type ClassLayer<'a> = (&'a Path, &'a Object);

struct Libraries<'a> {
    root: Option<&'a Path>,
    entries: &'a [(PathBuf, Vec<Object>)],
}

#[derive(Default)]
pub(crate) struct DynamicClasses {
    form_file: PathBuf,
    root: Option<PathBuf>,
    entries: Vec<(PathBuf, Vec<Object>)>,
}

impl DynamicClasses {
    pub(crate) fn form_workspace(&self) -> Option<(&Path, &Path)> {
        Some((self.root.as_deref()?, self.form_file.parent()?))
    }

    pub(crate) fn instantiate(
        &mut self,
        parent: &Object,
        name: &str,
        class: &str,
        library: &str,
        nested: bool,
    ) -> Result<Vec<Object>, String> {
        let native = library.is_empty() && runtime_class(class);
        let (base_class, owner) = if native {
            (class, self.form_file.as_path())
        } else {
            let explicit = if library.is_empty() {
                None
            } else {
                let path = self.resolve_library(library)?;
                self.load_library(&path)?;
                Some(path)
            };
            let mut matches = self
                .entries
                .iter()
                .filter(|(path, _)| explicit.as_ref().is_none_or(|wanted| path == wanted))
                .flat_map(|(path, objects)| {
                    top_level_classes(objects)
                        .filter(move |object| object.name.eq_ignore_ascii_case(class))
                        .map(move |object| (path, object))
                });
            let (path, definition) = matches
                .next()
                .ok_or_else(|| format!("unknown control class {class}"))?;
            if matches.next().is_some() {
                return Err(format!("ambiguous control class {class}"));
            }
            if !runtime_class(&definition.base_class) {
                return Err(format!(
                    "unsupported control base class {}",
                    definition.base_class
                ));
            }
            (definition.base_class.as_str(), path.as_path())
        };
        let libraries = Libraries {
            root: self.root.as_deref(),
            entries: &self.entries,
        };
        let mut object = Object {
            class: class.into(),
            class_location: String::new(),
            base_class: base_class.into(),
            name: name.into(),
            parent: parent.name.clone(),
            include_file: String::new(),
            properties: Default::default(),
            methods: String::new(),
            inherited_methods: Vec::new(),
        };
        let layers = if native {
            Vec::new()
        } else {
            libraries.inherit_from(&mut object, owner, true)?
        };
        if !native {
            object.class_location = owner
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
        }
        if visual_class(base_class) || ole_control(&object) {
            object.properties.insert("visible".into(), ".F.".into());
        }
        let path = object_path(&object);
        if nested {
            place_child(parent, &mut object)?;
        }
        let mut tree = ControlTree {
            by_parent: HashMap::new(),
            libraries: &libraries,
            controls: vec![object.clone()],
        };
        tree.add_class_children(&path, layers);
        tree.add_native_children(&path, &object, owner);
        tree.collect(&path, &object.name, Some(&object), 0)?;
        Ok(tree.controls)
    }

    fn resolve_library(&self, location: &str) -> Result<PathBuf, String> {
        if let Some(path) = self
            .root
            .as_deref()
            .and_then(|root| direct_library(root, &self.form_file, location))
        {
            return Ok(path);
        }
        let key = library_key(location);
        let mut matches = self.entries.iter().filter(|(path, _)| {
            path.file_name()
                .and_then(OsStr::to_str)
                .is_some_and(|name| name.eq_ignore_ascii_case(&key))
        });
        let (path, _) = matches
            .next()
            .ok_or_else(|| format!("class library {key} was not found"))?;
        if matches.next().is_some() {
            return Err(format!("ambiguous class library {key}"));
        }
        Ok(path.clone())
    }

    fn load_library(&mut self, path: &Path) -> Result<(), String> {
        if self.entries.iter().any(|(loaded, _)| loaded == path) {
            return Ok(());
        }
        let root = self
            .root
            .as_deref()
            .ok_or("class library has no project scope")?;
        let definitions =
            load_pair(path, "vcx", "vct", true, Some(root)).map_err(|error| error.to_string())?;
        let known: Vec<_> = self
            .entries
            .iter()
            .map(|(path, _)| path.as_path())
            .collect();
        let mut discovery = LibraryDiscovery {
            root,
            members: &known,
            workspace: None,
            libraries: known
                .iter()
                .map(|path| path.to_path_buf())
                .chain([path.to_owned()])
                .collect(),
            references: HashSet::new(),
        };
        if discovery.libraries.len() > MAX_LIBRARY_COUNT {
            return Err("Form class library limit exceeded.".into());
        }
        discovery
            .collect(
                path,
                &mut definitions
                    .iter()
                    .filter(|object| runtime_class(&object.base_class)),
            )
            .map_err(|error| error.to_string())?;
        let dependencies = discovery
            .libraries
            .into_iter()
            .skip(known.len() + 1)
            .map(|path| {
                let definitions = load_pair(&path, "vcx", "vct", true, Some(root))
                    .map_err(|error| error.to_string())?;
                Ok::<_, String>((path, definitions))
            })
            .collect::<Result<Vec<_>, _>>()?;
        self.entries.push((path.to_owned(), definitions));
        self.entries.extend(dependencies);
        Ok(())
    }
}

struct ControlTree<'a> {
    by_parent: HashMap<String, Vec<(Object, &'a Path)>>,
    libraries: &'a Libraries<'a>,
    controls: Vec<Object>,
}

impl<'a> ControlTree<'a> {
    fn collect(
        &mut self,
        path: &str,
        instance: &str,
        parent: Option<&Object>,
        depth: usize,
    ) -> Result<(), String> {
        let Some(children) = self.by_parent.remove(&path.to_ascii_lowercase()) else {
            return Ok(());
        };
        if depth == MAX_CLASS_DEPTH {
            return Err("form control nesting limit exceeded".into());
        }
        for (mut object, owner) in children {
            if self.controls.len() == MAX_LAYOUT_CONTROLS {
                return Err("form control limit exceeded".into());
            }
            let path = format!("{path}.{}", object.name);
            let layers = self.libraries.inherit(&mut object, owner)?;
            if let Some(parent) = parent {
                place_child(parent, &mut object)?;
            } else {
                object.parent = instance.to_owned();
            }
            self.controls.push(object.clone());
            self.add_class_children(&path, layers);
            self.add_native_children(&path, &object, owner);
            self.collect(&path, &object.name, Some(&object), depth + 1)?;
        }
        Ok(())
    }

    fn add_native_children(&mut self, path: &str, object: &Object, owner: &'a Path) {
        let base = BaseControlClass::from_name(&object.base_class);
        let (class, prefix, count_property, default_count) = match base {
            Some(BaseControlClass::PageFrame) => ("page", "Page", "pagecount", 2),
            Some(BaseControlClass::OptionGroup) => ("optionbutton", "Option", "buttoncount", 2),
            Some(BaseControlClass::CommandGroup) => ("commandbutton", "Command", "buttoncount", 2),
            Some(BaseControlClass::Grid) => ("column", "Column", "columncount", 0),
            Some(BaseControlClass::Column) => ("header", "Header", "", 1),
            _ => return,
        };
        let count = object
            .properties
            .get(count_property)
            .and_then(|value| value.parse::<i32>().ok())
            .unwrap_or(default_count)
            .clamp(0, 32);
        let children = self.by_parent.entry(path.to_ascii_lowercase()).or_default();
        if children
            .iter()
            .any(|(child, _)| child.base_class.eq_ignore_ascii_case(class))
        {
            return;
        }
        for index in 1..=count {
            let default_name = format!("{prefix}{index}");
            let root = format!("{}.", default_name.to_ascii_lowercase());
            let mut properties = object
                .properties
                .range(root.clone()..)
                .map_while(|(key, value)| {
                    key.strip_prefix(&root)
                        .map(|key| (key.to_owned(), value.clone()))
                })
                .collect::<std::collections::BTreeMap<_, _>>();
            // SCX files can store a Page's Name inline and its controls in separate rows.
            let name = properties
                .remove("name")
                .as_deref()
                .map(property_text)
                .filter(|name| forms::method_identifier(name) && !name.contains('.'))
                .map_or(default_name, str::to_owned);
            if matches!(class, "commandbutton" | "optionbutton") {
                properties
                    .entry("caption".into())
                    .or_insert_with(|| name.clone());
                let height = if class == "commandbutton" { 27 } else { 17 };
                properties
                    .entry("top".into())
                    .or_insert_with(|| (4 + (index - 1) * height).to_string());
                properties
                    .entry("left".into())
                    .or_insert_with(|| "4".into());
            }
            children.push((
                Object {
                    class: class.into(),
                    class_location: String::new(),
                    base_class: class.into(),
                    name,
                    parent: path.into(),
                    include_file: String::new(),
                    properties,
                    methods: String::new(),
                    inherited_methods: Vec::new(),
                },
                owner,
            ));
        }
    }

    fn add_class_children(&mut self, instance: &str, layers: Vec<ClassLayer<'a>>) {
        for (library, definition) in layers {
            let (_, objects) = self
                .libraries
                .entries
                .iter()
                .find(|(path, _)| path == library)
                .expect("class definition belongs to a loaded library");
            for object in objects
                .iter()
                .filter(|object| runtime_class(&object.base_class))
            {
                let Some(suffix) = child_suffix(&object.parent, &definition.name) else {
                    continue;
                };
                let children = self
                    .by_parent
                    .entry(format!("{instance}{suffix}").to_ascii_lowercase())
                    .or_default();
                if let Some((child, _)) = children
                    .iter_mut()
                    .find(|(child, _)| child.name.eq_ignore_ascii_case(&object.name))
                {
                    inherit_object(child, object);
                } else {
                    children.push((object.clone(), library));
                }
            }
        }
    }
}

fn inherit_object(object: &mut Object, definition: &Object) {
    object.inherit_properties(definition);
    if object.include_file.is_empty() {
        object.include_file.clone_from(&definition.include_file);
    }
    if !definition.methods.is_empty() {
        object.inherited_methods.push(definition.methods.clone());
    }
}

fn child_suffix<'a>(parent: &'a str, name: &str) -> Option<&'a str> {
    if !parent.get(..name.len())?.eq_ignore_ascii_case(name) {
        return None;
    }
    let suffix = &parent[name.len()..];
    (suffix.is_empty() || suffix.starts_with('.')).then_some(suffix)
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
    let result = if primary == "vcx" {
        forms::parse_class_library(&table, &memo, methods)
    } else if methods {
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

impl Libraries<'_> {
    fn definition(&self, object: &Object, owner: &Path) -> Result<ClassLayer<'_>, String> {
        let location = &object.class_location;
        let key = library_key(location);
        let exact = if location.is_empty() {
            Some(owner.to_owned())
        } else if let Some(root) = self.root {
            direct_library(root, owner, location)
        } else {
            owner.parent().and_then(|directory| {
                directory
                    .join(location.replace('\\', "/"))
                    .canonicalize()
                    .ok()
            })
        };
        let mut libraries = self
            .entries
            .iter()
            .filter(|(path, _)| {
                if let Some(exact) = &exact {
                    path == exact
                } else {
                    path.file_name()
                        .and_then(OsStr::to_str)
                        .is_some_and(|name| name.eq_ignore_ascii_case(&key))
                }
            })
            .peekable();
        if libraries.peek().is_none() {
            return Err(if location.is_empty() {
                format!("unsupported inline class {}", object.class)
            } else {
                format!("supply class library {key} with --library")
            });
        }
        let mut best = None;
        let mut ambiguous = false;
        for (path, definitions) in libraries {
            for definition in top_level_classes(definitions)
                .filter(|definition| class_matches(definition, object))
            {
                let score = location_suffix(path, location);
                match best {
                    Some((_, previous)) if previous > score => {}
                    Some((_, previous)) if previous == score => ambiguous = true,
                    _ => {
                        best = Some(((path.as_path(), definition), score));
                        ambiguous = false;
                    }
                }
            }
        }
        if ambiguous {
            return Err(format!("ambiguous class {} in library {key}", object.class));
        }
        best.map(|(definition, _)| definition)
            .ok_or_else(|| format!("class {} was not found in library {key}", object.class))
    }

    fn inherit(&self, object: &mut Object, owner: &Path) -> Result<Vec<ClassLayer<'_>>, String> {
        match self.inherit_from(object, owner, false) {
            Err(_) if ole_control(object) => Ok(Vec::new()),
            result => result,
        }
    }

    fn inherit_from(
        &self,
        object: &mut Object,
        owner: &Path,
        from_library: bool,
    ) -> Result<Vec<ClassLayer<'_>>, String> {
        let mut layers = Vec::new();
        if from_library || !native_class(object) {
            let mut layer = self.definition(object, owner)?;
            loop {
                if layers.len() == MAX_CLASS_DEPTH {
                    return Err("form class inheritance limit exceeded".into());
                }
                layers.push(layer);
                if native_class(layer.1) {
                    break;
                }
                layer = self.definition(layer.1, layer.0)?;
            }
        }
        for (_, definition) in &layers {
            inherit_object(object, definition);
        }
        if let Some((_, definition)) = layers.first() {
            object
                .properties
                .entry("parentclass".into())
                .or_insert_with(|| definition.class.clone());
        }
        Ok(layers)
    }
}

fn native_class(object: &Object) -> bool {
    (object.class_location.is_empty() && object.class.eq_ignore_ascii_case(&object.base_class))
        || ole_control(object) && !has_extension(Path::new(&object.class_location), "vcx")
}

fn ole_control(object: &Object) -> bool {
    is_ole_control(&object.base_class)
}

fn top_level_classes(objects: &[Object]) -> impl Iterator<Item = &Object> {
    objects.iter().filter(|object| object.parent.is_empty())
}

fn class_matches(definition: &Object, object: &Object) -> bool {
    definition.name.eq_ignore_ascii_case(&object.class)
        && definition
            .base_class
            .eq_ignore_ascii_case(&object.base_class)
}

fn place_child(container: &Object, child: &mut Object) -> Result<(), String> {
    if visual_class(&child.base_class) || ole_control(child) {
        for key in ["left", "top"] {
            let read = |object: &Object| {
                object
                    .properties
                    .get(key)
                    .map_or("0", String::as_str)
                    .parse::<f64>()
                    .ok()
                    .filter(|value| {
                        value.fract() == 0.0
                            && (f64::from(i32::MIN)..=f64::from(i32::MAX)).contains(value)
                    })
                    .map(|value| value as i32)
                    .ok_or_else(|| format!("unsupported {key} coordinate for {}", object.name))
            };
            let position = read(container)?
                .checked_add(read(child)?)
                .ok_or("control coordinate overflow")?;
            child.properties.insert(key.into(), position.to_string());
        }
    }
    child.name = format!("{}.{}", container.name, child.name);
    child.parent = container.name.clone();
    Ok(())
}

pub(crate) fn visual_class(class: &str) -> bool {
    BaseControlClass::from_name(class).is_some_and(|class| {
        class == BaseControlClass::Timer
            || class != BaseControlClass::Form && class.metadata().is_visual
    })
}

fn standalone_environment(object: &Object) -> bool {
    object.parent.is_empty() && object.base_class.eq_ignore_ascii_case("dataenvironment")
}

fn under_environment(object: &Object, environments: &HashSet<String>) -> bool {
    (object.base_class.eq_ignore_ascii_case("cursor")
        || object.base_class.eq_ignore_ascii_case("relation"))
        && object
            .parent
            .split('.')
            .next()
            .is_some_and(|parent| environments.contains(&parent.to_ascii_lowercase()))
}

fn runtime_class(class: &str) -> bool {
    visual_class(class)
        || is_ole_control(class)
        || ["custom", "dataenvironment", "cursor", "relation"]
            .iter()
            .any(|name| class.eq_ignore_ascii_case(name))
}

pub(crate) fn project_source(
    root: &Path,
    path: &Path,
    live: bool,
    members: &[&Path],
) -> Result<FormSource, Box<dyn Error>> {
    let objects = load_pair(path, "scx", "sct", live, Some(root))?;
    let (index, formset) = primary_form(objects.iter())?;
    let form = &objects[index];
    let formset_object = formset.map(|index| &objects[index]);
    let formset_members: HashSet<_> = std::iter::once(form)
        .chain(objects.iter().enumerate().filter_map(|(row, object)| {
            (live
                && row != index
                && formset_object.is_some_and(|set| formset_live_member(object, set)))
            .then_some(object)
        }))
        .map(|object| object.name.to_ascii_lowercase())
        .collect();
    let environments = objects
        .iter()
        .filter(|object| standalone_environment(object))
        .map(|object| object.name.to_ascii_lowercase())
        .collect();
    let mut reachable = objects.iter().enumerate().filter_map(|(row, object)| {
        let mut parents = object.parent.split('.');
        let head = parents.next().unwrap_or("");
        let in_formset = formset_object.is_some_and(|set| head.eq_ignore_ascii_case(&set.name));
        let owner = if in_formset {
            parents.next().unwrap_or("")
        } else {
            head
        };
        (row == index
            || Some(row) == formset
            || live && formset_object.is_some_and(|set| formset_child(object, set))
            || runtime_class(&object.base_class)
                && (formset_members.contains(&owner.to_ascii_lowercase())
                    || live && in_formset && object.parent.eq_ignore_ascii_case(head)
                    || standalone_environment(object)
                    || under_environment(object, &environments)))
        .then_some(object)
    });
    let mut discovery = LibraryDiscovery {
        root,
        members,
        workspace: None,
        libraries: Vec::new(),
        references: HashSet::new(),
    };
    discovery.collect(path, &mut reachable)?;
    Ok(FormSource {
        path: path.to_owned(),
        libraries: discovery.libraries,
        binding: None,
        initializers: Vec::new(),
        project_root: Some(root.to_owned()),
    })
}

struct LibraryDiscovery<'a> {
    root: &'a Path,
    members: &'a [&'a Path],
    workspace: Option<Vec<PathBuf>>,
    libraries: Vec<PathBuf>,
    references: HashSet<(PathBuf, String, String, String)>,
}

impl LibraryDiscovery<'_> {
    fn collect(
        &mut self,
        owner: &Path,
        objects: &mut dyn Iterator<Item = &Object>,
    ) -> Result<(), Box<dyn Error>> {
        for object in
            objects.filter(|object| !object.class_location.is_empty() && !native_class(object))
        {
            let location = &object.class_location;
            let key = (
                owner.to_owned(),
                location.to_ascii_lowercase(),
                object.class.to_ascii_lowercase(),
                object.base_class.to_ascii_lowercase(),
            );
            if !self.references.insert(key) {
                continue;
            }
            let name = library_key(location);
            let candidates = if let Some(path) = direct_library(self.root, owner, location) {
                vec![path]
            } else if let [path] = best_locations(
                library_candidates(self.root, &name, self.members.iter().copied()),
                location,
            )
            .as_slice()
                && library_has_class(self.root, path, object)
            {
                vec![path.clone()]
            } else {
                let workspace = self
                    .workspace
                    .get_or_insert_with(|| workspace_libraries(self.root));
                let mut candidates = library_candidates(
                    self.root,
                    &name,
                    self.members
                        .iter()
                        .copied()
                        .chain(workspace.iter().map(PathBuf::as_path)),
                );
                if candidates.len() > 1 {
                    let mut narrowed = Vec::new();
                    for path in &candidates {
                        if library_has_class(self.root, path, object) {
                            narrowed.push(path.clone());
                        }
                    }
                    if !narrowed.is_empty() {
                        candidates = narrowed;
                    }
                }
                let candidates = best_locations(candidates, location);
                if candidates.len() > 1 {
                    return Err(format!(
                        "Ambiguous class {} in class library {name}.",
                        object.class
                    )
                    .into());
                }
                candidates
            };
            let Some(library) = candidates.into_iter().next() else {
                if ole_control(object) {
                    continue;
                }
                return Err(format!("Missing class library {name}.").into());
            };
            if self.libraries.contains(&library) {
                continue;
            }
            if self.libraries.len() == MAX_LIBRARY_COUNT {
                return Err("Form class library limit exceeded.".into());
            }
            let definitions = load_pair(&library, "vcx", "vct", false, Some(self.root))?;
            self.libraries.push(library.clone());
            self.collect(
                &library,
                &mut definitions.iter().filter(|object| {
                    runtime_class(&object.base_class)
                        || object.base_class.eq_ignore_ascii_case("form")
                        || object.base_class.eq_ignore_ascii_case("formset")
                }),
            )?;
        }
        Ok(())
    }
}

fn library_has_class(root: &Path, path: &Path, object: &Object) -> bool {
    load_pair(path, "vcx", "vct", false, Some(root)).is_ok_and(|definitions| {
        top_level_classes(&definitions).any(|definition| class_matches(definition, object))
    })
}

fn direct_library(root: &Path, owner: &Path, location: &str) -> Option<PathBuf> {
    resolve(root, owner.parent()?, location)
        .filter(|path| path.is_file() && has_extension(path, "vcx"))
}

fn location_suffix(path: &Path, location: &str) -> usize {
    path.components()
        .rev()
        .zip(location.rsplit(['\\', '/']))
        .take_while(|(actual, expected)| {
            actual
                .as_os_str()
                .to_str()
                .is_some_and(|actual| actual.eq_ignore_ascii_case(expected))
        })
        .count()
}

fn library_candidates<'a>(
    root: &Path,
    name: &str,
    paths: impl Iterator<Item = &'a Path>,
) -> Vec<PathBuf> {
    let mut paths: Vec<_> = paths
        .filter(|path| {
            path.file_name()
                .and_then(OsStr::to_str)
                .is_some_and(|file| file.eq_ignore_ascii_case(name))
        })
        .filter_map(|path| scoped_path(path, Some(root)).ok())
        .filter(|path| path.is_file() && has_extension(path, "vcx"))
        .collect();
    paths.sort_unstable();
    paths.dedup();
    paths
}

fn best_locations(mut candidates: Vec<PathBuf>, location: &str) -> Vec<PathBuf> {
    let score = candidates
        .iter()
        .map(|path| location_suffix(path, location))
        .max();
    candidates.retain(|path| Some(location_suffix(path, location)) == score);
    candidates
}

fn workspace_libraries(root: &Path) -> Vec<PathBuf> {
    let mut pending = VecDeque::from([(root.to_owned(), 0)]);
    let mut libraries = Vec::new();
    let mut entries_left = MAX_WORKSPACE_ENTRIES;
    while let Some((directory, depth)) = pending.pop_front() {
        let Ok(entries) = fs::read_dir(directory) else {
            continue;
        };
        let mut directories = Vec::new();
        for entry in entries.take(entries_left) {
            entries_left -= 1;
            let Ok(entry) = entry else { continue };
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_file() && has_extension(&entry.path(), "vcx") {
                libraries.push(entry.path());
            } else if kind.is_dir()
                && depth < MAX_WORKSPACE_DEPTH
                && !entry.file_name().to_string_lossy().starts_with('.')
            {
                directories.push(entry.path());
            }
        }
        if entries_left == 0 {
            break;
        }
        directories.sort_unstable();
        pending.extend(directories.into_iter().map(|path| (path, depth + 1)));
    }
    libraries
}

pub(super) fn resolve_class_library(
    root: &Path,
    owner: &Path,
    location: &str,
    members: &[&Path],
) -> Option<PathBuf> {
    let name = library_key(location);
    direct_library(root, owner, location).or_else(|| {
        let matches = best_locations(
            library_candidates(root, &name, members.iter().copied()),
            location,
        );
        if let [path] = matches.as_slice() {
            return Some(path.clone());
        }
        let workspace = workspace_libraries(root);
        let matches = best_locations(
            library_candidates(
                root,
                &name,
                members
                    .iter()
                    .copied()
                    .chain(workspace.iter().map(PathBuf::as_path)),
            ),
            location,
        );
        match matches.as_slice() {
            [path] => Some(path.clone()),
            _ => None,
        }
    })
}

fn stored_text<'a>(object: &'a Object, key: &str) -> Option<&'a str> {
    object.properties.get(key).map(|value| property_text(value))
}

fn property_text(value: &str) -> &str {
    let value = value.trim();
    for (open, close) in [('"', '"'), ('\'', '\''), ('[', ']')] {
        if let Some(value) = value
            .strip_prefix(open)
            .and_then(|value| value.strip_suffix(close))
        {
            return value;
        }
    }
    value
}

fn form_binding(
    root: &Path,
    form: &Path,
    objects: &[Object],
) -> Result<Vec<TableBinding>, Box<dyn Error>> {
    let directory = form
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(root);
    let mut data_folders = Vec::new();
    for ancestor in directory
        .ancestors()
        .take_while(|path| path.starts_with(root))
    {
        for name in ["data", "Data"] {
            let path = ancestor.join(name);
            if fs::symlink_metadata(&path).is_ok_and(|metadata| metadata.is_dir())
                && let Ok(path) = scoped_path(&path, Some(root))
                && !data_folders.contains(&path)
            {
                data_folders.push(path);
            }
        }
        if let Some(path) = resolve(root, ancestor, "data")
            && path.is_dir()
            && !data_folders.contains(&path)
        {
            data_folders.push(path);
        }
    }
    let search = || {
        [directory]
            .into_iter()
            .chain(data_folders.iter().map(PathBuf::as_path))
            .chain([root])
    };
    let mut bindings = Vec::new();
    for cursor in objects
        .iter()
        .filter(|object| object.base_class.eq_ignore_ascii_case("cursor"))
    {
        let Some(source) = stored_text(cursor, "cursorsource").filter(|source| !source.is_empty())
        else {
            continue;
        };
        let filename = if has_extension(Path::new(source), "dbf") {
            source.to_owned()
        } else {
            format!("{source}.dbf")
        };
        let database = stored_text(cursor, "database")
            .and_then(|path| resolve_data_file(root, search(), path));
        let directories = database
            .as_deref()
            .and_then(Path::parent)
            .into_iter()
            .chain(search());
        let Some(path) = resolve_data_file(root, directories, &filename) else {
            continue;
        };
        let Some(alias) = stored_text(cursor, "alias")
            .filter(|alias| !alias.is_empty())
            .or_else(|| path.file_stem().and_then(OsStr::to_str))
            .filter(|alias| forms::method_identifier(alias) && !alias.contains('.'))
        else {
            continue;
        };
        if bindings.len() == MAX_FORM_CURSORS {
            return Err("Form cursor limit exceeded.".into());
        }
        if bindings
            .iter()
            .any(|binding: &TableBinding| binding.alias.eq_ignore_ascii_case(alias))
        {
            return Err(format!("Duplicate form data cursor alias {alias}.").into());
        }
        bindings.push(TableBinding {
            alias: alias.to_owned(),
            path,
        });
    }
    Ok(bindings)
}

fn resolve_data_file<'a>(
    root: &Path,
    directories: impl Iterator<Item = &'a Path> + Clone,
    filename: &str,
) -> Option<PathBuf> {
    let find = |name| {
        directories
            .clone()
            .filter_map(|directory| resolve(root, directory, name))
            .find(|path| path.is_file())
    };
    find(filename).or_else(|| {
        let basename = filename.rsplit(['\\', '/']).next()?;
        if basename == filename || !filename.contains(':') {
            return None;
        }
        find(basename)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::designer::Designer;
    use crate::application::program::FormExecution;
    use crate::form_engine::runtime::Session;
    use heritage_foxpro::prg::{FormHost, FormObject, FormValue};
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Workspace(PathBuf);

    impl Workspace {
        fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let path = std::env::temp_dir().join(format!(
                "heritage-foxpro-forms-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&path).unwrap();
            Self(path.canonicalize().unwrap())
        }

        fn file(&self, relative: &str, bytes: &[u8]) -> PathBuf {
            let path = self.0.join(relative);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, bytes).unwrap();
            path
        }

        fn objects<const N: usize>(&self, relative: &str, rows: &[[&str; N]]) -> PathBuf {
            self.platform_objects(relative, rows.iter().map(|row| ("WINDOWS", row)))
        }

        fn platform_objects<'a, const N: usize>(
            &self,
            relative: &str,
            rows: impl IntoIterator<Item = (&'a str, &'a [&'a str; N])>,
        ) -> PathBuf {
            let fields = [
                ("PLATFORM", b'C', 8, 0),
                ("CLASS", b'M', 4, 0),
                ("CLASSLOC", b'M', 4, 0),
                ("BASECLASS", b'M', 4, 0),
                ("OBJNAME", b'M', 4, 0),
                ("PARENT", b'M', 4, 0),
                ("PROPERTIES", b'M', 4, 0),
                ("METHODS", b'M', 4, 0),
                ("RESERVED3", b'M', 4, 0),
                ("RESERVED1", b'M', 4, 0),
                ("RESERVED8", b'M', 4, 0),
            ];
            let (bytes, memo) = dbf::create(&fields).unwrap();
            let mut editor = dbf::Editor::new(bytes).unwrap();
            let mut memo = memo.unwrap();
            for (platform, row) in rows {
                let record = editor.append_blank().unwrap();
                editor
                    .set(record, "PLATFORM", platform.as_bytes(), false)
                    .unwrap();
                for ((name, ..), value) in fields[1..].iter().zip(row) {
                    if !value.is_empty() {
                        let pointer = dbf::append_memo(&mut memo, value.as_bytes()).unwrap();
                        editor.set(record, name, &pointer, false).unwrap();
                    }
                }
            }
            let path = self.file(relative, &editor.finish());
            let extension = if has_extension(&path, "vcx") {
                "vct"
            } else {
                "sct"
            };
            fs::write(path.with_extension(extension), memo).unwrap();
            path
        }
    }

    #[test]
    fn uses_form_and_class_headers_in_stored_methods() {
        let workspace = Workspace::new();
        workspace.file(
            "include/parent.h",
            b"#IFDEF FORM_CAPTION\n#DEFINE INCLUDE_STATE 'Repeated'\n#ELSE\n#DEFINE INCLUDE_STATE 'First'\n#ENDIF\n#DEFINE FORM_CAPTION 'Inherited'\n",
        );
        workspace.file("screens/control.h", b"#DEFINE CONTROL_CAPTION 'Control'\n");
        workspace.objects(
            "screens/formbase.vcx",
            &[[
                "form",
                "",
                "form",
                "FormBase",
                "",
                "",
                "",
                "",
                "Class",
                " ..\\include\\parent.h ",
            ]],
        );
        let path = workspace.objects(
            "screens/demo.scx",
            &[
                [
                    "FormBase", "formbase.vcx", "form", "Demo", "", "",
                    "PROCEDURE Init\nTHIS.Caption = FORM_CAPTION\nENDPROC",
                    "", "", "",
                ],
                [
                    "label", "", "label", "Inherited", "Demo", "",
                    "PROCEDURE Init\nTHIS.Caption = FORM_CAPTION\nENDPROC",
                    "", "", "",
                ],
                [
                    "label", "", "label", "OwnHeader", "Demo", "",
                    "PROCEDURE Init\nTHIS.Caption = CONTROL_CAPTION\nENDPROC",
                    "", "", "control.h",
                ],
                [
                    "label", "", "label", "Explicit", "Demo", "",
                    "PROCEDURE Init\n#iNcLuDe [../INCLUDE/PARENT.H] && existing include\nTHIS.Caption = INCLUDE_STATE\nENDPROC",
                    "", "", "",
                ],
            ],
        );
        let prepared = load(
            project_source(&workspace.0, &path, true, &[]).unwrap(),
            true,
        )
        .unwrap();
        assert_eq!(prepared.form.include_file, "..\\include\\parent.h");
        let session = Session::open(
            prepared,
            std::rc::Rc::new(std::cell::RefCell::new(FormExecution::with_workspace(
                Default::default(),
                &workspace.0,
                path.parent().unwrap(),
            ))),
        )
        .unwrap();
        assert_eq!(session.source_path_str(), path.to_str());
        assert_eq!(session.form().properties["caption"], "\"Inherited\"");
        assert_eq!(session.controls()[0].properties["caption"], "\"Inherited\"");
        assert_eq!(session.controls()[1].properties["caption"], "\"Control\"");
        assert_eq!(session.controls()[2].properties["caption"], "\"First\"");
    }

    #[test]
    fn loads_ole_children_beneath_pages_named_in_pageframe_properties() {
        let workspace = Workspace::new();
        let path = workspace.objects(
            "demo.scx",
            &[
                [
                    "form", "", "form", "Demo", "", "",
                    "PROCEDURE Init\n\
                     IF TYPE('THIS.Tabs.Browse.Tree') # 'O' OR ISNULL(THIS.Tabs.Browse.Tree)\n\
                     RETURN .F.\n\
                     ENDIF\n\
                     THIS.Tabs.Browse.Tree.Nodes.Add(.F., 1, 'root', 'Root')\n\
                     ENDPROC",
                ],
                [
                    "pageframe", "", "pageframe", "Tabs", "Demo",
                    "Left = 10\nTop = 20\nPageCount = 2\nPage1.Name = 'Browse'\nPage1.Left = 4\nPage2.Name = [Details]",
                    "",
                ],
                ["olecontrol", "", "olecontrol", "Tree", "DEMO.TABS.BROWSE", "Left = 3\nTop = 5", ""],
                ["container", "", "container", "Panel", "Demo.Tabs.Browse", "Left = 7", ""],
                ["oleboundcontrol", "", "oleboundcontrol", "Images", "Demo.Tabs.Browse.Panel", "Left = 2", ""],
            ],
        );
        let prepared = load(
            project_source(&workspace.0, &path, true, &[]).unwrap(),
            true,
        )
        .unwrap();
        let session = Session::open(prepared, Default::default()).unwrap();
        assert!(!session.closed());
        let tabs = session.child(FormObject::ROOT, "Tabs").unwrap();
        let page = session.child(tabs, "Browse").unwrap();
        assert_eq!(session.child(tabs, "Page1"), Some(page));
        assert_eq!(session.child(tabs, "Page2"), session.child(tabs, "Details"));
        let tree = session.child(page, "Tree").unwrap();
        let panel = session.child(page, "Panel").unwrap();
        let images = session.child(panel, "Images").unwrap();
        assert_eq!(session.child(tree, "Nodes"), Some(tree));
        assert_eq!(session.child(images, "ListImages"), Some(images));
        assert_eq!(session.trees()["Tabs.Browse.Tree"][0].text, "Root");
        let controls = session.controls();
        assert_eq!(controls[2].name, "Tabs.Browse.Tree");
        assert_eq!(controls[2].properties["left"], "17");
        assert_eq!(controls[4].name, "Tabs.Browse.Panel.Images");
        assert_eq!(controls[4].parent, "Tabs.Browse.Panel");
        assert_eq!(controls[4].properties["left"], "23");
    }

    #[test]
    fn inherits_declared_windows_class_and_its_children_when_vcx_has_shadow_rows() {
        let workspace = Workspace::new();
        let draft = [
            "container",
            "",
            "container",
            "Stopwatch",
            "",
            "Width = 20",
            "",
            "",
            "",
        ];
        let timer = [
            "timer",
            "",
            "timer",
            "Clock",
            "Stopwatch",
            "Interval = 100",
            "",
            "",
            "",
        ];
        let library = workspace.platform_objects(
            "samples.vcx",
            [
                ("COMMENT", &draft),
                ("MAC", &draft),
                ("WINDOWS", &draft),
                ("WINDOWS", &timer),
                (
                    "WINDOWS",
                    &[
                        "timer",
                        "",
                        "timer",
                        "DraftOnly",
                        "Stopwatch",
                        "",
                        "",
                        "",
                        "",
                    ],
                ),
                (
                    "WINDOWS",
                    &[
                        "container",
                        "",
                        "container",
                        "Stopwatch",
                        "",
                        "Width = 80",
                        "",
                        "",
                        "Class",
                    ],
                ),
                (
                    "WINDOWS",
                    &[
                        "timer",
                        "",
                        "timer",
                        "Clock",
                        "Stopwatch",
                        "Interval = 500",
                        "",
                        "",
                        "",
                    ],
                ),
            ],
        );
        let path = workspace.objects(
            "watch.scx",
            &[
                ["form", "", "form", "Watch", "", "", ""],
                [
                    "stopwatch",
                    "samples.vcx",
                    "container",
                    "WatchFace",
                    "Watch",
                    "",
                    "",
                ],
            ],
        );
        let source = project_source(&workspace.0, &path, true, &[]).unwrap();
        assert_eq!(source.libraries, [library]);
        let prepared = load(source, true).unwrap();
        assert_eq!(prepared.controls.len(), 2);
        assert_eq!(prepared.controls[0].properties["width"], "80");
        assert_eq!(prepared.controls[1].name, "WatchFace.Clock");
        assert_eq!(prepared.controls[1].properties["interval"], "500");
    }

    #[test]
    fn live_formset_exposes_sibling_controls_and_declared_properties() {
        let workspace = Workspace::new();
        let library = workspace.objects(
            "layout.vcx",
            &[
                [
                    "form",
                    "",
                    "form",
                    "SideForm",
                    "",
                    "CurrentColor = 12",
                    "",
                    "currentcolor\nlReady",
                    "Class",
                ],
                [
                    "olecontrol",
                    "foreign.ocx",
                    "olecontrol",
                    "Tree",
                    "SideForm",
                    "",
                    "",
                    "",
                    "",
                ],
            ],
        );
        let path = workspace.objects(
            "group.scx",
            &[
                [
                    "formset",
                    "",
                    "formset",
                    "Suite",
                    "",
                    "",
                    "PROCEDURE RightPane.Note.Init\nTHIS.Text = 'from FormSet'\nENDPROC",
                    "",
                ],
                ["form", "", "form", "LeftPane", "Suite", "", "PROCEDURE Init\n? THISFORMSET.RightPane.CurrentColor, THISFORMSET.RightPane.lReady\nTHISFORMSET.RightPane.CurrentColor = 24\nTHISFORMSET.RightPane.lReady = .T.\nENDPROC", ""],
                [
                    "SideForm",
                    "layout.vcx",
                    "form",
                    "RightPane",
                    "sUiTe",
                    "Left = 45",
                    "",
                    "lActive",
                ],
                [
                    "textbox",
                    "",
                    "textbox",
                    "Note",
                    "rightpane",
                    "Left = 10",
                    "",
                    "",
                ],
                ["textbox", "", "textbox", "Note", "Suite.LeftPane", "", "", ""],
            ],
        );
        let source = project_source(&workspace.0, &path, true, &[]).unwrap();
        assert_eq!(source.libraries, [library]);
        let mut session = Session::open(
            load(source, true).unwrap(),
            std::rc::Rc::new(std::cell::RefCell::new(Default::default())),
        )
        .unwrap();
        let root = FormObject::ROOT;
        let set = session.parent(root).unwrap();
        let sibling = session.child(set, "rightpane").unwrap();
        assert_eq!(session.output(), "\r\n12 .F.");
        assert!(matches!(
            session.property(sibling, "currentcolor"),
            Ok(FormValue::Number(24.0))
        ));
        assert!(matches!(
            session.property(sibling, "lReady"),
            Ok(FormValue::Logical(true))
        ));
        assert!(matches!(
            session.property(sibling, "lActive"),
            Ok(FormValue::Logical(false))
        ));
        session
            .set_property(sibling, "lActive", FormValue::Logical(true))
            .unwrap();
        assert!(matches!(
            session.property(sibling, "lActive"),
            Ok(FormValue::Logical(true))
        ));
        assert_eq!(session.child(set, "leftpane"), Some(root));
        assert_eq!(session.parent(sibling), Some(set));
        let note = session.child(sibling, "Note").unwrap();
        assert_ne!(session.child(root, "Note"), Some(note));
        assert_eq!(session.parent(note), Some(sibling));
        assert!(matches!(
            session.property(note, "Left"),
            Ok(FormValue::Number(10.0))
        ));
        assert!(
            matches!(session.property(note, "Text"), Ok(FormValue::Character(text)) if &*text == "from FormSet")
        );
        let tree = session.child(sibling, "Tree").unwrap();
        assert!(
            matches!(session.property(tree, "BaseClass"), Ok(FormValue::Character(class)) if &*class == "olecontrol")
        );
    }

    #[test]
    fn live_formset_loads_toolbar_and_its_stored_and_inherited_children() {
        let workspace = Workspace::new();
        let toolbar_library = workspace.objects(
            "toolbar.vcx",
            &[
                ["toolbar", "", "toolbar", "EditingTools", "", "Top = 12", ""],
                [
                    "separator",
                    "",
                    "separator",
                    "Divider",
                    "EditingTools",
                    "",
                    "",
                ],
                [
                    "commandbutton",
                    "",
                    "commandbutton",
                    "Edit",
                    "EditingTools",
                    "",
                    "",
                ],
            ],
        );
        let combo_library = workspace.objects(
            "choices.vcx",
            &[["combobox", "", "combobox", "Choice", "", "", ""]],
        );
        let path = workspace.objects(
            "group.scx",
            &[
                ["formset", "", "formset", "Suite", "", "", "PROCEDURE Init\n? THIS.tbrEditing.Left, THIS.tbrEditing.Top, THIS.tbrEditing.Height\nENDPROC"],
                ["EditingTools", "toolbar.vcx", "toolbar", "tbrEditing", "Suite", "Left = 8", ""],
                ["form", "", "form", "Demo", "Suite", "", "PROCEDURE Init\nTHISFORMSET.tbrEditing.Refresh(THIS)\nENDPROC"],
                ["Choice", "choices.vcx", "combobox", "Style", "tBrEdItInG", "Top = 2", ""],
                ["label", "", "label", "Hint", "Suite.tbrEditing", "", ""],
            ],
        );
        let source = project_source(&workspace.0, &path, true, &[]).unwrap();
        assert_eq!(source.libraries, [toolbar_library, combo_library]);
        let session = Session::open(
            load(source, true).unwrap(),
            std::rc::Rc::new(std::cell::RefCell::new(Default::default())),
        )
        .unwrap();
        assert_eq!(session.output(), "\r\n8 12 28");
        let root = FormObject::ROOT;
        let set = session.parent(root).unwrap();
        let toolbar = session.child(set, "tbrEditing").unwrap();
        assert_eq!(session.child(root, "tbrEditing"), None);
        assert_eq!(session.parent(toolbar), Some(set));
        assert!(matches!(
            session.property(toolbar, "ControlCount"),
            Ok(FormValue::Number(4.0))
        ));
        let divider = session.child(toolbar, "Divider").unwrap();
        assert_eq!(session.parent(divider), Some(toolbar));
        assert!(matches!(
            session.property(divider, "BaseClass"),
            Ok(FormValue::Character(class)) if &*class == "separator"
        ));
        let combo = session.child(toolbar, "Style").unwrap();
        assert!(matches!(
            session.property(combo, "Top"),
            Ok(FormValue::Number(2.0))
        ));
        assert!(session.child(toolbar, "Edit").is_some());
        assert!(session.child(toolbar, "Hint").is_some());
    }

    impl Drop for Workspace {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    #[test]
    fn formset_opens_its_first_form_in_preview_and_designer() {
        let workspace = Workspace::new();
        let path = workspace.objects(
            "group.scx",
            &[
                ["formset", "", "formset", "Suite", "", "DataSession = 2", ""],
                ["form", "", "form", "Primary", "suite", "Width = 240", ""],
                ["form", "", "form", "Secondary", "Suite", "", ""],
                [
                    "pageframe",
                    "",
                    "pageframe",
                    "Tabs",
                    "Suite.Primary",
                    "Left = 10\nTop = 20",
                    "",
                ],
                ["page", "", "page", "First", "Suite.Primary.Tabs", "", ""],
                [
                    "label",
                    "",
                    "label",
                    "Name",
                    "Suite.Primary.Tabs.First",
                    "Left = 3\nTop = 5",
                    "",
                ],
                ["label", "", "label", "Other", "Suite.Secondary", "", ""],
            ],
        );
        let source = project_source(&workspace.0, &path, false, &[]).unwrap();
        let prepared = load(source, false).unwrap();
        assert_eq!(prepared.form.name, "Primary");
        assert_eq!(prepared.form.properties["datasession"], "2");
        assert_eq!(prepared.formset.unwrap().name, "Suite");
        assert_eq!(
            prepared
                .controls
                .iter()
                .map(|control| control.name.as_str())
                .collect::<Vec<_>>(),
            ["Tabs", "Tabs.First", "Tabs.First.Name"]
        );
        assert_eq!(prepared.controls[2].properties["left"], "13");
        assert_eq!(prepared.controls[2].properties["top"], "25");

        let mut designer = Designer::open(&workspace.0, path, 1).unwrap();
        assert_eq!(
            designer
                .objects()
                .unwrap()
                .iter()
                .map(|(_, object)| object.name.as_str())
                .collect::<Vec<_>>(),
            ["Primary", "Tabs"]
        );
        let row = designer
            .add_control(&workspace.0, "textbox", 9, 12)
            .unwrap();
        assert!(
            designer
                .object(row)
                .unwrap()
                .parent
                .eq_ignore_ascii_case("Suite.Primary")
        );
    }

    #[test]
    fn loads_multiple_dataenvironment_cursors_and_skips_dynamic_sources() {
        let workspace = Workspace::new();
        let table = dbf::create(&[("NAME", b'C', 10, 0)]).unwrap().0;
        let customer = workspace.file("Data/Customer.DBF", &table);
        let orders = workspace.file("other/Orders.dbf", &table);
        let category = workspace.file("Data/Category.dbf", &table);
        workspace.file("other/sales.dbc", b"");
        let path = workspace.objects(
            "screens/demo.scx",
            &[
                ["form", "", "form", "Demo", "", "", ""],
                [
                    "dataenvironment",
                    "",
                    "dataenvironment",
                    "DataEnvironment",
                    "",
                    "InitialSelectedAlias = Orders",
                    "",
                ],
                [
                    "cursor",
                    "",
                    "cursor",
                    "CustomerCursor",
                    "DataEnvironment",
                    "CursorSource = ..\\data\\customer.dbf",
                    "",
                ],
                [
                    "cursor",
                    "",
                    "cursor",
                    "OrdersCursor",
                    "DataEnvironment",
                    "Alias = Orders\nDatabase = ..\\OTHER\\sales.dbc\nCursorSource = \"Orders\"",
                    "",
                ],
                [
                    "cursor",
                    "",
                    "cursor",
                    "CategoryCursor",
                    "DataEnvironment",
                    "Alias = 'Category'\nCursorSource = Category",
                    "",
                ],
                [
                    "cursor",
                    "",
                    "cursor",
                    "DynamicCursor",
                    "DataEnvironment",
                    "CursorSource = JUSTSTEM(m.ViewName)",
                    "",
                ],
            ],
        );
        let objects = load_pair(&path, "scx", "sct", true, Some(&workspace.0)).unwrap();
        let found = form_binding(&workspace.0, &path, &objects).unwrap();
        assert_eq!(
            found
                .iter()
                .map(|binding| (binding.alias.as_str(), &binding.path))
                .collect::<Vec<_>>(),
            [
                ("Customer", &customer),
                ("Orders", &orders),
                ("Category", &category)
            ]
        );
        let prepared = load(
            project_source(&workspace.0, &path, true, &[]).unwrap(),
            true,
        )
        .unwrap();
        assert_eq!(prepared.initial_alias.as_deref(), Some("Orders"));
        assert_eq!(prepared.bindings.len(), 3);
    }

    #[test]
    fn dataenvironment_reads_mixed_case_memo_sidecars_in_load() {
        for extension in ["FPT", "DbT"] {
            let workspace = Workspace::new();
            let (table, memo) = dbf::create(&[("SOURCE", b'M', 4, 0)]).unwrap();
            let mut memo = memo.unwrap();
            let mut editor = dbf::Editor::new(table).unwrap();
            let row = editor.append_blank().unwrap();
            let pointer = dbf::append_memo(&mut memo, b"caf\xe9").unwrap();
            editor.set(row, "SOURCE", &pointer, false).unwrap();
            workspace.file("Data/Note.DBF", &editor.finish());
            workspace.file(&format!("Data/NOTE.{extension}"), &memo);
            let path = workspace.objects(
                "screens/demo.scx",
                &[
                    [
                        "form",
                        "",
                        "form",
                        "Demo",
                        "",
                        "",
                        "PROCEDURE Load\nTHIS.Caption = Notes.Source + ':' + THIS.Note.Value\nENDPROC",
                    ],
                    [
                        "editbox",
                        "",
                        "editbox",
                        "Note",
                        "Demo",
                        "ControlSource = Notes.Source",
                        "",
                    ],
                    [
                        "dataenvironment",
                        "",
                        "dataenvironment",
                        "DataEnvironment",
                        "",
                        "",
                        "",
                    ],
                    [
                        "cursor",
                        "",
                        "cursor",
                        "Notes",
                        "DataEnvironment",
                        "Alias = Notes\nCursorSource = ..\\data\\note.dbf",
                        "",
                    ],
                ],
            );
            let prepared = load(
                project_source(&workspace.0, &path, true, &[]).unwrap(),
                true,
            )
            .unwrap();
            assert_eq!(prepared.bindings[0].memo.as_deref(), Some(memo.as_slice()));
            let session = Session::open(prepared, Default::default()).unwrap();
            assert_eq!(session.form().properties["caption"], "\"café:café\"");
        }
    }

    #[test]
    fn finds_workspace_class_libraries_by_case_location_and_base_class() {
        let workspace = Workspace::new();
        let expected = workspace.objects(
            "FfC/_Utility.VCX",
            &[[
                "commandbutton",
                "",
                "commandbutton",
                "RunAction",
                "",
                "Caption = 'Run from FFC'",
                "",
            ]],
        );
        let other = workspace.objects(
            "classes/_utility.vcx",
            &[[
                "textbox",
                "",
                "textbox",
                "RunAction",
                "",
                "Value = 'other'",
                "",
            ]],
        );
        let path = workspace.objects(
            "screens/demo.scx",
            &[
                ["form", "", "form", "Demo", "", "", ""],
                [
                    "RunAction",
                    "C:\\previous\\_UTILITY.vcx",
                    "commandbutton",
                    "Run",
                    "Demo",
                    "",
                    "",
                ],
            ],
        );
        assert_eq!(
            resolve_class_library(&workspace.0, &path, "C:\\previous\\ffc\\_UTILITY.vcx", &[]),
            Some(expected.clone())
        );
        assert_eq!(
            resolve_class_library(&workspace.0, &path, "..\\CLASSES\\_utility.VCX", &[]),
            Some(other.clone())
        );
        let source = project_source(&workspace.0, &path, false, &[&other]).unwrap();
        assert_eq!(source.libraries, [expected]);
        let prepared = load(source, false).unwrap();
        assert_eq!(prepared.controls[0].properties["caption"], "'Run from FFC'");
    }

    #[test]
    fn loads_reserved3_inheritance_and_ignores_nested_vcx_name_collisions() {
        let workspace = Workspace::new();
        workspace.objects(
            "classes.vcx",
            &[
                ["container", "", "container", "Unrelated", "", "", "", ""],
                [
                    "custom",
                    "",
                    "custom",
                    "Stopwatch",
                    "Unrelated",
                    "cWrong = 'nested'",
                    "",
                    "cWrong",
                ],
                [
                    "custom",
                    "",
                    "custom",
                    "Stopwatch",
                    "",
                    "cSaveSetPath = 'class path'",
                    "",
                    "cSaveSetPath description\rlSetFfcPath description",
                ],
                [
                    "Stopwatch",
                    "",
                    "custom",
                    "SpecialWatch",
                    "",
                    "lSetFfcPath = .T.",
                    "",
                    "lDerived description",
                ],
            ],
        );
        let path = workspace.objects("demo.scx", &[
            ["form", "", "form", "Demo", "", "", "PROCEDURE Init\n? THISFORM.Watch.CSAVESETPATH, THISFORM.Watch.lSetFfcPath, THISFORM.Watch.lDerived\nTHISFORM.Watch.cSaveSetPath = 'new path'\nTHISFORM.Watch.lSetFfcPath = .F.\nENDPROC", ""],
            ["SpecialWatch", "classes.vcx", "custom", "Watch", "Demo", "", "", ""],
        ]);
        let prepared = load(
            project_source(&workspace.0, &path, true, &[]).unwrap(),
            true,
        )
        .unwrap();
        let object = &prepared.controls[0];
        assert_eq!(
            object.custom_properties().collect::<Vec<_>>(),
            ["csavesetpath", "lderived", "lsetffcpath"]
        );
        assert!(!object.properties.contains_key("cwrong"));

        let session = crate::form_engine::runtime::Session::open(
            prepared,
            std::rc::Rc::new(std::cell::RefCell::new(Default::default())),
        )
        .unwrap();
        assert_eq!(session.output(), "\r\nclass path .T. .F.");
        assert_eq!(
            session.controls()[0].properties["csavesetpath"],
            "\"new path\""
        );
        assert_eq!(session.controls()[0].properties["lsetffcpath"], ".F.");
    }

    #[test]
    fn preserves_nonvisual_and_ole_rows_and_loads_newobject_libraries() {
        let workspace = Workspace::new();
        workspace.objects(
            "controls.vcx",
            &[
                [
                    "container",
                    "",
                    "container",
                    "Widget",
                    "",
                    "Height = 123",
                    "",
                    "lReady",
                ],
                [
                    "timer",
                    "",
                    "timer",
                    "Clock",
                    "Widget",
                    "Interval = 100",
                    "",
                    "",
                ],
            ],
        );
        let path = workspace.objects("demo.scx", &[
            ["custom", "", "custom", "Settings", "Demo", "", ""],
            ["foreign.ole", "", "olecontrol", "Player", "Demo", "", ""],
            ["oleboundcontrol", "", "oleboundcontrol", "Bound", "Demo", "", ""],
            ["timer", "", "timer", "Clock", "Demo", "", ""],
            ["cursor", "", "cursor", "Items", "DataEnvironment", "", ""],
            ["dataenvironment", "", "dataenvironment", "DataEnvironment", "", "", ""],
            ["relation", "", "relation", "ByKey", "DataEnvironment", "", ""],
            ["form", "", "form", "Demo", "", "", "PROCEDURE Init\nTHISFORM.Clock.Interval = 500\nTHISFORM.NewObject('Panel', 'Widget', 'CONTROLS.VCX')\nTHISFORM.Panel.Show()\n? THISFORM.Panel.Height, THISFORM.Panel.Clock.Interval, THISFORM.Panel.lReady\nENDPROC"],
        ]);
        let source = project_source(&workspace.0, &path, true, &[]).unwrap();
        assert!(source.libraries.is_empty());
        let prepared = load(source, true).unwrap();
        let session = crate::form_engine::runtime::Session::open(
            prepared,
            std::rc::Rc::new(std::cell::RefCell::new(Default::default())),
        )
        .unwrap();
        assert_eq!(session.output(), "\r\n123 100 .F.");
        assert_eq!(
            session
                .controls()
                .iter()
                .map(|control| control.name.as_str())
                .collect::<Vec<_>>(),
            [
                "Settings",
                "Player",
                "Bound",
                "Clock",
                "DataEnvironment",
                "DataEnvironment.Items",
                "DataEnvironment.ByKey",
                "Panel",
                "Panel.Clock"
            ],
        );
        assert_eq!(session.controls()[3].properties["interval"], "500");
        assert_eq!(session.controls()[7].properties["visible"], ".T.");
    }

    #[test]
    fn form_controlsource_reads_and_writes_startup_memory_variables() {
        let workspace = Workspace::new();
        let path = workspace.file(
            "start.prg",
            b"quantity = 7\nlabel = 'imported'\nDO FORM demo.scx",
        );
        workspace.objects("demo.scx", &[
            ["form", "", "form", "Demo", "", "", "PROCEDURE Init\n? THISFORM.Amount.Value, THISFORM.Note.Value\nTHISFORM.Amount.Value = 9\nENDPROC\nPROCEDURE Show\n? m.quantity\nENDPROC"],
            ["spinner", "", "spinner", "Amount", "Demo", "ControlSource = m.quantity", ""],
            ["textbox", "", "textbox", "Note", "Demo", "ControlSource = label", ""],
        ]);
        let mut output = Vec::new();
        crate::application::program::run(&workspace.0, &workspace.0, path, &mut output).unwrap();
        assert_eq!(String::from_utf8(output).unwrap(), "\r\n7 imported\r\n9");
    }
}
