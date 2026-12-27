//! Tool labels, the argument shown in an expanded card, compact patch
//! counts and plan steps. The diff view owns full file and hunk parsing.

#[cfg(test)]
mod tests;

use serde_json::Value;
use std::borrow::Cow;

pub const APPLY_PATCH: &str = "apply_patch";
pub const UPDATE_PLAN: &str = "update_plan";
pub const CODE_MODE: &str = "code_mode";

pub fn display_name(name: &str) -> &str {
    match name {
        CODE_MODE => "Code Mode",
        "exec_command" => "shell",
        _ => name,
    }
}

/// Conventional argument names that usually carry the subject of an unknown tool.
const SUBJECT_KEYS: [&str; 8] = [
    "cmd",
    "command",
    "path",
    "file_path",
    "paths",
    "pattern",
    "query",
    "url",
];
const ARG_LIMIT: usize = 160;
const MAX_ARGS: usize = 6;
/// Arguments that tune how a tool runs and say nothing about what it does.
const TUNING_ARGS: &[&str] = &["yield_time_ms", "max_output_tokens"];

/// The argument a known tool acts on; `""` means the tool has no subject.
fn known_subject(name: &str) -> Option<&'static str> {
    Some(match name {
        "exec_command" => "cmd",
        "shell" => "command",
        "write_stdin" => "chars",
        "read_file" | "write_file" | "edit_file" | "list_dir" | "git_diff" | "view_image" => "path",
        "read_many_files" => "paths",
        "find_files" | "grep" => "pattern",
        "web_search" => "query",
        "request_permissions" => "justification",
        CODE_MODE => "code",
        "git_status" | "git_log" | APPLY_PATCH | UPDATE_PLAN => "",
        _ => return None,
    })
}

/// Show a known path-list in the expanded card without treating arbitrary
/// arrays as filenames.
pub fn path_list_preview(name: &str, args: &Value) -> Option<String> {
    if known_subject(name) != Some("paths") {
        return None;
    }
    let paths = args.get("paths")?.as_array()?;
    // The stock batch reader documents at most 20 paths. Do not expand
    // unbounded arrays just because supplied arguments use the same shape.
    if !(1..=20).contains(&paths.len()) {
        return None;
    }
    // Give every path its own line within a 2000-byte preview; reserve two
    // quotes, a three-byte ellipsis and a newline per path.
    let content_bytes = 2000 / paths.len() - 6;
    use std::fmt::Write as _;
    let mut preview = String::new();
    for (index, item) in paths.iter().enumerate() {
        let path = item.as_str()?;
        if index != 0 {
            preview.push('\n');
        }
        // Ordinary filename bytes contribute one byte per scalar without
        // requiring Debug escapes. Keep both of the original display limits.
        let budget = path.len().min(content_bytes.min(ARG_LIMIT));
        let plain = path.as_bytes()[..budget]
            .iter()
            .take_while(|&&byte| {
                (b' '..=b'~').contains(&byte) && !matches!(byte, b'"' | b'\'' | b'\\')
            })
            .count();
        if plain == budget {
            preview.push('"');
            preview.push_str(&path[..plain]);
            preview.push('"');
            if plain < path.len() {
                preview.push('…');
            }
            continue;
        }

        // Start the original Unicode escape budgeting at the first
        // exceptional byte, after charging for the printable prefix.
        let scalars = ARG_LIMIT - plain;
        let content = content_bytes - plain;
        let mut bytes = 0;
        let cut = path[plain..]
            .char_indices()
            .enumerate()
            .find_map(|(i, (at, ch))| {
                bytes += ch.escape_debug().map(char::len_utf8).sum::<usize>();
                (i == scalars || bytes > content).then_some(at)
            })
            .map(|at| plain + at);
        let visible = &path[..cut.unwrap_or(path.len())];
        write!(&mut preview, "{visible:?}").expect("writing to String cannot fail");
        if cut.is_some() {
            preview.push('…');
        }
    }
    Some(preview)
}

#[derive(Debug, PartialEq, Eq)]
pub enum ArgumentValue<'a> {
    /// Native text owns the final display value. A short string argument
    /// already has a UTF-8 allocation in the tool record.
    Inline(Cow<'a, str>),
    Block(&'a str),
}

/// Bounded, ordered arguments not already shown as the subject. Long strings
/// stay borrowed so the caller can disclose the original text on demand.
pub fn other_args<'a>(
    args: &'a Value,
    subject_key: Option<&str>,
) -> impl ExactSizeIterator<Item = (&'a str, ArgumentValue<'a>)> + use<'a> {
    // Live rows and snapshots need the same lexical ordering even when
    // serde_json preserves insertion order. Only the first MAX_ARGS can be shown.
    let mut selected: [Option<(&String, &Value)>; MAX_ARGS] = [None; MAX_ARGS];
    let mut len = 0;
    for (key, value) in args
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(key, value)| {
            !value.is_null()
                && Some(key.as_str()) != subject_key
                && !TUNING_ARGS.contains(&key.as_str())
        })
    {
        if len == MAX_ARGS && selected[MAX_ARGS - 1].is_some_and(|(last, _)| last < key) {
            continue;
        }
        let index =
            selected[..len].partition_point(|entry| entry.is_some_and(|(prior, _)| prior < key));
        let end = len.min(MAX_ARGS - 1);
        selected.copy_within(index..end, index + 1);
        selected[index] = Some((key, value));
        len = (len + 1).min(MAX_ARGS);
    }

    selected.into_iter().take(len).map(|entry| {
        let (key, value) = entry.expect("selected argument prefix");
        (key.as_str(), argument_value(value))
    })
}

pub fn patch_text(args: &Value) -> Option<&str> {
    args.get("patch")
        .or_else(|| args.get("input"))
        .and_then(Value::as_str)
        .filter(|patch| !patch.trim().is_empty())
}

/// Compact apply_patch counts, not a unified-diff parser. Once a file is
/// announced, count every +/- line, including after an end marker.
pub fn patch_line_stats(patch: &str) -> Option<(usize, usize)> {
    let mut lines = patch.lines();
    lines.find(|line| {
        line.starts_with("*** Add File: ")
            || line.starts_with("*** Delete File: ")
            || line.starts_with("*** Update File: ")
    })?;
    let (mut added, mut removed) = (0, 0);
    for line in lines {
        match line.as_bytes().first() {
            Some(b'+') => added += 1,
            Some(b'-') => removed += 1,
            _ => {}
        }
    }
    Some((added, removed))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepStatus {
    Pending,
    InProgress,
    Completed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlanStep<'a> {
    pub step: &'a str,
    pub status: StepStatus,
}

/// Keep each caption borrowed until it becomes native text.
pub fn plan_steps(args: &Value) -> impl Iterator<Item = PlanStep<'_>> {
    args.get("plan")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let step = entry.get("step").and_then(Value::as_str)?;
            let status = match entry.get("status").and_then(Value::as_str)? {
                "completed" => StepStatus::Completed,
                "in_progress" => StepStatus::InProgress,
                _ => StepStatus::Pending,
            };
            Some(PlanStep { step, status })
        })
}

/// Keep the selected key and its original value together. Each surface
/// still decides which kinds of value it can show or copy.
pub fn subject<'a>(name: &str, args: &'a Value) -> Option<(&'a str, &'a Value)> {
    let args = args.as_object()?;
    let select = |key: &'a str| {
        let value = args.get(key)?;
        has_subject(value).then_some((key, value))
    };
    if name == "shell" {
        return select("cmd").or_else(|| select("command"));
    }
    match known_subject(name) {
        Some("") => None,
        Some(key) => select(key),
        None => SUBJECT_KEYS.into_iter().find_map(select).or_else(|| {
            args.iter().find_map(|(key, value)| {
                let text = value.as_str()?;
                ((text.len() <= 120 || text.chars().nth(120).is_none())
                    && !text.contains('\n')
                    && !text.trim().is_empty())
                .then_some((key.as_str(), value))
            })
        }),
    }
}

/// Subject eligibility depends on the original value, not its formatted preview.
fn has_subject(value: &Value) -> bool {
    match value {
        Value::String(text) => !text.trim_start().is_empty(),
        Value::Array(items) => {
            let mut strings = items.iter().filter_map(Value::as_str);
            strings.next().is_some_and(|first| {
                // One visibly nonblank string is sufficient, without walking
                // a large tail of other JSON values to find a second one.
                // Keep the probe bounded so a huge whitespace prefix can
                // still take the existing quick path via a second string.
                let prefix = &first[..first.floor_char_boundary(64)];
                !prefix.trim_start().is_empty()
                    || strings.next().is_some()
                    || !first.trim_start().is_empty()
            })
        }
        Value::Number(_) => true,
        _ => false,
    }
}

fn argument_value(value: &Value) -> ArgumentValue<'_> {
    let inline = match value {
        Value::String(text) => {
            let mut chars = text.chars();
            if !chars
                .by_ref()
                .take(ARG_LIMIT)
                .all(|ch| !matches!(ch, '\r' | '\n'))
                || chars.next().is_some()
            {
                return ArgumentValue::Block(text);
            }
            Cow::Borrowed(text.trim())
        }
        Value::Null => Cow::Borrowed("null"),
        Value::Bool(flag) => Cow::Borrowed(if *flag { "true" } else { "false" }),
        Value::Array(items) => Cow::Owned(format!("[{}]", items.len())),
        Value::Object(map) => Cow::Owned(format!("{{{}}}", map.len())),
        Value::Number(number) => Cow::Owned(number.to_string()),
    };
    ArgumentValue::Inline(inline)
}
