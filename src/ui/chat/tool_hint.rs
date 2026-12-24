// Адаптировано из Zed: crates/agent_ui/src/sandbox_status_tooltip.rs
//! Tool parameters are read only when a tooltip opens. A preview has a small
//! character/node budget and never serializes or clones a large tool result.

use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use proteus_contracts::app_protocol::AppTranscriptTool;
use serde_json::Value;

use super::Chat;
use crate::transcript::tool_args;
use crate::ui::tip::Tip;

const ARGUMENTS: usize = 6;
const PREVIEW_CHARS: usize = 600;
const KEY_CHARS: usize = 64;

pub(super) fn row(
    trigger: impl Tip + IntoElement + Styled,
    chat: WeakEntity<Chat>,
    key: u64,
    call_id: String,
) -> impl IntoElement {
    // A tool label may also be the only child of a vertical container (the
    // subagent tool list). Do not let that container stretch its anchor.
    trigger.self_start().max_w_full().tip_element(move |_, cx| {
        chat.read_with(cx, |chat, cx| {
            let entries = chat.display_transcript().entries();
            let tool = chat
                .row_of(key)
                .map(|row| &entries[row])
                // A history window can change before its row index has caught up.
                .or_else(|| entries.iter().find(|entry| entry.key == key))
                .and_then(|entry| {
                    entry
                        .tool
                        .as_deref()
                        .filter(|tool| tool.call_id == call_id)
                        .or_else(|| {
                            entry
                                .subagent
                                .as_ref()?
                                .tools
                                .iter()
                                .find(|tool| tool.call_id == call_id)
                        })
                });
            tool.map_or_else(|| unavailable(cx), |tool| details(tool, PREVIEW_CHARS, cx))
        })
        .unwrap_or_else(|_| unavailable(cx))
    })
}

fn unavailable(cx: &App) -> Div {
    div()
        .text_xs()
        .text_color(cx.theme().muted_foreground)
        .child("Вызов больше не загружен")
}

fn details(tool: &AppTranscriptTool, budget: usize, cx: &App) -> Div {
    let status = match tool.status.as_str() {
        "done" => "Выполнен",
        "running" | "approved" => "Выполняется",
        "waiting_approval" => "Ожидает разрешения",
        "failed" => "Ошибка",
        "denied" => "Отклонён",
        _ => "Прерван",
    };
    let args = tool_args(tool);
    let mut remaining = budget;
    let row = |key: String, value: String| {
        v_flex()
            .min_w_0()
            .child(div().text_color(cx.theme().muted_foreground).child(key))
            .child(
                div()
                    .font_family(cx.theme().mono_font_family.clone())
                    .child(value),
            )
    };
    let mut body = v_flex().gap_1().text_xs().child(
        h_flex()
            .gap_2()
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(crate::tool_display::display_name(&tool.name).to_owned()),
            )
            .child(div().text_color(cx.theme().muted_foreground).child(status)),
    );
    if let Some(args) = args.as_object() {
        for (key, value) in args.iter().take(ARGUMENTS) {
            let key = preview_key(key);
            let value = preview(value, remaining.min(220));
            remaining = remaining.saturating_sub(key.chars().count() + value.chars().count());
            if value.is_empty() {
                break;
            }
            body = body.child(row(key.trim_matches('"').to_owned(), value));
        }
    } else {
        body = body.child(row("Аргументы".into(), preview(args, budget)));
    }
    body.when(
        args.as_object().is_some_and(|args| args.len() > ARGUMENTS) || remaining == 0,
        |body| {
            body.child(
                div()
                    .text_color(cx.theme().muted_foreground)
                    .child("Полные параметры — в раскрытом вызове"),
            )
        },
    )
}

/// A bounded nested JSON preview, including actual values rather than only
/// array/object lengths. Traversal stops as soon as its output budget ends.
fn preview(value: &Value, limit: usize) -> String {
    Preview::build(limit, |out| out.value(value, 0))
}

fn preview_key(key: &str) -> String {
    Preview::build(KEY_CHARS, |out| out.key(key, 0))
}

fn prefix_end(text: &str, chars: usize) -> usize {
    text.char_indices()
        .nth(chars)
        .map_or(text.len(), |(byte, _)| byte)
}

struct Preview {
    text: String,
    remaining: usize,
    clipped: bool,
    nodes: usize,
}
impl Preview {
    fn build(limit: usize, write: impl FnOnce(&mut Self)) -> String {
        let mut out = Self {
            text: String::new(),
            remaining: limit,
            clipped: false,
            nodes: 24,
        };
        write(&mut out);
        if out.clipped && limit > 0 {
            out.text.pop();
            out.text.push('…');
        }
        out.text
    }

    fn push(&mut self, text: &str) {
        let mut chars = text.chars();
        for ch in chars.by_ref().take(self.remaining) {
            self.text.push(ch);
            self.remaining -= 1;
        }
        self.clipped |= chars.next().is_some();
    }
    fn node(&mut self, depth: usize) -> bool {
        if self.remaining == 0 {
            return false;
        }
        if self.nodes == 0 || depth == 4 {
            self.push("…");
            return false;
        }
        self.nodes -= 1;
        true
    }

    fn quoted(&mut self, text: &str, limit: usize) {
        let end = prefix_end(text, self.remaining.min(limit));
        self.push(&serde_json::to_string(&text[..end]).unwrap_or_default());
        if end < text.len() {
            self.push("…");
        }
    }

    fn key(&mut self, key: &str, depth: usize) {
        if self.node(depth) {
            // Keep the original length so shortening a key is visible.
            self.quoted(key, KEY_CHARS);
        }
    }

    fn value(&mut self, value: &Value, depth: usize) {
        if !self.node(depth) {
            return;
        }
        match value {
            Value::String(text) => self.quoted(text, self.remaining),
            Value::Array(values) => {
                self.push("[");
                for (index, value) in values.iter().take(3).enumerate() {
                    if index > 0 {
                        self.push(", ");
                    }
                    self.value(value, depth + 1);
                    if self.remaining == 0 {
                        break;
                    }
                }
                if values.len() > 3 {
                    self.push(", …");
                }
                self.push("]");
            }
            Value::Object(values) => {
                self.push("{");
                for (index, (key, value)) in values.iter().take(3).enumerate() {
                    if index > 0 {
                        self.push(", ");
                    }
                    self.key(key, depth + 1);
                    self.push(": ");
                    self.value(value, depth + 1);
                    if self.remaining == 0 {
                        break;
                    }
                }
                if values.len() > 3 {
                    self.push(", …");
                }
                self.push("}");
            }
            Value::Null => self.push("null"),
            Value::Bool(true) => self.push("true"),
            Value::Bool(false) => self.push("false"),
            Value::Number(number) => self.push(&number.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::preview;
    use serde_json::json;

    #[test]
    fn nested_parameters_show_values_and_unicode_stays_bounded() {
        let value = json!({"command": ["echo", {"cwd": "/папка", "flag": true}]});
        let text = preview(&value, 200);
        assert!(text.contains("echo"));
        assert!(text.contains("/папка"));
        assert!(text.contains("true"));
        assert!(
            preview(&json!({"text": "я".repeat(100_000)}), 80)
                .chars()
                .count()
                <= 80
        );
    }

    #[::core::prelude::v1::test]
    fn nested_key_preview_marks_omitted_unicode_suffixes() {
        let prefix = "я".repeat(super::KEY_CHARS);
        let exact = json!({prefix.clone(): true});
        assert_eq!(preview(&exact, 220), format!("{{\"{prefix}\": true}}"));
        let long = json!({format!("{prefix}A"): true, format!("{prefix}B"): false});
        assert_eq!(
            preview(&long, 220),
            format!("{{\"{prefix}\"…: true, \"{prefix}\"…: false}}")
        );
        let escaped = format!("{}\n", "界".repeat(super::KEY_CHARS - 1));
        assert_eq!(
            preview(&json!({format!("{escaped}Z"): null}), 120),
            format!("{{{}…: null}}", serde_json::to_string(&escaped).unwrap())
        );
    }

    #[test]
    fn giant_collections_and_deep_values_do_not_expand_the_preview() {
        let value = Value::Array((0..100_000).map(|n| json!({"n": n})).collect());
        let text = preview(&value, 200);
        assert!(text.contains("\"n\": 0"));
        assert!(!text.contains("\"n\": 3"));
        assert!(text.contains('…'));
        assert_eq!(preview(&value, 0), "");
        let mut deep = json!("hidden");
        for _ in 0..16 {
            deep = json!({"nested": deep});
        }
        let text = preview(&deep, 200);
        assert!(text.contains('…'));
        assert!(!text.contains("hidden"));
    }
    use serde_json::Value;
}
