//! Project and session actions in the sidebar. Names, pins and the archive
//! are client preferences; deleting is a server call.

use proteus_tabs::ChatKey;
use std::path::Path;
use std::rc::Rc;

use gpui_kit::component::button::ButtonVariant;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::component::*;
use gpui_kit::*;

use crate::conversations::AgentKind;
use crate::ui::workspace::Workspace;
use crate::ui::{format, prefs};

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

/// Resolve the target when the menu opens, not on every project-row render.
pub(super) fn project(
    menu: PopupMenu,
    path: &Rc<Path>,
    workspace: &WeakEntity<Workspace>,
    cx: &App,
) -> PopupMenu {
    let Some(owner) = workspace.upgrade() else {
        return menu;
    };
    let (caption, open) = project_open_item(path, &owner, cx);
    let agent = prefs::current(cx).preferred_agent;
    let (workspace, path) = (workspace.clone(), path.clone());
    menu.label(caption).item(open).separator().item(
        PopupMenuItem::new(format!("Новый чат · {}", agent.title())).on_click(
            move |_, window, cx| {
                let _ = workspace.update(cx, |this, cx| {
                    this.new_chat_in_for_agent(path.to_path_buf(), agent, window, cx);
                });
            },
        ),
    )
}

fn project_open_item(
    path: &Rc<Path>,
    owner: &Entity<Workspace>,
    cx: &App,
) -> (SharedString, PopupMenuItem) {
    let view = owner.read(cx);
    let Some(key) = view.last_project_chat(path, cx) else {
        return (
            "Нет доступных основных чатов".into(),
            PopupMenuItem::new("Открыть последний чат").disabled(true),
        );
    };
    let title = view.session_title_text(&key, cx);
    let short = format::clip_slice(title, 40);
    let suffix = if short.len() < title.len() { "…" } else { "" };
    let agent = AgentKind::for_key(&key);
    let (workspace, path) = (owner.downgrade(), path.clone());
    let open = PopupMenuItem::new(format!("Открыть последний чат · {}", agent.title())).on_click(
        move |_, window, cx| {
            let _ = workspace.update(cx, |this, cx| {
                this.open_project_chat(&path, &key, window, cx);
            });
        },
    );
    (format!("«{short}{suffix}»").into(), open)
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::codex::Summary;
    use crate::conversations::from_codex_owned;
    use std::cell::Cell;

    #[::core::prelude::v1::test]
    fn project_menu_opens_only_the_named_chat_and_never_creates_one() {
        let mut app = ::gpui::TestAppContext::single();
        app.update(|cx| {
            gpui_kit::init(cx);
            prefs::init_in_memory(cx);
        });
        let window = app.add_empty_window();
        window.update(|window, cx| {
            let workspace = cx.new(|cx| Workspace::test_empty(window, cx));
            let path: Rc<Path> = Path::new(env!("CARGO_MANIFEST_DIR")).into();
            let row = |id: &str, updated_at| {
                from_codex_owned(Summary {
                    id: id.into(),
                    cwd: path.to_path_buf(),
                    updated_at,
                    ..Summary::default()
                })
            };
            let (_, empty) = project_open_item(&path, &workspace, cx);
            assert!(matches!(
                empty,
                PopupMenuItem::Item {
                    disabled: true,
                    handler: None,
                    ..
                }
            ));

            let target = row("original", 1);
            let key = target.key.clone();
            prefs::update(cx, |prefs| {
                prefs.preferred_agent = AgentKind::Proteus;
                prefs.sessions.rename(&key, "Отладка");
            });
            workspace.update(cx, |this, _| this.sessions.push(target));
            let (caption, item) = project_open_item(&path, &workspace, cx);
            let PopupMenuItem::Item {
                label,
                disabled: false,
                handler: Some(open),
                ..
            } = item
            else {
                panic!("expected a clickable project chat");
            };
            assert_eq!(caption.as_ref(), "«Отладка»");
            assert_eq!(label.as_ref(), "Открыть последний чат · Codex");

            workspace.update(cx, |this, _| this.sessions.push(row("newer", 2)));
            prefs::update(cx, |prefs| prefs.sessions.set_archived(&key, true));
            open(&ClickEvent::default(), window, cx);
            let view = workspace.read(cx);
            assert!(view.notice.is_some());
            assert!(view.active_chat.is_none());
            assert!(view.opening.is_empty());
            assert!(view.creating_chat.is_none());

            // Simulate an already pending resume without starting a backend.
            prefs::update(cx, |prefs| prefs.sessions.set_archived(&key, false));
            workspace.update(cx, |this, _| {
                this.opening.insert(key.tab_id(), Rc::new(Cell::new(None)));
            });
            open(&ClickEvent::default(), window, cx);
            let view = workspace.read(cx);
            assert_eq!(view.active_chat_key(), Some(key));
            assert!(view.creating_chat.is_none());
            assert_eq!(prefs::current(cx).preferred_agent, AgentKind::Proteus);
        });
    }
}
