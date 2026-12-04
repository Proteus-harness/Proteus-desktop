//! Page-owned multiline fields share the page's scroll area. Long values keep
//! a bounded preview and the same editor entity behind the common disclosure.

use gpui_kit::component::input::{Rope, RopeExt as _, TextareaState};
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::super::view::{DeclarativeView, WillResize};
use crate::ui::kit::Frame as _;
use crate::ui::kit::Pressable as _;
use crate::ui::{
    fade::faded,
    format::{editor_needs_preview, editor_preview},
    motion,
};

/// This limits measured display rows, rather than allocating a fixed height.
pub(super) fn max_rows(value: &str, min_rows: usize, grow: bool) -> usize {
    if grow {
        value.chars().count().saturating_add(1).max(min_rows)
    } else {
        min_rows
    }
}

pub(super) fn resize(state: &Entity<TextareaState>, min_rows: usize, grow: bool, cx: &mut App) {
    let max = if grow {
        state
            .read(cx)
            .text()
            .len_chars()
            .saturating_add(1)
            .max(min_rows)
    } else {
        min_rows
    };
    state.update(cx, |state, cx| state.set_auto_grow(min_rows, max, cx));
}

pub(super) fn needs_preview(text: &Rope) -> bool {
    editor_needs_preview(text.len_chars(), text.lines_len())
}

pub(in crate::ui::extensions::declarative) fn render(
    view: &DeclarativeView,
    id: &str,
    grow: bool,
    state: &Entity<TextareaState>,
    area: impl IntoElement,
    cx: &Context<DeclarativeView>,
) -> AnyElement {
    let Some(preview) = grow
        .then(|| editor_preview(state.read(cx).text().chars()))
        .flatten()
    else {
        // The editor propagates wheel events when it fits, or at its edge.
        return area.into_any_element();
    };
    let open = view
        .fields
        .inputs
        .get(id)
        .is_some_and(|input| input.preview_open);
    let key: SharedString = format!("extension-input-{}-input-preview:{id}", cx.entity_id()).into();
    let (toggle, input_id) = (key.clone(), id.to_owned());
    let (keyboard_toggle, keyboard_id) = (key.clone(), id.to_owned());
    let focus = state.read(cx).focus_handle(cx);
    let keyboard_focus = focus.clone();
    let header = h_flex()
        .id(ElementId::Name(key.clone()))
        .w_full()
        .px_2()
        .py_1p5()
        .gap_2()
        .disclosure_surface(cx)
        // A collapsed editor keeps its ordinary focus stop on the header.
        // Opening mounts the textarea with that same handle and selection.
        .when(!open, |header| header.track_focus(&focus))
        .child(motion::chevron(
            ElementId::Name(key.clone()),
            open,
            cx.theme().muted_foreground,
            cx,
        ))
        .child(faded(if open {
            "Свернуть"
        } else {
            "Развернуть для редактирования"
        }))
        .on_click(cx.listener(move |view, _, _, cx| {
            cx.emit(WillResize);
            view.fields.set_input_preview(&input_id, !open);
            motion::toggled_in(cx.entity_id(), toggle.clone(), !open, cx);
            cx.notify();
        }))
        .on_key_down(cx.listener(move |view, event: &KeyDownEvent, window, cx| {
            if !open
                && keyboard_focus.is_focused(window)
                && !event.keystroke.modifiers.modified()
                && matches!(event.keystroke.key.as_str(), "enter" | "space")
            {
                cx.emit(WillResize);
                view.fields.set_input_preview(&keyboard_id, true);
                motion::toggled_in(cx.entity_id(), keyboard_toggle.clone(), true, cx);
                cx.notify();
                cx.stop_propagation();
            }
        }));
    let preview = div()
        .px_2()
        .py_1()
        .text_sm()
        .text_color(cx.theme().muted_foreground)
        .child(preview);
    // Keep the field's smaller opaque quad inside the outer panel's corners.
    let area = div()
        .w_full()
        .p(cx.theme().radius)
        .child(area)
        .into_any_element();
    let body = if open || motion::moving(&key, open, cx) {
        motion::preview_reveal(key, open, cx, || preview, || area)
    } else {
        preview.into_any_element()
    };
    crate::ui::kit::surface(
        v_flex()
            .w_full()
            .min_w_0()
            .disclosure_frame(cx)
            .child(header)
            .child(body),
        cx,
    )
}

#[cfg(test)]
mod tests {
    use super::{Rope, editor_preview, max_rows, needs_preview};

    #[test]
    fn settings_growth_does_not_change_fixed_panel_height() {
        let value = "я".repeat(100_000);
        assert_eq!(max_rows(&value, 3, false), 3);
        assert_eq!(max_rows("a\nb", 3, true), 4);
    }

    #[test]
    fn rope_metrics_match_streamed_preview_limits() {
        for text in [
            String::new(),
            "a \t\u{3000}".into(),
            "я 🦀".into(),
            "🦀e\u{301}я".repeat(500),
            format!("{}!", "🦀e\u{301}я".repeat(500)),
            "\n".repeat(7),
            "\n".repeat(8),
            "\r\n".repeat(8),
            "\r\u{2028}".repeat(32),
            format!("{}\r\n", "я".repeat(1_998)),
            format!("{}\r\n", "я".repeat(1_999)),
        ] {
            let rope = Rope::from(text.as_str());
            assert_eq!(needs_preview(&rope), editor_preview(text.chars()).is_some());
        }
    }
}
