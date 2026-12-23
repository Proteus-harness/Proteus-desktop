//! Parse only the source sides painted by the unified diff, once per file.
//! Colors use the same tree-sitter registry and theme as native code editors.
use crate::diff::{File, Kind};
use gpui_kit::base::input::Rope;
use gpui_kit::component::ActiveTheme;
use gpui_kit::component::highlighter::{HighlightTheme, SyntaxHighlighter};
use gpui_kit::{App, EntityId, HighlightStyle, SharedString, Task};
use std::{borrow::Cow, ops::Range};
use std::{cell::OnceCell, rc::Rc, sync::Arc};

type Span = (Range<usize>, HighlightStyle);

/// A file side owns one span buffer; line endings index borrowed slices for paint.
struct Side {
    ends: Vec<usize>,
    // The same handful of colors is used for thousands of tokens. Keep one
    // copy of each full style and resolve only rows being painted.
    palette: Vec<HighlightStyle>,
    spans: Box<[(Range<usize>, usize)]>,
}

impl Side {
    fn line(&self, index: usize) -> impl Iterator<Item = Span> + '_ {
        let start = if index == 0 { 0 } else { self.ends[index - 1] };
        self.spans[start..self.ends[index]]
            .iter()
            .map(|(range, style)| (range.clone(), self.palette[*style]))
    }
}

/// Rows retained by GPUI can share this file's colors. Construction happens
/// only after the file intersects the content mask, never during measurement.
pub(super) type Cached = Rc<Cache>;

#[derive(Default)]
pub(super) struct Cache {
    pub(super) ready: OnceCell<Syntax>,
    pending: OnceCell<Task<()>>,
}

impl Cache {
    pub(super) fn started(&self) -> bool {
        self.ready.get().is_some() || self.pending.get().is_some()
    }

    pub(super) fn visible(
        self: &Rc<Self>,
        file: &Arc<File>,
        view: EntityId,
        cx: &mut App,
    ) -> &Syntax {
        if file.patch.as_str().len() < 32 * 1024 && file.lines.len() < 512 {
            return self
                .ready
                .get_or_init(|| Syntax::new(file, &cx.theme().highlight_theme));
        }
        // Never block prepaint on large files. The row contents, selection,
        // gutter and geometry are identical before the colors arrive.
        static PLAIN: Syntax = Syntax {
            before: None,
            after: None,
        };
        self.pending.get_or_init(|| {
            let entry = Rc::downgrade(self);
            let file = Arc::downgrade(file);
            let theme = cx.theme().highlight_theme.clone();
            cx.spawn(async move |cx| {
                let result = cx
                    .background_executor()
                    .spawn(async move {
                        #[cfg(not(target_family = "wasm"))]
                        let _permit = SyntaxHighlighter::large_preview_permit().await;
                        file.upgrade().map(|file| Syntax::new(&file, &theme))
                    })
                    .await;
                // Replacing the file, the theme or the language registry swaps
                // the slot. A late result cannot populate the new slot.
                if let (Some(entry), Some(syntax)) = (entry.upgrade(), result) {
                    let _ = entry.ready.set(syntax);
                    cx.update(|cx| cx.notify(view));
                }
            })
        });
        self.ready.get().unwrap_or(&PLAIN)
    }
}

pub(super) struct Syntax {
    before: Option<Side>,
    after: Option<Side>,
}

impl Syntax {
    pub fn new(file: &File, theme: &HighlightTheme) -> Self {
        // Unified rows use the old side only for deletions. Context is
        // painted from the new side, even in a hunk with no additions.
        let after = file.added > 0 || file.lines.iter().any(|line| line.kind == Kind::Context);
        Self {
            before: (file.removed > 0)
                .then(|| side(file, true, theme))
                .flatten(),
            after: after.then(|| side(file, false, theme)).flatten(),
        }
    }
    pub fn line(&self, index: usize, old: bool) -> impl Iterator<Item = Span> + '_ {
        let side = if old { &self.before } else { &self.after };
        side.iter().flat_map(move |side| side.line(index))
    }
}

fn language(path: &str) -> Cow<'_, str> {
    let name = path.rsplit('/').next().unwrap_or(path);
    let suffix = match name {
        "Cargo.lock" | "Pipfile" => return Cow::Borrowed("toml"),
        "Makefile" | "Dockerfile" | ".bashrc" | ".zshrc" | ".profile" => {
            return Cow::Borrowed("bash");
        }
        _ => match name.rsplit_once('.') {
            Some((_, suffix)) => suffix,
            None => return Cow::Borrowed("text"),
        },
    };
    let suffix = if suffix.bytes().any(|byte| byte.is_ascii_uppercase()) {
        Cow::Owned(suffix.to_ascii_lowercase())
    } else {
        Cow::Borrowed(suffix)
    };
    match suffix.as_ref() {
        "js" | "jsx" | "mjs" | "cjs" => Cow::Borrowed("javascript"),
        "rs" => Cow::Borrowed("rust"),
        "py" | "pyi" => Cow::Borrowed("python"),
        "sh" | "zsh" => Cow::Borrowed("bash"),
        "md" | "mdx" => Cow::Borrowed("markdown"),
        "yml" => Cow::Borrowed("yaml"),
        "jsonc" => Cow::Borrowed("json"),
        "ts" | "mts" | "cts" => Cow::Borrowed("typescript"),
        "h" | "hpp" | "cc" | "cxx" | "hh" => Cow::Borrowed("cpp"),
        "htm" => Cow::Borrowed("html"),
        _ => suffix,
    }
}

const TAB_SPACES: &str = "    ";

/// Both shaped widths and selectable rows use the same visible text.
pub(super) fn expand_tabs(line: &str) -> Cow<'_, str> {
    if line.as_bytes().contains(&b'\t') {
        Cow::Owned(line.replace('\t', TAB_SPACES))
    } else {
        Cow::Borrowed(line)
    }
}

fn append_expanded(source: &mut String, line: &str) {
    let mut parts = line.split('\t');
    source.push_str(parts.next().unwrap_or_default());
    for part in parts {
        source.push_str(TAB_SPACES);
        source.push_str(part);
    }
}

fn side(file: &File, old: bool, theme: &HighlightTheme) -> Option<Side> {
    let mut source = String::new();
    let mut ranges = vec![None; file.lines.len()];
    for row in file.syntax_rows() {
        let Some((index, line)) = row else {
            source.push('\n');
            continue;
        };
        if line.kind == Kind::Note
            || (old && line.kind == Kind::Added)
            || (!old && line.kind == Kind::Removed)
        {
            continue;
        }
        let start = source.len();
        append_expanded(&mut source, &line.text);
        ranges[index] = Some(start..source.len());
        source.push('\n');
    }
    let path = if old {
        file.old_path.as_deref().unwrap_or(&file.path)
    } else {
        &file.path
    };
    let mut highlighter = SyntaxHighlighter::new(&language(path));
    highlighter.update(None, &Rope::from_str(&source), None);
    project_styles(ranges, highlighter.styles(&(0..source.len()), theme))
}

fn project_styles(ranges: Vec<Option<Range<usize>>>, mut styles: Vec<Span>) -> Option<Side> {
    // StyledText supplies the inherited style in gaps. A resolved default
    // style has the same effect, so there is no reason to retain it per row.
    styles.retain(|(_, style)| *style != HighlightStyle::default());
    if styles.is_empty() {
        return None;
    }
    let mut ends = Vec::with_capacity(ranges.len());
    let mut spans = Vec::new();
    let mut palette = Vec::new();
    let mut ids = std::collections::HashMap::new();
    // Both sequences are ordered; do not rescan every token for every line.
    let mut at = 0;
    for range in ranges {
        let Some(range) = range else {
            ends.push(spans.len());
            continue;
        };
        while at < styles.len() && styles[at].0.end <= range.start {
            at += 1;
        }
        for (span, style) in &styles[at..] {
            if span.start >= range.end {
                break;
            }
            let start = span.start.max(range.start) - range.start;
            let end = span.end.min(range.end) - range.start;
            if start < end {
                let id = *ids.entry(*style).or_insert_with(|| {
                    palette.push(*style);
                    palette.len() - 1
                });
                spans.push((start..end, id));
            }
        }
        ends.push(spans.len());
    }
    (!spans.is_empty()).then(|| Side {
        ends,
        palette,
        spans: spans.into_boxed_slice(),
    })
}

pub(super) fn code(
    id: gpui_kit::ElementId,
    text: SharedString,
    highlights: impl Iterator<Item = Span>,
) -> gpui_kit::Div {
    use gpui_kit::base::SelectableText;
    use gpui_kit::*;
    // The native selection run owns hit testing and copy. The transparent
    // foreground allows the styled text above it to retain syntax colors.
    div()
        .relative()
        .child(
            SelectableText::new(id, text.clone()).text_style(TextStyleRefinement {
                color: Some(transparent_black()),
                ..Default::default()
            }),
        )
        .child(
            div()
                .absolute()
                .top_0()
                .left_0()
                .child(StyledText::new(text).with_highlights(highlights)),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn diff_language_preserves_aliases_and_unknown_suffixes() {
        for (path, expected) in [
            ("src/main.Rs", "rust"),
            ("dir.with.dot/Cargo.lock", "toml"),
            ("dir.with.dot/Makefile", "bash"),
            ("doc/Readme", "text"),
            ("plot.ÄBC", "Äbc"),
            (".lower", "lower"),
            ("file.", ""),
        ] {
            assert_eq!(language(path), expected);
        }
    }

    #[test]
    fn visible_text_and_highlighter_agree_on_tabs_and_unicode() {
        for raw in ["", "    e\u{301}🦀", "\tначало\tтекст", "a\t\t🦀\t", "\t"] {
            let mut highlighter = String::new();
            append_expanded(&mut highlighter, raw);
            assert_eq!(expand_tabs(raw), highlighter);
            assert_eq!(
                matches!(expand_tabs(raw), Cow::Borrowed(_)),
                !raw.contains('\t')
            );
        }
    }

    #[test]
    fn unified_syntax_keeps_context_after_a_deletion_but_skips_unused_sides() {
        let theme = HighlightTheme::default_dark();
        for (body, expected) in [
            ("@@ -0,0 +1 @@\n+let a = 1;\n", (false, true)),
            ("@@ -1 +0,0 @@\n-let a = 1;\n", (true, false)),
            ("@@ -1,2 +1 @@\n-let a = 1;\n let b = 2;\n", (true, true)),
            ("@@ -1 +1,2 @@\n let b = 2;\n+let a = 1;\n", (false, true)),
            ("", (false, false)),
        ] {
            let patch = format!("diff --git a/a.rs b/a.rs\n{body}");
            let file = &crate::diff::parse(&patch, &[])[0];
            let syntax = Syntax::new(file, &theme);
            assert_eq!((syntax.before.is_some(), syntax.after.is_some()), expected);
            for (index, line) in file.lines.iter().enumerate() {
                if line.kind == Kind::Note {
                    continue;
                }
                let old = line.kind == Kind::Removed;
                let direct = side(file, old, &theme);
                assert!(
                    syntax
                        .line(index, old)
                        .eq(direct.iter().flat_map(|side| side.line(index)))
                );
            }
        }
    }

    #[test]
    fn default_highlight_spans_leave_no_cached_rows_without_overrides() {
        let plain = [(0..11, HighlightStyle::default())];
        let rows = [Some(0..5), Some(6..11)];
        assert!(project_styles(rows.to_vec(), plain.to_vec()).is_none());

        let marked = HighlightStyle {
            font_weight: Some(gpui_kit::FontWeight::BOLD),
            ..HighlightStyle::default()
        };
        let mixed = vec![(0..2, HighlightStyle::default()), (2..8, marked)];
        let projected = project_styles(rows.to_vec(), mixed).unwrap();
        assert!(projected.line(0).eq([(2..5, marked)]));
        assert!(projected.line(1).eq([(0..2, marked)]));
    }

    #[test]
    fn replacement_highlights_keep_each_source_side_and_utf8_byte_ranges() {
        let files = crate::diff::parse(
            "diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n@@ -1 +1 @@\n-let old = \"раньше\";\n+let new = \"теперь\";\n",
            &[],
        );
        let syntax = Syntax::new(&files[0], &HighlightTheme::default_dark());
        for (index, old) in [(0, true), (1, false)] {
            let line = &files[0].lines[index].text;
            let highlights: Vec<_> = syntax.line(index, old).collect();
            assert!(highlights.iter().any(|(_, s)| s.color.is_some()));
            assert!(
                highlights
                    .iter()
                    .all(|(r, _)| line.is_char_boundary(r.start)
                        && line.is_char_boundary(r.end)
                        && r.end <= line.len())
            );
            assert!(syntax.line(index, !old).next().is_none());
        }
    }
}
