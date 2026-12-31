// Адаптировано из Zed: crates/markdown/src/markdown.rs (plain code text),
// crates/agent_ui/src/conversation_view/thread_view.rs (bounded disclosure).
//! Prose fences share tool output's selectable, naturally wrapping body.
//! The existing fence shell owns the only surface and full-source copy button.

use std::cell::{OnceCell, RefCell};
use std::sync::{Arc, Weak};

use super::{code_block, code_geometry::Width, fields::Code, view::DeclarativeView};
use crate::ui::kit::Pressable as _;
use crate::ui::{fade, format, kit, motion};

use gpui_kit::component::{ActiveTheme as _, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

const PEEK_LINES: usize = 12;
const PEEK_BYTES: usize = 2_000;
const FULL_LINES: usize = 400;
const FULL_BYTES: usize = 40_000;

// Short visible sources keep the original native string. Large fences share
// the accepted node's complete source; only the bounded preview is formatted.
#[derive(Clone)]
enum PlainSource {
    Short(SharedString),
    Long(Arc<String>),
}
impl PlainSource {
    fn new(source: &Arc<String>) -> Self {
        if source.len() <= PEEK_BYTES {
            Self::Short(SharedString::from(source.as_str()))
        } else {
            Self::Long(Arc::clone(source))
        }
    }
    fn as_str(&self) -> &str {
        match self {
            Self::Short(source) => source.as_str(),
            Self::Long(source) => source.as_str(),
        }
    }
    fn copy(&self) -> SharedString {
        match self {
            Self::Short(source) => source.clone(),
            Self::Long(source) => SharedString::from(source.as_str()),
        }
    }
    fn adopt(&mut self, source: &Arc<String>) -> bool {
        if matches!(self, Self::Long(current) if Arc::ptr_eq(current, source)) {
            return false;
        }
        let changed = self.as_str() != source.as_str();
        if changed || matches!(self, Self::Long(_)) {
            *self = Self::new(source);
        }
        changed
    }
}
pub(super) struct Plain {
    source: PlainSource,
    // The full endpoint always uses the same limits; count its hidden tail
    // once for this source, not on every open or animating redraw.
    remaining_lines: OnceCell<usize>,
    // The width cache already owns the presented text while it is mounted.
    // Keep only a weak pointer to its outer owner, not to the string's
    // allocation, so an offscreen fence cannot retain another preview.
    expanded_preview: RefCell<Weak<SharedString>>,
    open: bool,
}

impl Plain {
    pub(super) fn new(source: &Arc<String>) -> Self {
        Self {
            source: PlainSource::new(source),
            remaining_lines: OnceCell::new(),
            expanded_preview: RefCell::new(Weak::new()),
            open: false,
        }
    }

    pub(super) fn set_source(&mut self, source: &Arc<String>) {
        if self.source.adopt(source) {
            self.remaining_lines.take();
            *self.expanded_preview.get_mut() = Weak::new();
        }
    }

    fn full_preview(&self) -> String {
        format::clip_block_counting(self.source.as_str(), FULL_LINES, FULL_BYTES, |tail| {
            *self.remaining_lines.get_or_init(|| tail.count())
        })
    }

    fn expanded_text(&self) -> Arc<SharedString> {
        let mut cached = self.expanded_preview.borrow_mut();
        if let Some(preview) = cached.upgrade() {
            return preview;
        }
        let preview = Arc::new(self.full_preview().into());
        *cached = Arc::downgrade(&preview);
        preview
    }

    fn shown_text(
        &self,
        expanded: bool,
        collapsed: impl FnOnce() -> SharedString,
    ) -> (SharedString, Width) {
        if expanded {
            let preview = self.expanded_text();
            (preview.as_ref().clone(), Width::SharedSource(preview))
        } else {
            *self.expanded_preview.borrow_mut() = Weak::new();
            let preview = collapsed();
            (preview.clone(), Width::Source(preview))
        }
    }

    pub(super) fn render(
        &self,
        id: &str,
        language: &str,
        cx: &Context<DeclarativeView>,
    ) -> AnyElement {
        let source = self.source.as_str();
        let (prefix, long) = bounded_prefix(source, PEEK_LINES, PEEK_BYTES);
        let preview_text = || {
            let prefix = prefix.trim_end();
            if prefix.len() == source.len() {
                self.source.copy()
            } else {
                SharedString::from(prefix)
            }
        };
        let key: SharedString = format!("plain-code-{}-{id}", cx.entity_id()).into();
        // At rest a collapsed fence does not build, shape, or copy its tail.
        // During closing only the bounded full endpoint stays mounted.
        let expanded = long && (self.open || motion::moving(&key, self.open, cx));
        let (shown, width) = self.shown_text(expanded, &preview_text);
        let body = |text: SharedString, progress| {
            // Reuse the tool body's typography without a second frame,
            // padding, editor, wheel handler, or private scroll container.
            kit::code_surface(cx)
                .p_0()
                .min_w_0()
                .text_size(cx.theme().mono_font_size)
                .line_height(relative(1.5))
                .child(motion::OpeningPage {
                    id: ElementId::Name(format!("plain-code-text-{id}").into()),
                    text,
                    progress,
                    paint_order: true,
                })
        };
        let disclosure = long.then(|| {
            let toggle_id = id.to_owned();
            let toggle_key = key.clone();
            h_flex()
                .id(ElementId::Name(key.clone()))
                .w_full()
                .flex_none()
                .gap_1()
                .text_xs()
                .disclosure(cx)
                .child(motion::chevron(
                    ElementId::Name(key.clone()),
                    self.open,
                    cx.theme().muted_foreground,
                    cx,
                ))
                .child(fade::faded(if self.open {
                    "Свернуть"
                } else {
                    "Показать больше"
                }))
                .on_click(cx.listener(move |view, _, _, cx| {
                    cx.stop_propagation();
                    if let Some(Code::Plain(plain)) = view.fields.codes.get_mut(&toggle_id) {
                        cx.emit(super::view::WillResize);
                        plain.open = !plain.open;
                        motion::toggled_in(cx.entity_id(), toggle_key.clone(), plain.open, cx);
                        cx.notify();
                    }
                }))
                .into_any_element()
        });
        let content = if long {
            let preview = |text| {
                div()
                    .relative()
                    .w_full()
                    .min_w_0()
                    .overflow_hidden()
                    .child(body(text, None))
                    .child(
                        fade::bottom(cx.theme().muted, crate::ui::prefs::scaled(56.))
                            .max_h(relative(1.)),
                    )
            };
            if expanded {
                motion::preview_page(
                    key.clone(),
                    self.open,
                    cx,
                    || preview(preview_text()),
                    |progress| body(shown.clone(), progress),
                )
            } else {
                preview(shown.clone()).into_any_element()
            }
        } else {
            body(shown.clone(), None).into_any_element()
        };
        // Keep the exact painted source alive until an actual copy. Large hidden
        // text is converted to the native clipboard string only on demand.
        let copy_source = self.source.clone();
        code_block::shell(
            SharedString::from(format!("code-copy-{id}")),
            language,
            move |_, _| copy_source.copy(),
            None,
            content,
            cx,
        )
        // Measuring a closed fence must also avoid shaping the hidden source.
        .fit(width)
        .when_some(disclosure, |shell, disclosure| {
            shell.disclosure(disclosure, "Показать больше")
        })
        .into_any_element()
    }
}

/// Return a borrowed UTF-8 prefix without scanning even one overlong hidden
/// line. A final LF terminates its row and does not create another display row.
fn bounded_prefix(text: &str, max_lines: usize, max_bytes: usize) -> (&str, bool) {
    let mut lines = 1;
    for (i, byte) in text.bytes().take(max_bytes.saturating_add(1)).enumerate() {
        if i == max_bytes {
            return (&text[..text.floor_char_boundary(i)], true);
        }
        if byte == b'\n' {
            if lines == max_lines && i + 1 < text.len() {
                return (&text[..i], true);
            }
            lines += 1;
        }
    }
    (text, false)
}

#[cfg(test)]
mod tests {
    use super::{PEEK_BYTES, PEEK_LINES, Plain, PlainSource, bounded_prefix};
    use std::sync::Arc;

    #[test]
    fn full_preview_counts_once_and_recounts_only_for_new_source() {
        let mut first = Arc::new("abc  🦀\r\n".repeat(500));
        let mut block = Plain::new(&first);
        assert_eq!(block.remaining_lines.get(), None);
        assert!(block.full_preview().ends_with("Ещё строк: 100"));
        assert_eq!(block.remaining_lines.get(), Some(&99));

        block.set_source(&first);
        assert_eq!(block.remaining_lines.get(), Some(&99));
        Arc::make_mut(&mut first).push_str("последняя строка");
        block.set_source(&first);
        assert_eq!(block.remaining_lines.get(), None);
        assert!(block.full_preview().ends_with("Ещё строк: 101"));

        block.set_source(&Arc::new("short\r\nblock\n".into()));
        assert_eq!(block.full_preview(), "short\nblock");
        assert_eq!(block.remaining_lines.get(), None);
    }

    #[test]
    fn expanded_preview_shares_normalized_text_without_retaining_offscreen_bytes() {
        use super::Width;
        use gpui_kit::SharedString;

        let source = Arc::new(("row 🦀 ".repeat(32) + "\r\n").repeat(500));
        let mut block = Plain::new(&source);
        let expected = block.full_preview();
        let (shown, width) = block.shown_text(true, || unreachable!());
        let Width::SharedSource(owner) = width else {
            panic!("expanded width must keep the presentation owner");
        };
        assert_eq!(shown.as_ref(), expected);
        assert_eq!(block.source.as_str(), source.as_str());
        // The element and keyed width cache own the same presentation.
        let (again, width) = block.shown_text(true, || unreachable!());
        let Width::SharedSource(again_owner) = width else { unreachable!() };
        assert!(Arc::ptr_eq(&owner, &again_owner));
        assert_eq!(shown.as_ptr(), again.as_ptr());

        block.set_source(&source);
        assert!(Arc::ptr_eq(&owner, &block.expanded_text()));
        let count = *block.remaining_lines.get().unwrap();
        // A width state released offscreen drops the outer owner; the
        // fence may remain open without retaining its normalized preview.
        drop(owner);
        drop(again_owner);
        assert!(block.expanded_preview.borrow().upgrade().is_none());
        let reopened = block.expanded_text();
        assert_eq!(reopened.as_ref().as_ref(), expected);
        assert_ne!(shown.as_ptr(), reopened.as_ptr());

        let (collapsed, width) = block.shown_text(false, || SharedString::from("peek"));
        assert_eq!(collapsed.as_ref(), "peek");
        assert!(matches!(width, Width::Source(_)));
        assert!(block.expanded_preview.borrow().upgrade().is_none());
        assert_eq!(block.remaining_lines.get(), Some(&count));

        let changed = Arc::new("new row\n".repeat(600));
        block.set_source(&changed);
        assert!(block.expanded_preview.borrow().upgrade().is_none());
        assert!(block.remaining_lines.get().is_none());
        assert_eq!(block.source.as_str(), changed.as_str());
        let replacement = block.expanded_text();
        assert_eq!(replacement.as_ref().as_ref(), block.full_preview());
        assert_ne!(replacement.as_ref().as_ref(), shown.as_ref());
    }

    #[test]
    fn preview_omits_only_the_final_cursor_row_and_preserves_full_copy_source() {
        let source = ["row"; PEEK_LINES].join("\n") + "\n";
        assert_eq!(
            bounded_prefix(&source, PEEK_LINES, PEEK_BYTES),
            (source.as_str(), false)
        );
        let long = source.clone() + "last row\n";
        let (prefix, clipped) = bounded_prefix(&long, PEEK_LINES, PEEK_BYTES);
        assert!(clipped);
        assert_eq!(prefix.lines().count(), PEEK_LINES);
        let plain = Plain::new(&Arc::new(long.clone()));
        assert_eq!(plain.source.as_str(), long.as_str());
    }

    #[test]
    fn preview_bounds_multibyte_and_very_long_single_lines() {
        for source in ["я".repeat(1_000_000), "🚀".repeat(500_000)] {
            let (prefix, clipped) = bounded_prefix(&source, PEEK_LINES, 1_999);
            assert!(clipped);
            assert!(prefix.len() <= 1_999);
            assert!(source.is_char_boundary(prefix.len()));
            assert_eq!(prefix.as_ptr(), source.as_ptr());
        }
        assert!(!bounded_prefix(&"a".repeat(PEEK_BYTES), PEEK_LINES, PEEK_BYTES).1);
        assert!(bounded_prefix(&"a".repeat(PEEK_BYTES + 1), PEEK_LINES, PEEK_BYTES).1);
    }

    #[test]
    fn retained_snapshot_edits_keep_disclosure_and_complete_source() {
        let mut plain = Plain::new(&Arc::new("before".into()));
        plain.open = true;
        plain.set_source(&Arc::new("after\n\n".into()));
        assert!(plain.open);
        assert_eq!(plain.source.as_str(), "after\n\n");
        // SharedString may inline short values; use a heap-backed snapshot
        // when checking that an unchanged update keeps its shared allocation.
        let long = Arc::new("after".repeat(100) + "\n\n");
        plain.set_source(&long);
        let snapshot = plain.source.clone();
        plain.set_source(&long);
        assert!(plain.open);
        assert_eq!(plain.source.as_str(), long.as_str());
        assert_eq!(plain.source.as_str().as_ptr(), snapshot.as_str().as_ptr());
    }

    #[test]
    fn large_accepted_source_adopts_equal_revision_and_preserves_stale_copy() {
        let source = Arc::new("row 🦀\r\n".repeat(3000));
        let mut plain = Plain::new(&source);
        assert!(matches!(&plain.source, PlainSource::Long(current) if Arc::ptr_eq(current, &source)));
        let old_copy = plain.source.clone();
        let first = plain.expanded_text();
        let count = *plain.remaining_lines.get().unwrap();
        plain.open = true;
        let equal = Arc::new(source.as_str().to_owned());
        plain.set_source(&equal);
        assert!(matches!(&plain.source, PlainSource::Long(current) if Arc::ptr_eq(current, &equal)));
        assert!(Arc::ptr_eq(&first, &plain.expanded_text()));
        assert_eq!(plain.remaining_lines.get(), Some(&count));
        assert!(plain.open);
        let changed = Arc::new("replacement\r\n".repeat(3000));
        plain.set_source(&changed);
        assert_eq!(old_copy.copy().as_str(), source.as_str());
        assert_eq!(plain.source.copy().as_str(), changed.as_str());
        assert!(plain.remaining_lines.get().is_none());
        assert!(plain.expanded_preview.borrow().upgrade().is_none());
        assert!(plain.open);
    }
}
