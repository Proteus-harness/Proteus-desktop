//! Menus of the tab strip: the context menu of a tab (pinning, closing,
//! splitting) and the «+» menu with a new session and a terminal.

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::Icon;
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::*;

use crate::tabs::{Edge, Pane, PaneId, TabLayout};
use crate::ui::workspace::Workspace;

/// What the context menu of one tab offers, read from the layout when the
/// strip renders.
pub(super) struct TabMenu {
    pub(super) pane: PaneId,
    pub(super) id: SharedString,
    pinned: bool,
    can_split: bool,
    has_others: bool,
    has_right: bool,
}

impl TabMenu {
    pub(super) fn new(pane: PaneId, id: &str, pinned: bool, layout: &TabLayout) -> Self {
        Self::with_actions(
            pane,
            id,
            pinned,
            layout.can_split(id, pane),
            layout.close_availability(id),
        )
    }

    /// Resident tabs are traversed in their owning pane's actual strip order.
    pub(super) fn for_position(pane: &Pane, at: usize, can_split: bool) -> Self {
        Self::with_actions(
            pane.id,
            &pane.tabs[at],
            at < pane.pinned,
            can_split,
            pane.close_availability_at(at),
        )
    }

    fn with_actions(
        pane: PaneId,
        id: &str,
        pinned: bool,
        can_split: bool,
        (has_others, has_right): (bool, bool),
    ) -> Self {
        Self {
            pane,
            id: id.into(),
            pinned,
            can_split,
            has_others,
            has_right,
        }
    }

    pub(super) fn build(&self, menu: PopupMenu, workspace: &WeakEntity<Workspace>) -> PopupMenu {
        let item = |label: &'static str,
                    enabled: bool,
                    run: fn(&mut Workspace, &str, PaneId, &mut Window, &mut Context<Workspace>)| {
            let (workspace, id, pane) = (workspace.clone(), self.id.clone(), self.pane);
            PopupMenuItem::new(label)
                .disabled(!enabled)
                .on_click(move |_, window, cx| {
                    workspace
                        .update(cx, |this, cx| run(this, &id, pane, window, cx))
                        .ok();
                })
        };
        // A retained menu applies what it offered, even if the pin changed meanwhile.
        menu.item(if self.pinned {
            item("Открепить", true, |this, id, _, _, cx| {
                this.update_tabs(cx, |tabs| tabs.set_pinned(id, false));
            })
        } else {
            item("Закрепить", true, |this, id, _, _, cx| {
                this.update_tabs(cx, |tabs| tabs.set_pinned(id, true));
            })
        })
        .separator()
        .item(item("Закрыть", true, |this, id, _, window, cx| {
            this.close_tab(id, window, cx)
        }))
        .item(item(
            "Закрыть другие",
            self.has_others,
            |this, id, _, window, cx| this.close_other_tabs(id, window, cx),
        ))
        .item(item(
            "Закрыть справа",
            self.has_right,
            |this, id, _, window, cx| this.close_tabs_right(id, window, cx),
        ))
        .separator()
        .item(item(
            "Переместить в новое окно",
            true,
            |this, id, _, window, cx| this.detach_tab(id, window, cx),
        ))
        .separator()
        .item(item(
            "Разделить вправо",
            self.can_split,
            |this, id, pane, window, cx| this.split_tab(id, pane, Edge::Right, window, cx),
        ))
        .item(item(
            "Разделить вниз",
            self.can_split,
            |this, id, pane, window, cx| this.split_tab(id, pane, Edge::Bottom, window, cx),
        ))
    }
}

/// The «+» menu of the strip of `pane`: everything opens in this pane.
pub(super) fn new_tab_menu(
    menu: PopupMenu,
    pane: PaneId,
    workspace: &WeakEntity<Workspace>,
) -> PopupMenu {
    let open = {
        let workspace = workspace.clone();
        move |run: fn(&mut Workspace, PaneId, &mut Window, &mut Context<Workspace>)| {
            let workspace = workspace.clone();
            move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                workspace
                    .update(cx, |this, cx| run(this, pane, window, cx))
                    .ok();
            }
        }
    };
    new_chat_menu(menu, Some(pane), workspace).item(
        PopupMenuItem::new("Terminal")
            .icon(Icon::new(Lucide::SquareTerminal))
            .on_click(open(|this, pane, window, cx| {
                this.open_terminal(Some(pane), window, cx)
            })),
    )
}

pub(in crate::ui) fn new_chat_menu(
    mut menu: PopupMenu,
    pane: Option<PaneId>,
    workspace: &WeakEntity<Workspace>,
) -> PopupMenu {
    for agent in [
        crate::conversations::AgentKind::Codex,
        crate::conversations::AgentKind::Proteus,
    ] {
        let workspace = workspace.clone();
        menu = menu.item(
            PopupMenuItem::new(format!("Новый чат · {}", agent.title()))
                .icon(Icon::new(Lucide::MessageSquarePlus))
                .on_click(move |_, window, cx| {
                    workspace
                        .update(cx, |this, cx| this.new_session_for(agent, pane, window, cx))
                        .ok();
                }),
        );
    }
    menu
}

impl Workspace {
    fn close_other_tabs(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.update_tabs(cx, |tabs| tabs.close_others(id));
        self.focus_active(window, cx);
    }

    fn close_tabs_right(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.update_tabs(cx, |tabs| tabs.close_right(id));
        self.focus_active(window, cx);
    }
}
