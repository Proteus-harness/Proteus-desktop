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
    /// The unified rows, in paint and selection order.
    pub lines: Vec<Line>,
    /// Gaps from hunk boundaries, indexed by preceding visible rows.
    hunks: Vec<usize>,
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
    /// Stable identity of a visible row in the original parsed row order.
    pub fn parsed_index(&self, visible: usize) -> usize {
        visible + self.hunks.partition_point(|&gap| gap <= visible)
    }

    /// Source layout: each hidden hunk contributes one syntax separator.
    /// Visible rows retain their index into `lines`; consecutive and
    /// trailing hunk boundaries remain distinct.
    pub fn syntax_rows(&self) -> impl Iterator<Item = Option<(usize, &Line)>> {
        let mut visible = self.lines.iter().enumerate().peekable();
        let mut hunks = self.hunks.iter().copied().peekable();
        std::iter::from_fn(move || {
            let index = visible.peek().map_or(self.lines.len(), |(at, _)| *at);
            if hunks.peek() == Some(&index) {
                hunks.next();
                Some(None)
            } else {
                visible.next().map(Some)
            }
        })
    }

    fn has_source_rows(&self) -> bool {
        !self.lines.is_empty() || !self.hunks.is_empty()
    }

    fn finish(&mut self) {
        if self.path.is_empty() {
            self.path = "Changes".into();
        }
        if !self.has_source_rows() {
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
        for line in &self.lines {
            match line.kind {
                Kind::Removed => self.removed += 1,
                Kind::Added => self.added += 1,
                Kind::Context | Kind::Note => {}
            }
        }
        self.hunks.shrink_to_fit();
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
            && !file.has_source_rows()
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
