use super::{File, FilePatch, Kind, Line};
use std::sync::Arc;

pub(super) fn files(patch: &str, shared: Option<&Arc<String>>) -> Vec<File> {
    let mut files: Vec<File> = Vec::new();
    let mut block = "";
    let (mut block_start, mut kept, mut offset) = (0, 0, 0);
    let (mut old, mut new) = (None, None);
    let (mut hunk, mut envelope) = (false, false);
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
        let plain_header = line.starts_with("--- ")
            && input.peek().is_some_and(|next| next.starts_with("+++ "))
            && !envelope
            && (!hunk || remaining == Some((0, 0)))
            && (files.is_empty()
                || matches!(binary, BinaryPart::Header)
                || hunk
                || (block.starts_with("--- ")
                    && block.lines().any(|line| line.starts_with("+++ "))));
        let start = if plain_header {
            let old_path = path(&line[4..]);
            let mut file = File::default();
            // The following +++ header sets the display path, even for deletions.
            if old_path == "/dev/null" {
                file.status = "added".into();
            } else {
                file.old_path = Some(old_path);
            }
            Some(file)
        } else if let Some(header) = line.strip_prefix("diff --git ") {
            envelope = false;
            Some(File {
                path: git_destination(header),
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
        if let Some(file) = start {
            finish_block(&mut files, block, kept, None);
            block_start = line_start;
            block = raw;
            kept = raw.len();
            new = (file.status == "added").then_some(1);
            old = None;
            hunk = envelope;
            binary = BinaryPart::Outside;
            remaining = None;
            files.push(file);
            continue;
        }
        if files.is_empty() {
            if line.trim().is_empty() {
                continue;
            }
            block_start = line_start;
            files.push(File::default());
        }
        let file = files.last_mut().expect("a file was started");
        block = &patch[block_start..offset];
        kept += raw.len();
        if binary.hide(line) {
            continue;
        }
        if let Some(target) = line.strip_prefix("*** Move to: ") {
            file.old_path = Some(std::mem::replace(&mut file.path, target.into()));
            file.status = "renamed".into();
        } else if line.starts_with("@@") {
            let positions = positions(line);
            (old, new) = positions.map_or((None, None), |p| (Some(p.old), Some(p.new)));
            remaining = positions.map(|p| (p.old_count, p.new_count));
            hunk = true;
            file.lines.push(Line::new(Kind::Hunk, line));
        } else if !hunk && line.starts_with("--- ") {
            let path = path(&line[4..]);
            if path != "/dev/null" {
                file.old_path = Some(path);
            } else {
                file.status = "added".into();
            }
        } else if !hunk && line.starts_with("+++ ") {
            let path = path(&line[4..]);
            if path != "/dev/null" {
                file.path = path;
            } else {
                file.status = "deleted".into();
                file.path = file.old_path.clone().unwrap_or_default();
            }
        } else if !hunk && line.starts_with("rename from ") {
            file.old_path = Some(unquote(&line[12..]));
            file.status = "renamed".into();
        } else if !hunk && line.starts_with("rename to ") {
            file.path = unquote(&line[10..]);
            file.status = "renamed".into();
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
            if let Some(line) = file
                .lines
                .last_mut()
                .filter(|line| matches!(line.kind, Kind::Context | Kind::Added | Kind::Removed))
            {
                line.no_newline = true;
            } else {
                file.lines
                    .push(Line::new(Kind::Note, "Нет перевода строки в конце файла"));
            }
        } else if hunk {
            let (kind, text) = match line.as_bytes().first() {
                Some(b'+') => (Kind::Added, &line[1..]),
                Some(b'-') => (Kind::Removed, &line[1..]),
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
    let shared = shared.filter(|source| files.len() == 1 && std::ptr::eq(block, source.as_str()));
    finish_block(&mut files, block, kept, shared);
    files
}

fn content_line(raw: &str) -> Option<&str> {
    match raw.trim_end_matches(['\r', '\n']) {
        "*** Begin Patch" | "*** End Patch" | "*** End of File" => None,
        line => Some(line),
    }
}

fn finish_block(files: &mut [File], block: &str, kept: usize, shared: Option<&Arc<String>>) {
    if let Some(file) = files.last_mut() {
        if file.old_path.as_ref() == Some(&file.path) {
            file.old_path = None;
        }
        // Only empty cards can receive a single metadata note after parsing.
        file.lines.shrink_to_fit();
        file.patch = clipboard(block, kept, shared);
    }
}

// Copy the exact file slice once instead of growing a String row by row.
// Only markers embedded between kept lines make the clipboard non-contiguous.
fn clipboard(block: &str, kept: usize, shared: Option<&Arc<String>>) -> FilePatch {
    if block.len() == kept {
        return match shared {
            Some(source) => FilePatch(Some(Arc::clone(source))),
            None => FilePatch::new(block.to_owned()),
        };
    }
    let mut text = String::with_capacity(kept);
    for raw in block.split_inclusive('\n') {
        if content_line(raw).is_some() {
            text.push_str(raw);
        }
    }
    FilePatch::new(text)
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
    let value = unquote(header.split('\t').next().unwrap_or(header));
    let value = value
        .strip_prefix("a/")
        .or_else(|| value.strip_prefix("b/"))
        .unwrap_or(&value);
    value.strip_prefix("./").unwrap_or(value).to_owned()
}

/// Git quotes whitespace and non-ASCII bytes with C escapes, including
/// three-digit octal UTF-8 bytes. This is not JSON string escaping.
fn unquote(text: &str) -> String {
    let Some(text) = text.strip_prefix('"').and_then(|s| s.strip_suffix('"')) else {
        return text.into();
    };
    let mut out = Vec::new();
    let mut chars = text.bytes().peekable();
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
    String::from_utf8_lossy(&out).into_owned()
}

fn git_destination(header: &str) -> String {
    // Unquoted names may contain spaces. The ` b/` separator is reliable
    // for Git's binary/rename headers; +++/--- later refine textual paths.
    if let Some(rest) = header.strip_prefix('"') {
        let mut escaped = false;
        for (i, ch) in rest.char_indices() {
            if ch == '"' && !escaped {
                return path(rest[i + 1..].trim_start());
            }
            escaped = ch == '\\' && !escaped;
        }
    }
    match header.split_once(" b/") {
        Some((_, destination)) => destination.into(),
        None => path(header),
    }
}
