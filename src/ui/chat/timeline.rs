//! A gutter for jumping between the turns already in the chat's viewport data.

use gpui_kit::base::{Button, Placement};
use gpui_kit::component::{ActiveTheme as _, v_flex};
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

#[derive(Default)]
pub(super) struct Timeline {
    built_for: Option<(u64, usize)>,
    marks: Vec<Mark>,
}

struct Mark {
    row: usize,
    key: u64,
    turn: usize,
}

impl Timeline {
    pub(super) fn render(
        &mut self,
        chat: &Entity<Chat>,
        scroller: &ChatScroller,
        window: &Window,
        cx: &App,
    ) -> Option<AnyElement> {
        let (height, top, revision) = scroller.timeline_position();
        let height = height.unwrap_or(window.viewport_size().height);
        let room = prefs::unscaled(height, window) - TOP_INSET * 2.;
        let capacity = ((room / MARK_HEIGHT) as usize).min(MAX_MARKS);
        self.update(
            revision,
            capacity,
            chat.read(cx).display_transcript().entries(),
        );
        if self.marks.is_empty() {
            return None;
        }

        // Highlight the sampled region containing the first visible row.
        let active = self
            .marks
            .partition_point(|mark| mark.row <= top)
            .saturating_sub(1);
        let weak = chat.downgrade();
        Some(
            v_flex()
                .absolute()
                .left_1()
                .top(prefs::scaled(TOP_INSET))
                .bottom(prefs::scaled(TOP_INSET))
                .w_4()
                .overflow_hidden()
                .children(
                    self.marks.iter().enumerate().map(|(index, mark)| {
                        marker(&weak, mark.key, mark.turn, index == active, cx)
                    }),
                )
                .into_any_element(),
        )
    }

    fn update(&mut self, revision: u64, capacity: usize, entries: &[Entry]) {
        if self.built_for == Some((revision, capacity)) {
            return;
        }
        self.built_for = Some((revision, capacity));
        self.marks.clear();
        if capacity < 2 {
            return;
        }
        let mut turns = entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| entry.role == Role::User);
        let count = turns.clone().count();
        let marks = count.min(capacity);
        if marks < 2 {
            return;
        }

        let mut next = 0;
        self.marks.extend((0..marks).filter_map(|index| {
            let turn = sample(index, marks, count);
            let (row, entry) = turns.nth(turn - next)?;
            next = turn + 1;
            Some(Mark {
                row,
                key: entry.key,
                turn,
            })
        }));
    }
}

// Preserve both ends if the gutter is too short to show a mark for each turn.
fn sample(index: usize, marks: usize, count: usize) -> usize {
    index * (count - 1) / (marks - 1)
}

fn marker(chat: &WeakEntity<Chat>, key: u64, ordinal: usize, active: bool, cx: &App) -> Button {
    let anchor = TooltipAnchor::default().with_placement(Placement::Right);
    let theme = cx.theme();
    let hover = theme.list_hover;
    let mark_color = if active {
        theme.foreground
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
        .rounded(theme.radius)
        .cursor_pointer()
        .hover(move |style| style.bg(hover))
        .focus(move |style| style.bg(hover))
        .child(
            div()
                .rounded_full()
                .w(prefs::scaled(if active { 10. } else { 6. }))
                .h(prefs::scaled(if active { 3. } else { 2. }))
                .bg(mark_color),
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
    use super::sample;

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
}
