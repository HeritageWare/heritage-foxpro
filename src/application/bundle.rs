//! Opt-in Heritage Native Build for the current host platform.

use std::collections::HashSet;
use std::error::Error;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use heritage_foxpro::{dbf, prg::ir::HeritageIrV1, project};

use super::build_plan::{self, MemberState};
use super::paths::{MAX_DBF_BYTES, has_extension, read_input, resolve, sidecar};
use super::program::{self, MAX_PRG_BYTES, ProjectProgram};
use super::source_editor::decode_source;

const MANIFEST: &str = "heritage.bundle";
const VERSION: &str = "HERITAGE-BUNDLE-1";
const MAX_MANIFEST: usize = 1024 * 1024;
const MAX_BUNDLE_BYTES: usize = 512 * 1024 * 1024;
pub(super) const MAX_IR_BYTES: usize = 16 * 1024 * 1024 + 8;

pub(crate) fn build(input: &Path, destination: &Path) -> Result<(), Box<dyn Error>> {
    let project_file = input.canonicalize()?;
    if !has_extension(&project_file, "pjx") {
        return Err("Expected a .pjx project.".into());
    }
    let root = project_file.parent().ok_or("Missing project directory.")?;
    let memo = sidecar(root, &project_file, "pjt").ok_or("Missing project memo file (.pjt).")?;
    let project = project::parse(
        &read_input(&project_file, 32 * 1024 * 1024)?,
        &read_input(&memo, 32 * 1024 * 1024)?,
    )?;
    let plan = build_plan::plan(&project, root, root);
    let main = plan
        .main
        .filter(|_| plan.issues.is_empty())
        .ok_or_else(|| format!("Project build plan has issues: {:?}.", plan.issues))?;
    let stage = BundleStage::new(destination)?;
    let mut compiler = ProjectProgram::new(root, root);
    let mut files = HashSet::new();
    let mut members = Vec::new();
    let mut entry = None;
    let mut budget = MAX_BUNDLE_BYTES;
    for member in plan
        .members
        .iter()
        .filter(|member| member.state == MemberState::Included)
    {
        let relative = member
            .relative_path
            .as_ref()
            .ok_or("Missing included project member.")?;
        let path = root.join(relative);
        let relative_name = manifest_path(relative)?;
        let bundle_name = if has_extension(relative, "prg") {
            let source = decode_source(&read_input(&path, MAX_PRG_BYTES)?)?;
            let compiled =
                HeritageIrV1::compile(&source, &relative_name, Some(&mut compiler))?.to_bytes()?;
            let name = format!("{relative_name}.hwir");
            write_asset(&stage.0, &name, &compiled, &mut files, &mut budget)?;
            name
        } else {
            let bytes = read_input(&path, MAX_DBF_BYTES)?;
            write_asset(&stage.0, &relative_name, &bytes, &mut files, &mut budget)?;
            for (extension, required) in asset_sidecars(relative, &bytes)? {
                if let Some(sibling) = sidecar(root, &path, extension) {
                    let name = manifest_path(sibling.strip_prefix(root)?)?;
                    // A memo or index may also appear explicitly in the project.
                    if !files.contains(&name.to_ascii_lowercase()) {
                        let bytes = read_input(&sibling, MAX_DBF_BYTES)?;
                        write_asset(&stage.0, &name, &bytes, &mut files, &mut budget)?;
                    }
                } else if required {
                    return Err(format!("Missing .{extension} sidecar for {relative_name}.").into());
                }
            }
            relative_name
        };
        if member.index == main {
            entry = Some(bundle_name.clone());
        }
        members.push(bundle_name);
    }
    let entry = entry.ok_or("Missing bundle entry point.")?;
    let mut manifest = format!("{VERSION}\n{entry}\n");
    for member in members {
        manifest.push_str(&member);
        manifest.push('\n');
    }
    if manifest.len() > MAX_MANIFEST {
        return Err("Bundle manifest size limit exceeded.".into());
    }
    write_asset(
        &stage.0,
        MANIFEST,
        manifest.as_bytes(),
        &mut files,
        &mut budget,
    )?;
    launcher(&stage.0, &mut files)?;
    stage.publish(destination)?;
    Ok(())
}

fn asset_sidecars(path: &Path, bytes: &[u8]) -> Result<Vec<(&'static str, bool)>, Box<dyn Error>> {
    let sidecars = if has_extension(path, "scx") {
        vec![("sct", true)]
    } else if has_extension(path, "vcx") {
        vec![("vct", true)]
    } else if has_extension(path, "dbf") {
        let table = dbf::Table::parse(bytes)?;
        vec![
            ("fpt", table.table_flags & 2 != 0),
            ("cdx", table.table_flags & 1 != 0),
        ]
    } else {
        Vec::new()
    };
    Ok(sidecars)
}

pub(crate) fn run(directory: &Path, output: &mut dyn Write) -> Result<(), Box<dyn Error>> {
    let root = directory.canonicalize()?;
    let manifest = resolve(&root, &root, MANIFEST).ok_or("Bundle manifest was not found.")?;
    let bytes = read_input(&manifest, MAX_MANIFEST)?;
    let mut lines = std::str::from_utf8(&bytes)?.lines();
    if lines.next() != Some(VERSION) {
        return Err("Unsupported Heritage bundle version.".into());
    }
    let main = lines.next().ok_or("Bundle entry point is missing.")?;
    let mut entry = None;
    let mut members = Vec::new();
    for name in lines {
        if manifest_path(Path::new(name))? != name {
            return Err("Invalid member path in bundle manifest.".into());
        }
        let file = resolve(&root, &root, name)
            .filter(|path| path.is_file())
            .ok_or_else(|| format!("Bundle member {name} was not found."))?;
        if name == main {
            entry = Some(file.clone());
        }
        members.push(file);
    }
    let entry = entry
        .filter(|path| has_extension(path, "hwir") || has_extension(path, "scx"))
        .ok_or("Invalid bundle entry point.")?;
    program::run_headless(&root, &root, entry, true, &members, output)
}

fn manifest_path(path: &Path) -> Result<String, Box<dyn Error>> {
    let mut parts = Vec::new();
    for part in path.components() {
        let std::path::Component::Normal(part) = part else {
            return Err("Bundle members require relative paths.".into());
        };
        let part = part
            .to_str()
            .ok_or("Bundle paths require UTF-8 filenames.")?;
        if part
            .chars()
            .any(|ch| ch.is_control() || "<>:\"\\|?*".contains(ch))
            || part.ends_with(['.', ' '])
        {
            return Err("Bundle members require portable filenames.".into());
        }
        parts.push(part);
    }
    if parts.is_empty() {
        return Err("Bundle member path is empty.".into());
    }
    Ok(parts.join("/"))
}

fn write_asset(
    root: &Path,
    name: &str,
    bytes: &[u8],
    files: &mut HashSet<String>,
    budget: &mut usize,
) -> Result<(), Box<dyn Error>> {
    *budget = budget
        .checked_sub(bytes.len())
        .ok_or("Bundle size limit exceeded.")?;
    let path = root.join(name);
    if !files.insert(name.to_ascii_lowercase()) {
        if read_input(&path, MAX_DBF_BYTES)? == bytes {
            return Ok(());
        }
        return Err(format!("Bundle member path collides with {name}.").into());
    }
    fs::create_dir_all(path.parent().ok_or("Missing bundle asset directory.")?)?;
    let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
    file.write_all(bytes)?;
    Ok(())
}

fn launcher(root: &Path, files: &mut HashSet<String>) -> Result<(), Box<dyn Error>> {
    #[cfg(windows)]
    let (native, script, command) = (
        "heritage-foxpro.exe",
        "run.cmd",
        "@echo off\r\n\"%~dp0heritage-foxpro.exe\" run-bundle \"%~dp0.\"\r\n",
    );
    #[cfg(not(windows))]
    let (native, script, command) = (
        "heritage-foxpro",
        "run",
        "#!/bin/sh\nset -eu\ndir=$(CDPATH='' cd -- \"$(dirname -- \"$0\")\" && pwd)\nexec \"$dir/heritage-foxpro\" run-bundle \"$dir\"\n",
    );
    if !files.insert(native.to_owned()) || !files.insert(script.to_owned()) {
        return Err("A project file collides with the bundle launcher.".into());
    }
    let executable = std::env::current_exe()?;
    fs::copy(executable, root.join(native))?;
    fs::write(root.join(script), command)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(root.join(script), fs::Permissions::from_mode(0o755))?;
    }
    Ok(())
}

struct BundleStage(PathBuf);

impl BundleStage {
    fn new(destination: &Path) -> Result<Self, Box<dyn Error>> {
        let directory = destination
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or(Path::new("."))
            .canonicalize()?;
        if destination.file_name().is_none() {
            return Err("Expected an output bundle directory.".into());
        }
        check_destination(destination)?;
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let stage = directory.join(format!(
            ".heritage-bundle-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&stage)?;
        Ok(Self(stage))
    }

    fn publish(&self, destination: &Path) -> Result<(), Box<dyn Error>> {
        check_destination(destination)?;
        #[cfg(windows)]
        if destination.is_dir() {
            fs::remove_dir(destination)?;
        }
        fs::rename(&self.0, destination)?;
        Ok(())
    }
}

fn check_destination(destination: &Path) -> Result<(), Box<dyn Error>> {
    match destination.symlink_metadata() {
        Ok(metadata) if metadata.is_dir() && fs::read_dir(destination)?.next().is_none() => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
        Ok(_) => Err("Bundle output must be a new or empty directory.".into()),
    }
}

impl Drop for BundleStage {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
