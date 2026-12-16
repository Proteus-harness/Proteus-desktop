//! Read-only unified and apply_patch diffs. Unknown source positions stay
//! unknown; a patch without line ranges must never invent line numbers.

mod parse;
#[cfg(test)]
mod tests;

use serde::Deserialize;
use std::{collections::HashMap, sync::Arc};

/// File information supplied alongside a patch, including files for which
/// the server cannot return text (binary, over the size limit, unavailable).
#[derive(Clone, Debug, Deserialize, Default, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct FileInfo {
    pub path: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub message: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Context,
    Added,
    Removed,
    Hunk,
    Note,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line {
    pub kind: Kind,
    pub text: String,
    pub old: Option<usize>,
    pub new: Option<usize>,
    /// The source line has no terminating newline; metadata, not a diff row.
    pub no_newline: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct File {
    pub path: String,
    pub old_path: Option<String>,
    pub status: String,
    pub lines: Vec<Line>,
    /// Visible unified rows. Hunk markers remain parser metadata only.
    pub unified: Vec<usize>,
    pub added: usize,
    pub removed: usize,
    /// Exactly the input block, including Git metadata and newline markers.
    pub patch: FilePatch,
}

/// Raw clipboard text for this file, independently owned from its parsed lines.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FilePatch(Option<Arc<String>>);

impl FilePatch {
    fn new(text: String) -> Self {
        Self((!text.is_empty()).then(|| Arc::new(text)))
    }

    pub fn as_str(&self) -> &str {
        self.0.as_deref().map_or("", String::as_str)
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_none()
    }
}

impl Line {
    fn new(kind: Kind, text: &str) -> Self {
        Self {
            kind,
            text: text.into(),
            old: None,
            new: None,
            no_newline: false,
        }
    }
}

impl File {
    fn finish(&mut self) {
        if self.path.is_empty() {
            self.path = "Changes".into();
        }
        if self.lines.is_empty() {
            let note = match self.status.as_str() {
                "deleted" => "Файл удалён",
                // FileInfo alone says nothing about the contents of the file.
                _ if self.patch.is_empty() => "Текст изменений не предоставлен",
                "added" | "untracked" => "Пустой файл",
                "renamed" => "Файл переименован без изменения содержимого",
                _ => "Содержимое не изменилось",
            };
            self.lines = vec![Line::new(Kind::Note, note)];
        }
        // Project the final rows once, after any metadata-only card was filled.
        for (index, line) in self.lines.iter().enumerate() {
            match line.kind {
                Kind::Hunk => continue,
                Kind::Removed => self.removed += 1,
                Kind::Added => self.added += 1,
                Kind::Context | Kind::Note => {}
            }
            self.unified.push(index);
        }
        self.unified.shrink_to_fit();
    }
}

fn merge_metadata(files: &mut Vec<File>, info: &[FileInfo]) {
    // Short metadata lists are cheaper to scan than to index. For larger
    // lists, borrow keys from the input instead of cloning parsed paths.
    let mut by_path = (info.len() > 128).then(HashMap::new);
    if let Some(index) = &mut by_path
        && !files.is_empty()
    {
        for meta in info {
            index.insert(meta.path.as_str(), None);
        }
        for (at, file) in files.iter().enumerate() {
            if let Some(slot) = index.get_mut(file.path.as_str()) {
                // Multiple blocks may share a path. Update the first one.
                slot.get_or_insert(at);
            }
        }
    }
    for meta in info {
        let existing = if let Some(index) = &mut by_path {
            let at = index
                .entry(meta.path.as_str())
                .or_default()
                .get_or_insert(files.len());
            files.get_mut(*at)
        } else {
            files.iter_mut().find(|file| file.path == meta.path)
        };
        let file = match existing {
            Some(file) => file,
            None => files.push_mut(File {
                path: meta.path.clone(),
                status: String::with_capacity(meta.status.len()),
                ..File::default()
            }),
        };
        if !meta.status.is_empty() {
            file.status.clone_from(&meta.status);
        }
        if let Some(message) = &meta.message
            && file.lines.is_empty()
        {
            file.lines = vec![Line::new(Kind::Note, message)];
        }
    }
}

/// Parse the original patch once. Supplemental metadata also keeps files
/// without a textual diff visible as ordinary file cards.
pub fn parse(patch: &str, info: &[FileInfo]) -> Vec<File> {
    finish(parse::files(patch, None), info)
}

/// Share the clipboard bytes when one file consumes the entire document.
/// Partial blocks stay independent: reusing one old file must not retain
/// an unrelated document's other files or omitted marker bytes.
pub fn parse_shared(patch: &Arc<String>, info: &[FileInfo]) -> Vec<File> {
    finish(parse::files(patch, Some(patch)), info)
}

fn finish(mut files: Vec<File>, info: &[FileInfo]) -> Vec<File> {
    merge_metadata(&mut files, info);
    for file in &mut files {
        file.finish();
    }
    files
}
