//! Server calls of a chat: sending, stopping, answers and session config.

use std::sync::Arc;

use gpui_kit::*;
use proteus_contracts::app_protocol::AppRunStatus;
use proteus_contracts::app_protocol::config::ConfigSummary;
use proteus_contracts::app_protocol::http::SendRequest;
use proteus_contracts::contracts::{ApprovalCacheScope, UserInputRequest, UserInputResponse};
use proteus_contracts::domain::{MessageId, RunOptions};

use super::activity_dock::ActivityId;
use super::draft::SavedDraft;
use super::notice::Problem;
use super::{Chat, ChatEvent};
use crate::context_usage::ContextUsage;

enum SendFailure {
    Timeout,
    Rejected(String),
}

pub(super) enum QueueCommand {
    Edit,
    Discard,
    Resend,
}

pub(super) enum AnswerAction<'a> {
    Send,
    Skip(&'a str),
    Dismiss,
}

fn needs_inactive_catalog(config: &ConfigSummary) -> bool {
    let inactive = |provider: &str| config.model.as_ref().is_none_or(|m| m.provider != provider);
    // A newly saved connection can be absent from model_options until the
    // first full discovery. The local summary already carries its export.
    config
        .model_options
        .iter()
        .any(|option| inactive(&option.provider))
        || config
            .components
            .iter()
            .flat_map(|c| &c.exports)
            .any(|export| export.slot == "model" && inactive(&export.module_id))
}

#[cfg(test)]
#[::core::prelude::v1::test]
fn new_connection_without_a_preset_needs_inactive_catalog_discovery() {
    use proteus_contracts::app_protocol::config::{
        ConfigComponent, ConfigComponentExport, ConfigModel,
    };
    let mut config = ConfigSummary {
        model: Some(ConfigModel {
            provider: "current".into(),
            ..Default::default()
        }),
        components: vec![ConfigComponent {
            id: "worker".into(),
            exports: vec![
                ConfigComponentExport {
                    slot: "model".into(),
                    module_id: "current".into(),
                },
                ConfigComponentExport {
                    slot: "tool".into(),
                    module_id: "other".into(),
                },
            ],
        }],
        ..Default::default()
    };
    assert!(!needs_inactive_catalog(&config));
    config.components[0].exports[1].slot = "model".into();
    assert!(needs_inactive_catalog(&config));
}

impl Chat {
    pub fn load_config(&mut self, cx: &mut Context<Self>) {
        if !self.supports_core() {
            return;
        }
        self.config_generation = self.config_generation.wrapping_add(1);
        let generation = self.config_generation;
        let chat = cx.weak_entity();
        // A ready pump batch can contain both a cleared reload error and a
        // module revision. Only the newest request in this effect cycle can
        // publish a config; don't start the older HTTP pipeline.
        cx.defer(move |cx| {
            let _ = chat.update(cx, |this, cx| {
                if this.config_generation == generation {
                    this.read_local_config(generation, cx);
                }
            });
        });
    }

    fn read_local_config(&mut self, generation: u64, cx: &mut Context<Self>) {
        let dir = self.session.dir().to_path_buf();
        self.call_result(
            cx,
            move |api| api.local_config(&dir),
            move |this, result, cx| {
                if this.config_generation != generation {
                    return;
                }
                match result {
                    Ok(config) => {
                        this.apply_local_config(config, cx);
                    }
                    Err(error) => {
                        this.notice.problem(
                            Problem::Config,
                            format!("Не удалось загрузить настройки: {error:#}"),
                        );
                        cx.notify();
                    }
                }
            },
        );
    }

    pub(in crate::ui) fn apply_local_config(
        &mut self,
        config: ConfigSummary,
        cx: &mut Context<Self>,
    ) -> Arc<ConfigSummary> {
        let config = self.apply_config(config, cx);
        let generation = self.config_generation;
        let dir = self.session.dir().to_path_buf();
        self.call_result(
            cx,
            move |api| api.active_config(&dir),
            move |this, result, cx| {
                if this.config_generation != generation {
                    return;
                }
                if let Ok(config) = result {
                    let discover_inactive = needs_inactive_catalog(&config);
                    this.apply_config(config, cx);
                    if !discover_inactive {
                        return;
                    }
                }
                this.refresh_full_config(cx);
            },
        );
        config
    }

    /// A tunnel can come up after Core. A successful turn or explicitly
    /// opening session settings can recover an incomplete catalog without
    /// reloading the profile, clearing the picker, or replaying a command.
    pub(in crate::ui) fn retry_model_catalog(chat: &Entity<Self>, cx: &mut App) {
        let state = chat.read(cx);
        if state.supports_core()
            && state.catalog_read != Some(state.config_generation)
            && state.session.config.as_ref().is_some_and(|config| {
                config
                    .model_catalog_error
                    .as_deref()
                    .is_some_and(|e| !e.trim().is_empty())
            })
        {
            chat.update(cx, |chat, cx| chat.refresh_full_config(cx));
        }
    }

    fn refresh_full_config(&mut self, cx: &mut Context<Self>) {
        let generation = self.config_generation;
        if self.catalog_read == Some(generation) {
            return;
        }
        self.catalog_read = Some(generation);
        let dir = self.session.dir().to_path_buf();
        self.call_result(
            cx,
            move |api| api.config(&dir),
            move |this, result, cx| {
                if this.catalog_read != Some(generation) {
                    return;
                }
                this.catalog_read = None;
                if this.config_generation != generation {
                    return;
                }
                match result {
                    Ok(config) => {
                        this.apply_config(config, cx);
                    }
                    Err(error) => {
                        this.notice.problem(
                            Problem::Config,
                            format!("Не удалось загрузить настройки: {error:#}"),
                        );
                        cx.notify();
                    }
                }
            },
        );
    }

    pub(super) fn load_context(&mut self, cx: &mut Context<Self>) {
        if !self.supports_core() {
            return;
        }
        if let Some(generation) = self.context_requests.request() {
            self.fetch_context(generation, cx);
        }
    }

    fn fetch_context(&mut self, generation: u64, cx: &mut Context<Self>) {
        let dir = self.session.dir().to_path_buf();
        let Some(api) = self.api.clone() else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { api.context_usage(&dir) })
                .await;
            this.update(cx, |this, cx| {
                let completed = this.context_requests.finish(generation);
                if completed.apply {
                    match result {
                        Ok(snapshot) => {
                            this.notice.clear_problem(Problem::Context);
                            this.projection_revision(snapshot.projection_revision, cx);
                            this.session.context = snapshot
                                .latest_usage
                                .as_ref()
                                .map(ContextUsage::from_snapshot);
                            cx.emit(ChatEvent::state_changed());
                        }
                        Err(error) => {
                            this.notice.problem(
                                Problem::Context,
                                format!("Не удалось обновить контекст: {error:#}"),
                            );
                        }
                    }
                    cx.notify();
                }
                if let Some(generation) = completed.next {
                    this.fetch_context(generation, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// Sends the composer text and images; the server queues them while a
    /// run is active. A refused message returns to an empty composer.
    pub(super) fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.readonly.is_some() {
            return;
        }
        if self.codex.is_some() {
            self.send_codex(window, cx);
            return;
        }
        if !self.session.can_submit() || self.attachments_loading {
            return;
        }
        let draft_source = self.composer.read(cx).text();
        let draft_text = match draft_source.as_str() {
            Some(text) => text.to_owned(),
            None => String::from(draft_source),
        };
        let text = draft_text.trim();
        if text.is_empty() && self.attachments.is_empty() {
            return;
        }
        self.attachment_generation = self.attachment_generation.wrapping_add(1);
        let draft = std::mem::take(&mut self.attachments);
        // A failed send returns its receipt text. Keep a separate original
        // only when trimming changed what went on the wire.
        let (text, original) = if text.len() == draft_text.len() {
            (draft_text, None)
        } else {
            (text.to_owned(), Some(draft_text))
        };
        let request = SendRequest {
            id: Some(format!("run-{}", uuid::Uuid::new_v4().simple())),
            text,
            images: Vec::new(),
            options: RunOptions::default(),
            session_dir: self.session.dir().to_path_buf(),
        };
        let request_id = request.id.clone().expect("local sends have a request id");
        let queued = self
            .session
            .pending
            .as_ref()
            .map(|pending| pending.queued_user_messages.as_slice())
            .unwrap_or_default();
        self.session.feedback.begin_send(
            request_id.clone(),
            request.text.clone(),
            draft.clone(),
            queued,
        );
        self.composer.update(cx, |state, cx| {
            state.clean(window, cx);
            state.focus(window, cx);
        });
        self.clear_notice(cx);
        self.show_sent_message(cx);
        cx.emit(ChatEvent::Sent);
        cx.notify();
        let Some(api) = self.api.clone() else {
            return;
        };
        let session_id = self.session.durable_id();
        let images = draft.images();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let mut request = request;
                    request.images = images
                        .into_iter()
                        .map(|image| image.encode())
                        .collect::<anyhow::Result<_>>()
                        .map_err(|error| {
                            SendFailure::Rejected(format!(
                                "Не удалось подготовить вложения: {error:#}"
                            ))
                        })?;
                    let receipt = api.send_releasing_large_images(&mut request).map_err(|error| {
                        if crate::api::is_timeout(&error) {
                            SendFailure::Timeout
                        } else {
                            SendFailure::Rejected(format!(
                                "Core не подтвердил приём сообщения.\n{error:#}"
                            ))
                        }
                    })?;
                    let first_input = receipt.get("accepted").and_then(serde_json::Value::as_bool)
                        == Some(true)
                        && api.finish_session_draft(&request.session_dir);
                    let message_id = receipt
                        .get("message_id")
                        .and_then(|id| serde::Deserialize::deserialize(id).ok());
                    Ok::<_, SendFailure>((message_id, first_input))
                })
                .await;
            let Ok(owner) = this.read_with(cx, |this, _| this.window_handle) else {
                return;
            };
            owner
                .update(cx, |_, window, cx| {
                    this.update(cx, |this, cx| {
                        if matches!(result, Err(SendFailure::Timeout)) {
                            let session = &mut this.session;
                            session
                                .feedback
                                .timeout(&request_id, original, &session.execution);
                            cx.notify();
                            return;
                        }
                        let (message_id, first_input) =
                            result.as_ref().copied().unwrap_or_default();
                        let restore =
                            this.session
                                .feedback
                                .complete(&request_id, result.is_ok(), message_id);
                        if first_input {
                            // The HTTP acknowledgement and stream echo can arrive in
                            // either order. Never title a replacement or a failed send.
                            if this.session.durable_id() == session_id
                                && this.session.transcript.entries().is_empty()
                                && let Some(send) = this
                                    .session
                                    .feedback
                                    .visible_sends()
                                    .next()
                                    .filter(|s| s.id == request_id)
                            {
                                ChatEvent::first_input(&send.text, session_id, cx);
                            }
                            cx.emit(ChatEvent::DraftSubmitted);
                        }
                        let Err(SendFailure::Rejected(error)) = result else {
                            cx.notify();
                            return;
                        };
                        let Some(sent_text) = restore else {
                            // The server already echoed this message. Restoring it
                            // after a transport error would encourage a duplicate.
                            cx.notify();
                            return;
                        };
                        let draft_text = original.unwrap_or(sent_text);
                        if !this.has_draft(cx) {
                            this.composer
                                .update(cx, |state, cx| state.set_value(draft_text, window, cx));
                            this.attachments = draft;
                        } else {
                            this.saved_drafts.push(SavedDraft::new(draft_text, draft));
                        }
                        this.show_notice(error, cx);
                        cx.notify();
                    })
                })
                .ok();
        })
        .detach();
    }

    pub(super) fn stop_from_keyboard(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.session.connected || !self.session.running() {
            return false;
        }
        self.stop(cx);
        true
    }

    pub(super) fn stop(&mut self, cx: &mut Context<Self>) {
        if self.codex.is_some() {
            self.stop_codex(cx);
            return;
        }
        let Some(run) = &self.session.execution.active else {
            return;
        };
        let (dir, run_id) = (self.session.dir().to_path_buf(), run.run_id.clone());
        let expected = run_id.clone();
        self.call_result(
            cx,
            move |api| api.cancel(&dir, &run_id),
            move |this, result, cx| {
                if let Err(error) = result
                    && this.session.execution.active.as_ref().is_some_and(|run| {
                        run.run_id == expected && run.status == AppRunStatus::Running
                    })
                {
                    this.show_notice(
                        format!("Core не подтвердил запрос на остановку.\n{error:#}"),
                        cx,
                    );
                }
            },
        );
    }

    /// Resolve only the displayed live requests. Retain acknowledged IDs until
    /// the SSE snapshot removes them so key repeats and clicks cannot resend.
    pub(super) fn resolve_approval(
        &mut self,
        approval_id: String,
        approved: bool,
        cache: ApprovalCacheScope,
        cx: &mut Context<Self>,
    ) {
        self.resolve_approvals(&[approval_id], approved, cache, cx);
    }

    pub(super) fn resolve_approvals(
        &mut self,
        ids: &[String],
        approved: bool,
        cache: ApprovalCacheScope,
        cx: &mut Context<Self>,
    ) {
        if !self.session.connected || !self.supports_core() {
            return;
        }
        let Some(pending) = self.session.pending.as_ref() else {
            return;
        };
        let live: Vec<_> = ids
            .iter()
            .filter(|id| {
                pending
                    .approvals
                    .iter()
                    .any(|request| &request.approval_id == *id)
                    && self.approvals_in_flight.insert((*id).clone())
            })
            .cloned()
            .collect();
        if live.is_empty() {
            return;
        }
        cx.notify();
        let dir = self.session.dir().to_path_buf();
        let connection = self.core_connection();
        self.call_result(
            cx,
            move |api| {
                let errors: Vec<_> = live
                    .into_iter()
                    .filter_map(|id| {
                        api.approve(&dir, &id, approved, cache)
                            .err()
                            .map(|error| (id, format!("{error:#}")))
                    })
                    .collect();
                Ok(errors)
            },
            move |chat, result, cx| {
                if chat.core_connection() != connection {
                    return;
                }
                if let Ok(errors) = result
                    && !errors.is_empty()
                {
                    for (id, _) in &errors {
                        chat.approvals_in_flight.remove(id);
                    }
                    let details = errors
                        .into_iter()
                        .map(|(_, error)| error)
                        .collect::<Vec<_>>()
                        .join(
                            "
",
                        );
                    chat.show_notice(
                        format!(
                            "Не удалось передать решение агенту.
{details}"
                        ),
                        cx,
                    );
                }
            },
        );
    }

    pub(super) fn advance_pending_question(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(ActivityId::Question(id)) = self.activity_dock.pending_target()
            && self.user_input_request(&id).is_some()
            && self.reveal_pending_activity(&ActivityId::Question(id.clone()), cx)
        {
            self.next_question(&id, window, cx);
        }
    }

    /// An explicit shortcut answers only the approval whose details are visible.
    pub(super) fn approve_from_composer(&mut self, held: bool, cx: &mut Context<Self>) -> bool {
        let Some(ActivityId::Approval(id)) = self.activity_dock.pending_target() else {
            return false;
        };
        let activity = ActivityId::Approval(id.clone());
        if !held
            && self.session.connected
            && self.session.pending.as_ref().is_some_and(|pending| {
                pending
                    .approvals
                    .iter()
                    .any(|request| request.approval_id == id)
            })
            && !super::requests::request_fresh(&activity, self)
            && self.reveal_pending_activity(&activity, cx)
        {
            self.resolve_approval(id, true, ApprovalCacheScope::None, cx);
        }
        true
    }

    /// Composer Escape denies only the approval whose details are visible.
    pub(super) fn deny_pending(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(ActivityId::Approval(id)) = self.activity_dock.selected().cloned() else {
            return false;
        };
        let live = self.session.pending.as_ref().is_some_and(|pending| {
            pending
                .approvals
                .iter()
                .any(|request| request.approval_id == id)
        });
        if !live {
            return false;
        }
        self.resolve_approval(id, false, ApprovalCacheScope::None, cx);
        true
    }

    pub(super) fn delete_queued(&mut self, message_id: MessageId, cx: &mut Context<Self>) {
        self.queue_command(message_id, QueueCommand::Discard, cx);
    }

    pub(super) fn queue_command(
        &mut self,
        id: MessageId,
        command: QueueCommand,
        cx: &mut Context<Self>,
    ) {
        if self.queue_busy || !self.session.connected || !self.supports_core() {
            return;
        }
        let Some(row) = self
            .session
            .pending
            .as_ref()
            .and_then(|p| p.queued_user_messages.iter().find(|q| q.message_id == id))
        else {
            return;
        };
        let resend = matches!(command, QueueCommand::Resend);
        if resend && (!row.retained || self.session.running()) {
            return;
        }
        let draft = if matches!(command, QueueCommand::Edit) {
            let images = self
                .session
                .feedback
                .queued_images
                .get(&id)
                .cloned()
                .unwrap_or_default();
            if images.len() != row.image_count {
                return;
            }
            Some(SavedDraft::new(row.text.clone(), images))
        } else {
            None
        };
        let dir = self.session.dir().to_owned();
        self.queue_busy = true;
        cx.notify();
        self.call_in_window(
            cx,
            move |api| {
                if resend {
                    api.resend_queued(&dir, id)
                } else {
                    api.delete_queued(&dir, id)
                }
            },
            move |this, result, window, cx| {
                this.queue_busy = false;
                if let Err(error) = result {
                    this.show_notice(format!("{error:#}"), cx);
                    return;
                }
                if let Some(draft) = draft {
                    // The run can consume this row before the DELETE reaches Core.
                    // Only an acknowledged removal can be restored for editing.
                    let key = draft.id.clone();
                    this.saved_drafts.push(draft);
                    if this.composer.focus_handle(cx).is_focused(window) {
                        this.restore_draft(&key, window, cx);
                    }
                } else if resend {
                    this.show_latest(cx);
                    cx.emit(ChatEvent::Sent);
                }
            },
        );
    }

    /// Keep the editable draft until the server removes the request.
    pub(super) fn submit_user_input(
        &mut self,
        request_id: &str,
        action: AnswerAction<'_>,
        cx: &mut Context<Self>,
    ) {
        let Some(request) = self.user_input_request(request_id) else {
            return;
        };
        let response = match action {
            AnswerAction::Dismiss => UserInputResponse::empty(),
            AnswerAction::Send => self.user_input.response(request, cx),
            AnswerAction::Skip(question) => {
                let mut response = self.user_input.response(request, cx);
                response.answers.remove(question);
                response
            }
        };
        let dir = self.session.dir().to_path_buf();
        let connection = self.core_connection();
        let id = request_id.to_owned();
        self.answers_in_flight.insert(id.clone());
        self.clear_notice(cx);
        cx.notify();
        let sent_id = id.clone();
        self.call_result(
            cx,
            move |api| api.answer_user_input(&dir, &sent_id, response),
            move |chat, result, cx| {
                // An ACK is not a new snapshot. Keep the guard until the
                // request disappears, even if another input arrives first.
                if let Err(error) = result
                    && chat.core_connection() == connection
                    && chat.answers_in_flight.remove(&id)
                {
                    chat.show_notice(format!("Не удалось отправить ответ: {error:#}"), cx);
                }
            },
        );
    }

    pub(super) fn user_input_request(&self, request_id: &str) -> Option<&UserInputRequest> {
        if !self.supports_core() || self.answers_in_flight.contains(request_id) {
            return None;
        }
        self.session.pending_user_input(request_id)
    }

    /// Publish one immutable snapshot for both Chat and any command reply.
    pub(in crate::ui) fn apply_config(
        &mut self,
        config: ConfigSummary,
        cx: &mut Context<Self>,
    ) -> Arc<ConfigSummary> {
        self.config_generation = self.config_generation.wrapping_add(1);
        self.notice.clear_problem(Problem::Config);
        if let Some(error) = &config.model_catalog_error {
            if self
                .session
                .config
                .as_ref()
                .and_then(|c| c.model_catalog_error.as_ref())
                != Some(error)
            {
                self.notice.problem(
                    Problem::Catalog,
                    format!("Не удалось загрузить каталог моделей: {error}"),
                );
            }
        } else {
            self.notice.clear_problem(Problem::Catalog);
        }
        let prior_path = self
            .session
            .config
            .as_ref()
            .and_then(|config| config.config_path.as_deref());
        let profile_changed = prior_path != config.config_path.as_deref();
        let config = Arc::new(config);
        self.session.config = Some(config.clone());
        cx.notify();
        if profile_changed {
            cx.emit(ChatEvent::ProfileChanged);
        }
        cx.emit(ChatEvent::state_changed());
        config
    }
}

#[cfg(test)]
#[::core::prelude::v1::test]
fn catalog_recovery_is_single_flight_and_a_late_read_cannot_undo_a_switch() {
    use super::Session;
    use crate::api::Api;
    use std::{
        io::{BufRead, BufReader, Write},
        net::TcpListener,
        rc::Rc,
    };
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let api = Api::new(
        &format!("http://{}", listener.local_addr().unwrap()),
        "fixture",
    );
    let mut app = ::gpui::TestAppContext::single();
    app.update(|cx| {
        gpui_kit::init(cx);
        crate::ui::prefs::init_in_memory(cx);
    });
    let window = app.add_empty_window();
    let view = window.update(|w, cx| {
        cx.new(|cx| {
            let mut chat = Chat::base(
                None,
                WeakEntity::new_invalid(),
                Session::new("child".into()),
                Rc::new(|_, _, _| None),
                w,
                cx,
            );
            chat.api = Some(api);
            chat
        })
    });
    let serve = std::thread::spawn(move || {
        for epoch in [17, 18] {
            let (mut socket, _) = listener.accept().unwrap();
            let mut request = BufReader::new(&socket).lines();
            assert!(
                request
                    .next()
                    .unwrap()
                    .unwrap()
                    .starts_with("GET /config?session_dir=child ")
            );
            assert!(request.any(|line| line.unwrap().is_empty()));
            let body = serde_json::to_string(&ConfigSummary {
                module_epoch: epoch,
                ..Default::default()
            })
            .unwrap();
            write!(socket, "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",body.len()).unwrap();
        }
    });
    for switched in [false, true] {
        window.update(|_, cx| {
            view.update(cx, |chat, cx| {
                chat.apply_config(
                    ConfigSummary {
                        model_catalog_error: Some("offline".into()),
                        ..Default::default()
                    },
                    cx,
                );
            });
            Chat::retry_model_catalog(&view, cx);
            Chat::retry_model_catalog(&view, cx);
            assert_eq!(
                view.read(cx).catalog_read,
                Some(view.read(cx).config_generation)
            );
            if switched {
                view.update(cx, |chat, cx| {
                    chat.apply_config(
                        ConfigSummary {
                            module_epoch: 42,
                            ..Default::default()
                        },
                        cx,
                    );
                });
            }
        });
        window.run_until_parked();
        window.update(|_, cx| {
            Chat::retry_model_catalog(&view, cx);
            let chat = view.read(cx);
            assert!(chat.catalog_read.is_none());
            let config = chat.session.config.as_ref().unwrap();
            assert_eq!(config.module_epoch, if switched { 42 } else { 17 });
            assert!(config.model_catalog_error.is_none());
        });
    }
    serve.join().unwrap();
}
