//! Panels: the session list and the panels of extensions, shown one at a
//! time in the side panel next to the rail.

mod header;
mod session_list;
mod session_menu;
mod session_row;
mod sessions;
mod sidebar;

pub(super) use session_list::{SessionList, bind_keys};
pub(super) use session_menu::Renaming;

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::*;
use gpui_kit::*;

use super::extensions::{self, Host, SurfaceView};
use super::prefs;
use super::workspace::Workspace;
use crate::declarative::manifest::Installed;
use crate::preferences::SESSIONS_PANEL;

/// Identity and caption shared by panel navigation and the sidebar header.
pub(super) struct PanelInfo {
    pub name: SharedString,
    pub title: SharedString,
}

/// The shortcut target and rail buttons use the same catalog snapshot.
pub(super) fn rail_panels(
    cx: &App,
) -> (
    Option<SharedString>,
    impl Iterator<Item = (PanelInfo, Lucide)> + '_,
) {
    let mut extensions = extensions::visible_panels(cx).peekable();
    let first = extensions.peek().map(|entry| entry.manifest.id.clone().into());
    let sessions = || (sessions_info(), Lucide::MessagesSquare);
    let panels = std::iter::once(sessions()).chain(extensions.filter_map(move |entry| {
        if entry.id() == SESSIONS_PANEL {
            Some(sessions())
        } else {
            extension_info(&entry).map(|panel| (panel, extensions::icon(&entry)))
        }
    }));
    (first, panels)
}

/// The panel called `name`, when it can be shown.
pub(super) fn info(name: &str, cx: &App) -> Option<PanelInfo> {
    if name == SESSIONS_PANEL {
        return Some(sessions_info());
    }
    extensions::panel(name, cx).and_then(|entry| extension_info(&entry))
}

fn sessions_info() -> PanelInfo {
    PanelInfo {
        name: SESSIONS_PANEL.into(),
        title: "Сессии".into(),
    }
}

fn extension_info(entry: &Installed) -> Option<PanelInfo> {
    Some(PanelInfo {
        name: entry.manifest.id.clone().into(),
        title: entry.manifest.surfaces.panel.as_ref()?.title.clone().into(),
    })
}

/// The panel Ctrl+Shift+E goes to: the first extension panel.
pub(super) fn first_extension_panel(cx: &App) -> Option<SharedString> {
    extensions::visible_panels(cx)
        .next()
        .map(|entry| entry.manifest.id.clone().into())
}

impl Workspace {
    /// The view of an extension panel, built on first use and kept while
    /// the window lives, so a reopened panel is as it was left.
    fn ensure_panel(
        &mut self,
        name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<SurfaceView> {
        let entry = extensions::panel(name, cx)?;
        if entry.manifest.dependencies.core && !self.core_context() {
            return None;
        }
        if let Some(view) = self.panels.get(entry.id()) {
            return Some(view.clone());
        }
        let view = extensions::build_panel(Host::new(cx.weak_entity(), entry.manifest.id.clone()), window, cx);
        self.panels.insert(entry.manifest.id.clone().into(), view.clone());
        Some(view)
    }

    fn render_panel(
        &mut self,
        panel: &PanelInfo,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let content = if panel.name == SESSIONS_PANEL {
            self.render_sessions(window, cx).into_any_element()
        } else {
            match self.ensure_panel(panel.name.as_ref(), window, cx) {
                Some(view) => {
                    self.rendered_panel = Some(panel.name.clone());
                    view.view.into_any_element()
                }
                None => div().p_4().text_sm().text_color(cx.theme().muted_foreground).child("Это расширение требует чат Proteus Core. Откройте такой чат, чтобы использовать эту панель.").into_any_element(),
            }
        };
        let header = self.render_panel_header(panel, cx).into_any_element();
        let panel_view = v_flex()
            .size_full()
            .child(header)
            .child(div().flex_1().min_h_0().w_full().child(content));
        if panel.name == SESSIONS_PANEL {
            self.session_panel_actions(panel_view, cx)
                .into_any_element()
        } else {
            panel_view.into_any_element()
        }
    }

    /// Moves the keyboard into a panel.
    fn focus_panel(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        if name == SESSIONS_PANEL {
            return self.session_list.focus.focus(window, cx);
        }
        match self.ensure_panel(name, window, cx) {
            Some(view) => view.focus.focus(window, cx),
            None => self.focus_handle.focus(window, cx),
        }
    }

    /// Whether the keyboard is in the panel `name`.
    fn panel_focused(&self, name: &str, window: &Window, cx: &App) -> bool {
        if name == SESSIONS_PANEL {
            return self.session_list.focus.contains_focused(window, cx)
                || self
                    .session_list
                    .filter
                    .focus_handle(cx)
                    .contains_focused(window, cx);
        }
        match extensions::panel(name, cx).and_then(|m| self.panels.get(m.id())) {
            Some(view) => view.focus.contains_focused(window, cx),
            None => true,
        }
    }

    /// The panel in the side panel, when it is open and can be shown.
    pub(super) fn shown_panel(&self, cx: &App) -> Option<PanelInfo> {
        info(prefs::visual(cx).sidebar.panel.as_deref()?, cx)
    }

    /// Shows a panel in the side panel; the keyboard goes there.
    pub(super) fn open_panel(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(panel) = info(name, cx) else {
            return;
        };
        if !self.begin_navigation(cx) {
            return;
        }
        prefs::update_visual(cx, |prefs| {
            prefs.sidebar.panel = Some(panel.name.to_string())
        });
        self.focus_panel(panel.name.as_ref(), window, cx);
    }

    /// A click on the icon of a panel in the rail: shows the panel, or
    /// closes the side panel when it already shows it.
    pub(super) fn press_panel(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let shown = self.shown_panel(cx).is_some_and(|panel| panel.name == name);
        if !shown || self.settings.is_some() {
            self.open_panel(name, window, cx);
            return;
        }
        let focused = self.panel_focused(name, window, cx);
        prefs::update_visual(cx, |prefs| prefs.sidebar.panel = None);
        if focused {
            self.focus_active(window, cx);
        }
    }

    /// Ctrl+Shift+E and Ctrl+Shift+H: to the panel, and from it back to
    /// the active chat.
    pub(super) fn toggle_panel(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let shown = self.shown_panel(cx).is_some_and(|panel| panel.name == name);
        // Retaining other tabs or applying a split's pending size cannot
        // change the pane id of an available tab.
        if shown
            && self.panel_focused(name, window, cx)
            && let Some(chat) = self.active_chat.as_deref()
            && super::tabs::tab_available(chat, cx)
            && let Some(pane) = self.layout.pane_of(chat)
        {
            let chat = chat.to_owned();
            self.activate_tab(pane, &chat, window, cx);
        } else {
            self.open_panel(name, window, cx);
        }
    }

    /// Brings an extension forward: its panel.
    pub(super) fn activate_extension(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_panel(id, window, cx);
    }
}
