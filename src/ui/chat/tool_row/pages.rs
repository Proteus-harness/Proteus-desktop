//! A disclosed block shapes only one bounded slice, even after reading to EOF.
use super::{AppTranscriptTool, Arc, FULL_CHARS, FULL_LINES};
use std::sync::Weak;

#[derive(Default)]
pub(in crate::ui::chat) struct Pages {
    owner: Weak<AppTranscriptTool>,
    starts: Vec<usize>,
}

impl Pages {
    pub(super) fn current(&self, tool: &Arc<AppTranscriptTool>) -> (usize, usize) {
        if self.owner.as_ptr() != Arc::as_ptr(tool) {
            return (0, 0);
        }
        (
            self.starts.len(),
            self.starts.last().copied().unwrap_or_default(),
        )
    }
    pub(super) fn turn(&mut self, tool: &Arc<AppTranscriptTool>, next: Option<usize>) {
        if self.owner.as_ptr() != Arc::as_ptr(tool) {
            self.starts.clear();
            self.owner = Arc::downgrade(tool);
        }
        if let Some(start) = next {
            self.starts.push(start);
        } else {
            self.starts.pop();
        }
    }
}

/// Split after a newline if possible. Even a single very long UTF-8 line
/// advances; a CRLF ending never straddles two consecutive slices.
pub(super) fn end(text: &str, start: usize) -> usize {
    let rest = &text[start..];
    let limit = rest.floor_char_boundary(FULL_CHARS);
    let mut ends = memchr::memchr_iter(b'\n', &rest.as_bytes()[..limit]);
    for i in 1..=FULL_LINES {
        let Some(at) = ends.next() else {
            break;
        };
        if i == FULL_LINES {
            return start + at + 1;
        }
    }
    if limit == rest.len() {
        return text.len();
    }
    let offset = memchr::memrchr(b'\n', &rest.as_bytes()[..limit]).map_or_else(
        || limit - usize::from(rest.as_bytes()[limit - 1..].starts_with(b"\r\n")),
        |at| at + 1,
    );
    start + offset
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pages_cover_all_lines_and_utf8_without_synthetic_output() {
        let text = "row\n".repeat(540);
        let first = end(&text, 0);
        assert_eq!(text[first..].lines().count(), 140);
        assert_eq!(end(&text, first), text.len());
        let long = "я".repeat(19999) + "😀" + &"X".repeat(39995) + "\r\nend";
        let mut at = 0;
        while at < long.len() {
            let next = end(&long, at);
            assert!(next > at && next - at <= FULL_CHARS);
            assert!(long.is_char_boundary(next));
            assert!(!long[at..next].ends_with('\r'));
            at = next;
        }
    }
}
