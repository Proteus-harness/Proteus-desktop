// Адаптировано из Zed: crates/agent_ui/src/conversation_view/thread_view.rs
// (thinking block disclosure, with the shared Proteus row motion).
use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::*;
use gpui_kit::*;

use super::{Chat, replies::Part, reveal_key, row_id};
use crate::transcript::Entry;
use crate::ui::kit::Pressable as _;
use crate::ui::motion::{Spinner, chevron, reveal};
use crate::ui::prefs;

impl Chat {
    pub(super) fn render_reasoning(
        &self,
        entry: &Entry,
        expanded: bool,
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
        let header = h_flex()
            .gap_2()
            .child(icon)
            .child("Рассуждения")
            .children(self.projection.mark(entry));
        self.disclosure(key, header, expanded, cx, || {
            body.unwrap_or_else(|| Part::Plain(entry.text.clone()))
        })
    }

    pub(super) fn render_summary(
        &self,
        key: u64,
        title: &str,
        summary: &str,
        expanded: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let header = h_flex()
            .gap_2()
            .child(Icon::new(Lucide::Archive).xsmall().tone(IconTone::Muted))
            .child(title.to_owned());
        // Treat generated summaries as selectable text, never as commands or markup.
        self.disclosure(key, header, expanded, cx, || Part::Plain(summary.into()))
    }

    fn disclosure(
        &self,
        key: u64,
        header: Div,
        expanded: bool,
        cx: &mut Context<Self>,
        body: impl FnOnce() -> Part,
    ) -> AnyElement {
        let muted = cx.theme().chat_secondary_foreground;
        let header = header
            .id(row_id("reasoning", key))
            .text_sm()
            .text_color(muted)
            .chat_disclosure(cx)
            .child(chevron(
                row_id("reasoning-chevron", key),
                expanded,
                muted,
                cx,
            ))
            .on_click(cx.listener(move |this, _, _, cx| this.toggle_expanded(key, cx)));
        // The shared reveal does not construct the full text while collapsed.
        let details = reveal(reveal_key(cx.entity_id(), key), expanded, cx, || {
            div()
                .w_full()
                .pl_3()
                .pt_1()
                .font_family(prefs::chat_font(cx))
                .text_size(prefs::chat_text(cx))
                .text_color(muted)
                .child(body().element(key))
                .into_any_element()
        });
        v_flex()
            .w_full()
            .child(header)
            .children(details)
            .into_any_element()
    }
}
