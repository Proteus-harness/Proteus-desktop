//! Only the visible slice is shaped and sent to a content renderer. Transcript
//! identity, search, turn copy and the original source stay at message scope.

use super::{Chat, Entry, Part, Role, row_id};
use crate::ui::kit::{self, ButtonLabel as _, Hint as _};
use gpui_kit::component::*;
use gpui_kit::*;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use unicode_segmentation::GraphemeCursor;

const INLINE_BYTES: usize = 32 * 1024;
const PAGE_BYTES: usize = 8 * 1024;

pub(super) fn needed(entry: &Entry) -> bool {
    entry.text.len() > INLINE_BYTES && entry.role != Role::System
}

// Compute both ends from the same absolute landmarks. Prefer a nearby line
// break, but bound work and layout even for a single multi-megabyte line.
fn slice(text: &str, index: usize) -> &str {
    let boundary = |page: usize| {
        let at = page * PAGE_BYTES;
        if at == 0 || at >= text.len() {
            return at.min(text.len());
        }
        let end = text.floor_char_boundary(at);
        let start = text.ceil_char_boundary(at - PAGE_BYTES / 8);
        if let Some(newline) = text[start..end].rfind('\n') {
            start + newline + 1
        } else {
            // Back up over a split emoji, combining sequence or CRLF. A
            // pathological cluster can itself exceed the lookbehind budget;
            // in that case still guarantee progress on a UTF-8 boundary.
            let after = text.ceil_char_boundary(at + 1);
            GraphemeCursor::new(after, text.len(), true)
                .prev_boundary(&text[start..], start)
                .ok()
                .flatten()
                .unwrap_or(end)
        }
    };
    &text[boundary(index)..boundary(index + 1)]
}

// Copy buttons may outlive both a text update and a remounted page.
fn source_revision() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

pub(super) struct Page {
    owner: WeakEntity<Chat>,
    pub(super) role: Role,
    full: Arc<str>,
    source_revision: u64,
    pub(super) source: Arc<str>,
    index: usize,
    // Reading mode is independent of a transient completion. A reader who
    // did not move off the tail follows it if new bytes arrive again.
    follow: bool,
}

impl Page {
    pub(super) fn new(entry: &Entry, owner: WeakEntity<Chat>) -> Self {
        let index = if entry.streaming {
            entry.text.len().div_ceil(PAGE_BYTES) - 1
        } else {
            0
        };
        Self {
            owner,
            role: entry.role,
            full: entry.text.clone(),
            source_revision: source_revision(),
            source: slice(&entry.text, index).into(),
            index,
            follow: entry.streaming,
        }
    }

    /// Moving to another page needs a fresh surface, not an edit revision
    /// of the previous fragment. An actual delta within a page can reuse it.
    pub(super) fn refresh(&mut self, entry: &Entry) -> bool {
        let last = entry.text.len().div_ceil(PAGE_BYTES) - 1;
        let index = if self.follow {
            last
        } else {
            self.index.min(last)
        };
        if Arc::ptr_eq(&self.full, &entry.text) {
            return false;
        }
        self.full = entry.text.clone();
        self.source_revision = source_revision();
        let source = slice(&self.full, index);
        if self.source.as_ref() != source {
            self.source = source.into();
        }
        std::mem::replace(&mut self.index, index) != index
    }

    pub(super) fn part(&self, key: u64, body: Part) -> Part {
        Part::Paged(Box::new(Paged {
            owner: self.owner.clone(),
            key,
            index: self.index,
            source_revision: self.source_revision,
            count: self.full.len().div_ceil(PAGE_BYTES),
            body,
        }))
    }
}

impl Chat {
    /// Resolve against the current displayed row on activation. A retired
    /// toolbar must neither pin an old body nor clear the clipboard.
    fn copy_paged_reply(&self, key: u64, revision: u64) -> Option<String> {
        let page = self.replies.pages.get(&key)?;
        if page.source_revision != revision {
            return None;
        }
        let row = self.row_of(key)?;
        let entry = self.display_transcript().entries().get(row)?;
        (entry.role == page.role && Arc::ptr_eq(&entry.text, &page.full))
            .then(|| entry.text.to_string())
    }

    fn turn_reply_page(&mut self, key: u64, from: usize, to: usize, cx: &mut Context<Self>) {
        let Some(row) = self.row_of(key) else { return };
        let Some(page) = self.replies.pages.get_mut(&key) else {
            return;
        };
        if from != page.index || from == to || to >= page.full.len().div_ceil(PAGE_BYTES) {
            return;
        }
        page.index = to;
        page.follow = false;
        page.source = slice(&page.full, to).into();
        if let Some(reply) = self.replies.mounted.remove(&key) {
            App::notify(cx, reply.view.entity_id());
        }
        self.scroller.update(cx, |scroller, cx| {
            scroller.toggled(row..row + 1, false, cx);
            scroller.jump_to_loaded_row(row, None, cx);
        });
        cx.notify();
    }
}

#[derive(Clone, IntoElement)]
pub(in crate::ui::chat) struct Paged {
    owner: WeakEntity<Chat>,
    key: u64,
    index: usize,
    source_revision: u64,
    count: usize,
    body: Part,
}

impl RenderOnce for Paged {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let Self {
            owner,
            key,
            index,
            source_revision,
            count,
            body,
        } = self;
        let controls = |id| {
            let button = |name, hint: &'static str, target| {
                let owner = owner.clone();
                kit::button(row_id(name, key))
                    .quiet(cx)
                    .xsmall()
                    .accessibility_label(hint)
                    .hint(hint, cx)
                    .disabled(target == index || target >= count)
                    .on_click(move |_, _, cx| {
                        cx.stop_propagation();
                        let _ = owner
                            .update(cx, |chat, cx| chat.turn_reply_page(key, index, target, cx));
                    })
            };
            let copy_owner = owner.clone();
            h_flex()
                .id(row_id(id, key))
                .gap_1()
                .text_xs()
                .font_family(cx.theme().font_family.clone())
                .text_color(cx.theme().chat_secondary_foreground)
                .child(button("first", "Первая страница", 0).label("1"))
                .child(
                    button("previous", "Предыдущая страница", index.saturating_sub(1))
                        .icon(IconName::ChevronLeft),
                )
                .child(format!("Страница {} из {count}", index + 1))
                .child(button("next", "Следующая страница", index + 1).icon(IconName::ChevronRight))
                .child(button("last", "Последняя страница", count - 1).label(count.to_string()))
                .child(kit::copy_button(
                    row_id("copy-message", key),
                    "Копировать сообщение целиком",
                    move |cx| {
                        copy_owner
                            .read_with(cx, |chat, _| chat.copy_paged_reply(key, source_revision))
                            .ok()
                            .flatten()
                    },
                ))
        };
        v_flex()
            .min_w_0()
            .gap_1()
            .child(controls("reply-pages-top"))
            .child(
                div()
                    .id(row_id("reply-page", key))
                    .child(div().id(index).child(body.element(key))),
            )
            .child(controls("reply-pages-bottom"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn page_break_backs_up_to_the_start_of_a_grapheme() {
        for cluster in ["е\u{308}", "👩🏽‍💻", "🇦🇲", "\r\n"] {
            for split in 1..cluster.len() {
                let prefix = "a".repeat(PAGE_BYTES - split);
                let text = format!("{prefix}{cluster}end");
                assert_eq!(slice(&text, 0), prefix);
                assert!(slice(&text, 1).starts_with(cluster));
            }
        }
    }

    #[::core::prelude::v1::test]
    fn adjacent_pages_reconstruct_unicode_and_line_endings_exactly() {
        for text in [
            "x".repeat(540_672),
            format!(
                "{}\r\n{}",
                "a".repeat(PAGE_BYTES - 1),
                "界".repeat(PAGE_BYTES)
            ),
            "Ж🎨字".repeat(PAGE_BYTES),
            "\nПример\r\n".repeat(PAGE_BYTES),
            "я".repeat(INLINE_BYTES / 2 + 1),
        ] {
            let mut rebuilt = String::new();
            for index in 0..text.len().div_ceil(PAGE_BYTES) {
                let part = slice(&text, index);
                assert!(!part.is_empty() && part.len() <= PAGE_BYTES + PAGE_BYTES / 8);
                assert!(!part.ends_with('\r'));
                rebuilt.push_str(part);
            }
            assert_eq!(rebuilt, text);
        }
    }

    #[::core::prelude::v1::test]
    fn a_rendered_page_does_not_own_the_complete_reply() {
        let entry = Entry {
            key: 42,
            role: Role::Assistant,
            text: "x".repeat(INLINE_BYTES + PAGE_BYTES + 1).into(),
            message_id: None,
            images: vec![],
            tool: None,
            subagent: None,
            turn_metrics: None,
            streaming: false,
            time: None,
        };
        let page = Page::new(&entry, WeakEntity::new_invalid());
        let owners = Arc::strong_count(&entry.text);
        let Part::Paged(rendered) = page.part(entry.key, Part::Plain(page.source.clone())) else {
            panic!("expected paged reply");
        };
        assert_eq!(rendered.count, 6);
        assert_eq!(rendered.source_revision, page.source_revision);
        assert_eq!(Arc::strong_count(&entry.text), owners);
    }

    #[::core::prelude::v1::test]
    fn resuming_a_paged_stream_preserves_the_readers_follow_choice() {
        for follow in [true, false] {
            let mut entry = Entry {
                key: 42,
                role: Role::Assistant,
                text: "x".repeat(INLINE_BYTES + 1).into(),
                message_id: None,
                images: Vec::new(),
                tool: None,
                subagent: None,
                turn_metrics: None,
                streaming: true,
                time: None,
            };
            let mut page = Page::new(&entry, WeakEntity::new_invalid());
            if !follow {
                page.follow = false;
                page.index = 1;
                page.source = slice(&page.full, 1).into();
            }
            let previous_index = page.index;
            let previous_source = page.source.clone();

            entry.streaming = false;
            assert!(!page.refresh(&entry));
            assert!(Arc::ptr_eq(&previous_source, &page.source));

            entry.streaming = true;
            entry.text = format!("{}{}end", entry.text, "y".repeat(PAGE_BYTES - 1)).into();
            assert_eq!(page.refresh(&entry), follow);
            if follow {
                assert_eq!(page.index, previous_index + 1);
                assert_eq!(page.source.as_ref(), "end");
            } else {
                assert_eq!(page.index, previous_index);
                assert!(Arc::ptr_eq(&previous_source, &page.source));
            }
        }
    }

    #[::core::prelude::v1::test]
    fn stream_follows_tail_until_navigation_and_retains_unchanged_fragments() {
        let mut entry = Entry {
            key: 42,
            role: Role::Assistant,
            text: "x".repeat(INLINE_BYTES).into(),
            message_id: None,
            images: vec![],
            tool: None,
            subagent: None,
            turn_metrics: None,
            streaming: true,
            time: None,
        };
        assert!(!needed(&entry));
        entry.text = format!("{}尾", entry.text).into();
        assert!(needed(&entry));
        let mut page = Page::new(&entry, WeakEntity::new_invalid());
        assert_eq!(&*page.source, "尾");
        entry.text = format!("{}{}🎨", entry.text, "y".repeat(PAGE_BYTES - 3)).into();
        assert!(page.refresh(&entry));
        assert_eq!(&*page.source, "🎨");

        page.follow = false;
        page.index = 1;
        page.source = slice(&page.full, 1).into();
        let previous = page.source.clone();
        entry.text = format!("{}new tail", entry.text).into();
        assert!(!page.refresh(&entry));
        assert!(Arc::ptr_eq(&previous, &page.source));
        assert!(Arc::ptr_eq(&entry.text, &page.full));
    }
}
