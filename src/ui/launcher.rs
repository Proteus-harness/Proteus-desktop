//! What the window shows: the folder picker until a folder is chosen, then
//! the workspace of that folder. Once running, folder navigation opens an
//! existing project chat; an explicit restart replaces the server.

use crate::ui::kit::ButtonLabel as _;
use std::path::PathBuf;

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::button::{ButtonVariant, ButtonVariants as _};
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::chrome::{self, Projects, WorkspaceRequest};
use super::prefs;
use super::workspace::{DetachedWorkspace, Status, Workspace};
use crate::launch::{LaunchOptions, StartupIntent, Target};
use crate::ui::fade::faded;
use crate::ui::kit;
use crate::ui::kit::Pressable as _;

mod config;

pub struct Launcher {
    tooltips: Entity<gpui_kit::base::TooltipOverlay>,
    stage: Stage,
    target: Target,
    focus: FocusHandle,
    preparation: Option<super::Preparation>,
    startup: StartupIntent,
    agent: crate::conversations::AgentKind,
    _appearance: Subscription,
}

enum Stage {
    Picking {
        error: Option<SharedString>,
    },
    Ready {
        _requests: Subscription,
        view: Entity<Workspace>,
    },
}

impl Stage {
    fn ready(view: Entity<Workspace>, window: &Window, cx: &mut Context<Launcher>) -> Self {
        let subscription = cx.subscribe_in(
            &view,
            window,
            |this, _, request: &WorkspaceRequest, window, cx| match request {
                WorkspaceRequest::Open(path) => this.open(path.clone(), window, cx),
                WorkspaceRequest::ChooseFolder => this.choose_folder(window, cx),
                WorkspaceRequest::OpenConfig(path) => this.select_config(path.clone(), window, cx),
            },
        );
        Self::Ready {
            _requests: subscription,
            view,
        }
    }
}

impl Launcher {
    /// A tab window reuses its workspace's server and existing view entities.
    pub(super) fn from_workspace(
        view: Entity<Workspace>,
        target: Target,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        prefs::initialize_visual_window(window, cx);
        let agent = view.read(cx).windows.new_chat_agent();
        let stage = Stage::ready(view, window, cx);
        Self {
            _appearance: prefs::observe_appearance(window, cx),
            tooltips: super::tip::layer(window, cx),
            stage,
            target,
            focus: cx.focus_handle(),
            preparation: None,
            startup: StartupIntent::Restore,
            agent,
        }
    }

    pub(in crate::ui) fn ready_workspace(&self) -> Option<Entity<Workspace>> {
        match &self.stage {
            Stage::Ready { view, .. } => Some(view.clone()),
            Stage::Picking { .. } => None,
        }
    }

    fn open_detached_workspace(
        seed: DetachedWorkspace,
        cx: &mut App,
    ) -> Task<anyhow::Result<(AnyWindowHandle, Entity<Workspace>)>> {
        let opened = gpui_kit::open_window(crate::window_options(cx), cx, move |window, cx| {
            let (view, target) = seed.mount(window, cx);
            cx.new(|cx| Self::from_workspace(view, target, window, cx))
        });
        cx.spawn(async move |cx| {
            let (handle, launcher) = opened.await?;
            let workspace = launcher
                .read_with(cx, |launcher, _| launcher.ready_workspace())
                .expect("new tab window has a workspace");
            Ok((handle, workspace))
        })
    }

    /// Starts the workspace right away when `options` name one.
    pub fn new(
        workspace: Option<PathBuf>,
        target: Target,
        agent: crate::conversations::AgentKind,
        preparation: Option<super::Preparation>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::with_startup(
            workspace,
            target,
            agent,
            preparation,
            StartupIntent::Restore,
            window,
            cx,
        )
    }

    fn with_startup(
        workspace: Option<PathBuf>,
        target: Target,
        agent: crate::conversations::AgentKind,
        preparation: Option<super::Preparation>,
        startup: StartupIntent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        prefs::initialize_visual_window(window, cx);
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let mut launcher = Self {
            _appearance: prefs::observe_appearance(window, cx),
            tooltips: super::tip::layer(window, cx),
            stage: Stage::Picking { error: None },
            target,
            preparation,
            startup,
            agent,
            focus,
        };
        if let Some(workspace) = workspace {
            launcher.open(workspace, window, cx);
        }
        launcher
    }

    /// Shows `path` in the window; an open workspace and its server close.
    fn open(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let workspace = match path.canonicalize() {
            Ok(path) if path.is_dir() => path,
            _ => {
                let message = format!("Папка недоступна: {}", path.display());
                prefs::update(cx, |prefs| prefs.recent.forget(&path));
                match &mut self.stage {
                    Stage::Picking { error } => *error = Some(message.into()),
                    Stage::Ready { view, .. } => {
                        view.update(cx, |this, cx| this.report(message, cx))
                    }
                }
                cx.notify();
                return;
            }
        };
        if let Stage::Ready { view, .. } = &self.stage {
            let current = view.read(cx);
            // A workspace whose server is gone opens again: that restarts it.
            let failed = matches!(current.status, Status::Failed(_));
            if current.workspace_path == workspace && !failed {
                return;
            }
            let running = if failed { 0 } else { current.running_chats(cx) };
            if running > 0 {
                let origin = view.entity_id();
                if view.update(cx, |view, cx| view.can_leave_settings(cx)) {
                    self.confirm_switch(origin, workspace, running, window, cx);
                }
                return;
            }
        }
        self.replace(workspace, window, cx);
    }

    /// Asks before a folder switch ends runs that are still going.
    fn confirm_switch(
        &mut self,
        origin: EntityId,
        workspace: PathBuf,
        running: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let launcher = cx.entity().downgrade();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let (launcher, workspace) = (launcher.clone(), workspace.clone());
            alert
                .title("Открыть другую папку?")
                .description(format!(
                    "Агент ещё работает (чатов: {running}). Сервер этой папки закроется, \
                     и работа прервётся."
                ))
                .ok_text("Открыть")
                .ok_variant(ButtonVariant::Danger)
                .show_cancel(true)
                .cancel_text("Отмена")
                .on_ok(move |_, window, cx| {
                    launcher
                        .update(cx, |this, cx| {
                            if this
                                .ready_workspace()
                                .is_some_and(|view| view.entity_id() == origin)
                            {
                                this.replace(workspace.clone(), window, cx);
                            }
                        })
                        .ok();
                    true
                })
        });
    }

    fn replace(&mut self, workspace: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        // An editor or Save may have become active while a dialog was open.
        // Project entry, restart and native workspace replacement share this guard.
        if let Stage::Ready { view, .. } = &self.stage
            && !view.update(cx, |view, cx| view.begin_navigation(cx))
        {
            return;
        }
        prefs::touch_recent(&workspace, cx);
        let startup = std::mem::take(&mut self.startup);
        let options = LaunchOptions {
            workspace,
            target: self.target.clone(),
            agent: self.agent,
            startup,
        };
        let preparation = self.preparation.take();
        let view = cx.new(|cx| {
            Workspace::new(
                options,
                preparation,
                Self::open_detached_workspace,
                window,
                cx,
            )
        });
        self.stage = Stage::ready(view, window, cx);
        cx.notify();
    }

    fn choose_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Открыть".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            this.update_in(cx, |this, window, cx| match &this.stage {
                // Opening a folder selects its existing chat when available.
                Stage::Ready { view, .. } => {
                    view.update(cx, |view, cx| view.open_project(path, window, cx))
                }
                Stage::Picking { .. } => this.open(path, window, cx),
            })
            .ok();
        })
        .detach();
    }

    fn render_picker(&self, error: Option<SharedString>, cx: &Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let recent: Vec<_> = prefs::current(cx).recent.iter().collect();
        let has_recent = !recent.is_empty();
        let labels = chrome::recent_labels(&recent);
        let rows = recent
            .into_iter()
            .zip(labels)
            .enumerate()
            .map(|(index, (path, name))| {
                let exists = path.is_dir();
                let shown = if exists {
                    path.display().to_string()
                } else {
                    format!("{} · папка не найдена", path.display())
                };
                h_flex()
                    .id(("recent-workspace", index))
                    .px_3()
                    .py_2()
                    .gap_3()
                    .items_center()
                    .rounded(theme.radius)
                    .when(exists, |row| {
                        let path = path.to_path_buf();
                        row.cursor_pointer()
                            .pressable(cx)
                            .hover(|row| row.bg(theme.list_hover))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open(path.clone(), window, cx)
                            }))
                    })
                    .when(!exists, |row| row.opacity(0.5))
                    .child(Icon::new(Lucide::Folder).small().tone(IconTone::Muted))
                    .child(
                        v_flex()
                            .min_w_0()
                            .child(div().text_sm().font_medium().child(faded(name)))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(faded(shown)),
                            ),
                    )
            });
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .bg(theme.background)
            .child(
                v_flex()
                    .w(prefs::scaled(480.))
                    .gap_4()
                    .child(
                        v_flex()
                            .gap_1()
                            .child(div().text_2xl().font_semibold().child("Proteus"))
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(theme.muted_foreground)
                                    .child("Выберите рабочую папку агента."),
                            ),
                    )
                    .children(error.map(|error| {
                        div()
                            .text_sm()
                            .text_color(crate::ui::theme::danger_text(&theme))
                            .child(error)
                    }))
                    .when(has_recent, |column| {
                        column.child(
                            v_flex()
                                .gap_1()
                                .child(
                                    div()
                                        .px_2()
                                        .text_xs()
                                        .font_semibold()
                                        .text_color(theme.muted_foreground)
                                        .child("Недавние"),
                                )
                                .children(rows),
                        )
                    })
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                kit::button("choose-workspace")
                                    .icon(Lucide::FolderOpen)
                                    .faded_label("Открыть папку…")
                                    .primary()
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.choose_folder(window, cx)
                                    })),
                            )
                            .child(
                                kit::button("picker-settings")
                                    .icon(Lucide::Settings)
                                    .faded_label("Настройки")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.open_configuration_settings(window, cx)
                                    })),
                            ),
                    ),
            )
            .into_any_element()
    }
}

impl Focusable for Launcher {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for Launcher {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        match &self.stage {
            Stage::Ready {
                view: workspace, ..
            } => div()
                .relative()
                .size_full()
                .child(super::wheel::layer())
                .child(workspace.clone())
                .child(self.tooltips.clone())
                .into_any_element(),
            Stage::Picking { error } => {
                let launcher = cx.weak_entity();
                let chooser = launcher.clone();
                let projects = Projects::new(
                    move |path, window, cx| {
                        launcher
                            .update(cx, |this, cx| this.open(path, window, cx))
                            .ok();
                    },
                    move |window, cx| {
                        chooser
                            .update(cx, |this, cx| this.choose_folder(window, cx))
                            .ok();
                    },
                );
                v_flex()
                    .relative()
                    .size_full()
                    .track_focus(&self.focus)
                    .child(super::wheel::layer())
                    .child(chrome::picker_top_bar(projects, window, cx))
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .child(self.render_picker(error.clone(), cx)),
                    )
                    .child(self.tooltips.clone())
                    .into_any_element()
            }
        }
    }
}
