//! A small dialog that asks for one line of text before an action is sent.

use super::view::DeclarativeView;
use crate::declarative::control::Prompt;
use crate::ui::kit;
use gpui_kit::*;
use serde_json::Value;

/// Opens the prompt; confirming sends `action` with `{value, text}`.
pub(super) fn open(
    view: WeakEntity<DeclarativeView>,
    action: String,
    value: Option<Value>,
    prompt: Prompt,
    window: &mut Window,
    cx: &mut App,
) {
    kit::prompt(prompt, window, cx, move |text, cx| {
        let value = Value::from_iter([
            ("value", value.unwrap_or(Value::Null)),
            ("text", Value::String(text)),
        ]);
        let _ = view.update(cx, |view, cx| view.act(action, Some(value), cx));
    });
}
