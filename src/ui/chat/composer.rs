// Адаптировано из Zed: crates/agent_ui/src/conversation_view/thread_view.rs
// (send readiness, retained queued drafts and focus after sending).
use std::sync::Arc;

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
        let radius = theme.radius_lg;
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
                .children(dock.map(|dock| super::shared::dock(dock_background, radius).child(dock)))
                .child(
                    super::shared::writing_surface(input_background, radius)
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
                    let session = self.session.dir().to_path_buf();
                    kit::button("restart-agent")
                        .faded_label("Перезапустить")
                        .small()
                        .disabled(self.restarting_backend)
                        .on_click(move |_, _, cx| {
                            workspace
                                .update(cx, |workspace, cx| {
                                    workspace.restart_core(connection, &session, cx)
                                })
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
        let running = session.running();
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

        let mut uncertain = self.session.feedback.unconfirmed().peekable();
        super::shared::input_body()
            .children(
                (!self.saved_drafts.is_empty() || uncertain.peek().is_some()).then(|| {
                    v_flex()
                        .id("unsent-messages")
                        .max_h(prefs::scaled(160.))
                        .overflow_y_scrollbar()
                        .gap_1()
                        .children(
                            self.saved_drafts
                                .iter()
                                .map(|draft| {
                                    render_saved(draft, "Черновик", self.attachments_loading, cx)
                                })
                                .chain(uncertain.map(|draft| {
                                    render_saved(
                                        draft,
                                        "Доставка не подтверждена",
                                        self.attachments_loading,
                                        cx,
                                    )
                                })),
                        )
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
                            .child(div().flex_none().child(match stop {
                                Some(button) => button.into_any_element(),
                                None => self.send_button.clone().into_any_element(),
                            })),
                    ),
            )
    }
}

/// InputBase reads its state while building its frame. Keep that dependency
/// inside this view so cursor and text edits do not invalidate the thread.
/// The draft is local even when the event stream reconnects. Only submission
/// needs a live session (checked both on the button and in the send actions).
pub(super) struct ComposerInput {
    chat: WeakEntity<Chat>,
    state: Entity<TextareaState>,
}

impl ComposerInput {
    pub(super) fn new(chat: WeakEntity<Chat>, state: Entity<TextareaState>) -> Self {
        Self { chat, state }
    }
}

impl Render for ComposerInput {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let chat = self.chat.clone();
        kit::contain_scroll(
            Textarea::new(&self.state)
                .font_family(prefs::user_chat_font(cx))
                .text_size(prefs::chat_text(cx))
                .appearance(false)
                .bordered(false)
                .on_paste_mut(move |item, _, cx| {
                    chat.update(cx, |this, cx| this.attach_clipboard(item, cx))
                        .unwrap_or(false)
                }),
        )
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct SendButtonState {
    enabled: bool,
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
        let keys = if state.enter_sends {
            "Enter"
        } else {
            "Ctrl+Enter"
        };
        let chat = self.chat.clone();
        kit::icon_button("send")
            .icon(Lucide::ArrowUp)
            .hint_keys("Отправить", Some(keys), cx)
            .primary()
            .small()
            .disabled(!state.enabled)
            .on_click(move |_, window, cx| {
                chat.update(cx, |this, cx| this.send(window, cx)).ok();
            })
    }
}

/// Only locally saved drafts belong inside the composer.
fn unsent_row(caption: impl IntoElement, image_count: usize, label: &'static str, cx: &App) -> Div {
    let theme = cx.theme();
    h_flex()
        .gap_2()
        .px_2()
        .py_1()
        .rounded(theme.radius)
        .bg(theme.muted)
        .text_xs()
        .child(Icon::new(IconName::Inbox).xsmall().tone(IconTone::Warning))
        .child(
            div()
                .flex_none()
                .text_color(theme.muted_foreground)
                .child(label),
        )
        .child(div().flex_1().min_w_0().child(caption))
        .when(image_count > 0, |row| {
            let count = format::plural(image_count, "изображение", "изображения", "изображений");
            row.child(div().text_color(theme.muted_foreground).child(count))
        })
}

fn render_saved(
    draft: &SavedDraft,
    label: &'static str,
    loading: bool,
    cx: &Context<Chat>,
) -> impl IntoElement {
    let restore_id = draft.id.clone();
    let copy = Arc::clone(draft.text());
    unsent_row(faded(draft.caption()), draft.attachments.len(), label, cx)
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

pub(super) fn queued_bubble(
    message: &AppQueuedUserMessage,
    chat: &Chat,
    cx: &Context<Chat>,
) -> AnyElement {
    use super::actions::QueueCommand;
    let id = message.message_id;
    let disabled = !chat.session.connected || chat.queue_busy;
    let local = chat.session.feedback.queued_images.get(&id);
    let editable = message.image_count == local.map_or(0, |images| images.len());
    let label = if message.retained {
        "Черновик"
    } else {
        "В очереди"
    };
    let actions = h_flex()
        .h_5()
        .gap_1()
        .items_center()
        .text_xs()
        .text_color(cx.theme().chat_secondary_foreground)
        .child(label)
        .when(!editable, |row| {
            row.child(format!("· Изображений: {}", message.image_count))
        })
        .when(message.retained, |row| {
            row.child(
                kit::button("resend")
                    .icon(IconName::ArrowUp)
                    .quiet(cx)
                    .xsmall()
                    .hint("Отправить черновик", cx)
                    .disabled(disabled || chat.session.running())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.queue_command(id, QueueCommand::Resend, cx)
                    })),
            )
        })
        .child(
            kit::button("edit")
                .icon(Lucide::Pencil)
                .quiet(cx)
                .xsmall()
                .disabled(disabled || !editable)
                .hint(
                    if editable {
                        "Вернуть в поле для редактирования"
                    } else {
                        "Вложения недоступны на этом устройстве"
                    },
                    cx,
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.focus(window, cx);
                    this.queue_command(id, QueueCommand::Edit, cx);
                })),
        )
        .child(
            kit::button("discard")
                .icon(IconName::Close)
                .quiet(cx)
                .xsmall()
                .disabled(disabled)
                .hint(
                    if message.retained {
                        "Удалить черновик"
                    } else {
                        "Убрать из очереди"
                    },
                    cx,
                )
                .on_click(cx.listener(move |this, _, _, cx| this.delete_queued(id, cx))),
        );
    v_flex()
        .id(SharedString::from(format!("queue-{id}")))
        .pt_4()
        .w_full()
        .items_end()
        .gap_0p5()
        .children(local.and_then(|images| images.render_pending(cx)))
        .when(!message.text.is_empty(), |row| {
            row.child(super::thread::user_bubble(
                "queued-bubble".into(),
                gpui_kit::base::SelectableText::new(
                    "queued-text",
                    format::peek_block(&message.text, 8, 1024),
                ),
                cx,
            ))
        })
        .child(actions)
        .into_any_element()
}
