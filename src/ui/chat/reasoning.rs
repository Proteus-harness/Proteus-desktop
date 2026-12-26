// Адаптировано из Zed: crates/agent_ui/src/conversation_view/thread_view.rs
// (thinking block disclosure, with the shared Proteus row motion).
use gpui_kit::assets::IconName as Lucide;
use gpui_kit::base::SelectableText;
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{Chat, replies::Part, reveal_key, row_id};
use crate::transcript::Entry;
use crate::ui::kit::{self, Pressable as _};
use crate::ui::motion::{Spinner, chevron, reveal};
use crate::ui::prefs;

// Keep all headings of a public summary in a single selectable text run.
// Substantive Markdown still uses the existing paged disclosure.
fn summary_text(text: &str, streaming: bool) -> Option<String> {
    if text.len() > 1024 {
        return None;
    }
    let text = text.trim();
    let mut summary = String::new();
    let mut parts = text
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .enumerate()
        .peekable();
    while let Some((i, line)) = parts.next() {
        // OpenAI can split either delimiter between deltas. Only the last
        // paragraph may still be incomplete.
        let partial = streaming && parts.peek().is_none();
        if partial && matches!(line, "*" | "**") {
            break;
        }
        let label = if let Some(title) = line.strip_prefix("**") {
            let title = match title.strip_suffix("**") {
                Some(title) => title,
                None if partial => title.strip_suffix('*').unwrap_or(title),
                None => return None,
            };
            if title.contains("**") {
                return None;
            }
            title.trim()
        } else if line == text && !line.contains(['#', '*', '`', '>', '[']) {
            line
        } else {
            return None;
        };
        if label.is_empty() || label.chars().count() > 120 || i == 4 {
            return None;
        }
        if i != 0 {
            summary.push('\n');
        }
        summary.push_str(label);
    }
    (streaming || !summary.is_empty()).then_some(summary)
}

impl Chat {
    pub(super) fn render_reasoning(
        &self,
        entry: &Entry,
        expanded: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let key = entry.key;
        let mark = self.projection.mark(entry);
        let row = v_flex()
            .w_full()
            .when(mark.is_some(), super::projection::dim);
        let active = entry.streaming && self.session.connected && self.session.running();
        let icon = if active {
            Spinner::new().xsmall().into_any_element()
        } else {
            Icon::new(Lucide::Brain)
                .xsmall()
                .tone(IconTone::Muted)
                .into_any_element()
        };
        if let Some(summary) = summary_text(&entry.text, entry.streaming) {
            if summary.is_empty() && !active {
                return Empty.into_any_element();
            }
            return row
                .child(
                    h_flex()
                        .debug_selector(|| "chat-summary-line".into())
                        .items_start()
                        .min_w_0()
                        .gap_2()
                        .text_sm()
                        .text_color(cx.theme().chat_secondary_foreground)
                        .child(h_flex().flex_none().h_5().child(icon))
                        .child(
                            div()
                                .min_w_0()
                                .child(SelectableText::new(row_id("summary-text", key), summary)),
                        )
                        .children(mark),
                )
                .into_any_element();
        }
        let body = self.replies.rendered(key);
        let header = h_flex()
            .gap_2()
            .child(icon)
            .child("Рассуждения")
            .children(mark);
        row.child(
            disclosure_header(key, header, expanded, cx)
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

#[cfg(test)]
mod tests {
    use super::summary_text;

    #[test]
    fn public_headings_share_one_text_run_through_streaming_and_completion() {
        let message = "**First**\n\n**Second**";
        for end in 0..=message.len() {
            let text = summary_text(&message[..end], true).expect("no disclosure during streaming");
            assert!("First\nSecond".starts_with(&text));
        }
        assert_eq!(
            summary_text(message, false).as_deref(),
            Some("First\nSecond")
        );
        assert_eq!(
            summary_text("**First**\r\n\r\n**Second*", true).as_deref(),
            Some("First\nSecond")
        );
        assert_eq!(
            summary_text("Проверяю сборку", false).as_deref(),
            Some("Проверяю сборку")
        );
    }

    #[test]
    fn prose_and_rich_bodies_keep_the_original_disclosure() {
        for body in [
            "**Title**\n\nDetails",
            "**one** and **two**",
            "```rust\ncode\n```",
            "**open",
            &"x".repeat(2048),
        ] {
            assert!(summary_text(body, false).is_none());
        }
    }
}
