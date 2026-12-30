// Адаптировано из Zed: crates/ui/src/components/tab.rs, crates/workspace/src/pane.rs.
//! One tab of a strip: its look, clicks, drag and context menu. Pinned
//! tabs are compact and have no close button.

use crate::ui::context::RightClickMenu as _;
use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::catalog::CatalogLabels;
use super::document::Target as DocumentTarget;
use super::menu::TabMenu;
use super::strip_tab::{MAX_WIDTH, SURFACE_HEIGHT, StripTab, TabState};
use crate::shortcuts::Command;
use crate::tabs;
use crate::ui::chat::ChatState;
use crate::ui::drag;
use crate::ui::fade::faded;
use crate::ui::kit;
use crate::ui::prefs;
use crate::ui::workspace::Workspace;

/// How narrow a tab gets in a crowded strip before the strip scrolls.
pub(super) fn min_width(pinned: bool) -> Rems {
    if pinned {
        prefs::scaled(56.)
    } else {
        prefs::scaled(88.)
    }
}

/// Payload of a tab being dragged; the preview is a lifted copy of the tab.
#[derive(Clone)]
pub(in crate::ui) struct DraggedTab {
    pub id: SharedString,
    icon: Icon,
    title: SharedString,
    preview: bool,
}

impl Render for DraggedTab {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let foreground = cx.theme().tab_foreground;
        let style = window.text_style();
        let font_size = prefs::scaled(14.).to_pixels(window.rem_size());
        let width = window
            .text_system()
            .shape_line(
                self.title.clone(),
                font_size,
                &[style.to_run(self.title.len())],
                None,
            )
            .width();
        let width = (width + prefs::scaled(64.).to_pixels(window.rem_size())).clamp(
            prefs::scaled(120.).to_pixels(window.rem_size()),
            prefs::scaled(MAX_WIDTH).to_pixels(window.rem_size()),
        );
        drag::lifted(
            h_flex()
                .h(prefs::scaled(SURFACE_HEIGHT))
                .w(width)
                .min_w(width)
                .flex_none()
                .px_3()
                .gap_2()
                .text_sm()
                .text_color(foreground)
                .child(self.icon.clone().small())
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .when(self.preview, |title| title.italic())
                        .child(faded(self.title.clone())),
                ),
            cx,
        )
    }
}

struct TabLabel {
    icon: Icon,
    title: SharedString,
    tooltip: Option<SharedString>,
    busy: bool,
}

impl Workspace {
    #[cfg(test)]
    pub(in crate::ui) fn test_tab_title(&self, id: &str, cx: &App) -> SharedString {
        self.tab_label(id, None, &CatalogLabels::direct(&self.sessions), cx)
            .title
    }

    #[cfg(test)]
    pub(in crate::ui) fn test_tab_busy(&self, id: &str, cx: &App) -> bool {
        self.tab_label(
            id,
            self.chat_state(id, cx),
            &CatalogLabels::direct(&self.sessions),
            cx,
        )
        .busy
    }

    fn chat_state(&self, id: &str, cx: &App) -> Option<ChatState> {
        Some(self.chats.get(id)?.view.read(cx).session.state())
    }

    fn tab_label(
        &self,
        id: &str,
        chat_state: Option<ChatState>,
        labels: &CatalogLabels<'_>,
        cx: &App,
    ) -> TabLabel {
        if let Some(key) = tabs::chat_key(id) {
            let tooltip = match chat_state {
                Some(ChatState::Busy(text) | ChatState::Trouble(text)) => Some(text.into()),
                _ => None,
            };
            return TabLabel {
                icon: Icon::new(Lucide::MessageSquare),
                title: self
                    .session_title_from(&key, cx, || labels.summary(&key))
                    .into(),
                tooltip,
                busy: matches!(chat_state, Some(ChatState::Busy(_))),
            };
        }
        match DocumentTarget::resolve(id, cx) {
            Some(DocumentTarget::Operations) => TabLabel {
                icon: Icon::new(Lucide::ListChecks),
                title: "Задачи".into(),
                busy: false,
                tooltip: None,
            },
            Some(DocumentTarget::SavedSubagent(target)) => {
                // A reused path is not the same saved child.
                let row = self.sessions.iter().find(|summary| {
                    summary.proteus_session_id == Some(target.session.session_id)
                        && summary.key.proteus_dir() == Some(target.session.session_dir.as_path())
                });
                let title = row
                    .map(|summary| {
                        prefs::current(cx)
                            .sessions
                            .title(&summary.key)
                            .unwrap_or_else(|| crate::ui::format::session_title_text(summary))
                    })
                    .unwrap_or("Чат субагента");
                TabLabel {
                    icon: Icon::new(Lucide::MessageSquare),
                    title: title.into(),
                    busy: self.saved_child_running(&target, row),
                    tooltip: Some("Сохранённая история · только просмотр".into()),
                }
            }
            Some(DocumentTarget::Extension(document)) => TabLabel {
                icon: Icon::new(IconName::File),
                title: self
                    .space_views
                    .titles
                    .get(id)
                    .cloned()
                    .unwrap_or_else(|| document.title()),
                busy: false,
                tooltip: std::path::Path::new(document.argument)
                    .parent()
                    .filter(|parent| !parent.as_os_str().is_empty())
                    .map(|_| document.argument.to_owned().into()),
            },
            None => TabLabel {
                icon: Icon::new(IconName::File),
                title: id.to_string().into(),
                busy: false,
                tooltip: None,
            },
        }
    }

    pub(super) fn render_tab(
        &self,
        state: TabState,
        menu: TabMenu,
        labels: &CatalogLabels<'_>,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let pane = menu.pane;
        let id = menu.id.as_str();
        let chat_state = self.chat_state(id, cx);
        let label = self.tab_label(id, chat_state, labels, cx);
        let lifted = drag::is_source(&format!("tab:{id}"), cx);
        let icon = match chat_state {
            Some(ChatState::Trouble(_)) => Icon::new(IconName::TriangleAlert)
                .small()
                .tone(IconTone::Warning)
                .into_any_element(),
            _ => label.icon.clone().small().into_any_element(),
        };
        let dragged = DraggedTab {
            id: menu.id.clone(),
            icon: label.icon,
            title: label.title.clone(),
            preview: state.preview,
        };
        let click_id = menu.id.clone();
        let workspace = cx.weak_entity();
        StripTab::new(format!("tab-{id}"), label.title, state)
            .icon(icon)
            .busy(label.busy)
            .description(label.tooltip)
            .when(lifted, |tab| tab.opacity(drag::SOURCE_OPACITY))
            .when(!state.pinned, |tab| {
                let close_id = menu.id.clone();
                let keys = state
                    .active
                    .then(|| kit::command_keys(Command::CloseTab, cx))
                    .flatten();
                tab.on_close(
                    format!("tab-close-{id}"),
                    false,
                    keys.as_deref(),
                    cx,
                    move |this, window, cx| this.close_tab(&close_id, window, cx),
                )
            })
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                if event.click_count() > 1 {
                    this.keep_tab(&click_id, cx);
                } else {
                    this.activate_tab(pane, &click_id, window, cx);
                }
            }))
            .on_drag(dragged, {
                let workspace = cx.weak_entity();
                move |dragged, _, _, cx| {
                    drag::start(format!("tab:{}", dragged.id), cx);
                    workspace
                        .update(cx, |this, cx| {
                            this.tab_drag = true;
                            cx.notify();
                        })
                        .ok();
                    cx.new(|_| dragged.clone())
                }
            })
            .right_click_menu(move |popup, _, cx| menu.build(popup, &workspace, cx))
            .trigger_style(StyleRefinement::default().h_full().flex_none())
    }
}
