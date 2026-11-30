//! Editor snapshots and publication of original SCX/SCT pairs.

use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};

use heritage_foxpro::forms::{self, PropertyEdits};

use super::paths::{has_extension, read_input, resolve, scoped_path, sidecar};

use super::publication::{StagedFile, lock_for_write};

const MAX_FILE: usize = 32 * 1024 * 1024;
const SAVE_LOCK: &str = ".heritage-foxpro-designer.lock";

pub(crate) struct Designer {
    id: u64,
    path: PathBuf,
    memo: PathBuf,
    scx: Vec<u8>,
    sct: Vec<u8>,
    rows: Vec<usize>,
    class_library: bool,
}

impl Designer {
    pub(crate) fn open(root: &Path, path: PathBuf, id: u64) -> Result<Self, Box<dyn Error>> {
        Self::open_pair(root, path, id, false)
    }

    pub(crate) fn open_class(root: &Path, path: PathBuf, id: u64) -> Result<Self, Box<dyn Error>> {
        Self::open_pair(root, path, id, true)
    }

    fn open_pair(
        root: &Path,
        path: PathBuf,
        id: u64,
        class_library: bool,
    ) -> Result<Self, Box<dyn Error>> {
        let extension = if class_library { "vct" } else { "sct" };
        let memo = sidecar(root, &path, extension)
            .ok_or_else(|| format!("Missing .{extension} designer memo file."))?;
        let scx = read_input(&path, MAX_FILE)?;
        let sct = read_input(&memo, MAX_FILE)?;
        let rows = designer_objects(&scx, &sct, class_library)?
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
            class_library,
        })
    }

    pub(crate) fn class_properties(
        &self,
        row: usize,
    ) -> Result<Vec<(String, String)>, Box<dyn Error>> {
        Ok(forms::class_properties(&self.scx, &self.sct, row)?)
    }

    pub(crate) fn id(&self) -> u64 {
        self.id
    }

    pub(crate) fn objects(&self) -> Result<Vec<(usize, forms::Object)>, Box<dyn Error>> {
        designer_objects(&self.scx, &self.sct, self.class_library)
    }

    pub(crate) fn contains_row(&self, row: usize) -> bool {
        self.rows.contains(&row)
    }

    pub(crate) fn save(
        &mut self,
        root: &Path,
        changes: &PropertyEdits,
    ) -> Result<(), Box<dyn Error>> {
        let (scx, sct) = forms::update_properties(&self.scx, &self.sct, changes)?;
        self.publish(root, scx, sct)
    }

    pub(crate) fn object(&self, row: usize) -> Result<forms::Object, Box<dyn Error>> {
        self.objects()?
            .into_iter()
            .find_map(|(index, object)| (row == index).then_some(object))
            .ok_or_else(|| "The object is outside the editable form layout.".into())
    }

    pub(crate) fn add_control(
        &mut self,
        root: &Path,
        class: &str,
        left: i32,
        top: i32,
    ) -> Result<usize, Box<dyn Error>> {
        let (prefix, width, height, caption) = match class {
            "label" => ("Label", 80, 20, true),
            "textbox" => ("Text", 120, 24, false),
            "editbox" => ("Edit", 160, 80, false),
            "commandbutton" => ("Command", 100, 28, true),
            "commandgroup" => ("Commandgroup", 120, 72, false),
            "optiongroup" => ("Optiongroup", 120, 64, false),
            "checkbox" => ("Check", 100, 20, true),
            "combobox" => ("Combo", 120, 24, false),
            "listbox" => ("List", 120, 80, false),
            "spinner" => ("Spinner", 96, 24, false),
            "grid" => ("Grid", 240, 140, false),
            "image" => ("Image", 100, 80, false),
            "timer" => ("Timer", 24, 24, false),
            "pageframe" => ("Pageframe", 240, 140, false),
            "line" => ("Line", 100, 1, false),
            "shape" => ("Shape", 80, 50, false),
            "container" => ("Container", 160, 100, false),
            _ => return Err("Unsupported designer control class.".into()),
        };
        if !(-16384..=16384).contains(&left) || !(-16384..=16384).contains(&top) {
            return Err("Control coordinates are outside the editable range.".into());
        }
        let objects = forms::indexed_objects(&self.scx, &self.sct, false)?;
        let form = self.object(self.rows[0])?;
        let parent = super::forms::object_path(&form);
        let name = (1..)
            .map(|number| format!("{prefix}{number}"))
            .find(|name| {
                !objects.iter().any(|(_, obj)| {
                    (obj.parent.eq_ignore_ascii_case(&parent)
                        || obj.parent.eq_ignore_ascii_case(&form.name))
                        && obj.name.eq_ignore_ascii_case(name)
                })
            })
            .expect("the object count is bounded");
        let index = objects
            .iter()
            .filter(|(_, obj)| {
                obj.parent.eq_ignore_ascii_case(&parent)
                    || obj.parent.eq_ignore_ascii_case(&form.name)
            })
            .filter_map(|(_, obj)| obj.properties.get("tabindex")?.parse::<u16>().ok())
            .max()
            .unwrap_or(0)
            .checked_add(1)
            .ok_or("No tab index is available.")?;
        let mut properties = format!(
            "Left = {left}\r\nTop = {top}\r\nWidth = {width}\r\nHeight = {height}\r\nTabIndex = {index}\r\n"
        );
        if caption {
            properties.push_str(&format!("Caption = \"{name}\"\r\n"));
        }
        let (scx, sct, row) = forms::append_object(
            self.scx.clone(),
            self.sct.clone(),
            class,
            &name,
            &parent,
            &properties,
        )?;
        self.publish(root, scx, sct)?;
        Ok(row)
    }

    pub(crate) fn delete_control(&mut self, root: &Path, row: usize) -> Result<(), Box<dyn Error>> {
        if !self.rows[1..].contains(&row) {
            return Err("Only a control record can be deleted.".into());
        }
        let table = forms::delete_object(self.scx.clone(), row)?;
        self.publish(root, table, self.sct.clone())
    }

    pub(crate) fn add_cursor(
        &mut self,
        root: &Path,
        table_path: &str,
        alias: &str,
    ) -> Result<(), Box<dyn Error>> {
        if self.class_library {
            return Err("DataEnvironment cursors belong to forms.".into());
        }
        if !forms::method_identifier(alias) || alias.contains('.') {
            return Err("Enter a Visual FoxPro identifier for the cursor alias.".into());
        }
        if table_path.len() > 1024 || table_path.chars().any(char::is_control) {
            return Err("Enter a single-line workspace table path up to 1024 bytes.".into());
        }
        let table = resolve(root, root, table_path)
            .filter(|path| path.is_file() && has_extension(path, "dbf"))
            .ok_or("Expected a .dbf file within the workspace.")?;
        super::designer_assets::structure(&table)?;

        let directory = self.path.parent().ok_or("Missing form folder.")?;
        let common = directory
            .ancestors()
            .find(|path| table.starts_with(path))
            .ok_or("The table and form must share the workspace.")?;
        let levels = directory.strip_prefix(common)?.components().count();
        let relative = table
            .strip_prefix(common)?
            .to_str()
            .ok_or("Expected a UTF-8 table path.")?;
        let mut source = "..\\".repeat(levels);
        source.push_str(&relative.replace('/', "\\"));
        let (scx, sct) = forms::add_data_environment_cursor(&self.scx, &self.sct, &source, alias)?;
        self.publish(root, scx, sct)
    }

    pub(crate) fn remove_cursor(&mut self, root: &Path, alias: &str) -> Result<(), Box<dyn Error>> {
        if self.class_library {
            return Err("DataEnvironment cursors belong to forms.".into());
        }
        let (scx, sct) = forms::remove_data_environment_cursor(&self.scx, &self.sct, alias)?;
        self.publish(root, scx, sct)
    }

    pub(crate) fn set_tab_order(
        &mut self,
        root: &Path,
        rows: &[usize],
    ) -> Result<(), Box<dyn Error>> {
        let mut changes = PropertyEdits::new();
        for (index, &row) in rows.iter().enumerate() {
            if !self.rows[1..].contains(&row) || changes.contains_key(&row) {
                return Err("Tab order requires distinct control records.".into());
            }
            changes
                .entry(row)
                .or_default()
                .insert("tabindex".into(), (index + 1).to_string());
        }
        self.save(root, &changes)
    }

    pub(crate) fn method_body(
        &self,
        row: usize,
        method_name: &str,
    ) -> Result<String, Box<dyn Error>> {
        let object = self.object(row)?;
        Ok(forms::stored_methods(&object.methods)?
            .into_iter()
            .find(|method| method.name.eq_ignore_ascii_case(method_name))
            .map_or_else(String::new, |method| method.body.to_owned()))
    }

    pub(crate) fn save_method(
        &mut self,
        root: &Path,
        row: usize,
        method_name: &str,
        body: &str,
    ) -> Result<(), Box<dyn Error>> {
        if !self.contains_row(row) {
            return Err("The object is outside the editable form layout.".into());
        }
        let (scx, sct) = forms::update_methods(&self.scx, &self.sct, row, method_name, body)?;
        self.publish(root, scx, sct)
    }

    fn publish(&mut self, root: &Path, scx: Vec<u8>, sct: Vec<u8>) -> Result<(), Box<dyn Error>> {
        if scx.len() > MAX_FILE || sct.len() > MAX_FILE {
            return Err("Form exceeds the editable size limit.".into());
        }
        let rows = designer_objects(&scx, &sct, self.class_library)?
            .into_iter()
            .map(|(row, _)| row)
            .collect();
        if scoped_path(&self.path, Some(root))? != self.path
            || scoped_path(&self.memo, Some(root))? != self.memo
        {
            return Err("A form file was moved. Reopen the form.".into());
        }

        let directory = self.path.parent().ok_or("Missing form folder.")?;
        let _lock = lock_for_write(directory, SAVE_LOCK)
            .map_err(|error| format!("Could not lock the form before saving: {error}"))?;
        if read_input(&self.path, MAX_FILE)? != self.scx
            || read_input(&self.memo, MAX_FILE)? != self.sct
        {
            return Err("The form changed on disk. Close the designer and reopen the form.".into());
        }
        if scx != self.scx {
            let staged_table = StagedFile::write(
                directory,
                &scx,
                Some(fs::metadata(&self.path)?.permissions()),
            )?;
            let staged_memo = StagedFile::write(
                directory,
                &sct,
                Some(fs::metadata(&self.memo)?.permissions()),
            )?;
            // Existing SCX pointers remain valid if this sequence stops after the SCT rename.
            fs::rename(&staged_memo.0, &self.memo)?;
            // Keep the opened snapshot valid even if SCX publication fails and is retried.
            self.sct = sct;
            #[cfg(unix)]
            fs::File::open(directory)?.sync_all()?;
            fs::rename(&staged_table.0, &self.path)?;
            self.scx = scx;
            self.rows = rows;
            #[cfg(unix)]
            fs::File::open(directory)?.sync_all()?;
        }
        Ok(())
    }
}

fn designer_objects(
    scx: &[u8],
    sct: &[u8],
    class_library: bool,
) -> Result<Vec<(usize, forms::Object)>, Box<dyn Error>> {
    let mut objects = forms::indexed_objects(scx, sct, true)?;
    if class_library {
        objects.retain(|(_, object)| object.parent.is_empty());
        if objects.len() > 512 {
            return Err("Class library exceeds the designer class limit.".into());
        }
        return Ok(objects);
    }
    let (index, _) = super::forms::primary_form(objects.iter().map(|(_, object)| object))?;
    let form = objects.remove(index);
    let path = super::forms::object_path(&form.1);
    objects.retain(|(_, object)| {
        (object.parent.eq_ignore_ascii_case(&path)
            || object.parent.eq_ignore_ascii_case(&form.1.name))
            && super::forms::visual_class(&object.base_class)
    });
    if objects.len() > 512 {
        return Err("Form exceeds the designer control limit.".into());
    }
    objects.insert(0, form);
    Ok(objects)
}
