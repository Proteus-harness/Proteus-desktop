//! Parse only the source sides painted by the unified diff, once per file.
//! Colors use the same tree-sitter registry and theme as native code editors.
use crate::diff::{File, Kind};
use gpui_kit::base::input::RopeBuilder;
use gpui_kit::component::ActiveTheme;
use gpui_kit::component::highlighter::{HighlightTheme, SyntaxHighlighter};
use gpui_kit::{App, EntityId, HighlightStyle, SharedString, Task};
use std::{borrow::Cow, ops::Range};
use std::{cell::OnceCell, rc::Rc, sync::Arc};

type Span = (Range<usize>, HighlightStyle);

/// Diff offsets are ordinary UTF-8 byte positions, not native pointers.
enum PaintSpans {
    Compact(Vec<(Range<u32>, u32)>),
    Wide(Vec<(Range<usize>, usize)>),
}

impl PaintSpans {
    fn new(ranges: &[Range<usize>], palette_limit: usize) -> Self {
        // Direction-independent byte ranges and palette IDs fit in most diffs.
        // Leave enormous files on native-width indices rather than truncating.
        if palette_limit <= u32::MAX as usize
            && ranges.iter().all(|row| row.len() <= u32::MAX as usize)
        {
            Self::Compact(Vec::new())
        } else {
            Self::Wide(Vec::new())
        }
    }

    fn push(&mut self, range: Range<usize>, style: usize) {
        match self {
            Self::Compact(spans) => {
                spans.push((range.start as u32..range.end as u32, style as u32))
            }
            Self::Wide(spans) => spans.push((range, style)),
        }
    }

    fn len(&self) -> usize {
        match self {
            Self::Compact(spans) => spans.len(),
            Self::Wide(spans) => spans.len(),
        }
    }

    fn finish(mut self) -> Self {
        match &mut self {
            Self::Compact(spans) => spans.shrink_to_fit(),
            Self::Wide(spans) => spans.shrink_to_fit(),
        }
        self
    }

    fn row(&self, indices: Range<usize>) -> impl Iterator<Item = (Range<usize>, usize)> + '_ {
        let (compact, wide) = match self {
            Self::Compact(spans) => (&spans[indices], &[][..]),
            Self::Wide(spans) => (&[][..], &spans[indices]),
        };
        compact
            .iter()
            .map(|(range, style)| (range.start as usize..range.end as usize, *style as usize))
            .chain(wide.iter().map(|(range, style)| (range.clone(), *style)))
    }
}

/// A file side owns one span buffer; line endings index borrowed slices for paint.
struct Side {
    ends: Vec<usize>,
    // A sparse old side indexes only deletion rows. Both arrays use the
    // same order; absent unified rows draw from the new side or have no color.
    rows: Option<Vec<usize>>,
    // The same handful of colors is used for thousands of tokens. Keep one
    // copy of each full style and resolve only rows being painted.
    palette: Vec<HighlightStyle>,
    spans: PaintSpans,
}

impl Side {
    fn line(&self, index: usize) -> impl Iterator<Item = Span> + '_ {
        let index = match &self.rows {
            Some(rows) => rows.binary_search(&index).ok(),
            None => Some(index),
        };
        let indices = index.map_or(0..0, |index| {
            let start = if index == 0 { 0 } else { self.ends[index - 1] };
            start..self.ends[index]
        });
        self.spans
            .row(indices)
            .map(|(range, style)| (range, self.palette[style]))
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

fn append_expanded(source: &mut RopeBuilder, line: &str) -> usize {
    let mut parts = line.split('\t');
    let first = parts.next().unwrap_or_default();
    source.append(first);
    let mut len = first.len();
    for part in parts {
        source.append(TAB_SPACES);
        source.append(part);
        len += TAB_SPACES.len() + part.len();
    }
    len
}

fn side(file: &File, old: bool, theme: &HighlightTheme) -> Option<Side> {
    // Build the parser's rope directly. Don't keep a second flat copy
    // of the source alive across the native parse and span projection.
    let mut source = RopeBuilder::new();
    let mut offset = 0;
    // The unified view never paints old context. Keep it in the parser input
    // for multiline tokens, but retain old color ranges only for deletions.
    // Sparse sides avoid allocating a range and an endpoint per unified row.
    let sparse = old && file.removed <= file.lines.len() / 4;
    let mut rows = sparse.then(|| Vec::with_capacity(file.removed));
    let mut ranges = if sparse {
        Vec::with_capacity(file.removed)
    } else {
        vec![0..0; file.lines.len()]
    };
    for row in file.syntax_rows() {
        let Some((index, line)) = row else {
            source.append("\n");
            offset += 1;
            continue;
        };
        if line.kind == Kind::Note
            || (old && line.kind == Kind::Added)
            || (!old && line.kind == Kind::Removed)
        {
            continue;
        }
        let start = offset;
        offset += append_expanded(&mut source, &line.text);
        if !old || line.kind == Kind::Removed {
            let range = start..offset;
            if let Some(rows) = &mut rows {
                rows.push(index);
                ranges.push(range);
            } else {
                ranges[index] = range;
            }
        }
        source.append("\n");
        offset += 1;
    }
    let path = if old {
        file.old_path.as_deref().unwrap_or(&file.path)
    } else {
        &file.path
    };
    let mut highlighter = SyntaxHighlighter::new(&language(path));
    let source = source.finish();
    debug_assert_eq!(offset, source.len());
    highlighter.update(None, &source, None);
    project_styles(ranges, highlighter.styles(&(0..source.len()), theme), rows)
}

fn project_styles(
    ranges: Vec<Range<usize>>,
    mut styles: Vec<Span>,
    rows: Option<Vec<usize>>,
) -> Option<Side> {
    // StyledText supplies the inherited style in gaps. A resolved default
    // style has the same effect, so there is no reason to retain it per row.
    styles.retain(|(_, style)| *style != HighlightStyle::default());
    if styles.is_empty() {
        return None;
    }
    // A byte of a non-default style can contribute to at most one row:
    // the source ranges do not overlap. Only index painted rows when even
    // this upper bound is small enough to beat a dense endpoint array.
    let budget = ranges.len() / 8;
    if rows.is_none()
        && ranges.len() >= 512
        && styles.len() <= budget
        && styles
            .iter()
            .try_fold(budget, |left, (span, _)| left.checked_sub(span.len()))
            .is_some()
    {
        project_style_rows::<true>(ranges, styles, Some(Vec::new()))
    } else {
        project_style_rows::<false>(ranges, styles, rows)
    }
}

fn project_style_rows<const SPARSE: bool>(
    ranges: Vec<Range<usize>>,
    styles: Vec<Span>,
    mut rows: Option<Vec<usize>>,
) -> Option<Side> {
    let mut ends = Vec::with_capacity(if SPARSE { 0 } else { ranges.len() });
    let mut spans = PaintSpans::new(&ranges, styles.len());
    let mut palette = Vec::new();
    let mut ids = std::collections::HashMap::new();
    // Both sequences are ordered; do not rescan every token for every line.
    let mut at = 0;
    for (index, range) in ranges.into_iter().enumerate() {
        if range.is_empty() {
            if !SPARSE {
                ends.push(spans.len());
            }
            continue;
        }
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
                spans.push(start..end, id);
            }
        }
        if !SPARSE || ends.last().copied().unwrap_or_default() != spans.len() {
            if SPARSE {
                rows.as_mut().unwrap().push(index);
            }
            ends.push(spans.len());
        }
    }
    (spans.len() != 0).then(|| Side {
        ends,
        rows,
        palette,
        spans: spans.finish(),
    })
}

pub(super) fn code(
    id: gpui_kit::ElementId,
    text: SharedString,
    mut highlights: impl Iterator<Item = Span>,
) -> gpui_kit::AnyElement {
    use gpui_kit::IntoElement as _;
    if let Some(first) = highlights.next() {
        // Highlight runs can change font metrics, not just color. Preserve the
        // independent selection layout for every highlighted line.
        return overlay(id, text, std::iter::once(first).chain(highlights)).into_any_element();
    }
    PlainCode { id, text }.into_any_element()
}

#[derive(gpui_kit::IntoElement)]
struct PlainCode {
    id: gpui_kit::ElementId,
    text: SharedString,
}

impl gpui_kit::RenderOnce for PlainCode {
    fn render(self, window: &mut gpui_kit::Window, _: &mut App) -> impl gpui_kit::IntoElement {
        use gpui_kit::base::SelectableText;
        use gpui_kit::*;
        // Resolve the inherited style at layout, not when constructing the row.
        // The old overlay duplicates decorations, and overflow/alignment can
        // make an absolute child differ from the selection's normal flow.
        let style = window.text_style();
        let shared = style.background_color.is_none()
            && style.underline.is_none()
            && style.strikethrough.is_none()
            && style.text_align == TextAlign::Left
            && style.white_space == WhiteSpace::Nowrap
            && style.text_overflow.is_none()
            && style.line_clamp.is_none()
            && !self.text.contains('\n')
            && {
                // A transparent text run still paints color glyphs. Consult the
                // actual font layout, rather than guessing from codepoints. This
                // cached line uses the same font run as the painting element.
                let layout = window.text_system().layout_line(
                    self.text.clone(),
                    style.font_size.to_pixels(window.rem_size()),
                    &[style.to_run(self.text.len())],
                    None,
                );
                !layout
                    .runs
                    .iter()
                    .flat_map(|run| run.glyphs.iter())
                    .any(|glyph| glyph.is_emoji)
            };
        if shared {
            div()
                .relative()
                .child(SelectableText::new(self.id, self.text))
        } else {
            overlay(self.id, self.text, std::iter::empty())
        }
    }
}

fn overlay(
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
            let mut highlighter = RopeBuilder::new();
            let len = append_expanded(&mut highlighter, raw);
            let parsed = highlighter.finish();
            assert_eq!(len, parsed.len());
            assert_eq!(expand_tabs(raw), parsed.to_string());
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
    fn sparse_deletion_colors_do_not_retain_old_context_but_use_it_to_parse() {
        let files = crate::diff::parse(
            "diff --git a/lib.rs b/lib.rs\n--- a/lib.rs\n+++ b/lib.rs\n@@ -1,7 +1,7 @@\n /* context\n-старое значение\n+новое значение\n  продолжение\n */\n const A: u8 = 1;\n const B: u8 = 2;\n const C: u8 = 3;\n",
            &[],
        );
        let file = &files[0];
        let syntax = Syntax::new(file, &HighlightTheme::default_dark());
        let old = syntax.before.as_ref().unwrap();
        assert_eq!(old.rows.as_deref(), Some(&[1][..]));
        assert_eq!(old.ends.len(), 1);
        assert!(old.line(0).next().is_none());
        assert!(old.line(4).next().is_none());
        // Without the old opening comment, this text would not have a
        // highlight covering the entire deleted line.
        assert!(
            old.line(1)
                .any(|(span, _)| span == (0..file.lines[1].text.len()))
        );
        assert!(syntax.line(0, false).next().is_some());
        assert!(syntax.line(2, false).next().is_some());
    }

    #[test]
    fn default_highlight_spans_leave_no_cached_rows_without_overrides() {
        let plain = [(0..11, HighlightStyle::default())];
        let rows = [0..5, 5..5, 0..0, 6..11];
        assert!(project_styles(rows.to_vec(), plain.to_vec(), None).is_none());

        let marked = HighlightStyle {
            font_weight: Some(gpui_kit::FontWeight::BOLD),
            ..HighlightStyle::default()
        };
        let mixed = vec![(0..2, HighlightStyle::default()), (2..8, marked)];
        let projected = project_styles(rows.to_vec(), mixed, None).unwrap();
        assert!(projected.line(0).eq([(2..5, marked)]));
        assert_eq!(projected.line(1).next(), None);
        assert_eq!(projected.line(2).next(), None);
        assert!(projected.line(3).eq([(0..2, marked)]));
    }

    #[test]
    fn sparse_style_index_preserves_painted_unified_rows() {
        let marked = HighlightStyle {
            font_weight: Some(gpui_kit::FontWeight::BOLD),
            ..HighlightStyle::default()
        };
        let mut ranges: Vec<_> = (0..1_024).map(|i| 8 * i..8 * i + 6).collect();
        ranges[26] = 0..0;
        let styles = vec![(8 * 13 + 3..8 * 13 + 6, marked), (8 * 24 + 4..8 * 28 + 2, marked)];
        let dense = project_style_rows::<false>(ranges.clone(), styles.clone(), None).unwrap();
        let sparse = project_styles(ranges, styles, None).unwrap();
        assert_eq!(sparse.rows.as_deref(), Some(&[13, 24, 25, 27, 28][..]));
        for i in 0..1_024 {
            assert!(sparse.line(i).eq(dense.line(i)), "row {i}");
        }
    }

    #[test]
    fn projected_spans_preserve_row_relative_offsets_after_a_large_prefix() {
        let marked = HighlightStyle {
            font_weight: Some(gpui_kit::FontWeight::BOLD),
            ..HighlightStyle::default()
        };
        // Absolute source offsets are not stored, only offsets within a row.
        let start = (u32::MAX as usize).saturating_add(64).min(usize::MAX - 100);
        let side = project_styles(
            vec![0..0, start..start + 22, start + 23..start + 30],
            vec![(start + 15..start + 27, marked)],
            None,
        )
        .unwrap();
        assert!(matches!(side.spans, PaintSpans::Compact(_)));
        assert_eq!(side.line(0).next(), None);
        assert!(side.line(1).eq([(15..22, marked)]));
        assert!(side.line(2).eq([(0..4, marked)]));
    }

    #[cfg(target_pointer_width = "64")]
    #[test]
    fn a_line_beyond_compact_range_preserves_exact_wide_highlights() {
        let marked = HighlightStyle {
            font_weight: Some(gpui_kit::FontWeight::BOLD),
            ..HighlightStyle::default()
        };
        let start = u32::MAX as usize + 1;
        let side =
            project_styles(vec![0..start + 16], vec![(start + 1..start + 9, marked)], None).unwrap();
        assert!(matches!(side.spans, PaintSpans::Wide(_)));
        assert!(side.line(0).eq([(start + 1..start + 9, marked)]));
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
