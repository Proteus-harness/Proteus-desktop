// Адаптировано из Zed: crates/agent_ui/src/conversation_view/thread_view.rs
// (thinking block disclosure, with the shared Proteus row motion).
use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{Chat, replies::Part, reveal_key, row_id};
use crate::transcript::Entry;
use crate::ui::kit::{self, Pressable as _};
use crate::ui::motion::{Spinner, chevron, reveal};
use crate::ui::prefs;

impl Chat {
    pub(super) fn render_reasoning(
        &self,
        entry: &Entry,
        expanded: bool,
        status_line: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let key = entry.key;
        let body = self.replies.rendered(key);
        let connected = self.session.connected && self.session.running();
        let active = entry.streaming && connected;
        let icon = if active {
            Spinner::new().xsmall().into_any_element()
        } else {
            Icon::new(Lucide::Brain)
                .xsmall()
                .tone(IconTone::Muted)
                .into_any_element()
        };
        let mark = self.projection.mark(entry);
        let row = v_flex()
            .w_full()
            .when(mark.is_some(), super::projection::dim);
        let header = h_flex()
            .gap_2()
            .child(icon)
            .child("Рассуждения")
            .children(mark);
        row.child(
            disclosure_header(key, header, expanded, cx)
                .when(status_line, |row| row.h_6())
                .debug_selector(|| "chat-reasoning-header".into()),
        )
        .children(details(
            key,
            expanded,
            cx.theme().chat_secondary_foreground,
            cx,
            || body.unwrap_or_else(|| Part::Plain(entry.text.clone())),
        ))
        .into_any_element()
    }

    pub(super) fn render_summary(
        &self,
        key: u64,
        title: &str,
        summary: &str,
        expanded: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let action = if expanded {
            "Скрыть сводку"
        } else {
            "Показать сводку"
        };
        let header = h_flex()
            .debug_selector(|| "chat-compaction".into())
            .min_w_0()
            .gap_2()
            .child(Icon::new(Lucide::Archive).xsmall().tone(IconTone::Muted))
            .child(div().min_w_0().truncate().child(title.to_owned()))
            .child(
                div()
                    .flex_none()
                    .text_color(cx.theme().foreground)
                    .child(action),
            );
        let chat = cx.entity().downgrade();
        let controls = h_flex()
            .gap_1()
            .child(disclosure_header(key, header, expanded, cx))
            .child(
                div()
                    .flex_none()
                    .debug_selector(|| "chat-compaction-copy".into())
                    .child(kit::copy_button(
                        row_id("copy-summary", key),
                        "Копировать сводку",
                        move |cx| {
                            chat.read_with(cx, |chat, _| {
                                let row = chat.row_of(key)?;
                                let notice =
                                    chat.display_transcript().entries()[row].compaction()?;
                                notice.summary.map(str::to_owned)
                            })
                            .ok()
                            .flatten()
                        },
                    )),
            );
        // Treat generated summaries as selectable text, never as commands or markup.
        v_flex()
            .w_full()
            .child(controls)
            .children(details(key, expanded, cx.theme().foreground, cx, || {
                Part::Plain(summary.into())
            }))
            .into_any_element()
    }
}

fn disclosure_header(
    key: u64,
    header: Div,
    expanded: bool,
    cx: &mut Context<Chat>,
) -> Stateful<Div> {
    header
        .id(row_id("reasoning", key))
        .text_sm()
        .chat_disclosure(cx)
        .child(chevron(
            row_id("reasoning-chevron", key),
            expanded,
            cx.theme().chat_secondary_foreground,
            cx,
        ))
        .on_click(cx.listener(move |this, _, _, cx| this.toggle_expanded(key, cx)))
}

fn details(
    key: u64,
    expanded: bool,
    color: Hsla,
    cx: &Context<Chat>,
    body: impl FnOnce() -> Part,
) -> Option<AnyElement> {
    // The shared reveal does not construct the full text while collapsed.
    reveal(reveal_key(cx.entity_id(), key), expanded, cx, || {
        div()
            .w_full()
            .pl_3()
            .pt_1()
            .font_family(prefs::chat_font(cx))
            .text_size(prefs::chat_text(cx))
            .text_color(color)
            .child(body().element(key))
            .into_any_element()
    })
}
