//! The live session stream: connection state and server events folded into
//! the chat.

use gpui_kit::*;
use proteus_contracts::app_protocol::{AppRun, AppRunStatus, AppServerEvent};
use proteus_contracts::domain::Event as RuntimeEvent;

use super::notice::Problem;
use super::row_layout::{reconciles_rows, row_layout, spliced_tool_runs};
use super::stream_batch::{BatchItem, ReadyBatch, ready_batch, yield_after_batch};
use super::{Chat, ChatEvent};
use crate::connection::PumpItem;
use crate::context_usage::ContextUsage;
use crate::transcript::Change;

#[cfg(test)]
#[path = "pump/tests.rs"]
mod tests;

/// A parked tab still has its last viewport and can still be following the
/// tail. Neither is proof that its Markdown surface is currently on screen.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum StreamPaint {
    Visible,
    Parked,
    ParkedWithEdits,
}

#[derive(Clone, Copy)]
enum RowUpdate {
    AssistantDelta,
    General,
}

fn settled_error(run: &AppRun) -> Option<String> {
    let fallback = match run.status {
        AppRunStatus::Error => "Выполнение завершилось с ошибкой",
        AppRunStatus::Timeout => "Истекло время выполнения",
        _ => return None,
    };
    Some(run.error.clone().unwrap_or_else(|| fallback.into()))
}

/// Streams the session into the chat until the chat is dropped; dropping
/// the task closes the channel, which stops the stream thread.
pub(super) fn start(events: async_channel::Receiver<PumpItem>, cx: &mut Context<Chat>) -> Task<()> {
    cx.spawn(async move |this, cx| {
        while let Ok(first) = events.recv().await {
            let batch = ready_batch(first, &events);
            let applied = this.update(cx, |this, cx| {
                if this.apply_batch(batch, cx) {
                    Window::record_frame_pump_notification();
                    cx.notify();
                }
            });
            if applied.is_err() {
                break;
            }
            yield_after_batch().await;
        }
    })
}

impl Chat {
    pub(in crate::ui) fn set_tab_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        if !visible {
            if self.stream_paint == StreamPaint::Visible {
                self.stream_paint = StreamPaint::Parked;
            }
            self.release_hidden_activities(cx);
        } else if std::mem::replace(&mut self.stream_paint, StreamPaint::Visible)
            == StreamPaint::ParkedWithEdits
        {
            // The list already knows which measurements expired. Re-enter it
            // once; Replies::part will sync only the sources actually drawn.
            self.scroller.update(cx, |_, cx| cx.notify());
        }
    }

    /// Partition only the already-ready batch; no timer delays incoming text.
    /// Return whether the chat itself needs a notification. The list can
    /// redraw a streaming reply independently of the composer and footer.
    pub(super) fn apply_batch(&mut self, batch: ReadyBatch, cx: &mut Context<Self>) -> bool {
        let mut notify_chat = false;
        batch.for_each(|item| match item {
            BatchItem::Barrier(item) => notify_chat |= self.apply(item, cx),
            BatchItem::Text(run) => {
                let streaming_tail = self
                    .session
                    .transcript
                    .entries()
                    .last()
                    .is_some_and(|entry| entry.streaming && !entry.text.is_empty());
                let outcome = self.session.apply_text_run(run);
                let mut row_only = false;
                for change in outcome.layout_changes() {
                    // A run edits at most one assistant row. Entering or
                    // leaving an empty reply can change Session::activity
                    // even when the feedback phase stays the same.
                    if let Change::Updated(row) = change
                        && streaming_tail
                        && !outcome.feedback_changed
                        && row + 1 == self.session.transcript.entries().len()
                        && !self.session.transcript.entries()[row].text.is_empty()
                        && !self.history.archived()
                        && !self.history.request_pending()
                    {
                        row_only = true;
                        let parked = self.stream_paint != StreamPaint::Visible;
                        if self.scroller.read(cx).defer_hidden_tail(row, parked) {
                            if parked {
                                self.stream_paint = StreamPaint::ParkedWithEdits;
                            }
                            continue;
                        }
                        // The renderer can keep an accepted prefix until the
                        // next tree arrives. Still publish every delta below.
                        if self.scroller.read(cx).following_visible_tail(row)
                            && self
                                .replies
                                .extend_stream(&self.session.transcript.entries()[row], cx)
                        {
                            self.scroller.read(cx).pending_reply(row);
                            continue;
                        }
                    }
                    // A visible edit syncs the renderer and notifies the
                    // list through remeasure_geometry, even for plain text.
                    self.apply_live_change(change, RowUpdate::AssistantDelta, cx);
                }
                for (position, change) in outcome.event_changes().enumerate() {
                    // All deltas already share the final parent transcript.
                    // Keep each extension effect, but resolve child status once.
                    cx.emit(ChatEvent::entries_changed_with_child_refresh(
                        change,
                        position == 0,
                    ));
                }
                notify_chat |= outcome.shown() && !row_only;
            }
        });
        self.schedule_generation_metrics(cx);
        notify_chat
    }

    // One timer per active session. A ReadyBatch never waits for the timer,
    // and a stalled stream stops scheduling once its last rate expires.
    fn schedule_generation_metrics(&mut self, cx: &mut Context<Self>) {
        if !self.session.generation.schedule() {
            return;
        }
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(super::generation_metrics::REFRESH)
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.session.generation.tick(std::time::Instant::now()) {
                    cx.emit(ChatEvent::state_changed());
                }
                this.schedule_generation_metrics(cx);
            });
        })
        .detach();
    }

    /// Folds one stream item in; true when the chat looks different.
    pub(super) fn apply(&mut self, item: PumpItem, cx: &mut Context<Self>) -> bool {
        let session = &mut self.session;
        match item {
            PumpItem::Connected => {
                // A reconnect baseline does not carry profile/config state.
                // Initial setup already starts its own config request.
                let reconnecting = session.link_error.is_some();
                self.context_requests.invalidate();
                session.stream_connected();
                self.reset_projection(cx);
                if reconnecting {
                    self.sent_images.rearm_after_reconnect();
                    let timeline = self.thread_view.read(cx).timeline.clone();
                    timeline.update(cx, |timeline, cx| timeline.rearm_after_reconnect(cx));
                    self.load_config(cx);
                }
                cx.emit(ChatEvent::state_changed());
                true
            }
            PumpItem::Disconnected(error) => {
                session.stream_disconnected(error);
                self.context_requests.retire_connection();
                self.reset_projection(cx);
                cx.emit(ChatEvent::state_changed());
                true
            }
            PumpItem::Event(event) => self.apply_event(*event, cx),
        }
    }

    fn apply_event(&mut self, event: AppServerEvent, cx: &mut Context<Self>) -> bool {
        if matches!(event, AppServerEvent::SessionCatalogUpdated) {
            cx.emit(ChatEvent::CatalogUpdated);
            return false;
        }
        if let AppServerEvent::SessionActivityUpdated {
            session_dir,
            activity,
        } = event
        {
            if let Some(connection) = self.core_connection() {
                cx.emit(ChatEvent::Activity {
                    connection,
                    session_dir,
                    activity,
                });
            }
            return false;
        }
        let session = &mut self.session;
        let Some(previous) = session.cursor.accept_with_previous(&event) else {
            return false;
        };
        let state_changed = match &event {
            AppServerEvent::Runtime { envelope } => {
                matches!(envelope.event, RuntimeEvent::TokenUsageUpdated { .. })
            }
            _ => true,
        };
        let refresh_context = matches!(&event, AppServerEvent::SessionSnapshot { .. });
        let execution_changed =
            refresh_context || matches!(&event, AppServerEvent::ExecutionUpdated { .. });
        // The local fallback belongs to this turn only. Do not mutate the
        // durable transcript or carry an old failure into a new execution.
        let next_execution = match &event {
            AppServerEvent::SessionSnapshot { snapshot } => Some(&snapshot.execution),
            AppServerEvent::ExecutionUpdated { execution } => Some(execution),
            _ => None,
        };
        if next_execution.is_some_and(|execution| {
            execution.active.as_ref().is_some_and(|run| {
                session
                    .execution
                    .active
                    .as_ref()
                    .is_none_or(|old| old.run_id != run.run_id)
            })
        }) || (refresh_context && !previous.same_session)
        {
            self.notice.clear_turn();
        }
        let mut shown = true;
        let mut display_changes = None;
        let mut new_sample = false;
        let change = match event {
            AppServerEvent::SessionSnapshot { snapshot } => {
                crate::startup_trace::first("chat.snapshot.applied");
                if let Some(first) = snapshot
                    .transcript
                    .iter()
                    .find(|message| message.role == "user")
                    && self
                        .api
                        .as_ref()
                        .is_some_and(|api| api.finish_session_draft(session.dir()))
                {
                    if snapshot
                        .history
                        .as_ref()
                        .is_none_or(|cursor| cursor.before == 0)
                    {
                        ChatEvent::first_input(&first.text, Some(snapshot.session_id), cx);
                    }
                    cx.emit(ChatEvent::DraftSubmitted);
                }
                self.notice.clear_problem(Problem::HistoryChanged);
                let settled = session.snapshot_settled_run(&snapshot, previous);
                let error = settled.and_then(settled_error);
                let settled = settled.is_some();
                let cancelled = self.history.request_pending();
                let scroller = self.scroller.read(cx);
                let mut anchor = None;
                let trim = if scroller.reading_paused() && previous.same_session {
                    anchor = scroller
                        .snapshot_anchor(self.history.displayed(&session.transcript).entries());
                    self.history.retain_evicted_reader(
                        &session.transcript,
                        snapshot.history.as_ref(),
                        scroller.visible_rows(),
                    )
                } else {
                    None
                };
                let (change, mut display) =
                    session.apply_snapshot(*snapshot, previous, &mut self.history);
                if let Some(trim) = trim {
                    display.insert(0, trim);
                }
                if cancelled {
                    self.scroller
                        .update(cx, |state, cx| state.history_cancelled(cx));
                }
                if settled {
                    cx.emit(ChatEvent::RunSettled);
                }
                if let Some(error) = error {
                    self.show_stream_error(error, cx);
                }
                display_changes = Some((display, anchor));
                change
            }
            AppServerEvent::ExecutionUpdated { execution } => {
                let settled = session.running() && execution.active.is_none();
                let error = session.settled_run(&execution).and_then(settled_error);
                if execution.active.is_none() {
                    session.generation.finish();
                }
                session.feedback.execution(&execution);
                session.execution = execution;
                if settled {
                    self.load_context(cx);
                    cx.emit(ChatEvent::RunSettled);
                }
                if let Some(error) = error {
                    self.show_stream_error(error, cx);
                }
                Change::None
            }
            AppServerEvent::Runtime { envelope } => {
                if matches!(&envelope.event, RuntimeEvent::SubagentSessionBound { .. }) {
                    // The actual child identity is now durable. Discover it
                    // while it is running, rather than waiting for RunSettled.
                    cx.emit(ChatEvent::CatalogUpdated);
                }
                if let RuntimeEvent::SubagentFinished {
                    child_thread_id,
                    status,
                    ..
                } = &envelope.event
                {
                    cx.emit(ChatEvent::SubagentLifecycle {
                        child_thread_id: child_thread_id.to_string(),
                        status: status.clone(),
                    });
                }
                let feedback_changed = session.runtime_feedback(&envelope);
                if matches!(&envelope.event, RuntimeEvent::TurnStarted { .. })
                    && session.root_thread == Some(envelope.thread_id)
                {
                    self.notice.clear_turn();
                }
                if let RuntimeEvent::SteeringDelivered { message_id, .. } = &envelope.event
                    && session
                        .root_thread
                        .is_none_or(|root| root == envelope.thread_id)
                {
                    let pending = session
                        .pending
                        .as_ref()
                        .map(|p| p.queued_user_messages.as_slice())
                        .unwrap_or_default();
                    session.feedback.delivered(*message_id, pending);
                }
                if let RuntimeEvent::TokenUsageUpdated { usage, .. } = &envelope.event
                    && session
                        .root_thread
                        .is_none_or(|root| root == envelope.thread_id)
                {
                    self.context_requests.invalidate();
                    self.notice.clear_problem(Problem::Context);
                    session.context = Some(ContextUsage::from_event(usage));
                    new_sample = true;
                } else {
                    shown = feedback_changed;
                }
                let (change, error) = match envelope.event {
                    RuntimeEvent::Error { message }
                        if session.root_thread == Some(envelope.thread_id) =>
                    {
                        (Change::None, Some(message))
                    }
                    event => (
                        session
                            .transcript
                            .apply_runtime_owned(envelope.thread_id, event),
                        None,
                    ),
                };
                session.transcript.stamp(change, envelope.timestamp_ms);
                if let Some(message) = error {
                    self.show_stream_error(message, cx);
                }
                change
            }
            AppServerEvent::UserMessageSubmitted { text, images } => {
                if self
                    .api
                    .as_ref()
                    .is_some_and(|api| api.finish_session_draft(session.dir()))
                {
                    // An authoritative echo can arrive even if the HTTP reply is lost.
                    cx.emit(ChatEvent::DraftSubmitted);
                }
                // A tail after paging is not the beginning of a conversation.
                if session.transcript.entries().is_empty() && self.history.live_start() == 0 {
                    ChatEvent::first_input(&text, session.durable_id(), cx);
                }
                self.notice.clear_turn();
                session.feedback.submitted(&text, &images);
                let change = session.transcript.push_user(None, &text, images);
                let now = chrono::Utc::now().timestamp_millis();
                session.transcript.stamp(change, now);
                change
            }
            AppServerEvent::PendingRequestsUpdated { snapshot } => {
                let accepted = session.pending_cursor.accept_stream(
                    &snapshot.session_id,
                    &snapshot.stream_id,
                    snapshot.seq,
                );
                if accepted {
                    for key in
                        super::requests::new_request_keys(&snapshot, session.pending.as_deref())
                    {
                        self.fresh_requests.mark(key);
                    }
                    self.answers_in_flight.retain(|id| {
                        snapshot
                            .user_inputs
                            .iter()
                            .any(|request| &request.request_id == id)
                    });
                    self.approvals_in_flight.retain(|id| {
                        snapshot
                            .approvals
                            .iter()
                            .any(|request| &request.approval_id == id)
                    });
                    if session.running()
                        && !self.queue_busy
                        && session.visible_queue().filter(|m| !m.retained).count()
                            > snapshot
                                .queued_user_messages
                                .iter()
                                .filter(|m| !m.retained)
                                .count()
                    {
                        self.scroller
                            .update(cx, |state, cx| state.begin_queue_handoff(cx));
                    }
                    session.feedback.queued(&snapshot.queued_user_messages);
                    session.pending = Some(snapshot.into());
                }
                if let Some(pending) = &session.pending {
                    self.user_input.retain(pending);
                }
                // A rejected revision did not change session state. Don't
                // project it into other windows or ask for another frame.
                if !accepted {
                    return false;
                }
                Change::None
            }
            AppServerEvent::EventStreamLagged { .. } => {
                session.generation.finish();
                self.load_config(cx);
                Change::None
            }
            AppServerEvent::ModulesReloaded { .. } => {
                self.load_config(cx);
                Change::None
            }
            AppServerEvent::Error { message } => {
                session.generation.finish();
                session.feedback.fail_activity();
                self.show_stream_error(message, cx);
                Change::None
            }
            AppServerEvent::ProfileReloadStatus { error } => {
                if let Some(error) = error {
                    self.notice.problem(
                        Problem::Profile,
                        format!("Не удалось перезагрузить профиль: {error}"),
                    );
                } else {
                    self.notice.clear_problem(Problem::Profile);
                    self.load_config(cx);
                }
                Change::None
            }
            AppServerEvent::Shutdown => {
                session.stream_shutdown();
                self.context_requests.retire_connection();
                self.reset_projection(cx);
                self.approvals_in_flight.clear();
                self.answers_in_flight.clear();
                self.user_input = Default::default();
                Change::None
            }
            _ => Change::None,
        };
        if execution_changed {
            self.sync_turn_notice(cx);
        }
        shown |= !matches!(change, Change::None);
        if let Some((changes, anchor)) = display_changes {
            self.apply_history_baseline(changes, anchor, cx);
        } else {
            self.apply_live_change(change, RowUpdate::General, cx);
        }
        if refresh_context {
            if !previous.same_session || !previous.same_stream {
                self.reset_projection(cx);
            }
            self.load_context(cx);
        } else if new_sample {
            self.refresh_projection(cx);
        }
        if !matches!(change, Change::None) {
            cx.emit(ChatEvent::entries_changed(change));
        }
        if state_changed {
            cx.emit(ChatEvent::state_changed());
        }
        shown
    }

    fn apply_live_change(&mut self, change: Change, update: RowUpdate, cx: &mut Context<Self>) {
        if change == Change::None {
            return;
        }
        let unseen_edit = self.history.note_live_change(change);
        if self.history.archived() {
            self.invalidate_archived_live_heights(cx);
        } else {
            self.apply_row_change(change, reconciles_rows(change), update, cx);
        }
        if unseen_edit || matches!(change, Change::Pushed | Change::Spliced { .. }) {
            self.sync_history_range(cx);
        }
    }

    /// Hidden live rows can still have cached heights from an earlier visit.
    /// Their raw coordinates differ from those of the archived native list.
    fn invalidate_archived_live_heights(&mut self, cx: &mut Context<Self>) {
        let rows = self.history.mutable_tail();
        self.scroller
            .update(cx, |state, cx| state.invalidate_history_rows(rows, cx));
    }

    pub(super) fn apply_change(&mut self, change: Change, cx: &mut Context<Self>) {
        self.apply_changes([change], cx);
    }

    /// The transcript already contains the final window of these edits.
    /// Reconcile its row-indexed state at the first splice, while applying
    /// every splice to the native list to preserve its measured anchor.
    pub(super) fn apply_changes(
        &mut self,
        changes: impl IntoIterator<Item = Change>,
        cx: &mut Context<Self>,
    ) {
        let reset_chains = self.bind_chain_memory();
        let mut needs_reconcile = true;
        for change in changes {
            let reconcile = reconciles_rows(change) && std::mem::take(&mut needs_reconcile);
            self.apply_row_change(change, reconcile, RowUpdate::General, cx);
        }
        if reset_chains {
            let count = self.display_transcript().entries().len();
            self.scroller
                .update(cx, |state, cx| state.remeasure_geometry(0..count, cx));
        }
    }

    fn apply_row_change(
        &mut self,
        change: Change,
        reconcile: bool,
        update: RowUpdate,
        cx: &mut Context<Self>,
    ) {
        let transcript = super::displayed(self.codex.as_ref(), &self.history, &self.session);
        let entries = transcript.entries();
        if reconcile {
            // A reconnect or an archived-to-live splice can replace a long run with a
            // small tail. Do not keep its large, empty hash table for the life of the tab.
            // Keep ordinary paging and similarly sized updates on the reusable table.
            let capacity = self.row_positions.capacity();
            if capacity > 1024 && entries.len() < capacity / 4 {
                self.row_positions = Default::default();
            } else {
                self.row_positions.clear();
            }
            self.row_positions.extend(
                entries
                    .iter()
                    .enumerate()
                    .map(|(row, entry)| (entry.key, row)),
            );
            if !self.replies.is_empty()
                || !self.tool_diffs.get_mut().is_empty()
                || !self.expanded.is_empty()
                || !self.full_blocks.is_empty()
                || !self.open_chains.is_empty()
            {
                self.replies.reconcile(entries, &self.row_positions, cx);
                self.tool_diffs.get_mut().retain(|key, diff| {
                    self.row_positions
                        .get(key)
                        .is_some_and(|&row| diff.relevant_to(&entries[row]))
                });
                self.expanded
                    .retain(|key| self.row_positions.contains_key(key));
                self.full_blocks
                    .retain(|key, _| self.row_positions.contains_key(key));
                super::tool_chain::reconcile_open(
                    &mut self.open_chains,
                    entries,
                    &self.row_positions,
                );
            }
            // All formerly open rows can be gone, including their local keys.
            // Restore before the list measures the new window and exclude the
            // newly learned portion of the run from persisted folded heights.
            let range = self.history.range(&self.session.transcript);
            self.chain_memory.restore(
                &mut self.open_chains,
                transcript,
                self.codex.is_some(),
                |rows| {
                    if self.codex.is_none()
                        && let Some(range) = range
                    {
                        self.scroller.read(cx).exclude_document_disk(
                            range.start + rows.start..range.start + rows.end,
                            range.total,
                        );
                    }
                },
            );
            if self.sent_images.retain(entries, &self.row_positions) {
                // Another visible row may be waiting for the released slot.
                cx.defer(|cx| cx.refresh_windows());
            }
        }
        if let Some(layout) = row_layout(entries, change) {
            if let Change::Updated(row) = change
                && let Some(entry) = entries.get(row)
            {
                self.replies.sync_entry(entry, cx);
                if self
                    .tool_diffs
                    .get_mut()
                    .get(&entry.key)
                    .is_some_and(|diff| !diff.relevant_to(entry))
                {
                    self.tool_diffs.get_mut().remove(&entry.key);
                }
            }
            if let Some(key) = layout.fresh_key {
                self.row_positions.insert(key, entries.len() - 1);
                // Growing text is its own entrance. Fading the whole row from
                // transparent hides the first few deltas of short answers.
                // Decide only on insertion, so completion cannot replay it.
                if !matches!(update, RowUpdate::AssistantDelta) {
                    self.fresh_rows.mark(key);
                }
                // A child's invalidation span can reach an alias in a different
                // turn. Only extend the disclosure of the actual appended run.
                if !self.open_chains.is_empty()
                    && layout.chain.is_some()
                    && entries
                        .last()
                        .is_some_and(crate::transcript::Entry::is_call)
                    && let Some(rows) = crate::transcript::tool_run(entries, entries.len() - 1)
                    && self
                        .open_chains
                        .contains(&crate::transcript::tool_chain_key(entries, &rows))
                {
                    self.open_chains.insert(key);
                    self.chain_memory
                        .extend_tail(transcript, self.codex.is_some(), rows);
                }
            }
            self.scroller.update(cx, |scroller, cx| match change {
                Change::Pushed => {
                    scroller.append(1, cx);
                    if let Some(rows) = layout.chain {
                        scroller.remeasure_items(rows, cx);
                    }
                }
                Change::Updated(row) => {
                    let rows = layout.chain.unwrap_or(row..row + 1);
                    match update {
                        // TextRun can only update an existing Assistant row.
                        RowUpdate::AssistantDelta => scroller.remeasure_geometry(rows, cx),
                        RowUpdate::General => scroller.remeasure_items(rows, cx),
                    }
                }
                _ => unreachable!("row layout is only produced for pushes and updates"),
            });
        } else if let Change::Spliced {
            start,
            removed,
            inserted,
        } = change
        {
            let compact = super::prefs::visual(cx).view.compact_tools;
            self.scroller.update(cx, |scroller, cx| {
                scroller.splice(start..start + removed, inserted, cx);
                let [left, mut right] = if compact {
                    spliced_tool_runs(entries, start, inserted)
                } else {
                    [None, None]
                };
                // Prepending or trimming changes whether the retained edge
                // row has complete context, even outside a tool run.
                if start == 0 && (removed == 0) != (inserted == 0) && right.is_none() {
                    right = Some(inserted..inserted + 1);
                }
                for rows in [left, right].into_iter().flatten() {
                    scroller.remeasure_splice_rows(rows);
                }
            });
        }
    }
}
