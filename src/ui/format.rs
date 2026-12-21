use chrono::Utc;
use gpui_kit::component::input::{Rope, RopeExt as _};

use crate::conversations::ConversationSummary;

pub fn session_title(session: &ConversationSummary) -> String {
    session_title_text(session).to_owned()
}

pub(super) fn session_title_text(session: &ConversationSummary) -> &str {
    clip_slice(crate::sessions::preview_title(session), 80)
}

/// Joining the same title on every frame just to compare it is unnecessary.
pub(super) fn window_title_change(
    current: &str,
    session: Option<&str>,
    project: &str,
) -> Option<String> {
    let (session, divider) = session.map_or(("", ""), |title| (title, " — "));
    let parts = [session, divider, project, " — Proteus"];
    let remainder = parts
        .iter()
        .try_fold(current, |rest, part| rest.strip_prefix(*part));
    (remainder != Some("")).then(|| parts.concat())
}

/// First line of `text`, cut to `max_chars`.
pub fn clip(text: &str, max_chars: usize) -> String {
    clip_slice(text, max_chars).to_owned()
}

/// Borrow the first nonblank line, trimmed and capped in Unicode scalar values.
pub fn clip_slice(text: &str, max_chars: usize) -> &str {
    let text = text.trim_start();
    let mut chars = text.chars();
    if chars.by_ref().take(max_chars).any(|ch| ch == '\n') {
        return text[..text.len() - chars.as_str().len() - 1].trim_end();
    }

    let (head, tail) = text.split_at(text.len() - chars.as_str().len());
    let trimmed = head.trim_end();
    // At the cap, whitespace is part of the preview only if the same line
    // has nonwhitespace text beyond it.
    if trimmed.len() == head.len()
        || tail
            .chars()
            .take_while(|&ch| ch != '\n')
            .any(|ch| !ch.is_whitespace())
    {
        head
    } else {
        trimmed
    }
}

/// The first lines of `text`, with a byte cap, without a mark of
/// what is left out: the caller fades the end out instead.
pub fn peek_block(text: &str, max_lines: usize, max_bytes: usize) -> String {
    let inspect = max_bytes.saturating_add(max_lines).saturating_add(4);
    let text = &text[..text.floor_char_boundary(inspect)];
    let (mut out, _) = block_prefix(&mut text.lines(), max_lines, max_bytes);
    out.truncate(out.trim_end().len());
    out
}

/// Leading part of a long tool result, kept short enough for the thread.
pub fn clip_block(text: &str, max_lines: usize, max_bytes: usize) -> String {
    clip_block_counting(text, max_lines, max_bytes, Iterator::count)
}

/// Let a retained preview reuse the same source's omitted-line count.
pub(super) fn clip_block_counting<'a>(
    text: &'a str,
    max_lines: usize,
    max_bytes: usize,
    remaining: impl FnOnce(std::iter::Skip<std::str::Lines<'a>>) -> usize,
) -> String {
    let mut input = text.lines();
    // Two extra bytes account for a possible CRLF boundary. With no LF
    // that close, even a stripped CR cannot make the first line fit.
    let long_first = max_lines > 0
        && text
            .as_bytes()
            .get(..max_bytes.saturating_add(2))
            .is_some_and(|prefix| !prefix.contains(&b'\n'));
    let (mut out, cut) = if long_first {
        let cut = text.floor_char_boundary(max_bytes);
        (text[..cut].to_owned(), Some(cut))
    } else {
        block_prefix(&mut input, max_lines, max_bytes)
    };
    // Ordinarily the byte cut already consumed its line. The fast path
    // defers skipping that line so a cached count never scans its tail.
    if cut.is_some() || input.next().is_some() {
        let partial = cut.is_some_and(|bytes| bytes != 0);
        let rest = remaining(input.skip(usize::from(long_first))) + usize::from(!partial);
        if rest == 0 {
            out.truncate(out.trim_end().len());
            out.push_str("\n… Текст обрезан");
            return out;
        }
        if partial {
            out.push_str("\n… Текст обрезан · ");
        }
        out.push_str(&format!("Ещё строк: {rest}"));
        return out;
    }
    out.truncate(out.trim_end().len());
    out
}

/// Both previews normalize line endings and stop at the same UTF-8 boundary.
/// Some(n) means the byte limit cut a line, with n bytes fitting (possibly zero).
fn block_prefix(
    input: &mut std::str::Lines<'_>,
    max_lines: usize,
    max_bytes: usize,
) -> (String, Option<usize>) {
    let mut out = String::new();
    for line in input.by_ref().take(max_lines) {
        if out.len() + line.len() > max_bytes {
            let cut = line.floor_char_boundary(max_bytes.saturating_sub(out.len()));
            out.push_str(&line[..cut]);
            return (out, Some(cut));
        }
        out.push_str(line);
        out.push('\n');
    }
    (out, None)
}

const PREVIEW_LINES: usize = 8;
const PREVIEW_CHARS: usize = 2_000;

/// Counts are Unicode scalar values and LF-delimited lines (including a final
/// empty line after LF), matching the streaming preview below.
pub fn editor_needs_preview(text: &Rope) -> bool {
    text.len_chars() > PREVIEW_CHARS || text.lines_len() > PREVIEW_LINES
}

/// The editor already indexes characters and LF lines. Short text stays in
/// the editor; only a long-text preview needs a new string.
pub fn editor_preview(text: &Rope) -> Option<String> {
    editor_needs_preview(text).then(|| editor_preview_prefix(text.chars()))
}

fn editor_preview_prefix(chars: impl Iterator<Item = char>) -> String {
    let mut preview = String::new();
    let mut lines = 1;
    for ch in chars.take(PREVIEW_CHARS) {
        if ch == '\n' {
            if lines == PREVIEW_LINES {
                break;
            }
            lines += 1;
        }
        preview.push(ch);
    }
    preview.truncate(preview.trim_end().len());
    preview
}

/// Russian noun form. Longer labels can use it without an intermediate String.
pub(super) fn count_form(count: usize, [one, few, many]: [&str; 3]) -> &str {
    match (count % 100, count % 10) {
        (11..=14, _) => many,
        (_, 1) => one,
        (_, 2..=4) => few,
        _ => many,
    }
}

pub(super) fn plural(count: usize, one: &str, few: &str, many: &str) -> String {
    let word = count_form(count, [one, few, many]);
    format!("{count} {word}")
}

/// Time elapsed since the last change, displayed when the hint opens.
pub fn relative_age(updated_at_ms: u64) -> String {
    let now_ms = u64::try_from(Utc::now().timestamp_millis()).unwrap_or_default();
    format_age(now_ms.saturating_sub(updated_at_ms) / 1_000)
}

fn format_age(seconds: u64) -> String {
    let (count, one, few, many) = match seconds {
        0..=59 => return "только что".to_owned(),
        60..=3_599 => (seconds / 60, "минуту", "минуты", "минут"),
        3_600..=86_399 => (seconds / 3_600, "час", "часа", "часов"),
        _ => (seconds / 86_400, "день", "дня", "дней"),
    };
    format!("{} назад", plural(count as usize, one, few, many))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn count_uses_the_last_two_digits() {
        assert_eq!(plural(0, "пакет", "пакета", "пакетов"), "0 пакетов");
        assert_eq!(plural(3, "пакет", "пакета", "пакетов"), "3 пакета");
        assert_eq!(plural(11, "пакет", "пакета", "пакетов"), "11 пакетов");
        assert_eq!(plural(101, "пакет", "пакета", "пакетов"), "101 пакет");
        assert_eq!(plural(114, "пакет", "пакета", "пакетов"), "114 пакетов");
    }

    #[test]
    fn session_age_uses_completed_units_and_russian_forms() {
        assert_eq!(format_age(59), "только что");
        assert_eq!(format_age(60), "1 минуту назад");
        assert_eq!(format_age(3_599), "59 минут назад");
        assert_eq!(format_age(3_600), "1 час назад");
        assert_eq!(format_age(7_200), "2 часа назад");
        assert_eq!(format_age(86_399), "23 часа назад");
        assert_eq!(format_age(86_400), "1 день назад");
        assert_eq!(format_age(3 * 86_400), "3 дня назад");
        assert_eq!(format_age(11 * 86_400), "11 дней назад");
    }

    #[test]
    fn clip_keeps_utf8_without_an_artificial_ellipsis() {
        assert_eq!(clip("hello", 10), "hello");
        assert_eq!(clip("héllo world", 5), "héllo");
        assert_eq!(clip("\nfirst\nsecond", 10), "first");
        assert_eq!(clip("\t\r\n　🦀е\u{301} x\nskip", 4), "🦀е\u{301} ");
        assert_eq!(clip("🦀е\u{301} \r\nskip", 4), "🦀е\u{301}");
        assert_eq!(clip("🦀е\u{301}\rx", 4), "🦀е\u{301}\r");
    }

    #[test]
    fn peek_block_keeps_the_first_lines() {
        assert_eq!(peek_block("a\nb\nc", 2, 100), "a\nb");
        assert_eq!(peek_block("abcdef\nz", 5, 3), "abc");
        assert_eq!(peek_block("ab\ncdef", 5, 4), "ab\nc");
    }

    #[test]
    fn clip_block_counts_hidden_lines() {
        assert_eq!(clip_block("a\nb\nc", 2, 100), "a\nb\nЕщё строк: 1");
        assert_eq!(clip_block("a\nb\n", 5, 100), "a\nb");
        assert_eq!(clip_block("abcdef", 5, 3), "abc\n… Текст обрезан");
        assert_eq!(
            clip_block("abcdef\nz", 5, 3),
            "abc\n… Текст обрезан · Ещё строк: 1"
        );
    }

    #[test]
    fn opening_long_tool_output_retains_the_previews_visible_prefix() {
        let source = format!("Output:\r\n{}", "я🦀".repeat(10_000));
        let preview = peek_block(&source, 12, 2_000);
        let expanded = clip_block(&source, 400, 40_000);
        assert!(preview.starts_with("Output:\nя🦀"));
        assert!(expanded.starts_with(&preview));
        let payload = expanded.strip_suffix("\n… Текст обрезан").unwrap();
        assert!(payload.len() <= 40_000);
        let byte_boundary = payload.len() + 1; // CRLF normalized in the payload.
        assert!(source.is_char_boundary(byte_boundary));
        assert_eq!(payload, source[..byte_boundary].replace("\r\n", "\n"));
    }

    #[test]
    fn partial_lines_are_not_counted_as_fully_hidden() {
        assert_eq!(
            clip_block("ab\n🦀z\ny\n", 5, 7),
            "ab\n🦀\n… Текст обрезан · Ещё строк: 1"
        );
        assert_eq!(clip_block("ab\n🦀z\ny\n", 5, 6), "ab\nЕщё строк: 2");
        assert_eq!(clip_block("ab\n🦀z\ny\n", 1, 7), "ab\nЕщё строк: 2");
    }

    #[test]
    fn values_at_the_preview_limits_stay_editable() {
        assert_eq!(editor_preview(&Rope::from("one\ntwo")), None);
        assert_eq!(
            editor_preview(&Rope::from(["line"; PREVIEW_LINES].join("\n").as_str())),
            None
        );
        assert_eq!(
            editor_preview(&Rope::from(["line"; PREVIEW_LINES + 1].join("\n").as_str())),
            Some(["line"; PREVIEW_LINES].join("\n"))
        );
        assert_eq!(
            editor_preview(&Rope::from("я".repeat(PREVIEW_CHARS).as_str())),
            None
        );
    }

    #[test]
    fn render_preview_stops_before_reading_the_hidden_tail() {
        let mut read = 0;
        let chars = std::iter::from_fn(|| {
            read += 1;
            assert!(read <= PREVIEW_CHARS, "read the hidden tail");
            Some('я')
        });
        assert!(
            editor_preview_prefix(chars)
                .chars()
                .eq(std::iter::repeat_n('я', PREVIEW_CHARS))
        );
        assert_eq!(read, PREVIEW_CHARS);
        let mut read = 0;
        let chars = std::iter::from_fn(|| {
            read += 1;
            assert!(read <= PREVIEW_LINES * 2, "read beyond the line preview");
            Some(if read % 2 == 0 { '\n' } else { 'x' })
        });
        assert_eq!(
            editor_preview_prefix(chars),
            ["x"; PREVIEW_LINES].join("\n")
        );
        assert_eq!(read, PREVIEW_LINES * 2);
    }
}
