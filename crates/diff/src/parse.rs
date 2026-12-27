use super::{File, FilePatch, Kind, Line};
use std::{borrow::Cow, sync::Arc};

pub(super) fn files(patch: &str, shared: Option<&Arc<String>>) -> Vec<File> {
    let mut files: Vec<File> = Vec::new();
    let mut clipboard = ClipboardBlock::new(0);
    // Most old headers name the final destination and need no owned
    // old_path. Keep the candidate borrowed until the block is complete.
    let mut old_path = None;
    let mut offset = 0;
    let (mut old, mut new) = (None, None);
    let (mut hunk, mut envelope) = (false, false);
    let mut keep_literal_path = false;
    let (mut explicit_source, mut explicit_target) = (false, false);
    let mut remaining = None;
    let mut binary = BinaryPart::Outside;
    let mut input = patch.split_inclusive('\n').peekable();
    while let Some(raw) = input.next() {
        let line_start = offset;
        offset += raw.len();
        let Some(line) = content_line(raw) else {
            continue;
        };
        // A plain unified patch has no `diff --git` envelope. Count the
        // current hunk before interpreting ---/+++ as a new file: source
        // lines beginning with --/++ are valid changed content too.
        let at_file_boundary = !envelope && (!hunk || remaining == Some((0, 0)));
        let plain_header = line.starts_with("--- ")
            && input.peek().is_some_and(|next| next.starts_with("+++ "))
            && at_file_boundary
            && (files.is_empty()
                || matches!(binary, BinaryPart::Header)
                || hunk
                || (clipboard.text(patch).starts_with("--- ")
                    && clipboard
                        .text(patch)
                        .lines()
                        .any(|line| line.starts_with("+++ "))));
        let git_header = line.strip_prefix("diff --git ");
        // GNU recursive output includes a command before each pair of
        // timestamped file headers. Keep it with that file's clipboard bytes,
        // but don't render it as a source row or a note on the previous file.
        let gnu_preamble =
            at_file_boundary && git_header.is_none() && line.starts_with("diff -") && {
                let mut headers = input.clone();
                headers
                    .next()
                    .is_some_and(|old| old.starts_with("--- ") && timestamped_header(old))
                    && headers
                        .next()
                        .is_some_and(|new| new.starts_with("+++ ") && timestamped_header(new))
            };
        let same_path = git_header.and_then(literal_git_directory);
        let literal_path = gnu_preamble
            || same_path.is_some()
            || (plain_header
                && timestamped_header(line)
                && input.peek().is_some_and(|next| timestamped_header(next)));
        let start = if plain_header || gnu_preamble {
            Some(File::default())
        } else if let Some(header) = git_header {
            envelope = false;
            Some(File {
                path: same_path.unwrap_or_else(|| git_destination(header)),
                ..File::default()
            })
        } else {
            [
                ("*** Update File: ", "modified"),
                ("*** Add File: ", "added"),
                ("*** Delete File: ", "deleted"),
            ]
            .into_iter()
            .find_map(|(prefix, status)| {
                line.strip_prefix(prefix).map(|path| {
                    envelope = true;
                    File {
                        path: path.into(),
                        status: status.into(),
                        ..File::default()
                    }
                })
            })
        };
        // Git and apply_patch start lines only delimit a block. A plain
        // unified start is also the block's old-file header.
        let consumed_start = start.is_some() && !plain_header;
        if let Some(file) = start {
            finish_block(&mut files, patch, &clipboard, None, old_path.take());
            clipboard = ClipboardBlock::new(line_start);
            keep_literal_path = literal_path;
            (explicit_source, explicit_target) = (false, false);
            new = (file.status == "added").then_some(1);
            old = None;
            hunk = envelope;
            binary = BinaryPart::Outside;
            remaining = None;
            files.push(file);
        } else if files.is_empty() {
            if line.trim().is_empty() {
                continue;
            }
            clipboard = ClipboardBlock::new(line_start);
            files.push(File::default());
        }
        let file = files.last_mut().expect("a file was started");
        clipboard.keep(line_start, offset);
        if consumed_start || binary.hide(line) {
            continue;
        }
        if let Some(target) = line.strip_prefix("*** Move to: ") {
            old_path = Some(Cow::Owned(std::mem::replace(&mut file.path, target.into())));
            file.status = "renamed".into();
        } else if line.starts_with("@@") {
            let positions = positions(line);
            (old, new) = positions.map_or((None, None), |p| (Some(p.old), Some(p.new)));
            remaining = positions.map(|p| (p.old_count, p.new_count));
            hunk = true;
            file.hunks.push(file.lines.len());
        } else if !hunk && line.starts_with("--- ") {
            if explicit_source {
                continue;
            }
            let path = file_header_path(&line[4..], keep_literal_path);
            if path != "/dev/null" {
                old_path = Some(path);
            } else {
                file.status = "added".into();
            }
        } else if !hunk && line.starts_with("+++ ") {
            if explicit_target {
                continue;
            }
            let path = file_header_path(&line[4..], keep_literal_path);
            if path == "/dev/null" {
                file.status = "deleted".into();
                if let Some(source) = &old_path {
                    set_path(&mut file.path, Cow::Borrowed(source));
                } else {
                    file.path.clear();
                }
            } else {
                set_path(&mut file.path, path);
            }
        } else if !hunk && line.starts_with("rename from ") {
            // Rename metadata is already repository-relative. The later
            // ---/+++ headers may have no artificial a/ and b/ prefixes.
            explicit_source = true;
            old_path = Some(unquote(&line[12..]));
            file.status = "renamed".into();
        } else if !hunk && line.starts_with("rename to ") {
            explicit_target = true;
            set_path(&mut file.path, unquote(&line[10..]));
            file.status = "renamed".into();
        } else if !hunk && let Some(source) = line.strip_prefix("copy from ") {
            // Copy metadata is repository-relative too. A later unified
            // header may have been emitted without artificial prefixes.
            explicit_source = true;
            old_path = Some(unquote(source));
            file.status = "copied".into();
            file.lines.push(Line::new(Kind::Note, line));
        } else if !hunk && let Some(target) = line.strip_prefix("copy to ") {
            explicit_target = true;
            set_path(&mut file.path, unquote(target));
            file.status = "copied".into();
            file.lines.push(Line::new(Kind::Note, line));
        } else if !hunk && line.starts_with("new file mode ") {
            file.status = "added".into();
        } else if !hunk && line.starts_with("deleted file mode ") {
            file.status = "deleted".into();
        } else if line.starts_with("Binary files ") || line == "GIT binary patch" {
            if line == "GIT binary patch" {
                binary = BinaryPart::Header;
            }
            file.lines.push(Line::new(Kind::Note, "Двоичный файл"));
        } else if line.starts_with("\\ No newline at end of file") {
            if file.hunks.last() != Some(&file.lines.len())
                && let Some(line) = file
                    .lines
                    .last_mut()
                    .filter(|line| matches!(line.kind, Kind::Context | Kind::Added | Kind::Removed))
            {
                line.no_newline = true;
            } else {
                file.lines
                    .push(Line::new(Kind::Note, "Нет перевода строки в конце файла"));
            }
        } else if hunk && remaining != Some((0, 0)) {
            // Once both declared counts are consumed, a trailing line like
            // the "-- " format-patch signature is not a source deletion.
            let (kind, text) = match line.as_bytes().first() {
                Some(b'+') => {
                    file.added += 1;
                    (Kind::Added, &line[1..])
                }
                Some(b'-') => {
                    file.removed += 1;
                    (Kind::Removed, &line[1..])
                }
                Some(b' ') => (Kind::Context, &line[1..]),
                _ => {
                    file.lines.push(Line::new(Kind::Note, line));
                    continue;
                }
            };
            let has_old = kind != Kind::Added;
            let has_new = kind != Kind::Removed;
            file.lines.push(Line {
                old: old.filter(|_| has_old),
                new: new.filter(|_| has_new),
                ..Line::new(kind, text)
            });
            remaining = remaining.and_then(|(a, b)| {
                Some((
                    a.checked_sub(usize::from(has_old))?,
                    b.checked_sub(usize::from(has_new))?,
                ))
            });
            if has_old {
                old = old.and_then(|n| n.checked_add(1));
            }
            if has_new {
                new = new.and_then(|n| n.checked_add(1));
            }
        } else if !(line.starts_with("index ") || line.starts_with("similarity index ")) {
            file.lines.push(Line::new(Kind::Note, line));
        }
    }
    let shared = shared
        .filter(|source| files.len() == 1 && std::ptr::eq(clipboard.text(patch), source.as_str()));
    finish_block(&mut files, patch, &clipboard, shared, old_path);
    files
}

/// GNU unified headers append a tab and an ISO date to the real path.
/// Without that evidence keep recognizing the conventional a/ and b/ labels.
fn timestamped_header(header: &str) -> bool {
    let Some((_, stamp)) = header.split_once('\t') else {
        return false;
    };
    let Some(date) = stamp.as_bytes().get(..11) else {
        return false;
    };
    date[4] == b'-'
        && date[7] == b'-'
        && date[10] == b' '
        && date[..4]
            .iter()
            .chain(&date[5..7])
            .chain(&date[8..10])
            .all(u8::is_ascii_digit)
}

/// With no prefix, Git repeats the exact same path for same-file changes
/// (including adds/deletes). Only use this evidence to protect a literal a/
/// or b/ directory that the default header normalizer would otherwise erase.
fn literal_git_directory(header: &str) -> Option<String> {
    let (source, rest) = header.split_at_checked(header.len() / 2)?;
    if rest.strip_prefix(' ') != Some(source) {
        return None;
    }
    let path = unquote(source);
    (path.starts_with("a/") || path.starts_with("b/")).then(|| path.into_owned())
}

fn content_line(raw: &str) -> Option<&str> {
    match raw.trim_end_matches(['\r', '\n']) {
        "*** Begin Patch" | "*** End Patch" | "*** End of File" => None,
        line => Some(line),
    }
}

fn set_path(destination: &mut String, path: Cow<'_, str>) {
    if destination.as_str() != path.as_ref() {
        *destination = path.into_owned();
    }
}

fn finish_block(
    files: &mut [File],
    patch: &str,
    clipboard: &ClipboardBlock,
    shared: Option<&Arc<String>>,
    old_path: Option<Cow<'_, str>>,
) {
    if let Some(file) = files.last_mut() {
        file.old_path = old_path
            .filter(|old| old.as_ref() != file.path.as_str())
            .map(Cow::into_owned);
        // Only empty cards can receive a single metadata note after parsing.
        file.lines.shrink_to_fit();
        file.patch = clipboard.finish(patch, shared);
    }
}

/// Track the exact source bounds and kept bytes during parsing, not per line.
struct ClipboardBlock {
    start: usize,
    end: usize,
    kept: usize,
    first_gap: Option<(usize, usize)>,
}

impl ClipboardBlock {
    fn new(start: usize) -> Self {
        Self {
            start,
            end: start,
            kept: 0,
            first_gap: None,
        }
    }

    fn keep(&mut self, start: usize, end: usize) {
        if start > self.end && self.first_gap.is_none() {
            self.first_gap = Some((self.end, start));
        }
        self.end = end;
        self.kept += end - start;
    }

    fn text<'a>(&self, patch: &'a str) -> &'a str {
        &patch[self.start..self.end]
    }

    fn finish(&self, patch: &str, shared: Option<&Arc<String>>) -> FilePatch {
        let block = self.text(patch);
        let omitted = block.len() - self.kept;
        if omitted == 0 {
            return match shared {
                Some(source) => FilePatch(Some(Arc::clone(source))),
                None => FilePatch::new(block.to_owned()),
            };
        }
        let mut text = String::with_capacity(self.kept);
        // An end-of-file marker can sit inside a file block. If its gap
        // accounts for all excluded bytes, copy the two original slices.
        if let Some((from, to)) = self.first_gap.filter(|(from, to)| to - from == omitted) {
            text.push_str(&patch[self.start..from]);
            text.push_str(&patch[to..self.end]);
        } else {
            for raw in block.split_inclusive('\n') {
                if content_line(raw).is_some() {
                    text.push_str(raw);
                }
            }
        }
        FilePatch::new(text)
    }
}

// Git can include forward and reverse records. Keep their exact bytes in
// File::patch; neither their headers nor their encoded lines are source rows.
enum BinaryPart {
    Outside,
    Header,
    Body,
}

impl BinaryPart {
    fn hide(&mut self, line: &str) -> bool {
        match self {
            Self::Outside => false,
            Self::Header => {
                let count = line
                    .strip_prefix("literal ")
                    .or_else(|| line.strip_prefix("delta "));
                if count.is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())) {
                    *self = Self::Body;
                    true
                } else {
                    *self = Self::Outside;
                    false
                }
            }
            Self::Body => {
                if line.is_empty() {
                    *self = Self::Header;
                }
                true
            }
        }
    }
}

#[derive(Clone, Copy)]
struct Positions {
    old: usize,
    new: usize,
    old_count: usize,
    new_count: usize,
}

fn positions(line: &str) -> Option<Positions> {
    fn range(text: &str, prefix: char) -> Option<(usize, usize)> {
        let mut parts = text.strip_prefix(prefix)?.split(',');
        let start = parts.next()?.parse().ok()?;
        let count = parts.next().map_or(Some(1), |n| n.parse().ok())?;
        parts.next().is_none().then_some((start, count))
    }
    let mut parts = line.strip_prefix("@@ ")?.split_whitespace();
    let (old, old_count) = range(parts.next()?, '-')?;
    let (new, new_count) = range(parts.next()?, '+')?;
    (parts.next()? == "@@").then_some(Positions {
        old,
        new,
        old_count,
        new_count,
    })
}

fn path(header: &str) -> String {
    file_header_path(header, false).into_owned()
}

fn file_header_path(header: &str, keep_literal_path: bool) -> Cow<'_, str> {
    let value = unquote(header.split('\t').next().unwrap_or(header));
    if keep_literal_path {
        return value;
    }
    let bare = value
        .strip_prefix("a/")
        .or_else(|| value.strip_prefix("b/"))
        .unwrap_or(&value);
    let offset = value.len() - bare.strip_prefix("./").unwrap_or(bare).len();
    if offset == 0 {
        return value;
    }
    match value {
        Cow::Borrowed(text) => Cow::Borrowed(&text[offset..]),
        Cow::Owned(mut text) => {
            text.replace_range(..offset, "");
            Cow::Owned(text)
        }
    }
}

/// Git quotes whitespace and non-ASCII bytes with C escapes, including
/// three-digit octal UTF-8 bytes. This is not JSON string escaping.
fn unquote(text: &str) -> Cow<'_, str> {
    let Some(text) = text.strip_prefix('"').and_then(|s| s.strip_suffix('"')) else {
        return Cow::Borrowed(text);
    };
    let Some(escaped_at) = text.find('\\') else {
        return Cow::Borrowed(text);
    };
    // Ordinary repository/filename prefixes need no per-byte escape work.
    // Limit the initial allowance for a long run of compact octal escapes.
    let mut out = Vec::with_capacity(text.len().min(escaped_at + 32));
    out.extend_from_slice(&text.as_bytes()[..escaped_at]);
    let mut chars = text[escaped_at..].bytes().peekable();
    while let Some(byte) = chars.next() {
        if byte != b'\\' {
            out.push(byte);
            continue;
        }
        let Some(byte) = chars.next() else {
            break;
        };
        if (b'0'..=b'7').contains(&byte) {
            let mut value = (byte - b'0') as u16;
            for _ in 0..2 {
                if let Some(next) = chars.peek().copied().filter(|b| (b'0'..=b'7').contains(b)) {
                    chars.next();
                    value = value * 8 + (next - b'0') as u16;
                } else {
                    break;
                }
            }
            out.push(value as u8);
        } else {
            out.push(match byte {
                b'a' => 0x07,
                b'b' => 0x08,
                b'v' => 0x0b,
                b'f' => 0x0c,
                b'n' => b'\n',
                b't' => b'\t',
                b'r' => b'\r',
                other => other,
            });
        }
    }
    Cow::Owned(String::from_utf8_lossy(&out).into_owned())
}

fn git_destination(header: &str) -> String {
    // Quoted fields have an explicit end even if the path contains spaces.
    // Textual and rename/copy headers may refine this initial path later.
    if let Some(rest) = header.strip_prefix('"') {
        let mut escaped = false;
        for (i, ch) in rest.char_indices() {
            if ch == '"' && !escaped {
                return path(rest[i + 1..].trim_start());
            }
            escaped = ch == '\\' && !escaped;
        }
    }
    // On a same-file change the standard a/ and b/ paths have
    // identical byte lengths. Prove that pair first: an earlier " b/"
    // can belong to the source filename, not to the separator.
    if let Some((left, right)) = header.split_at_checked(header.len() / 2)
        && let Some(source) = left.strip_prefix("a/")
        && let Some(destination) = right.strip_prefix(" b/")
        && source == destination
    {
        return destination.to_owned();
    }
    match header.split_once(" b/") {
        Some((_, destination)) => destination.into(),
        None => path(header),
    }
}
