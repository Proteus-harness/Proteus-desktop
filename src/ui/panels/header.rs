//! The shared header with the panel's title and its own actions.

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::PanelInfo;
use crate::preferences::SESSIONS_PANEL;
use crate::shortcuts::Command;
use crate::ui::fade::faded;
use crate::ui::kit;
use crate::ui::kit::ButtonLabel as _;
use crate::ui::kit::Hint as _;
use crate::ui::search;
use crate::ui::workspace::Workspace;

impl Workspace {
    pub(super) fn render_panel_header(
        &self,
        panel: &PanelInfo,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let name = panel.name.as_ref();
        h_flex()
            .flex_none()
            .h_10()
            .pl_4()
            .pr_2()
            .gap_1()
            .when(name != SESSIONS_PANEL, |header| {
                header.child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_sm()
                        .font_semibold()
                        .child(faded(panel.title.clone())),
                )
            })
            .when(name == SESSIONS_PANEL, |header| {
                header
                    .child(
                        search::Search::new(
                            "sessions-search",
                            self.session_list.filter.clone(),
                            self.session_list.focus.clone(),
                            "Поиск по сессиям",
                        )
                        .title(panel.title.clone()),
                    )
                    .child(
                        kit::button("open-project-folder")
                            .icon(Lucide::FolderOpen)
                            .quiet(cx)
                            .small()
                            .hint("Открыть папку…", cx)
                            .on_click(cx.listener(|_, _, _, cx| {
                                cx.emit(crate::ui::chrome::WorkspaceRequest::ChooseFolder);
                            })),
                    )
                    .child(
                        kit::button("new-session")
                            .icon(IconName::Plus)
                            .quiet(cx)
                            .small()
                            .hint_keys(
                                "Новый чат",
                                kit::command_keys(Command::NewSession, cx).as_deref(),
                                cx,
                            )
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.new_session(None, window, cx)
                            })),
                    )
            })
    }
}
