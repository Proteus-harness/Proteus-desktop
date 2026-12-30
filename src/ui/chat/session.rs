use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use gpui_kit::SharedString;
use proteus_client_common::pending::PendingCursor;
use proteus_client_common::sync::{PreviousSnapshot, SessionCursor};
use proteus_contracts::app_protocol::config::ConfigSummary;
use proteus_contracts::app_protocol::{
    AppExecutionState, AppPendingRequests, AppQueuedUserMessage, AppRun, AppRunStatus,
    AppServerEvent, AppSessionSnapshot, AppTranscriptCursor, AppTranscriptMessage,
};
use proteus_contracts::contracts::UserInputRequest;
use proteus_contracts::domain::{Event, EventEnvelope, SessionId, ThreadId};

use super::history::History;
use crate::context_usage::ContextUsage;
use crate::transcript::{Change, TextRun, TextRunOutcome, Transcript};

/// What the client knows about one open session.
pub(in crate::ui) struct Session {
    pub key: proteus_tabs::ChatKey,
    pub(super) external: Option<super::codex::RunState>,
    pub(super) cursor: SessionCursor,
    pub(super) pending_cursor: PendingCursor,
    pub transcript: Transcript,
    pub execution: AppExecutionState,
    /// Complete server snapshot, shared unchanged with extension projections.
    pub pending: Option<Arc<AppPendingRequests>>,
    pub connected: bool,
    pub link_error: Option<SharedString>,
    /// This session's server closed its stream; the shared Core may still live.
    stream_closed: bool,
    pub config: Option<Arc<ConfigSummary>>,
    pub context: Option<ContextUsage>,
    pub(super) generation: super::generation_metrics::Meter,
    pub(super) root_thread: Option<ThreadId>,
    pub(super) feedback: super::feedback::Feedback,
}

/// What a chat tab says about the run and the connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::ui) enum ChatState {
    Idle,
    Busy(&'static str),
    Trouble(&'static str),
}

/// One persistent root-turn caption. Tool names remain the same identifiers
/// as the transcript; rendering does not parse or clone their arguments.
pub(super) struct Activity<'a> {
    pub text: &'a str,
    pub animated: bool,
    /// An already visible tool or reasoning row owns its own progress indicator.
    pub inline_key: Option<u64>,
}

impl Session {
    /// First matching user input in the current server snapshot.
    pub(super) fn pending_user_input(&self, id: &str) -> Option<&UserInputRequest> {
        self.pending
            .as_ref()?
            .user_inputs
            .iter()
            .find(|request| request.request_id == id)
    }

    /// Durable session identity, independent of stream/reconnect generations.
    pub(in crate::ui) fn durable_id(&self) -> Option<SessionId> {
        self.cursor.session_id()
    }

    /// A Codex session uses no Core path. Keep the old empty-path projection
    /// for shared display comparisons; driver routing is still explicit.
    pub(in crate::ui) fn dir(&self) -> &Path {
        self.key.proteus_dir().unwrap_or_else(|| Path::new(""))
    }

    pub(super) fn new(dir: PathBuf) -> Self {
        Self::from_key(proteus_tabs::ChatKey::Proteus(dir))
    }

    pub(super) fn from_key(key: proteus_tabs::ChatKey) -> Self {
        Self {
            key,
            external: None,
            cursor: SessionCursor::default(),
            pending_cursor: PendingCursor::default(),
            transcript: Transcript::default(),
            execution: AppExecutionState::default(),
            pending: None,
            connected: false,
            link_error: None,
            stream_closed: false,
            config: None,
            context: None,
            generation: Default::default(),
            root_thread: None,
            feedback: super::feedback::Feedback::default(),
        }
    }

    pub fn generation_metrics(&self) -> Option<crate::declarative::session::GenerationMetrics> {
        self.generation.projection(
            self.config
                .as_ref()
                .and_then(|config| config.model.as_ref()),
        )
    }

    pub fn running(&self) -> bool {
        self.external
            .as_ref()
            .map_or_else(|| self.execution.active.is_some(), |state| state.running())
    }

    /// Keep the server snapshot intact for extensions and queue commands.
    pub(super) fn visible_queue(&self) -> impl Iterator<Item = &AppQueuedUserMessage> {
        self.pending
            .iter()
            .flat_map(|p| &p.queued_user_messages)
            .filter(|item| self.feedback.queue_visible(item))
    }

    pub(super) fn stopping_run(&self) -> Option<&AppRun> {
        self.execution
            .active
            .as_ref()
            .filter(|run| run.status == AppRunStatus::CancelRequested)
    }

    /// Core queues during a run, but refuses new input while stopping.
    /// Codex has no queue. Only a fresh user action may submit a held draft.
    pub(super) fn can_submit(&self) -> bool {
        self.connected
            && match &self.external {
                Some(run) => !run.running(),
                None => self.stopping_run().is_none(),
            }
    }

    fn canceling(&self) -> bool {
        self.external
            .as_ref()
            .map_or_else(|| self.stopping_run().is_some(), |run| run.canceling())
    }

    pub(super) fn stream_connected(&mut self) {
        self.generation.finish();
        self.cursor.begin_connection();
        self.pending_cursor.begin_connection();
        self.connected = true;
        self.link_error = None;
        self.stream_closed = false;
    }

    pub(super) fn stream_disconnected(&mut self, error: String) {
        self.generation.finish();
        self.feedback.clear_activity();
        self.connected = false;
        self.link_error = Some(error.into());
        self.stream_closed = false;
    }

    /// Shutdown belongs to one session stream, including deletion of an open
    /// session. It is not evidence that the shared backend process has died.
    pub(super) fn stream_shutdown(&mut self) {
        self.generation.finish();
        self.feedback.clear_activity();
        self.connected = false;
        self.link_error = None;
        self.stream_closed = true;
        self.pending = None;
    }

    pub(super) fn input_unavailable(&self) -> Option<&'static str> {
        if self.connected {
            None
        } else if self.stream_closed {
            Some("Сессия закрыта")
        } else {
            self.link_error.as_ref().map(|_| "Нет связи с агентом")
        }
    }

    /// A baseline can confirm settlement of a run this chat actually observed.
    /// Keep generation identity across reconnect, but never infer a completion
    /// from another server generation or an unrelated historical last run.
    pub(super) fn snapshot_settled_run<'a>(
        &self,
        snapshot: &'a AppSessionSnapshot,
        previous: PreviousSnapshot,
    ) -> Option<&'a AppRun> {
        if !previous.same_stream {
            return None;
        }
        self.settled_run(&snapshot.execution)
    }

    pub(super) fn settled_run<'a>(&self, execution: &'a AppExecutionState) -> Option<&'a AppRun> {
        let last = execution.last.as_ref()?;
        (execution.active.is_none()
            && self.execution.active.as_ref()?.run_id == last.run_id
            && matches!(
                last.status,
                AppRunStatus::Success
                    | AppRunStatus::Error
                    | AppRunStatus::Canceled
                    | AppRunStatus::Timeout
            ))
        .then_some(last)
    }

    /// Keep snapshot routing, transient feedback and bounded history atomic.
    pub(super) fn apply_snapshot(
        &mut self,
        snapshot: AppSessionSnapshot,
        previous: PreviousSnapshot,
        history: &mut History,
    ) -> (Change, Vec<Change>) {
        let (messages, cursor) = self.restore_snapshot(snapshot, previous);
        history.apply(&mut self.transcript, messages, cursor)
    }

    /// A phone receives replacement states and never operates the native page window.
    /// Keep only whether the restored tail has an earlier prefix.
    pub(super) fn apply_tail_snapshot(
        &mut self,
        snapshot: AppSessionSnapshot,
        previous: PreviousSnapshot,
    ) -> bool {
        let (messages, cursor) = self.restore_snapshot(snapshot, previous);
        self.transcript.replace_snapshot(messages);
        cursor.is_some_and(|cursor| cursor.before > 0)
    }

    fn restore_snapshot(
        &mut self,
        snapshot: AppSessionSnapshot,
        previous: PreviousSnapshot,
    ) -> (Vec<AppTranscriptMessage>, Option<AppTranscriptCursor>) {
        self.feedback.snapshot(
            &snapshot.execution,
            || {
                snapshot.transcript.iter().any(|entry| {
                    entry
                        .tool
                        .as_ref()
                        .is_some_and(|tool| super::tool_row::is_running(&tool.status))
                })
            },
            |id| {
                snapshot
                    .transcript
                    .iter()
                    .any(|entry| entry.message_id == Some(id))
            },
        );
        if !previous.same_session {
            self.generation.reset_session();
        } else if self.root_thread != snapshot.root_thread_id
            || snapshot.execution.active.is_none()
            || !previous.same_stream
        {
            self.generation.finish();
        }
        self.execution = snapshot.execution;
        self.root_thread = snapshot.root_thread_id;
        self.transcript.set_root_thread(snapshot.root_thread_id);
        let mut rows = snapshot.transcript;
        crate::transcript::subagent::fold_background(&mut rows);
        (rows, snapshot.history)
    }

    /// Every original event retains its cursor gate and feedback transition.
    pub(super) fn apply_text_run(&mut self, mut run: TextRun) -> TextRunOutcome {
        let mut feedback_changed = false;
        run.retain(|event| {
            if !self.cursor.accept(event) {
                return false;
            }
            if let AppServerEvent::Runtime { envelope } = event {
                feedback_changed |= self.runtime_feedback(envelope);
            }
            true
        });
        let mut outcome = self.transcript.apply_text_run(&run);
        outcome.feedback_changed = feedback_changed;
        outcome
    }

    /// An empty initial snapshot has no root yet. Learn it from the first
    /// TurnStarted before accepting activity; forwarded child tool/error events
    /// must not change the parent's indicator during its first turn.
    pub(super) fn runtime_feedback(&mut self, envelope: &EventEnvelope) -> bool {
        if self.root_thread.is_none() && matches!(envelope.event, Event::TurnStarted { .. }) {
            self.root_thread = Some(envelope.thread_id);
        }
        if self.root_thread == Some(envelope.thread_id) {
            self.generation.observe(envelope);
        }
        self.root_thread
            .is_none_or(|root| root == envelope.thread_id)
            && self.feedback.runtime(&envelope.event)
    }

    #[cfg(test)]
    pub(super) fn thinking(&self) -> bool {
        if let Some(external) = &self.external {
            return self.connected && external.thinking();
        }
        let waiting = !self.connected
            || self.pending.as_ref().is_some_and(|pending| {
                !pending.approvals.is_empty() || !pending.user_inputs.is_empty()
            });
        let tools_running = self.transcript.latest_running_tool().is_some();
        !tools_running && self.feedback.thinking(&self.execution, waiting)
    }

    pub(super) fn activity(&self) -> Option<Activity<'_>> {
        if !self.connected {
            return None;
        }
        if self.canceling() {
            return Some(Activity {
                text: "Остановка…",
                animated: false,
                inline_key: None,
            });
        }
        let waiting = self.pending.as_ref().is_some_and(|pending| {
            !pending.approvals.is_empty() || !pending.user_inputs.is_empty()
        }) || self.external.as_ref().is_some_and(|run| run.waiting);
        if waiting {
            return self.running().then_some(Activity {
                text: "Жду ответа",
                animated: false,
                inline_key: None,
            });
        }
        let active = self.external.as_ref().map_or_else(
            || self.feedback.active(&self.execution),
            |run| run.running(),
        );
        if !active {
            return None;
        }
        let entries = self.transcript.entries();
        let tool = self.transcript.latest_running_tool();
        let streaming = entries
            .last()
            .filter(|row| row.streaming && !row.text.is_empty());
        let (text, inline_key) = if let Some((key, tool)) = tool {
            (crate::tool_display::display_name(&tool.name), Some(key))
        } else if streaming
            .is_some_and(|row| row.role == crate::transcript::Role::Assistant && row.tool.is_none())
        {
            return None;
        } else if self.external.is_none()
            && let Some(caption) = self.feedback.preparation_caption()
        {
            (caption, None)
        } else if self.feedback.preparing_tools() {
            ("Подготавливаю инструменты", None)
        } else {
            let reasoning = streaming.filter(|row| row.role == crate::transcript::Role::Reasoning);
            (
                crate::primitives::feedback::THINKING,
                reasoning.map(|row| row.key),
            )
        };
        Some(Activity {
            text,
            animated: true,
            inline_key,
        })
    }

    pub fn state(&self) -> ChatState {
        if !self.connected {
            if self.stream_closed {
                return ChatState::Trouble("Сессия закрыта");
            }
            if self.external.is_some() {
                return ChatState::Trouble("Codex отключён");
            }
            return match self.link_error {
                Some(_) => ChatState::Trouble("Переподключение…"),
                None => ChatState::Busy("Подключение…"),
            };
        }
        if !self.running() {
            ChatState::Idle
        } else if self.canceling() {
            ChatState::Busy("Остановка…")
        } else {
            ChatState::Busy("Работает…")
        }
    }
}

#[cfg(test)]
#[path = "feedback_routing_tests.rs"]
mod feedback_routing_tests;

#[cfg(test)]
#[path = "session_projection_tests.rs"]
mod session_projection_tests;
