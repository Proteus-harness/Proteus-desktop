//! Input routing shared by the local terminal and the tool terminal viewer.

use crate::terminal::Key;
use gpui_kit::*;

pub(in crate::ui) fn capture<V: 'static>(
    cx: &mut Context<V>,
    key: impl Fn(&mut V, &Keystroke, &mut Context<V>) -> bool + 'static,
) -> (FocusHandle, Subscription) {
    let focus = cx.focus_handle();
    let weak = cx.weak_entity();
    let keys = focus.clone();
    let intercept = cx.intercept_keystrokes(move |event, window, cx| {
        if !keys.is_focused(window) {
            return;
        }
        let chord = &event.keystroke;
        if chord.modifiers.control
            && !chord.modifiers.alt
            && !chord.modifiers.platform
            && chord.key.eq_ignore_ascii_case("c")
        {
            let selected = gpui_kit::base::TextSelection::selected_text(window, cx);
            if !selected.is_empty() {
                cx.write_to_clipboard(ClipboardItem::new_string(selected));
                cx.stop_propagation();
                return;
            }
        }
        if weak
            .update(cx, |view, cx| key(view, &event.keystroke, cx))
            .unwrap_or(false)
        {
            cx.stop_propagation();
        }
    });
    (focus, intercept)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::ui) enum Route {
    App,
    /// The paste chord was consumed, even if the clipboard had no text.
    Paste,
    /// The terminal handled an ordinary key (not a paste chord).
    Key,
}

/// Call only after the view has established that its terminal can accept input.
pub(in crate::ui) fn forward(
    keystroke: &Keystroke,
    cx: &App,
    paste: impl FnOnce(&str),
    send: impl FnOnce(Key<'_>) -> bool,
) -> Route {
    let modifiers = &keystroke.modifiers;
    if modifiers.platform || crate::ui::keys::reserved_in_terminal(keystroke, cx) {
        return Route::App;
    }
    if modifiers.control && modifiers.shift {
        if keystroke.key != "v" {
            return Route::App;
        }
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            paste(&text);
        }
        return Route::Paste;
    }
    let sent = send(Key {
        key: &keystroke.key,
        text: keystroke.key_char.as_deref(),
        ctrl: modifiers.control,
        alt: modifiers.alt,
        shift: modifiers.shift,
    });
    if sent { Route::Key } else { Route::App }
}
