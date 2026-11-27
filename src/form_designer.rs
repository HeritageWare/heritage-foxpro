//! Editor snapshots and publication of original SCX/SCT pairs.

use std::error::Error;
use std::fmt::Write as _;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use heritage_foxpro::forms::{self, PropertyEdits};

use crate::{
    ide::{json, sidecar},
    read_input, scoped_path,
};

const MAX_FILE: usize = 32 * 1024 * 1024;
const GEOMETRY: [&str; 4] = ["left", "top", "width", "height"];

pub(crate) struct Designer {
    id: u64,
    path: PathBuf,
    memo: PathBuf,
    scx: Vec<u8>,
    sct: Vec<u8>,
    rows: Vec<usize>,
}

impl Designer {
    pub(crate) fn open(root: &Path, path: PathBuf, id: u64) -> Result<Self, Box<dyn Error>> {
        let memo = sidecar(root, &path, "sct").ok_or("Missing form memo file (.sct).")?;
        let scx = read_input(&path, MAX_FILE)?;
        let sct = read_input(&memo, MAX_FILE)?;
        let rows = editable_objects(&scx, &sct)?
            .into_iter()
            .map(|(row, _)| row)
            .collect();
        Ok(Self {
            id,
            path,
            memo,
            scx,
            sct,
            rows,
        })
    }

    pub(crate) fn describe(&self) -> Result<String, Box<dyn Error>> {
        let objects = editable_objects(&self.scx, &self.sct)?;
        let mut out = format!(r#"{{"id":"{}","objects":["#, self.id);
        for (index, (row, object)) in objects.iter().enumerate() {
            if index > 0 {
                out.push(',');
            }
            write!(
                out,
                r#"{{"row":{row},"name":{},"class":{},"properties":{{"#,
                json(&object.name),
                json(&object.base_class)
            )?;
            for (i, key) in GEOMETRY.into_iter().chain(["caption"]).enumerate() {
                if i > 0 {
                    out.push(',');
                }
                let value = object.properties.get(key).map_or("", String::as_str);
                write!(out, r#""{key}":{}"#, json(value))?;
            }
            out.push_str("}}");
        }
        out.push_str("]}");
        Ok(out)
    }

    pub(crate) fn save(&mut self, root: &Path, body: &str) -> Result<(), Box<dyn Error>> {
        let (id, lines) = body
            .split_once('\n')
            .ok_or("Expected designer ID and property changes.")?;
        if id.parse::<u64>().ok() != Some(self.id) {
            return Err("The designer is out of date. Reopen the form.".into());
        }
        let mut changes = PropertyEdits::new();
        for (index, line) in lines.split('\n').enumerate() {
            if index == 256 {
                return Err("Too many property changes in one save.".into());
            }
            let mut fields = line.splitn(3, '\t');
            let [Some(row), Some(key), Some(value)] = [fields.next(), fields.next(), fields.next()]
            else {
                return Err("Expected an object, property, and value.".into());
            };
            let row = row.parse()?;
            if !self.rows.contains(&row) {
                return Err("The object is outside the editable form layout.".into());
            }
            if changes
                .entry(row)
                .or_default()
                .insert(key.to_owned(), value.to_owned())
                .is_some()
            {
                return Err("Duplicate property change.".into());
            }
        }

        let (scx, sct) = forms::update_properties(&self.scx, &self.sct, &changes)?;
        if scoped_path(&self.path, Some(root))? != self.path
            || scoped_path(&self.memo, Some(root))? != self.memo
        {
            return Err("A form file was moved. Reopen the form.".into());
        }

        let lock = OpenOptions::new().read(true).write(true).open(&self.path)?;
        lock.try_lock()
            .map_err(|error| format!("Could not lock the form before saving: {error}"))?;
        if read_input(&self.path, MAX_FILE)? != self.scx
            || read_input(&self.memo, MAX_FILE)? != self.sct
        {
            return Err("The form changed on disk. Close the designer and reopen the form.".into());
        }
        if scx != self.scx {
            let staged_table = StagedFile::write(&self.path, &scx)?;
            let staged_memo = StagedFile::write(&self.memo, &sct)?;
            // Existing SCX pointers remain valid if this sequence stops after the SCT rename.
            fs::rename(&staged_memo.0, &self.memo)?;
            #[cfg(unix)]
            fs::File::open(self.memo.parent().ok_or("Missing form folder.")?)?.sync_all()?;
            fs::rename(&staged_table.0, &self.path)?;
            self.scx = scx;
            self.sct = sct;
        }
        Ok(())
    }
}

fn editable_objects(scx: &[u8], sct: &[u8]) -> Result<Vec<(usize, forms::Object)>, Box<dyn Error>> {
    let mut objects = forms::indexed_objects(scx, sct, false)?;
    let is_form = |object: &forms::Object| {
        object.parent.is_empty() && object.base_class.eq_ignore_ascii_case("form")
    };
    let index = objects
        .iter()
        .position(|(_, object)| is_form(object))
        .ok_or("Expected a top-level Form record.")?;
    let form = objects.remove(index);
    if objects.iter().any(|(_, object)| is_form(object)) {
        return Err("The designer supports one top-level Form.".into());
    }
    objects.retain(|(_, object)| {
        object.parent.eq_ignore_ascii_case(&form.1.name)
            && crate::form_cli::visual_class(&object.base_class)
    });
    if objects.len() > 512 {
        return Err("Form exceeds the designer control limit.".into());
    }
    objects.insert(0, form);
    Ok(objects)
}

struct StagedFile(PathBuf);

impl StagedFile {
    fn write(destination: &Path, bytes: &[u8]) -> io::Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let parent = destination
            .parent()
            .ok_or_else(|| io::Error::other("Missing form folder."))?;
        let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = parent.join(format!(
            ".heritage-form-{}-{sequence}.tmp",
            std::process::id()
        ));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)?;
        let staged = Self(path);
        file.write_all(bytes)?;
        file.set_permissions(fs::metadata(destination)?.permissions())?;
        file.sync_all()?;
        Ok(staged)
    }
}

impl Drop for StagedFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}
