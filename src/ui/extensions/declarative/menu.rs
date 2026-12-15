//! Menus, confirmations and prompts of declarative controls.

use super::view::DeclarativeView;
use crate::declarative::control::{Confirm, MenuItem, Prompt};
use gpui_kit::component::button::ButtonVariant;
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::Value;
use std::cell::Cell;
use std::rc::Rc;

/// A rendered button or menu item retains its own destination and payload.
pub(super) fn action_handler(
    view: &WeakEntity<DeclarativeView>,
    action: &str,
    value: &Option<Value>,
    confirm: &Option<Confirm>,
    prompt: &Option<Prompt>,
) -> impl Fn(&ClickEvent, &mut Window, &mut App) + use<> {
    let (view, action, value) = (view.clone(), action.to_owned(), value.clone());
    let (confirm, prompt) = (confirm.clone(), prompt.clone());
    move |_, window, cx| {
        let (view, action, value) = (view.clone(), action.clone(), value.clone());
        let confirm = match (&confirm, &prompt) {
            (Some(confirm), _) => confirm.clone(),
            (None, Some(prompt)) => {
                return super::prompt::open(view, action, value, prompt.clone(), window, cx);
            }
            (None, None) => {
                view.update(cx, |view, cx| view.act(action, value, cx)).ok();
                return;
            }
        };
        // The dialog builder runs on each draw; its pending action is consumed only on OK.
        let pending = Rc::new(Cell::new(Some((action, value))));
        window.open_alert_dialog(cx, move |alert, _, _| {
            let (view, pending) = (view.clone(), pending.clone());
            alert
                .title(confirm.title.clone())
                .when_some(confirm.message.clone(), |alert, message| {
                    alert.description(message)
                })
                .ok_text(confirm.ok.clone().unwrap_or_else(|| "Да".into()))
                .ok_variant(if confirm.danger {
                    ButtonVariant::Danger
                } else {
                    ButtonVariant::Primary
                })
                .show_cancel(true)
                .cancel_text("Отмена")
                .on_ok(move |_, _, cx| {
                    if let Some((action, value)) = pending.take() {
                        view.update(cx, |view, cx| view.act(action, value, cx)).ok();
                    }
                    true
                })
        });
    }
}

/// Fills a popup menu with the process's entries.
pub(super) fn fill(
    menu: PopupMenu,
    items: &[MenuItem],
    view: &WeakEntity<DeclarativeView>,
) -> PopupMenu {
    items.iter().fold(menu, |menu, item| {
        let menu = if item.separated {
            menu.separator()
        } else {
            menu
        };
        if item.header {
            return menu.item(PopupMenuItem::label(item.label.clone()));
        }
        let danger = item.danger && !item.disabled;
        let row = if item.selected {
            crate::ui::selection::menu_option_with_color(item.label.clone(), true, move |theme| {
                danger.then(|| {
                    crate::ui::theme::glyph_color_on(
                        IconTone::Danger,
                        theme.popover.blend(theme.sidebar_accent),
                        theme,
                    )
                })
            })
        } else if danger {
            let label = item.label.clone();
            PopupMenuItem::element(move |_, cx| {
                div()
                    .text_color(crate::ui::theme::glyph_color_on(
                        IconTone::Danger,
                        cx.theme().popover,
                        cx.theme(),
                    ))
                    .child(label.clone())
            })
        } else {
            PopupMenuItem::new(item.label.clone())
        };
        let row = row
            .disabled(item.disabled)
            .when_some(item.checked, |row, checked| row.checked(checked))
            .when_some(item.icon.as_deref(), |row, icon| {
                row.icon(super::icon(Some(icon)))
            });
        if item.disabled {
            return menu.item(row);
        }
        menu.item(row.on_click(action_handler(
            view,
            &item.action,
            &item.value,
            &item.confirm,
            &item.prompt,
        )))
    })
}
