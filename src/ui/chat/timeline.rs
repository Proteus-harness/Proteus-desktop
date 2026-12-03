//! A gutter for jumping between the turns already in the chat's viewport data.

use std::ops::Range;

use gpui_kit::base::{Button, Placement};
use gpui_kit::component::{ActiveTheme as _, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{Chat, scroller::ChatScroller};
use crate::transcript::{Entry, Role};
use crate::ui::{
    format, prefs,
    tip::{Tip as _, TooltipAnchor},
};

const MARK_HEIGHT: f32 = 12.;
const TOP_INSET: f32 = 16.;
const MAX_MARKS: usize = 64;

pub(super) struct Timeline {
    chat: WeakEntity<Chat>,
    scroller: Entity<ChatScroller>,
    built_for: Option<u64>,
    height: Option<Pixels>,
    active: Range<usize>,
    marks: Vec<Mark>,
}

struct Mark {
    row: usize,
    key: u64,
}

impl Timeline {
    pub(super) fn new(chat: WeakEntity<Chat>, scroller: Entity<ChatScroller>) -> Self {
        Self {
            chat,
            scroller,
            built_for: None,
            height: None,
            active: 0..0,
            marks: Vec::new(),
        }
    }

    pub(super) fn viewport_changed(&self, cx: &App) -> bool {
        let scroller = self.scroller.read(cx);
        let (height, revision) = scroller.timeline_position();
        self.built_for != Some(revision)
            || self.height != height
            || self.marks.len() >= 2
                && self.active != visible_marks(&self.marks, scroller.visible_rows())
    }

    fn update(&mut self, revision: u64, entries: &[Entry]) {
        if self.built_for == Some(revision) {
            return;
        }
        self.built_for = Some(revision);
        self.marks.clear();
        self.marks.extend(
            entries
                .iter()
                .enumerate()
                .filter(|(_, entry)| entry.role == Role::User)
                .map(|(row, entry)| Mark {
                    row,
                    key: entry.key,
                }),
        );
    }
}

impl Render for Timeline {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(chat) = self.chat.upgrade() else {
            return Empty.into_any_element();
        };
        let scroller = self.scroller.read(cx);
        let (height, revision) = scroller.timeline_position();
        let visible = scroller.visible_rows();
        self.update(revision, chat.read(cx).display_transcript().entries());
        self.height = height;
        self.active = visible_marks(&self.marks, visible);

        let room = prefs::unscaled(height.unwrap_or(window.viewport_size().height), window)
            - TOP_INSET * 2.;
        let capacity = ((room / MARK_HEIGHT) as usize).min(MAX_MARKS);
        if capacity.min(self.marks.len()) < 2 {
            return Empty.into_any_element();
        }

        v_flex()
            .absolute()
            .left_1()
            .top(prefs::scaled(TOP_INSET))
            .bottom(prefs::scaled(TOP_INSET))
            .w_4()
            .justify_center()
            .overflow_hidden()
            .children(
                display_marks(self.marks.len(), capacity, self.active.clone()).map(|turn| {
                    marker(
                        &self.chat,
                        self.marks[turn].key,
                        turn,
                        self.active.contains(&turn),
                        cx,
                    )
                }),
            )
            .into_any_element()
    }
}

fn visible_marks(marks: &[Mark], rows: Range<usize>) -> Range<usize> {
    if rows.is_empty() {
        return 0..0;
    }
    // The first visible row may be the reply to a prompt above the viewport.
    let first = marks
        .partition_point(|mark| mark.row <= rows.start)
        .saturating_sub(1);
    let end = marks.partition_point(|mark| mark.row < rows.end);
    first..end
}

fn display_marks(
    count: usize,
    capacity: usize,
    active: Range<usize>,
) -> impl Iterator<Item = usize> {
    let slots = count.min(capacity);
    let visible = active.len().min(slots);
    let free = slots - visible;
    let before = active.start;
    let after = count - active.end;

    // Show visible turns individually and distribute the leftover marks
    // between turns above and below the viewport.
    let above = if before == 0 || free == 0 {
        0
    } else if after == 0 {
        free
    } else {
        let proportional = (free * before + (before + after) / 2) / (before + after);
        if free > 1 {
            proportional.clamp(1, free - 1)
        } else {
            proportional
        }
    };
    let below = free - above;
    (0..above)
        .map(move |i| sample(i, above, before))
        .chain((0..visible).map(move |i| active.start + sample(i, visible, active.len())))
        .chain((0..below).map(move |i| count - 1 - sample(below - 1 - i, below, after)))
}

fn sample(index: usize, slots: usize, count: usize) -> usize {
    index * (count - 1) / (slots - 1).max(1)
}

fn marker(chat: &WeakEntity<Chat>, key: u64, ordinal: usize, active: bool, cx: &App) -> Button {
    let anchor = TooltipAnchor::default().with_placement(Placement::Right);
    let theme = cx.theme();
    let hover = theme.muted_foreground;
    let mark_color = if active {
        if theme.mode.is_dark() {
            white()
        } else {
            theme.foreground
        }
    } else {
        theme.muted_foreground.opacity(0.6)
    };
    let preview_chat = chat.clone();
    let click_chat = chat.clone();
    Button::new(ElementId::NamedInteger("chat-turn".into(), key))
        .accessibility_label(format!("К сообщению пользователя {}", ordinal + 1))
        .w_full()
        .h(prefs::scaled(MARK_HEIGHT))
        .flex_none()
        .group("chat-timeline-mark")
        .cursor_pointer()
        .child(
            div()
                .w(prefs::scaled(6.))
                .h(prefs::scaled(2.))
                .bg(mark_color)
                .when(!active, |line| {
                    line.group_hover("chat-timeline-mark", move |style| style.bg(hover))
                }),
        )
        .tip_anchor(anchor.clone())
        .tip_element_at(anchor, move |_, cx| preview(&preview_chat, key, cx))
        .on_click(move |_, _, cx| {
            cx.stop_propagation();
            let _ = click_chat.update(cx, |chat, cx| {
                let Some(row) = chat.row_of(key) else {
                    return;
                };
                let ordinal = if chat.codex.is_none() {
                    chat.history
                        .range(&chat.session.transcript)
                        .map(|range| range.start + row)
                } else {
                    None
                };
                chat.scroller
                    .update(cx, |scroll, cx| scroll.jump_to_loaded_row(row, ordinal, cx));
            });
        })
}

fn preview(chat: &WeakEntity<Chat>, key: u64, cx: &App) -> Div {
    let content = chat
        .read_with(cx, |chat, _| {
            let row = chat.row_of(key)?;
            let entries = chat.display_transcript().entries();
            let prompt = format::peek_block(&entries[row].text, 2, 112);
            let reply = entries[row + 1..]
                .iter()
                .take_while(|entry| entry.role != Role::User)
                .filter(|entry| entry.role == Role::Assistant)
                .find_map(|entry| {
                    let text = format::peek_block(&entry.text, 3, 224);
                    (!text.is_empty()).then_some(text)
                });
            Some((prompt, reply))
        })
        .ok()
        .flatten();
    let Some((prompt, reply)) = content else {
        return div();
    };
    div().max_w(rems(20.)).text_xs().child(
        v_flex()
            .gap_1()
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(if prompt.is_empty() {
                        "Сообщение пользователя".to_owned()
                    } else {
                        prompt
                    }),
            )
            .children(
                reply.map(|reply| div().text_color(cx.theme().muted_foreground).child(reply)),
            ),
    )
}

#[cfg(test)]
mod tests {
    use super::{Mark, display_marks, sample, visible_marks};

    #[test]
    fn all_visible_turns_light_even_when_the_first_prompt_is_above_the_view() {
        let marks = [2, 7, 11, 17].map(|row| Mark {
            row,
            key: row as u64,
        });
        assert_eq!(visible_marks(&marks, 6..15), 0..3);
        assert_eq!(visible_marks(&marks, 7..11), 1..2);
        assert_eq!(visible_marks(&marks, 1..2), 0..0);
        assert_eq!(visible_marks(&marks, 20..21), 3..4);
    }

    #[test]
    fn crowded_timeline_keeps_both_ends_and_never_duplicates_a_turn() {
        for marks in 2..=64 {
            for count in marks..=marks + 100 {
                let selected: Vec<_> = (0..marks)
                    .map(|index| sample(index, marks, count))
                    .collect();
                assert_eq!(selected[0], 0);
                assert_eq!(selected[marks - 1], count - 1);
                assert!(selected.windows(2).all(|pair| pair[0] < pair[1]));
            }
        }
    }

    #[test]
    fn crowded_timeline_reserves_one_mark_per_visible_turn() {
        for active in [0..3, 17..20, 83..86, 97..100] {
            let shown: Vec<_> = display_marks(100, 16, active.clone()).collect();
            assert_eq!(shown.len(), 16);
            assert_eq!(shown.first(), Some(&0));
            assert_eq!(shown.last(), Some(&99));
            assert!(shown.windows(2).all(|pair| pair[0] < pair[1]));
            assert_eq!(shown.into_iter().filter(|i| active.contains(i)).count(), 3);
        }
    }
}
