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

// A public summary item can contain several heading-only paragraphs. Show
// them as labels, not as one more disclosure. Keep substantive Markdown in
// the existing paged renderer; do not flatten it or scan a long body.
fn summary_lines(text: &str, streaming: bool) -> Option<Vec<&str>> {
    if text.len() > 1024 {
        return None;
    }
    let text = text.trim();
    let mut lines = Vec::new();
    let mut parts = text
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .peekable();
    while let Some(line) = parts.next() {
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
        if label.is_empty() || label.chars().count() > 120 || lines.len() == 4 {
            return None;
        }
        lines.push(label);
    }
    (streaming || !lines.is_empty()).then_some(lines)
}

impl Chat {
    pub(super) fn render_reasoning(
        &self,
        entry: &Entry,
        expanded: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let key = entry.key;
        let mut mark = self.projection.mark(entry);
        let row = v_flex()
            .w_full()
            .when(mark.is_some(), super::projection::dim);
        let brain = || Icon::new(Lucide::Brain).xsmall().tone(IconTone::Muted);
        if let Some(lines) = summary_lines(&entry.text, entry.streaming) {
            return row
                .id(row_id("summary-lines", key))
                .text_sm()
                .text_color(cx.theme().chat_secondary_foreground)
                .gap_2()
                .children(lines.into_iter().enumerate().map(|(i, label)| {
                    h_flex()
                        .debug_selector(|| "chat-summary-line".into())
                        .min_w_0()
                        .gap_2()
                        .child(brain())
                        .child(
                            div()
                                .min_w_0()
                                .child(SelectableText::new(("summary-line", i), label.to_owned())),
                        )
                        .children(mark.take())
                }))
                .into_any_element();
        }
        let body = self.replies.rendered(key);
        let active = entry.streaming && self.session.connected && self.session.running();
        let icon = if active {
            Spinner::new().xsmall().into_any_element()
        } else {
            brain().into_any_element()
        };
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
    use super::summary_lines;

    #[test]
    fn each_public_heading_is_a_label_even_while_the_last_one_is_streaming() {
        let message = "**First**\n\n**Second**";
        for end in 0..=message.len() {
            let labels =
                summary_lines(&message[..end], true).expect("no disclosure during streaming");
            assert!(labels.iter().all(|text| !text.contains('*')));
        }
        assert_eq!(summary_lines(message, false), Some(vec!["First", "Second"]));
        assert_eq!(
            summary_lines("**First**\r\n\r\n**Second*", true),
            Some(vec!["First", "Second"])
        );
        assert_eq!(
            summary_lines("Проверяю сборку", false),
            Some(vec!["Проверяю сборку"])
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
            assert!(summary_lines(body, false).is_none());
        }
    }
}
