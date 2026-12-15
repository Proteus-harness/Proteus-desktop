// Адаптировано из Zed: crates/agent_ui/src/conversation_view/thread_view.rs
// (send readiness, retained queued drafts and focus after sending).
use std::rc::Rc;

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::button::ButtonVariants as _;
use gpui_kit::component::input::{Textarea, TextareaState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use proteus_contracts::app_protocol::AppQueuedUserMessage;

use super::draft::SavedDraft;
use super::{Chat, ComposerSlot};
use crate::ui::fade::faded;
use crate::ui::kit;
use crate::ui::kit::ButtonLabel as _;
use crate::ui::kit::Frame as _;
use crate::ui::kit::Hint as _;
use crate::ui::motion::Spinner;
use crate::ui::{format, prefs};

mod gap;
pub(super) use gap::INPUT_GAP;

/// Keep input controls and extension badges outside the scrolling subtree.
/// The chat owns the draft and all its event handlers. Reading it through
/// render_part still invalidates this panel on a chat change.
pub(super) struct ComposerPanel(pub(super) WeakEntity<Chat>);

impl Render for ComposerPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(chat) = self.0.upgrade() else {
            return Empty.into_any_element();
        };
        chat.render_part(cx, |chat, cx| {
            chat.render_composer(window, cx).into_any_element()
        })
    }
}

impl Chat {
    /// The composer with pending activity and widgets above the input.
    fn render_composer(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let caption_color = theme.muted_foreground;
        let input_background = kit::composer_background(theme);
        let dock_background = kit::composer_dock_background(theme);
        let dock = self.render_activity_dock(window, cx);
        let start = self.composer_extra(ComposerSlot::ControlsStart, cx);
        let end = self.composer_extra(ComposerSlot::ControlsEnd, cx);
        let banner = self.render_connection_banner(cx);
        h_flex().w_full().justify_center().px_6().pb_4().child(
            v_flex()
                .w_full()
                .max_w(prefs::chat_width(cx))
                .children(self.showing_saved_history().then(|| {
                    div()
                        .px_2()
                        .pb_1()
                        .text_xs()
                        .text_color(caption_color)
                        .child("Показана сохранённая история")
                }))
                .children(banner)
                .children(dock.map(|dock| {
                    div()
                        .mx_3()
                        .pb_2()
                        .mb_neg_2()
                        .surface_frame(cx)
                        .rounded_b(px(0.))
                        .bg(dock_background)
                        .child(dock)
                }))
                .child(
                    div()
                        .relative()
                        .surface_frame(cx)
                        .bg(input_background)
                        .child(self.render_input_box(start, end, cx)),
                ),
        )
    }

    fn render_connection_banner(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let reason = self.session.input_unavailable()?;
        let theme = cx.theme();
        let warning = crate::ui::theme::tone_surface(IconTone::Warning, 0.12, theme);
        let can_restart = self.core_connection().filter(|_| {
            self.session.link_error.is_some()
                && self.backend_stopped
                && self
                    .workspace
                    .upgrade()
                    .is_some_and(|workspace| workspace.read(cx).can_restart_core())
        });
        let workspace = self.workspace.clone();
        Some(
            h_flex()
                .min_h(prefs::scaled(36.))
                .mb_2()
                .px_3()
                .gap_2()
                .justify_between()
                .rounded(theme.radius)
                .border_1()
                .border_color(crate::ui::theme::tone_border(IconTone::Warning, theme))
                .bg(warning.fill)
                .text_color(warning.ink)
                .text_sm()
                .child(if self.restarting_backend {
                    "Запускаю агента…"
                } else {
                    reason
                })
                .children(can_restart.map(|connection| {
                    kit::button("restart-agent")
                        .faded_label("Перезапустить")
                        .small()
                        .disabled(self.restarting_backend)
                        .on_click(move |_, _, cx| {
                            workspace
                                .update(cx, |workspace, cx| workspace.restart_core(connection, cx))
                                .ok();
                        })
                }))
                .into_any_element(),
        )
    }

    fn render_input_box(
        &self,
        start: Option<AnyElement>,
        end: Option<AnyElement>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        self.update_send_button(cx);
        let session = &self.session;
        if self.composer_input.read(cx).connected != session.connected {
            self.composer_input.update(cx, |input, cx| {
                input.connected = session.connected;
                cx.notify();
            });
        }
        let running = session.running();
        let queued = session
            .pending
            .as_ref()
            .map(|pending| pending.queued_user_messages.as_slice())
            .unwrap_or_default();

        let attach = self.supports_core().then(|| {
            kit::button("attach")
                .when(!self.attachments_loading, |button| {
                    button.icon(IconName::Plus)
                })
                .when(self.attachments_loading, |button| {
                    button.child(Spinner::new().small())
                })
                .hint(
                    if self.attachments_loading {
                        "Загружаю изображения"
                    } else {
                        "Прикрепить изображения"
                    },
                    cx,
                )
                .quiet(cx)
                .small()
                .disabled(!self.can_pick_images())
                .on_click(cx.listener(|this, _, window, cx| this.choose_images(window, cx)))
        });
        let stop = (session.connected && running).then(|| {
            kit::icon_button("stop")
                .icon(IconName::Square)
                .hint_keys(
                    "Остановить",
                    Some(if cx.platform_info().is_mac() {
                        "Esc / ⌘C"
                    } else {
                        "Esc / Ctrl+C"
                    }),
                    cx,
                )
                .danger()
                .small()
                .on_click(cx.listener(|this, _, _, cx| this.stop(cx)))
        });

        v_flex()
            .w_full()
            .gap_1()
            .p_2()
            .children(
                (!self.saved_drafts.is_empty() || !queued.is_empty()).then(|| {
                    v_flex()
                        .id("unsent-messages")
                        .max_h(prefs::scaled(160.))
                        .overflow_y_scrollbar()
                        .gap_1()
                        .children(
                            self.saved_drafts
                                .iter()
                                .map(|draft| render_saved(draft, self.attachments_loading, cx)),
                        )
                        .children(queued.iter().map(|message| {
                            render_queued(message, session.connected && !running, cx)
                        }))
                }),
            )
            .children(self.render_attachments(cx))
            .child(self.composer_input.clone())
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_x_2()
                    .gap_y_1()
                    .children(attach)
                    .children(start)
                    .child(
                        h_flex()
                            .ml_auto()
                            .min_w_0()
                            .max_w_full()
                            .gap_2()
                            .children(end)
                            .children(stop.map(|button| button.flex_none()))
                            .child(div().flex_none().child(self.send_button.clone())),
                    ),
            )
    }
}

/// InputBase reads its state while building its frame. Keep that dependency
/// inside this view so cursor and text edits do not invalidate the thread.
pub(super) struct ComposerInput {
    chat: WeakEntity<Chat>,
    state: Entity<TextareaState>,
    connected: bool,
}

impl ComposerInput {
    pub(super) fn new(chat: WeakEntity<Chat>, state: Entity<TextareaState>) -> Self {
        Self {
            chat,
            state,
            connected: false,
        }
    }
}

impl Render for ComposerInput {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let chat = self.chat.clone();
        kit::contain_scroll(
            Textarea::new(&self.state)
                .font_family(prefs::user_chat_font(cx))
                .text_size(prefs::chat_text(cx))
                .disabled(!self.connected)
                .appearance(false)
                .bordered(false)
                .on_paste(move |item, _, cx| {
                    chat.update(cx, |this, cx| this.attach_clipboard(item, cx))
                        .unwrap_or(false)
                }),
        )
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct SendButtonState {
    enabled: bool,
    queues: bool,
    enter_sends: bool,
}

pub(super) struct SendButton {
    chat: WeakEntity<Chat>,
    state: Option<SendButtonState>,
}

impl SendButton {
    pub(super) fn new(chat: WeakEntity<Chat>) -> Self {
        Self { chat, state: None }
    }
}

impl Chat {
    pub(super) fn update_send_button(&self, cx: &mut Context<Self>) {
        let can_submit = self.session.can_submit();
        let state = SendButtonState {
            enabled: can_submit
                && (!self.composer_blank || !self.attachments.is_empty())
                && !self.attachments_loading,
            queues: can_submit && self.session.running() && self.supports_core(),
            enter_sends: self.enter_sends,
        };
        if self.send_button.read(cx).state != Some(state) {
            self.send_button.update(cx, |button, cx| {
                button.state = Some(state);
                cx.notify();
            });
        }
    }
}

impl Render for SendButton {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let state = self
            .state
            .expect("composer sets send state before rendering");
        let (icon, text) = if state.queues {
            (Lucide::ListPlus, "Добавить в очередь")
        } else {
            (Lucide::ArrowUp, "Отправить")
        };
        let keys = if state.enter_sends {
            "Enter"
        } else {
            "Ctrl+Enter"
        };
        let chat = self.chat.clone();
        kit::icon_button("send")
            .icon(icon)
            .hint_keys(text, Some(keys), cx)
            .primary()
            .small()
            .disabled(!state.enabled)
            .on_click(move |_, window, cx| {
                chat.update(cx, |this, cx| this.send(window, cx)).ok();
            })
    }
}

/// Local drafts and retained queue entries use the same row. Their
/// actions stay separate because their text and lifetime have different owners.
fn unsent_row(caption: impl IntoElement, image_count: usize, retained: bool, cx: &App) -> Div {
    let theme = cx.theme();
    h_flex()
        .gap_2()
        .px_2()
        .py_1()
        .rounded(theme.radius)
        .bg(theme.muted)
        .text_xs()
        .child(Icon::new(IconName::Inbox).xsmall().tone(if retained {
            IconTone::Warning
        } else {
            IconTone::Muted
        }))
        .when(retained, |row| {
            row.child(
                div()
                    .flex_none()
                    .text_color(theme.muted_foreground)
                    .child("Черновик"),
            )
        })
        .child(div().flex_1().min_w_0().child(caption))
        .when(image_count > 0, |row| {
            let count = format::plural(image_count, "изображение", "изображения", "изображений");
            row.child(div().text_color(theme.muted_foreground).child(count))
        })
}

fn render_saved(draft: &SavedDraft, loading: bool, cx: &Context<Chat>) -> impl IntoElement {
    let restore_id = draft.id.clone();
    let copy = Rc::clone(draft.text());
    unsent_row(faded(draft.caption()), draft.attachments.len(), true, cx)
        .child(
            kit::copy_button(
                SharedString::from(format!("copy-draft-{}", draft.id)),
                "Копировать текст черновика",
                move |_| Some(copy.as_ref().clone()),
            )
            .disabled(draft.text().is_empty()),
        )
        .child(
            kit::button(SharedString::from(format!("restore-draft-{}", draft.id)))
                .icon(IconName::Undo2)
                .hint("Вернуть в поле; текущий черновик сохранится отдельно", cx)
                .quiet(cx)
                .xsmall()
                .disabled(loading)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.restore_draft(&restore_id, window, cx)
                })),
        )
}

/// Plain text only. Bound the work before looking for line breaks or
/// trimming whitespace, even when a pasted document is one very long line.
fn queued_caption(text: &str) -> (&str, Option<SharedString>) {
    let prefix = &text[..text.floor_char_boundary(2048)];
    let visible = prefix.trim_start();
    if visible.is_empty() && prefix.len() < text.len() {
        return ("…", None);
    }
    let title = format::clip_slice(visible, 200);
    let rest = visible[title.len()..].trim();
    let mut detail = format::peek_block(rest, 5, 600);
    if prefix.len() < text.len() || !detail.lines().eq(rest.lines()) {
        detail.push('…');
    }
    (title, (!detail.is_empty()).then(|| detail.into()))
}

fn render_queued(
    message: &AppQueuedUserMessage,
    can_resend: bool,
    cx: &Context<Chat>,
) -> impl IntoElement {
    let message_id = message.message_id;
    let (title, detail) = queued_caption(&message.text);
    let caption = crate::ui::fade::caption(
        SharedString::from(format!("queued-caption-{message_id}")),
        title,
    )
    .description(detail);
    unsent_row(caption, message.image_count, message.retained, cx)
        .when(message.retained, |row| {
            row.child(
                kit::button(SharedString::from(format!("resend-queued-{message_id}")))
                    .icon(IconName::ArrowUp)
                    .hint("Отправить черновик", cx)
                    .quiet(cx)
                    .xsmall()
                    .disabled(!can_resend)
                    .on_click(
                        cx.listener(move |this, _, _, cx| this.resend_queued(message_id, cx)),
                    ),
            )
        })
        .child(
            kit::button(SharedString::from(format!("unqueue-{message_id}")))
                .icon(IconName::Close)
                .hint(
                    if message.retained {
                        "Удалить черновик"
                    } else {
                        "Убрать из очереди"
                    },
                    cx,
                )
                .quiet(cx)
                .xsmall()
                .on_click(cx.listener(move |this, _, _, cx| this.delete_queued(message_id, cx))),
        )
}

#[cfg(test)]
mod tests {
    use super::queued_caption;

    #[test]
    fn queued_caption_reveals_only_a_bounded_plain_text_continuation() {
        assert_eq!(queued_caption("  Заголовок  \n  "), ("Заголовок", None));
        for text in ["Вариант А", "**Вариант Б**"] {
            let message = format!("Заголовок\n{text}");
            let (title, detail) = queued_caption(&message);
            assert_eq!(title, "Заголовок");
            assert_eq!(detail.as_deref(), Some(text));
        }
        let (_, detail) = queued_caption("title\r\na\r\nb");
        assert_eq!(detail.as_deref(), Some("a\nb"));
        assert_eq!(queued_caption(&" ".repeat(4096)), ("…", None));
        let long = "🦀".repeat(500_000);
        let (title, detail) = queued_caption(&long);
        assert_eq!(title.chars().count(), 200);
        let detail = detail.unwrap();
        assert!(detail.len() <= 600 + '…'.len_utf8());
        assert!(detail.ends_with('…'));
        let (_, detail) = queued_caption("start\n1\n2\n3\n4\n5\n6");
        assert_eq!(detail.as_deref(), Some("1\n2\n3\n4\n5…"));
    }
}
