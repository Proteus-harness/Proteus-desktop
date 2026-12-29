//! Codex binds to the common transcript, renderer, input and scroller directly.
mod batch;
mod controls;
mod history;
mod requests;
mod state;
pub(super) use state::RunState;

use super::{Chat, ChatEvent, ComposerExtras, Session};
use crate::agents::codex::{DeltaKind, Event, Item, ItemKind, Model, Opened, ThreadHandle};
use crate::transcript::{Change, Transcript};
use gpui_kit::*;
use serde_json::Value;
use std::collections::HashMap;

pub(super) struct Binding {
    pub handle: ThreadHandle,
    pub models: std::sync::Arc<[Model]>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub pending: Vec<requests::Request>,
    pub answers: HashMap<(String, String), Entity<gpui_kit::component::input::InputState>>,
    pub selected: HashMap<(String, String), String>,
    pub responding: Vec<Value>,
    pub archive: Option<Transcript>,
    live_headroom: usize,
    pub next_cursor: Option<String>,
    pub cursor_chain: Vec<Option<String>>,
    pub page_rows: std::collections::VecDeque<usize>,
    pub oldest_page: usize,
    pub newest_page: usize,
    history_flight: history::PageFlight,
    pub history_exhausted: bool,
    pub history_epoch: u64,
    pub history_cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
    awaiting_first_input: bool,
    pub send_generation: u64,
    pub sending: Option<Send>,
    plan: Option<controls::Plan>,
}
pub(super) struct Send {
    generation: u64,
    local: String,
    // Keep the exact composer contents only until the canonical echo.
    draft: Option<SharedString>,
}

impl Send {
    fn reconcile_user_echo(&mut self, transcript: &mut Transcript, item: &Item) {
        // Resume can replay an already identified user row with the same
        // text. It is not an echo of this send and must keep its old row key.
        if let ItemKind::User { text } = &item.kind
            && self
                .draft
                .take_if(|draft| {
                    draft.trim() == text.trim()
                        && !transcript.external_contains(&item.turn_id, &item.id)
                })
                .is_some()
        {
            transcript.external_reidentify("", &self.local, &item.turn_id, &item.id);
        }
    }
}

#[cfg(test)]
mod send_tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn duplicate_user_text_in_retained_codex_history_does_not_claim_an_optimistic_send() {
        fn user(turn: &str, id: &str) -> Item {
            Item {
                turn_id: turn.into(),
                id: id.into(),
                kind: ItemKind::User {
                    text: "same prompt".into(),
                },
                status: "completed".into(),
                timestamp_ms: None,
            }
        }

        let mut transcript = Transcript::default();
        transcript.external_upsert(user("old-turn", "old-item"));
        transcript.external_upsert(user("", "local-send:7"));
        let mut send = Send {
            generation: 7,
            local: "local-send:7".into(),
            draft: Some("same prompt  ".into()),
        };
        let old_key = transcript.entries()[0].key;
        let optimistic_key = transcript.entries()[1].key;

        // Resync passes the same history item through the live reducer.
        let replay = user("old-turn", "old-item");
        send.reconcile_user_echo(&mut transcript, &replay);
        transcript.external_upsert(replay);
        assert!(send.draft.is_some());
        assert_eq!(
            transcript.external_identity(old_key),
            Some(("old-turn", "old-item"))
        );
        assert_eq!(
            transcript.external_identity(optimistic_key),
            Some(("", "local-send:7"))
        );

        // A fresh canonical echo still reuses the optimistic row and clears
        // the exact retained draft, even when its text equals an old prompt.
        let accepted = user("current-turn", "new-item");
        send.reconcile_user_echo(&mut transcript, &accepted);
        transcript.external_upsert(accepted);
        assert!(send.draft.is_none());
        assert_eq!(transcript.entries().len(), 2);
        assert_eq!(
            transcript.external_identity(old_key),
            Some(("old-turn", "old-item"))
        );
        assert_eq!(
            transcript.external_identity(optimistic_key),
            Some(("current-turn", "new-item"))
        );
    }
}

impl Drop for Binding {
    fn drop(&mut self) {
        self.history_cancel
            .store(true, std::sync::atomic::Ordering::Release);
    }
}

impl Binding {
    fn prune_requests(&mut self) {
        let live: std::collections::HashSet<_> = self
            .pending
            .iter()
            .map(|request| request.id.to_string())
            .collect();
        self.answers
            .retain(|(request, _), _| live.contains(request));
        self.selected
            .retain(|(request, _), _| live.contains(request));
        self.responding.retain(|id| live.contains(&id.to_string()));
    }
}

impl Chat {
    pub(in crate::ui) fn new_codex(
        opened: Opened,
        models: std::sync::Arc<[Model]>,
        is_new: bool,
        workspace: WeakEntity<crate::ui::workspace::Workspace>,
        extras: ComposerExtras,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let Opened {
            handle,
            events,
            metadata,
            history,
        } = opened;
        let mut session = Session::from_key(proteus_tabs::ChatKey::Codex(metadata.id.clone()));
        session.connected = handle.is_connected();
        let state = RunState::resumed(handle.current_turn());
        session.external = Some(state);
        for item in history.data {
            session.transcript.external_upsert(item);
        }
        let (_, live_headroom) = session.transcript.external_trim_budget(50, 8 * 1024 * 1024);
        let mut chat = Self::base(None, workspace, session, extras, window, cx);
        chat.composer.update(cx, |state, cx| {
            state.set_placeholder("Сообщение для Codex", window, cx)
        });
        let saved =
            crate::ui::prefs::current(cx)
                .codex_selection
                .selection(&metadata.id, is_new, &models);
        // A catalog default is only a display hint. Send None until the
        // server chose a model or the user explicitly selected one.
        let (model, effort) = match saved {
            Some(saved) => (Some(saved.model), saved.effort),
            None => (metadata.model, metadata.effort),
        };
        chat.codex = Some(Binding {
            handle,
            models,
            model,
            effort,
            pending: vec![],
            answers: HashMap::new(),
            selected: HashMap::new(),
            responding: vec![],
            archive: None,
            live_headroom,
            next_cursor: history.next_cursor,
            cursor_chain: vec![None],
            page_rows: Default::default(),
            oldest_page: 0,
            newest_page: 0,
            history_flight: Default::default(),
            history_exhausted: false,
            history_epoch: 0,
            history_cancel: Default::default(),
            awaiting_first_input: is_new && chat.session.transcript.entries().is_empty(),
            send_generation: 0,
            sending: None,
            plan: None,
        });
        let rows = chat.session.transcript.entries().len();
        chat.apply_change(
            Change::Spliced {
                start: 0,
                removed: 0,
                inserted: rows,
            },
            cx,
        );
        chat._pump = Some(cx.spawn(async move |this, cx| {
            while let Ok(first) = events.recv().await {
                let mut batch = vec![first];
                for _ in 1..128 {
                    match events.try_recv() {
                        Ok(event) => batch.push(event),
                        Err(_) => break,
                    }
                }
                if this
                    .update(cx, |this, cx| {
                        let mut events = batch.into_iter().peekable();
                        while let Some(first) = events.next() {
                            let headroom = this.codex.as_ref().map_or(0, |b| b.live_headroom);
                            let event = batch::coalesce(
                                first,
                                &mut events,
                                &this.session.transcript,
                                headroom,
                            );
                            this.apply_codex(event, cx);
                        }
                        cx.notify();
                    })
                    .is_err()
                {
                    return;
                }
                super::stream_batch::yield_after_batch().await;
            }
            let reason = events
                .disconnect_reason()
                .unwrap_or_else(|| "Codex app-server закрыл соединение".into());
            this.update(cx, |this, cx| {
                this.apply_codex(Event::Disconnected(reason), cx)
            })
            .ok();
        }));
        chat
    }

    fn apply_codex(&mut self, event: Event, cx: &mut Context<Self>) {
        if let Event::Resynced {
            current_turn,
            history,
        } = event
        {
            // Resubscription repairs the existing chat. Keep its draft, frozen
            // reader window and scroll anchor; only reconcile the bounded tail.
            for item in history {
                self.apply_codex(Event::ItemUpsert(item), cx);
            }
            let binding = self.codex.as_ref().expect("Codex binding");
            let state = self.session.external.as_mut().expect("Codex state");
            *state = RunState::resumed(current_turn);
            state.waiting = !binding.pending.is_empty();
            self.session.connected = binding.handle.is_connected();
            self.session.link_error = None;
            cx.emit(ChatEvent::state_changed());
            return;
        }
        self.pause_codex_before_eviction(&event, cx);
        let Some(binding) = &mut self.codex else {
            return;
        };
        let state = self.session.external.as_mut().expect("Codex state");
        let mut settled = false;
        let mut rejected = None;
        let append_bound = match &event {
            Event::Delta(delta) => Some(delta.text.len()),
            _ => None,
        };
        let change = match event {
            Event::SubscriptionSuspended => {
                self.session.connected = false;
                Change::None
            }
            Event::ResyncStarted => {
                self.session.connected = false;
                binding.pending.clear();
                binding.answers.clear();
                binding.selected.clear();
                binding.responding.clear();
                state.waiting = false;
                Change::None
            }
            Event::Resynced { .. } => unreachable!(),
            Event::ItemUpsert(item) => {
                if binding.awaiting_first_input
                    && let ItemKind::User { text } = &item.kind
                {
                    binding.awaiting_first_input = false;
                    ChatEvent::first_input(text, None, cx);
                }
                if let Some(send) = &mut binding.sending {
                    send.reconcile_user_echo(&mut self.session.transcript, &item);
                }
                self.session.transcript.external_upsert(item)
            }
            Event::Delta(delta) => self.session.transcript.external_delta(
                delta.turn_id,
                delta.id,
                delta.text,
                delta.kind == DeltaKind::Reasoning,
                delta.kind == DeltaKind::ToolOutput,
            ),
            Event::TurnStarted { id } => {
                state.started(id);
                Change::None
            }
            Event::TurnCompleted { id, status, error } => {
                settled = state.completed(&id);
                if settled {
                    binding.pending.retain(|request| {
                        request.params.get("turnId").and_then(Value::as_str) != Some(&id)
                    });
                    binding.prune_requests();
                    if binding
                        .sending
                        .as_ref()
                        .is_some_and(|send| send.draft.is_none())
                    {
                        binding.sending = None;
                    }
                    if let Some(error) = error {
                        self.show_notice(format!("Codex: {error}"), cx);
                    } else if status == "interrupted" {
                        self.show_notice("Codex: выполнение остановлено", cx);
                    }
                }
                Change::None
            }
            Event::PendingRequest { id, method, params } => {
                if !binding.pending.iter().any(|request| request.id == id) {
                    let request = requests::Request::projected(id, method, params);
                    if binding.pending.len() >= 32
                        || binding
                            .pending
                            .iter()
                            .map(requests::Request::retained_bytes)
                            .sum::<usize>()
                            .saturating_add(request.retained_bytes())
                            > 8 * 1024 * 1024
                    {
                        rejected = Some(request.id);
                    } else {
                        binding.pending.push(request);
                    }
                }
                state.waiting = !binding.pending.is_empty();
                Change::None
            }
            Event::RequestResolved { id } => {
                binding.pending.retain(|request| request.id != id);
                binding.prune_requests();
                state.waiting = !binding.pending.is_empty();
                Change::None
            }
            Event::Plan(plan) => {
                binding.plan = controls::Plan::project(plan);
                Change::None
            }
            Event::Usage(usage) => {
                let count = |path| {
                    usage
                        .pointer(path)
                        .and_then(Value::as_u64)
                        .map(|n| n.min(u32::MAX as u64) as u32)
                };
                let max = count("/tokenUsage/modelContextWindow").filter(|max| *max > 0);
                self.session.context = count("/tokenUsage/last/inputTokens")
                    .or_else(|| max.map(|_| 0))
                    .map(|used| crate::context_usage::ContextUsage::measured(used, max));
                Change::None
            }
            Event::Disconnected(error) => {
                state.clear_turn();
                binding
                    .history_cancel
                    .store(true, std::sync::atomic::Ordering::Release);
                binding.history_flight = Default::default();
                binding.history_epoch = binding.history_epoch.wrapping_add(1);
                binding.pending.clear();
                binding.answers.clear();
                binding.selected.clear();
                binding.responding.clear();
                self.session.connected = false;
                self.session.link_error = Some(error.clone().into());
                self.show_notice(
                    format!(
                        "Codex отключён: {error}. Отправка отключена; чат и черновик сохранены."
                    ),
                    cx,
                );
                Change::None
            }
        };
        if let Some(id) = rejected {
            self.reject_codex_overflow(id, cx);
        }
        if !matches!(change, Change::None) {
            if self
                .codex
                .as_ref()
                .is_some_and(|binding| binding.archive.is_none())
            {
                self.apply_change(change, cx);
            }
            let headroom = &mut self.codex.as_mut().expect("Codex binding").live_headroom;
            let trimmed = self.session.transcript.external_trim_after_change(
                50,
                8 * 1024 * 1024,
                headroom,
                change,
                append_bound,
            );
            if self
                .codex
                .as_ref()
                .is_some_and(|binding| binding.archive.is_none())
            {
                self.apply_change(trimmed, cx);
            }
            cx.emit(ChatEvent::entries_changed(change));
        }
        cx.emit(ChatEvent::state_changed());
        if settled {
            cx.emit(ChatEvent::RunSettled);
        }
        self.interrupt_codex_if_ready(cx);
    }

    pub(super) fn send_codex(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.session.connected {
            return;
        }
        let draft = self.composer.read(cx).value();
        let text = draft.trim();
        if text.is_empty() {
            return;
        }
        if !self.attachments.is_empty() {
            self.show_notice(
                "Codex: пока поддерживается только текст; уберите изображения",
                cx,
            );
            return;
        }
        let state = self.session.external.as_mut().expect("Codex state");
        if !state.begin() {
            self.show_notice("Дождитесь завершения Codex или остановите текущий ход", cx);
            return;
        }
        let binding = self.codex.as_mut().expect("Codex binding");
        // The optimistic row bypasses apply_codex until its canonical echo.
        binding.live_headroom = 0;
        binding.send_generation += 1;
        let generation = binding.send_generation;
        let local = format!("local-send:{generation}");
        // Share the editor snapshot with the RPC when the wire text is identical.
        // Otherwise keep discarded whitespace out of the background task.
        let text = if text.len() == draft.len() {
            draft.clone()
        } else {
            SharedString::from(text)
        };
        binding.sending = Some(Send {
            generation,
            local: local.clone(),
            draft: Some(draft),
        });
        let (handle, model, effort) = (
            binding.handle.clone(),
            binding.model.clone(),
            binding.effort.clone(),
        );
        self.codex_latest(cx);
        let change = self.session.transcript.external_upsert(Item {
            id: local,
            turn_id: String::new(),
            kind: ItemKind::User {
                text: text.as_str().to_owned(),
            },
            status: "completed".into(),
            timestamp_ms: Some(chrono::Utc::now().timestamp_millis()),
        });
        self.apply_change(change, cx);
        self.composer.update(cx, |state, cx| {
            state.clean(window, cx);
            state.focus(window, cx);
        });
        self.clear_notice(cx);
        cx.emit(ChatEvent::Sent);
        cx.emit(ChatEvent::state_changed());
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx.background_executor().spawn(async move { handle.send(&text, model.as_deref(), effort.as_deref()) }).await;
            let Ok(owner) = this.read_with(cx, |this, _| this.window_handle) else { return; };
            owner.update(cx, |_, window, cx| { this.update(cx, |this, cx| {
                let Some(binding) = &mut this.codex else { return; };
                let Some(send) = binding.sending.as_ref().filter(|send| send.generation == generation) else { return; };
                match result {
                    Ok(turn) => {
                        if binding.awaiting_first_input && let Some(text) = &send.draft {
                            binding.awaiting_first_input = false;
                            ChatEvent::first_input(text, None, cx);
                        }
                        this.session.external.as_mut().unwrap().acknowledged(turn);
                    }
                    Err(error) => {
                        // A late echo can still match after a transport failure.
                        let recovery = send.draft.as_ref().map(|draft| (send.local.clone(), draft.as_str().to_owned()));
                        this.session.external.as_mut().unwrap().failed_send();
                        if let Some((local, draft)) = recovery {
                            let change = this.session.transcript.external_remove("", &local);
                            if binding.archive.is_none() { this.apply_change(change, cx); }
                            if this.has_draft(cx) { this.saved_drafts.push(super::draft::SavedDraft::new(draft, Default::default())); }
                            else { this.composer.update(cx, |state, cx| state.set_value(draft, window, cx)); }
                        }
                        this.show_notice(format!("Codex: отправка не подтверждена: {error}. Автоматического повтора нет."), cx);
                    }
                }
                this.interrupt_codex_if_ready(cx);
                cx.emit(ChatEvent::state_changed()); cx.notify();
            }).ok(); }).ok();
        }).detach();
    }

    fn remember_codex_selection(&self, cx: &mut Context<Self>) {
        let binding = self.codex.as_ref().unwrap();
        // Unsubscribe suspends the route before the delete RPC. A retained
        // popup from that route must not recreate an acknowledged deletion.
        if !binding.handle.is_connected() {
            return;
        }
        let Some(model) = &binding.model else {
            return;
        };
        let selection = crate::conversations::CodexSelection {
            model: model.clone(),
            effort: binding.effort.clone(),
        };
        let thread = binding.handle.thread_id().to_owned();
        crate::ui::prefs::update(cx, |prefs| {
            prefs.codex_selection.remember(&thread, selection)
        });
    }

    pub(super) fn stop_codex(&mut self, cx: &mut Context<Self>) {
        if let Some(state) = self.session.external.as_mut() {
            state.request_cancel();
        }
        self.interrupt_codex_if_ready(cx);
        cx.notify();
    }

    fn interrupt_codex_if_ready(&mut self, cx: &mut Context<Self>) {
        let Some(binding) = &self.codex else {
            return;
        };
        let Some(turn) = self
            .session
            .external
            .as_mut()
            .and_then(|state| state.take_interrupt())
        else {
            return;
        };
        let handle = binding.handle.clone();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let requested_turn = turn.clone();
            let result = cx
                .background_executor()
                .spawn(async move { handle.interrupt(&requested_turn) })
                .await;
            this.update(cx, |this, cx| {
                if let Err(error) = result
                    && this
                        .session
                        .external
                        .as_mut()
                        .is_some_and(|state| state.interrupt_failed(&turn))
                {
                    this.show_notice(format!("Не удалось остановить Codex: {error}"), cx);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}
