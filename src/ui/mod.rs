use crate::ui::kit::{ButtonLabel as _, WorkspaceSurface as _};
mod actions;
mod badges;
mod chat;
mod chats;
mod chrome;
mod context;
mod decoration;
mod diff;
mod divider;
mod drag;
mod extensions;
mod fade;
mod floor;
mod format;
mod keys;
mod kit;
mod launcher;
mod layout_readiness;
mod motion;
mod navigation;
mod notifications;
mod operations;
mod panels;
mod picker;
mod prefs;
mod projects;
mod render_image;
pub(crate) mod reorder;
mod search;
mod selection;
mod settings;
#[path = "../../vendor/proteus-ui/gpui/mod.rs"]
mod surfaces;
use crate::primitives::control_metrics;
use surfaces::controls as shared;
mod state;
mod tabs;
mod terminal;
mod theme;
mod tip;
mod wheel;
mod workspace;

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::*;
use gpui_kit::*;

use crate::preferences::SESSIONS_PANEL;
use crate::tabs::Edge;
use crate::ui::chrome::WorkspaceRequest;
use crate::ui::motion::Spinner;
pub use launcher::Launcher;
use workspace::Status;
use workspace::Workspace;
pub(crate) use workspace::startup::Preparation;

gpui_kit::actions!(
    proteus_native,
    [
        ToggleSettings,
        ToggleFiles,
        ToggleSessions,
        NewSession,
        NewTerminal,
        NextSettingsPage,
        PreviousSettingsPage,
        FocusSettingsSearch,
        DismissSettings,
        NextTab,
        PreviousTab,
        NavigateBack,
        NavigateForward,
        CloseTab,
        ReopenClosedTab,
        SplitRight,
        SplitDown,
        FocusPaneLeft,
        FocusPaneRight,
        FocusPaneUp,
        FocusPaneDown,
        ZoomIn,
        ZoomOut,
        ZoomReset
    ]
);

pub(crate) const SETTINGS_CONTEXT: &str = "ProteusSettings";

pub fn init(cx: &mut App, preferences: anyhow::Result<crate::preferences::Preferences>) {
    theme::init(cx);
    drag::init(cx);
    tip::init(cx);
    // Command shortcuts are bound by `prefs::init` from the preferences.
    prefs::init(cx, preferences);
    cx.bind_keys([
        KeyBinding::new("alt-down", NextSettingsPage, Some(SETTINGS_CONTEXT)),
        KeyBinding::new("alt-up", PreviousSettingsPage, Some(SETTINGS_CONTEXT)),
        KeyBinding::new("ctrl-f", FocusSettingsSearch, Some(SETTINGS_CONTEXT)),
        KeyBinding::new("escape", DismissSettings, Some(SETTINGS_CONTEXT)),
    ]);
    panels::bind_keys(cx);
    settings::bind_keys(cx);
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Settings and the chat share this transient drag. Clear it here,
        // even when the ordinary sidebar is not mounted after cancellation.
        if !cx.has_active_drag() {
            self.sidebar_drag = None;
        }
        motion::drive(window, cx);
        self.record_navigation(cx);
        let theme = cx.theme();
        let workspace_insets = self.workspace_insets.clone();
        let workspace = cx.weak_entity();
        let root = v_flex()
            .size_full()
            .on_prepaint(move |bounds, window, cx| {
                let insets = (window.viewport_size().width - bounds.size.width).max(px(0.));
                if workspace_insets.replace(insets) != insets {
                    let workspace = workspace.clone();
                    window.defer(cx, move |_, cx| {
                        let _ = workspace.update(cx, |_, cx| cx.notify());
                    });
                }
            })
            .track_focus(&self.focus_handle)
            .capture_any_mouse_down(|event: &MouseDownEvent, window, cx| {
                if event.button == MouseButton::Left {
                    drag::begin_press(window, cx);
                }
            })
            .on_mouse_down(
                MouseButton::Navigate(NavigationDirection::Back),
                cx.listener(|this, _, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                    this.navigate(NavigationDirection::Back, window, cx);
                }),
            )
            .on_mouse_down(
                MouseButton::Navigate(NavigationDirection::Forward),
                cx.listener(|this, _, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                    this.navigate(NavigationDirection::Forward, window, cx);
                }),
            )
            // The window root already paints the background.
            .text_color(theme.foreground)
            .on_action(
                cx.listener(|this, _: &ToggleSettings, window, cx| {
                    this.toggle_settings(window, cx)
                }),
            )
            .on_action(cx.listener(|this, _: &ToggleFiles, window, cx| {
                if this.settings.is_none()
                    && let Some(name) = panels::first_extension_panel(cx)
                {
                    this.toggle_panel(name.as_ref(), window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &ToggleSessions, window, cx| {
                if this.settings.is_none() {
                    this.toggle_panel(SESSIONS_PANEL, window, cx);
                }
            }))
            .on_action(
                cx.listener(|this, _: &NewSession, window, cx| this.new_session(None, window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &NewTerminal, window, cx| {
                    this.open_terminal(None, window, cx)
                }),
            )
            .on_action(cx.listener(|this, _: &NextTab, window, cx| this.step_tab(1, window, cx)))
            .on_action(
                cx.listener(|this, _: &PreviousTab, window, cx| this.step_tab(-1, window, cx)),
            )
            .on_action(cx.listener(|this, _: &NavigateBack, window, cx| {
                this.navigate(NavigationDirection::Back, window, cx)
            }))
            .on_action(cx.listener(|this, _: &NavigateForward, window, cx| {
                this.navigate(NavigationDirection::Forward, window, cx)
            }))
            .on_action(
                cx.listener(|this, _: &CloseTab, window, cx| this.close_active_tab(window, cx)),
            )
            .on_action(cx.listener(|this, _: &ReopenClosedTab, window, cx| {
                this.reopen_closed_tab(window, cx)
            }))
            .on_action(cx.listener(|this, _: &SplitRight, window, cx| {
                this.split_active(Edge::Right, window, cx)
            }))
            .on_action(cx.listener(|this, _: &SplitDown, window, cx| {
                this.split_active(Edge::Bottom, window, cx)
            }))
            .on_action(cx.listener(|this, _: &FocusPaneLeft, window, cx| {
                this.focus_neighbor(Edge::Left, window, cx)
            }))
            .on_action(cx.listener(|this, _: &FocusPaneRight, window, cx| {
                this.focus_neighbor(Edge::Right, window, cx)
            }))
            .on_action(cx.listener(|this, _: &FocusPaneUp, window, cx| {
                this.focus_neighbor(Edge::Top, window, cx)
            }))
            .on_action(cx.listener(|this, _: &FocusPaneDown, window, cx| {
                this.focus_neighbor(Edge::Bottom, window, cx)
            }))
            .on_action(|_: &ZoomIn, _, cx| prefs::update_visual(cx, |prefs| prefs.view.zoom(1)))
            .on_action(|_: &ZoomOut, _, cx| prefs::update_visual(cx, |prefs| prefs.view.zoom(-1)))
            .on_action(|_: &ZoomReset, _, cx| prefs::update_visual(cx, |prefs| prefs.view.zoom(0)))
            .on_drop(cx.listener(|this, _: &tabs::SplitDrag, _, cx| this.finish_resize(cx)))
            .on_drop(cx.listener(|this, _: &workspace::SidebarDrag, _, cx| {
                this.finish_sidebar_resize(cx)
            }));
        if matches!(self.status, Status::Ready) {
            self.sync_window_title(window, cx);
            self.sync_badges(window, cx);
        }
        let root = root
            .child(self.render_top_bar(window, cx))
            .child(drag::release_boundary());
        let previous_panel = self.rendered_panel.take();
        let root = match &self.status {
            Status::Starting => root.child(centered(
                h_flex()
                    .gap_2()
                    .child(Spinner::new())
                    .child("Запуск Proteus…"),
            )),
            Status::Failed(error) => root.child(centered(
                v_flex()
                    .max_w(prefs::scaled(720.))
                    .gap_2()
                    .child(div().font_semibold().child("Proteus недоступен"))
                    .child(
                        div()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(error.clone()),
                    )
                    .child(
                        h_flex().pt_2().child(
                            kit::button("workspace-restart")
                                .icon(Lucide::RotateCcw)
                                .faded_label("Перезапустить")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    cx.emit(WorkspaceRequest::Open(this.workspace_path.clone()))
                                })),
                        ),
                    ),
            )),
            Status::Ready => {
                let rail = self.render_rail(cx);
                let (radius, chrome, panel) = (
                    cx.theme().radius_lg,
                    cx.theme().status_bar,
                    cx.theme().sidebar,
                );
                let main = match self.settings.clone() {
                    Some(settings) => motion::switch_in(
                        div().flex_1().min_w_0().h_full().child(settings),
                        "settings-screen",
                    )
                    .into_any_element(),
                    None => {
                        let width = window.viewport_size().width - self.workspace_insets.get();
                        let available = prefs::unscaled(width, window) - chrome::RAIL_WIDTH;
                        let max_sidebar = prefs::scaled((available - tabs::MIN_WIDTH).max(0.));
                        let (sidebar, extent, sliding) = self
                            .render_sidebar(max_sidebar, window, cx)
                            .map_or((None, Rems::ZERO, false), |(sidebar, extent, sliding)| {
                                (Some(sidebar), extent, sliding)
                            });
                        let remaining = available
                            - prefs::unscaled(extent.to_pixels(window.rem_size()), window);
                        let tabs = self.render_tabs(
                            remaining.max(0.),
                            sliding.then_some(available.max(0.)),
                            window,
                            cx,
                        );
                        motion::switch_in(
                            h_flex()
                                .flex_1()
                                .min_w_0()
                                .h_full()
                                .bg(panel)
                                .children(sidebar)
                                .child(tabs)
                                .workspace_surface(radius, chrome),
                            "chat-screen",
                        )
                        .into_any_element()
                    }
                };
                root.child(
                    h_flex()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .bg(chrome)
                        .child(rail)
                        .child(main),
                )
            }
        };
        if previous_panel != self.rendered_panel {
            for (panel, hidden) in [(previous_panel.as_ref(), true), (self.rendered_panel.as_ref(), false)] {
                if let Some(view) = panel.and_then(|name| self.panels.get(name)) {
                    extensions::set_panel_hidden(view, hidden, cx);
                }
            }
        }
        root
    }
}

fn centered(content: impl IntoElement) -> Div {
    h_flex()
        .flex_1()
        .min_h_0()
        .w_full()
        .p_8()
        .items_center()
        .justify_center()
        .child(content)
}

impl Workspace {
    fn toggle_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings.is_some() {
            if self.begin_navigation(cx) {
                self.focus_active_chat(window, cx);
            }
        } else {
            self.open_settings(window, cx);
        }
    }

    fn sync_window_title(&mut self, window: &mut Window, cx: &App) {
        let project = chrome::folder_name(self.active_project_path());
        let session = self.space_root_key();
        let title = session.as_ref().map(|dir| self.session_title_text(dir, cx));
        if let Some(title) = format::window_title_change(&self.window_title, title, &project) {
            window.set_window_title(&title);
            self.window_title = title;
        }
    }
}
