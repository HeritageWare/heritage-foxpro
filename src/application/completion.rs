//! Project metadata for source completion. Object values and method bodies stay on disk.

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};

use super::{
    forms::{control_path, identifier, load_pair_bounded, resolve_class_library},
    paths::has_extension,
};

const MAX_FILES: usize = 32;
const MAX_BYTES: usize = 64 * 1024 * 1024;
const MAX_OBJECTS: usize = 2048;
const MAX_MEMBERS: usize = 16384;

pub(crate) struct File {
    pub path: String,
    pub objects: Vec<Object>,
}

pub(crate) struct Object {
    pub name: String,
    pub parent: String,
    pub base: String,
    pub class: String,
    pub library: Option<String>,
    pub properties: Vec<String>,
    pub methods: Vec<String>,
}

pub(crate) fn relative(root: &Path, path: &Path) -> Option<String> {
    Some(path.strip_prefix(root).ok()?.to_str()?.replace('\\', "/"))
}

pub(crate) fn index(root: &Path, members: &[&Path]) -> Vec<File> {
    let mut queue = VecDeque::new();
    let mut seen = HashSet::<PathBuf>::new();
    for path in members.iter().copied() {
        if has_extension(path, "vcx") || has_extension(path, "scx") {
            enqueue(path.to_owned(), &mut queue, &mut seen);
        }
    }

    let mut files = Vec::new();
    let mut bytes = MAX_BYTES;
    let mut objects_left = MAX_OBJECTS;
    let mut members_left = MAX_MEMBERS;
    while let Some(path) = queue.pop_front() {
        if bytes == 0 || objects_left == 0 {
            break;
        }
        let Some(relative_path) = relative(root, &path) else {
            continue;
        };
        let (primary, memo) = if has_extension(&path, "vcx") {
            ("vcx", "vct")
        } else {
            ("scx", "sct")
        };
        let Ok(records) = load_pair_bounded(&path, primary, memo, true, Some(root), &mut bytes)
        else {
            continue;
        };

        let mut libraries = BTreeMap::new();
        let mut objects = Vec::new();
        for record in records
            .into_iter()
            .filter(|record| {
                symbol(&record.name)
                    && (record.parent.is_empty() || control_path(&record.parent))
                    && symbol(&record.base_class)
            })
            .take(objects_left)
        {
            let library = if record.class_location.is_empty() {
                None
            } else {
                libraries
                    .entry(record.class_location)
                    .or_insert_with_key(|location| {
                        let library = resolve_class_library(root, &path, location, members)
                            .filter(|path| has_extension(path, "vcx"))?;
                        let relative = relative(root, &library)?;
                        enqueue(library, &mut queue, &mut seen);
                        Some(relative)
                    })
                    .clone()
            };
            let properties: Vec<_> = record
                .properties
                .into_keys()
                .filter(|name| symbol(name))
                .take(members_left)
                .collect();
            members_left -= properties.len();
            let mut methods = BTreeMap::new();
            for line in record.methods.split(['\r', '\n']) {
                if methods.len() == members_left {
                    break;
                }
                let mut parts = line.split_ascii_whitespace();
                let Some(keyword) = parts.next() else {
                    continue;
                };
                if !keyword.eq_ignore_ascii_case("PROCEDURE")
                    && !keyword.eq_ignore_ascii_case("FUNCTION")
                {
                    continue;
                }
                let Some(name) = parts
                    .next()
                    .and_then(|name| name.split('(').next())
                    .filter(|name| symbol(name))
                else {
                    continue;
                };
                methods
                    .entry(name.to_ascii_uppercase())
                    .or_insert_with(|| name.to_owned());
            }
            members_left -= methods.len();
            let class = if symbol(&record.class) {
                record.class
            } else {
                String::new()
            };
            objects.push(Object {
                name: record.name,
                parent: record.parent,
                base: record.base_class,
                class,
                library,
                properties,
                methods: methods.into_values().collect(),
            });
        }
        objects_left -= objects.len();
        files.push(File {
            path: relative_path,
            objects,
        });
    }
    files
}

fn enqueue(path: PathBuf, queue: &mut VecDeque<PathBuf>, seen: &mut HashSet<PathBuf>) {
    if seen.len() < MAX_FILES && seen.insert(path.clone()) {
        queue.push_back(path);
    }
}

fn symbol(name: &str) -> bool {
    identifier(name) && !name.as_bytes()[0].is_ascii_digit()
}
