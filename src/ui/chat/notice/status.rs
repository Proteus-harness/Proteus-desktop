//! One non-floating status line. A connection problem always takes precedence
//! over background reads, and recovery of one read cannot erase another.
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{Chat, Notice};
use crate::ui::kit::{self, ButtonLabel as _, Hint as _};
use crate::ui::prefs;
use crate::ui::tip::Tip as _;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::ui::chat) enum Problem {
    Restore,
    Config,
    Profile,
    Catalog,
    Context,
    History,
    HistoryChanged,
}

impl Notice {
    pub(in crate::ui::chat) fn clear_problem(&mut self, kind: Problem) {
        self.problems.retain(|(key, _)| *key != kind);
    }

    pub(in crate::ui::chat) fn problem(&mut self, kind: Problem, text: impl Into<SharedString>) {
        self.clear_problem(kind);
        let message = self.message(text.into());
        self.problems.push((kind, message));
    }
}

impl Chat {
    pub(in crate::ui) fn restore_problem(&mut self, message: String, cx: &mut Context<Self>) {
        self.notice.problem(Problem::Restore, message);
        cx.notify();
    }

    fn connection_status(&self) -> Option<&'static str> {
        if self.restarting_backend {
            return Some("Запускаю агента…");
        }
        let reason = self.session.input_unavailable()?;
        if self.session.link_error.is_none() {
            return Some(reason);
        }
        Some(if self.session.external.is_some() {
            "Codex отключён. Чат и черновик сохранены"
        } else if self.backend_stopped {
            "Агент остановлен"
        } else if self.api.is_none() {
            "Не удалось подключить чат"
        } else {
            "Переподключение…"
        })
    }

    pub(in crate::ui::chat) fn render_status(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (caption, detail, dismiss) = if let Some(reason) = self.connection_status() {
            let detail = self
                .session
                .link_error
                .clone()
                .filter(|_| !self.restarting_backend);
            (Some(reason), detail, None)
        } else {
            let (_, message) = self.notice.problems.last()?;
            (None, Some(message.text.clone()), Some(message.sequence))
        };
        let can_restart = self.core_connection().filter(|_| {
            self.session.link_error.is_some()
                && self.backend_stopped
                && self
                    .workspace
                    .upgrade()
                    .is_some_and(|workspace| workspace.read(cx).can_restart_core())
        });
        let workspace = self.workspace.clone();
        let line = h_flex()
            .debug_selector(|| "chat-status".into())
            .w_full()
            .min_w_0()
            .max_w(prefs::chat_width(cx))
            .px_2()
            .pb_1()
            .gap_1()
            .text_xs()
            .text_color(cx.theme().chat_secondary_foreground)
            .children(caption.map(|text| div().flex_initial().min_w_0().truncate().child(text)))
            .when_some(detail, |line, text| {
                // A multi-line Core report must not displace the composer.
                // Preserve the complete diagnostic in the hint and clipboard.
                let summary = if text.contains(['\n', '\r']) {
                    SharedString::from(
                        text.lines()
                            .find(|line| !line.trim().is_empty())
                            .unwrap_or("Подробности"),
                    )
                } else {
                    text.clone()
                };
                line.child(
                    div()
                        .id("chat-status-detail")
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .tip_text(text.clone())
                        .child(summary),
                )
                .child(
                    kit::Clipboard::new("chat-status-copy")
                        .value(text)
                        .hint("Копировать подробности", cx)
                        .xsmall(),
                )
            })
            .children(dismiss.map(|seq| {
                kit::button("chat-status-close")
                    .icon(IconName::Close)
                    .quiet(cx)
                    .xsmall()
                    .hint("Скрыть сообщение", cx)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.notice
                            .problems
                            .retain(|(_, message)| message.sequence != seq);
                        cx.notify();
                    }))
            }))
            .children(can_restart.map(|connection| {
                let session = self.session.dir().to_path_buf();
                kit::button("restart-agent")
                    .faded_label("Перезапустить")
                    .quiet(cx)
                    .small()
                    .disabled(self.restarting_backend)
                    .on_click(move |_, _, cx| {
                        workspace
                            .update(cx, |workspace, cx| {
                                workspace.restart_core(connection, &session, cx)
                            })
                            .ok();
                    })
            }));
        Some(
            h_flex()
                .w_full()
                .justify_center()
                .px_6()
                .child(line)
                .into_any_element(),
        )
    }
}
