//! What can be done to a session from the list: rename it, pin it to the
//! top, archive it or delete it on the server. Names, pins and the archive
//! are client preferences; deleting is a server call.

use proteus_tabs::ChatKey;
use std::rc::Rc;

use gpui_kit::component::button::ButtonVariant;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::component::*;
use gpui_kit::*;

use crate::ui::prefs;
use crate::ui::workspace::Workspace;

/// The session whose name is being edited in the list.
pub(in crate::ui) struct Renaming {
    pub key: ChatKey,
    pub input: Entity<InputState>,
    _events: Subscription,
}

pub(super) fn pin_label(pinned: bool) -> &'static str {
    if pinned {
        "Открепить"
    } else {
        "Закрепить сверху"
    }
}

/// The menu of one row, both on right click and behind its «⋯» button.
pub(super) fn build(
    menu: PopupMenu,
    dir: &Rc<ChatKey>,
    workspace: &WeakEntity<Workspace>,
    cx: &App,
) -> PopupMenu {
    // Read when the menu opens. Each click retains only its labelled intent.
    let (pinned, archived) = prefs::current(cx)
        .sessions
        .get_ref(dir)
        .map_or((false, false), |mark| (mark.pinned, mark.archived));
    let item =
        |label: &'static str,
         run: fn(&mut Workspace, ChatKey, &mut Window, &mut Context<Workspace>)| {
            let (workspace, dir) = (workspace.clone(), dir.clone());
            PopupMenuItem::new(label).on_click(move |_, window, cx| {
                workspace
                    .update(cx, |this, cx| run(this, dir.as_ref().clone(), window, cx))
                    .ok();
            })
        };
    let pin = PopupMenuItem::new(pin_label(pinned)).on_click({
        let dir = dir.clone();
        move |_, _, cx| prefs::update(cx, |p| p.sessions.set_pinned(&dir, !pinned))
    });
    let archive = if archived {
        item("Вернуть из архива", |_, dir, _, cx| {
            prefs::update(cx, |p| p.sessions.set_archived(&dir, false))
        })
    } else {
        item("В архив", |_, dir, _, cx| {
            prefs::update(cx, |p| p.sessions.set_archived(&dir, true))
        })
    };
    menu.item(item(
        "Переименовать",
        |this, dir, window, cx| this.start_rename(dir, window, cx),
    ))
    .item(pin)
    .item(archive)
    .item(item("Удалить чат", |this, dir, window, cx| {
        this.confirm_delete(dir, window, cx)
    }))
}

impl Workspace {
    pub(in crate::ui) fn start_rename(
        &mut self,
        dir: ChatKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let title = self.session_title(&dir, cx);
        let input = cx.new(|cx| InputState::new(window, cx).default_value(title));
        let events = cx.subscribe_in(
            &input,
            window,
            |this, input, event: &InputEvent, window, cx| match event {
                InputEvent::PressEnter { .. } => {
                    if this.finish_rename(input.entity_id(), true, cx) {
                        this.session_list.focus.focus(window, cx);
                    }
                }
                InputEvent::Blur => {
                    this.finish_rename(input.entity_id(), true, cx);
                }
                _ => {}
            },
        );
        input.update(cx, |input, cx| {
            input.focus(window, cx);
            input.select_all(window, cx);
        });
        self.renaming = Some(Renaming {
            key: dir,
            input,
            _events: events,
        });
        cx.notify();
    }

    /// Only the input that owns the edit may commit or cancel it. Reopening
    /// the same session creates a different input.
    pub(super) fn finish_rename(
        &mut self,
        input: EntityId,
        save: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(renaming) = self
            .renaming
            .take_if(|edit| edit.input.entity_id() == input)
        else {
            return false;
        };
        if save {
            let value = renaming.input.read(cx).value().to_string();
            prefs::update(cx, |p| p.sessions.rename(&renaming.key, &value));
        }
        cx.notify();
        true
    }

    fn confirm_delete(&mut self, dir: ChatKey, window: &mut Window, cx: &mut Context<Self>) {
        let title = self.session_title(&dir, cx);
        let mut description = match &dir {
            ChatKey::Codex(_) => format!(
                "«{title}», его история и дочерние чаты будут удалены с диска. Это нельзя отменить."
            ),
            ChatKey::Proteus(_) => {
                format!("«{title}» и вся его история будут удалены с диска. Это нельзя отменить.")
            }
        };
        if self.spaces.roots().any(|root| root == dir.tab_id())
            || self
                .sessions
                .iter()
                .any(|row| row.key == dir && row.parent.is_none())
        {
            description
                .push_str("\nЕго рабочая область с вкладками и терминалами также закроется.");
        }
        let workspace = cx.entity().downgrade();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let (workspace, dir) = (workspace.clone(), dir.clone());
            alert
                .title("Удалить чат?")
                .description(description.clone())
                .ok_text("Удалить")
                .ok_variant(ButtonVariant::Danger)
                .show_cancel(true)
                .cancel_text("Отмена")
                .on_ok(move |_, window, cx| {
                    workspace
                        .update(cx, |this, cx| this.delete_session(dir.clone(), window, cx))
                        .ok();
                    true
                })
        });
    }
}
