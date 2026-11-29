//! Bounded editing and optimistic publication of workspace source files.

use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};

use heritage_foxpro::text::{decode_windows_1252, encode_windows_1252};

use super::paths::{read_input, scoped_path};
use super::program::MAX_PRG_BYTES;
use super::publication::{StagedFile, lock_for_write};

const UTF8_BOM: &[u8] = b"\xef\xbb\xbf";

pub(crate) fn decode_source(bytes: &[u8]) -> Result<String, std::str::Utf8Error> {
    match bytes.strip_prefix(UTF8_BOM) {
        Some(text) => Ok(std::str::from_utf8(text)?.to_owned()),
        None => Ok(decode_windows_1252(bytes)),
    }
}

pub(crate) struct SourceEditor {
    pub(crate) id: u64,
    path: PathBuf,
    original: Vec<u8>,
}

impl SourceEditor {
    pub(crate) fn open(path: PathBuf, id: u64) -> Result<Self, Box<dyn Error>> {
        let original = read_input(&path, MAX_PRG_BYTES)?;
        Ok(Self { id, path, original })
    }

    pub(crate) fn text(&self) -> Result<String, Box<dyn Error>> {
        Ok(normalize(&decode_source(&self.original)?))
    }

    pub(crate) fn save(&mut self, root: &Path, draft: &str) -> Result<(), Box<dyn Error>> {
        if scoped_path(&self.path, Some(root))? != self.path {
            return Err("The source file moved. Reopen it before saving.".into());
        }
        let parent = self
            .path
            .parent()
            .ok_or("Source file has no parent directory.")?;
        let _lock = lock_for_write(parent, ".heritage-foxpro-source.lock")?;
        if read_input(&self.path, MAX_PRG_BYTES)? != self.original {
            return Err(
                "The source file changed on disk. Copy your edits before reopening it.".into(),
            );
        }
        let draft = normalize(draft);
        let original_text = decode_source(&self.original)?;
        if draft == normalize(&original_text) {
            return Ok(());
        }
        let text = restore_endings(&original_text, &draft);
        let bytes = if self.original.starts_with(UTF8_BOM) {
            [UTF8_BOM, text.as_bytes()].concat()
        } else {
            encode_windows_1252(&text).ok_or("The source file requires Windows-1252 text.")?
        };
        if bytes.len() > MAX_PRG_BYTES {
            return Err("Source exceeds the 1 MiB limit.".into());
        }
        let staged = StagedFile::write(
            parent,
            &bytes,
            Some(fs::metadata(&self.path)?.permissions()),
        )?;
        fs::rename(&staged.0, &self.path)?;
        self.original = bytes;
        Ok(())
    }
}

fn normalize(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

fn restore_endings(original: &str, draft: &str) -> String {
    let mut physical = Vec::new();
    let mut endings = [0; 3];
    let mut lines = original.split_inclusive(['\r', '\n']).peekable();
    while let Some(line) = lines.next() {
        let (content, separator) = if let Some(content) = line.strip_suffix('\r') {
            if lines.peek() == Some(&"\n") {
                lines.next();
                (content, "\r\n")
            } else {
                (content, "\r")
            }
        } else if let Some(content) = line.strip_suffix('\n') {
            (content, "\n")
        } else {
            (line, "")
        };
        match separator {
            "\r\n" => endings[0] += 1,
            "\n" => endings[1] += 1,
            "\r" => endings[2] += 1,
            _ => {}
        }
        physical.push((content, separator));
    }
    let fallback = if endings[0] >= endings[1] && endings[0] >= endings[2] {
        "\r\n"
    } else if endings[1] >= endings[2] {
        "\n"
    } else {
        "\r"
    };
    let lines: Vec<_> = draft.split_inclusive('\n').collect();
    let equal = |line: &str, content: &str| line.strip_suffix('\n').unwrap_or(line) == content;
    let prefix = lines
        .iter()
        .zip(&physical)
        .take_while(|(line, (content, _))| equal(line, content))
        .count();
    let suffix = lines[prefix..]
        .iter()
        .rev()
        .zip(physical[prefix..].iter().rev())
        .take_while(|(line, (content, _))| equal(line, content))
        .count();
    let mut text = String::with_capacity(draft.len());
    for (index, line) in lines.iter().enumerate() {
        if let Some(content) = line.strip_suffix('\n') {
            let old = if index < prefix || lines.len() == physical.len() {
                physical.get(index)
            } else if index >= lines.len() - suffix {
                physical.get(physical.len() - (lines.len() - index))
            } else {
                None
            };
            text.push_str(content);
            text.push_str(
                old.map(|(_, ending)| *ending)
                    .filter(|ending| !ending.is_empty())
                    .unwrap_or(fallback),
            );
        } else {
            text.push_str(line);
        }
    }
    text
}
