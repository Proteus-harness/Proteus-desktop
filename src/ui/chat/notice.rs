// По образцу Zed: crates/agent_ui/src/conversation_view/thread_view.rs
// (сообщение о результате рядом с ответом агента).
//! Only feedback on a local action floats over the thread. Turn outcomes
//! scroll with it; connectivity and background reads have a status line.

mod status;
pub(super) use status::Problem;

use crate::ui::kit::ButtonLabel as _;
use crate::ui::kit::Frame as _;
use std::time::{Duration, Instant};

use gpui_kit::component::*;
use gpui_kit::*;
use proteus_contracts::app_protocol::AppRunStatus;

use super::Chat;
use crate::ui::kit::Hint as _;
use crate::ui::{kit, motion, prefs, theme as colors};

const SHOWN: Duration = Duration::from_secs(4);
const PER_CHAR: Duration = Duration::from_millis(40);
const LONGEST: Duration = Duration::from_secs(12);
const CANCEL_WAIT: Duration = Duration::from_secs(10);
const CANCEL_PENDING: &str = "Запрос остановки принят. Core ещё не подтвердил завершение хода.";

fn notice_duration(text: &str) -> Duration {
    const SATURATED_CHARS: usize =
        (LONGEST.as_millis() - SHOWN.as_millis()).div_ceil(PER_CHAR.as_millis()) as usize;
    // Each Unicode scalar takes at most four bytes. A long diagnostic is
    // already at the deadline; do not walk its full payload on the UI thread.
    if text.len() >= 4 * SATURATED_CHARS {
        return LONGEST;
    }
    (SHOWN + PER_CHAR * text.chars().count() as u32).min(LONGEST)
}

#[derive(Default)]
pub(super) struct Notice {
    info: Option<Message>,
    turn: Option<Message>,
    problems: Vec<(Problem, Message)>,
    // Stream failures can precede their durable row by a few frames.
    turn_grace: Option<Task<()>>,
    cancel: Option<CancelNotice>,
    /// Counts the notes, so each one fades in afresh.
    count: usize,
    hide: Option<Task<()>>,
}

struct Message {
    text: SharedString,
    sequence: usize,
    shown_at: Instant,
}

struct CancelNotice {
    run_id: String,
    message: Option<Message>,
    _timer: Task<()>,
}

impl Notice {
    pub(super) fn clear_turn(&mut self) {
        self.turn = None;
        self.turn_grace = None;
    }

    // The footer shares space with pending sends but never changes the
    // server's message IDs, history cursor, selection or model context.
    fn inline(&self) -> Option<&Message> {
        self.turn
            .as_ref()
            .filter(|_| self.turn_grace.is_none())
            .or_else(|| self.cancel.as_ref()?.message.as_ref())
    }

    pub(super) fn inline_revision(&self) -> Option<usize> {
        self.inline().map(|message| message.sequence)
    }

    fn message(&mut self, text: SharedString) -> Message {
        self.count = self.count.wrapping_add(1);
        Message {
            text,
            sequence: self.count,
            shown_at: Instant::now(),
        }
    }
}

impl Chat {
    pub fn show_notice(&mut self, text: impl Into<SharedString>, cx: &mut Context<Self>) {
        let text = text.into();
        let stay = notice_duration(&text);
        let message = self.notice.message(text);
        self.notice.info = Some(message);
        self.notice.hide = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(stay).await;
            this.update(cx, |this, cx| {
                this.notice.info = None;
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    pub(super) fn clear_notice(&mut self, cx: &mut Context<Self>) {
        self.notice.hide = None;
        if self.notice.info.take().is_some() {
            cx.notify();
        }
    }

    pub(super) fn render_turn_note(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let message = self.notice.inline()?;
        Some(super::thread::copyable_note(
            "local-turn-note".into(),
            message.text.clone(),
            message.text.clone(),
            cx,
        ))
    }

    /// Core projects a settled failure as a system row in the live tail. Never
    /// search older turns or the text of a user, assistant or tool message.
    fn failure_in_chat(&self, message: &str) -> bool {
        if self.session.execution.active.is_some() {
            return false;
        }
        let Some(row) = self.session.transcript.entries().last() else {
            return false;
        };
        if row.role != crate::transcript::Role::System
            || row.tool.is_some()
            || row.subagent.is_some()
        {
            return false;
        }
        let Some((prefix, detail)) = row.text.split_once(": ") else {
            return false;
        };
        matches!(prefix, "AppServer error" | "AppServer timeout")
            && (detail.trim() == message.trim()
                || matches!(
                    (prefix, detail, message),
                    (
                        "AppServer error",
                        "turn failed",
                        "Выполнение завершилось с ошибкой"
                    ) | (
                        "AppServer timeout",
                        "turn timed out",
                        "Истекло время выполнения"
                    )
                ))
    }

    /// Stream, execution and replacement snapshot can arrive in either order.
    /// Give the row a chance to arrive without flashing a second copy. Local
    /// errors (failed send, attachment, etc.) still appear immediately.
    pub(super) fn show_stream_error(&mut self, text: String, cx: &mut Context<Self>) {
        if self.failure_in_chat(&text)
            || self.canceled_error(&text)
            || self
                .notice
                .turn
                .as_ref()
                .is_some_and(|m| m.text.as_str() == text)
        {
            return;
        }
        self.notice.turn = Some(self.notice.message(text.into()));
        cx.notify();
        self.notice.turn_grace = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(450))
                .await;
            this.update(cx, |this, cx| {
                this.notice.turn_grace = None;
                cx.notify();
            })
            .ok();
        }));
    }

    fn canceled_error(&self, detail: &str) -> bool {
        self.session.execution.active.is_none()
            && self.session.execution.last.as_ref().is_some_and(|last| {
                last.status == AppRunStatus::Canceled && last.error.as_deref() == Some(detail)
            })
    }

    /// A stream can report a failure before or after the authoritative
    /// snapshot. Keep an unmatched failure until the next turn, never both
    /// a local note and the corresponding system row.
    pub(super) fn sync_turn_notice(&mut self, cx: &mut Context<Self>) {
        if let Some(note) = self.notice.turn.as_ref()
            && (self.failure_in_chat(&note.text) || self.canceled_error(&note.text))
        {
            self.notice.clear_turn();
            cx.notify();
        }
        // Start once per authoritative CancelRequested run, including a
        // reconnect baseline. The timer only changes presentation.
        let Some(run) = self.session.stopping_run() else {
            self.notice.cancel = None;
            return;
        };
        if self
            .notice
            .cancel
            .as_ref()
            .is_some_and(|notice| notice.run_id == run.run_id)
        {
            return;
        }
        let run_id = run.run_id.clone();
        let expected = run_id.clone();
        let timer = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(CANCEL_WAIT).await;
            this.update(cx, |this, cx| {
                if !this
                    .notice
                    .cancel
                    .as_ref()
                    .is_some_and(|notice| notice.run_id == expected)
                {
                    return;
                }
                let message = this.notice.message(CANCEL_PENDING.into());
                this.notice
                    .cancel
                    .as_mut()
                    .expect("current cancellation")
                    .message = Some(message);
                cx.notify();
            })
            .ok();
        });
        self.notice.cancel = Some(CancelNotice {
            run_id,
            message: None,
            _timer: timer,
        });
    }

    fn dismiss_notice(&mut self, sequence: usize, cx: &mut Context<Self>) {
        if self
            .notice
            .info
            .as_ref()
            .is_some_and(|m| m.sequence == sequence)
        {
            self.clear_notice(cx);
        }
    }

    pub(super) fn render_notice(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let message = self.notice.info.as_ref()?;
        let text = message.text.clone();
        let sequence = message.sequence;
        let theme = cx.theme();
        let color = colors::glyph_color_on(IconTone::Muted, theme.popover, theme);
        let note = h_flex()
            .id("info")
            .min_w_0()
            .max_w(prefs::chat_width(cx))
            .gap_1()
            .pl_3()
            .pr_1()
            .py_0p5()
            .frame(cx)
            .border_color(theme.transparent)
            .bg(theme.popover)
            .text_xs()
            .text_color(color)
            .child(div().flex_1().min_w_0().child(text.clone()))
            .child(
                kit::Clipboard::new("notice-copy")
                    .value(text)
                    .hint("Копировать полный текст уведомления", cx)
                    .xsmall(),
            )
            .child(
                kit::button("notice-close")
                    .icon(IconName::Close)
                    .quiet(cx)
                    .xsmall()
                    .hint("Закрыть уведомление", cx)
                    .on_click(cx.listener(move |this, _, _, cx| this.dismiss_notice(sequence, cx))),
            );
        Some(
            v_flex()
                .absolute()
                .bottom_2()
                .left_0()
                .right_0()
                .px_6()
                .items_center()
                .child(motion::fade_in_if(
                    note,
                    ("info", sequence),
                    message.shown_at.elapsed() < motion::BASE * 2,
                )),
        )
    }
}

#[cfg(test)]
mod tests;
