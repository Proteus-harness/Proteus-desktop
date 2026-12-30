//! Transient send receipts and the root run's visible activity. These never
//! enter the persisted transcript: only server events create chat entries.
// Адаптировано из Zed: crates/agent_ui/src/conversation_view/thread_view.rs
// (the generating caption follows run state and yields to interactive requests).

use std::{collections::HashSet, time::Instant};

use gpui_kit::SharedString;
use proteus_contracts::app_protocol::{AppExecutionState, AppQueuedUserMessage, AppRunStatus};
use proteus_contracts::domain::{Event, ImageRef, MessageId};

use super::{attachments::Attachments, draft::SavedDraft};

#[derive(Default)]
pub(super) struct Feedback {
    // Only sends not yet echoed by the server. Their unique run IDs also
    // let late HTTP failures distinguish already-delivered drafts by absence.
    sends: Vec<PendingSend>,
    // The pending protocol only echoes counts. Share local image buffers
    // while their queue entries exist; never reconstruct a partial draft.
    pub queued_images: std::collections::HashMap<MessageId, Attachments>,
    // Delivery and the pending-queue snapshot travel independently. Never
    // draw a second copy after a queued message has joined the transcript.
    delivered: HashSet<MessageId>,
    run: Option<(String, Instant)>,
    phase: Phase,
}

pub(super) struct PendingSend {
    pub id: String,
    pub text: SharedString,
    images: Vec<String>,
    pub attachments: Attachments,
    message_id: Option<MessageId>,
    // The same receipt owns the recovery draft, so any authoritative echo
    // (including after reconnect) removes both in a single operation.
    unconfirmed: Option<Box<SavedDraft>>,
    /// Taken only within one queue update, so a receipt can match at most once in it.
    queue_baseline: Option<HashSet<MessageId>>,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Phase {
    #[default]
    Idle,
    Running,
    Preparing,
    Compacting,
    Model(Instant),
    Thinking,
    Writing,
    Tools,
}

impl Feedback {
    // Exercise the same receipt path from the existing wire-oriented tests.
    #[cfg(test)]
    fn begin(
        &mut self,
        id: String,
        text: String,
        images: &[proteus_contracts::domain::ImageAttachment],
        queued: &[AppQueuedUserMessage],
    ) {
        self.begin_with_names(
            id,
            text,
            images.iter().map(|image| image.name.clone()).collect(),
            Attachments::default(),
            queued,
        );
    }

    pub fn begin_send(
        &mut self,
        id: String,
        text: String,
        attachments: Attachments,
        queued: &[AppQueuedUserMessage],
    ) {
        self.begin_with_names(id, text, attachments.image_names(), attachments, queued);
    }

    fn begin_with_names(
        &mut self,
        id: String,
        text: String,
        images: Vec<String>,
        attachments: Attachments,
        queued: &[AppQueuedUserMessage],
    ) {
        self.sends.push(PendingSend {
            id,
            text: text.into(),
            images,
            attachments,
            message_id: None,
            unconfirmed: None,
            queue_baseline: Some(queued.iter().map(|message| message.message_id).collect()),
        });
    }

    pub fn visible_sends(&self) -> impl Iterator<Item = &PendingSend> {
        self.sends.iter()
    }

    pub fn latest_receipt(&self) -> Option<&PendingSend> {
        self.sends
            .iter()
            .rev()
            .find(|send| send.unconfirmed.is_none())
    }

    pub fn timeout(&mut self, id: &str, original: Option<String>, execution: &AppExecutionState) {
        let Some(index) = self.sends.iter().position(|send| send.id == id) else {
            return;
        };
        if execution
            .active
            .iter()
            .chain(&execution.last)
            .any(|run| run.run_id == id)
        {
            self.sends.remove(index);
            return;
        }
        let send = &mut self.sends[index];
        send.unconfirmed = Some(Box::new(SavedDraft::new(
            original.unwrap_or_else(|| send.text.to_string()),
            send.attachments.clone(),
        )));
    }

    pub fn unconfirmed(&self) -> impl Iterator<Item = &SavedDraft> {
        self.sends
            .iter()
            .filter_map(|send| send.unconfirmed.as_deref())
    }

    pub fn take_unconfirmed(&mut self, draft: &str) -> Option<SavedDraft> {
        let index = self.sends.iter().position(|send| {
            send.unconfirmed
                .as_ref()
                .is_some_and(|item| item.id == draft)
        })?;
        self.sends.remove(index).unconfirmed.map(|item| *item)
    }

    /// Successful HTTP acceptance alone does not remove the visible receipt:
    /// SSE can arrive later. A failure after a server echo must not restore an
    /// already delivered draft, even if the HTTP connection failed afterwards.
    /// Return the receipt text for recovery only on an unconfirmed failure;
    /// an image-only draft still needs restoring even when its text is empty.
    pub fn complete(
        &mut self,
        id: &str,
        success: bool,
        message_id: Option<MessageId>,
    ) -> Option<String> {
        let index = self.sends.iter().position(|send| send.id == id)?;
        if success {
            let send = &mut self.sends[index];
            send.message_id = message_id;
            if let Some(id) = message_id
                && let Some(baseline) = &mut send.queue_baseline
            {
                // This one-shot ACK narrows future echoes to a single ID.
                // Keep its prior observation so a repeated snapshot can't
                // acknowledge another receipt, and release the old allocation.
                *baseline = baseline.get(&id).copied().into_iter().collect();
            }
            return None;
        }
        Some(self.sends.remove(index).text.to_string())
    }

    pub fn submitted(&mut self, text: &str, images: &[ImageRef]) {
        if let Some(index) = self.sends.iter().position(|send| {
            send.text.as_str() == text
                && send.images.len() == images.len()
                && send
                    .images
                    .iter()
                    .zip(images)
                    .all(|(name, image)| *name == image.name)
        }) {
            self.sends.remove(index);
        }
    }

    pub fn delivered(&mut self, id: MessageId, pending: &[AppQueuedUserMessage]) {
        self.sends.retain(|send| send.message_id != Some(id));
        if pending
            .iter()
            .any(|item| item.message_id == id && !item.retained)
        {
            self.delivered.insert(id);
        }
    }

    pub fn queue_visible(&self, message: &AppQueuedUserMessage) -> bool {
        !self.delivered.contains(&message.message_id)
    }

    pub fn queued(&mut self, messages: &[AppQueuedUserMessage]) {
        self.delivered
            .retain(|id| messages.iter().any(|m| m.message_id == *id && !m.retained));
        self.queued_images
            .retain(|id, _| messages.iter().any(|m| m.message_id == *id));
        for message in messages {
            let mut matched = false;
            let mut waiting_for_echo = false;
            for send in &mut self.sends {
                let Some(baseline) = &mut send.queue_baseline else {
                    continue;
                };
                // Remember eligible IDs for every still-unobserved send;
                // a repeated snapshot cannot consume another identical send.
                let fresh = send.message_id.is_none_or(|id| id == message.message_id)
                    && baseline.insert(message.message_id);
                if !matched
                    && fresh
                    && send.text.as_str() == message.text
                    && send.images.len() == message.image_count
                {
                    if !send.attachments.is_empty() {
                        self.queued_images
                            .insert(message.message_id, send.attachments.clone());
                    }
                    send.queue_baseline = None;
                    matched = true;
                } else {
                    waiting_for_echo = true;
                }
            }
            if !waiting_for_echo {
                break;
            }
        }
        self.sends.retain(|send| send.queue_baseline.is_some());
    }

    /// A reconnect snapshot is an authoritative handoff even when the user
    /// row has already left its bounded live tail. Correlate by the request's
    /// run id, never by an old identical message's text. Only look up a
    /// transcript message when its ID is known and the run did not match.
    pub fn snapshot(
        &mut self,
        execution: &AppExecutionState,
        has_running_tool: impl FnOnce() -> bool,
        mut has_message: impl FnMut(MessageId) -> bool,
    ) {
        self.sends.retain(|send| {
            !(execution
                .active
                .iter()
                .chain(&execution.last)
                .any(|run| run.run_id == send.id)
                || send.message_id.is_some_and(&mut has_message))
        });
        self.execution(execution);
        // Only a running turn can show a tool caption. Idle and canceling
        // snapshots should not walk the transcript just for this hint.
        if self.run.is_some() && has_running_tool() {
            self.phase = Phase::Tools;
        }
    }

    pub fn execution(&mut self, execution: &AppExecutionState) {
        self.sends.retain(|send| {
            send.unconfirmed.is_none()
                || !execution
                    .active
                    .iter()
                    .chain(&execution.last)
                    .any(|run| run.run_id == send.id)
        });
        let active = execution
            .active
            .as_ref()
            .filter(|run| run.status == AppRunStatus::Running);
        let id = active.map(|run| run.run_id.as_str());
        if self.run.as_ref().map(|(id, _)| id.as_str()) != id {
            self.phase = if id.is_some() {
                Phase::Running
            } else {
                Phase::Idle
            };
            self.run = id.map(|id| (id.to_owned(), Instant::now()));
        }
    }

    pub fn started_at(&self) -> Option<Instant> {
        self.run.as_ref().map(|(_, start)| *start)
    }

    /// The caller filters child-thread events. Text and tool preparation are
    /// intermediate work, never a terminal signal for the root activity.
    pub fn runtime(&mut self, event: &Event) -> bool {
        let before = self.phase;
        self.phase = match event {
            Event::TurnStarted { .. }
            | Event::ContextBuilt { .. }
            | Event::ToolFinished { .. }
            | Event::HistoryCompactionCompleted { .. } => Phase::Preparing,
            Event::HistoryCompactionStarted { .. } => Phase::Compacting,
            // One pending caption across hooks, transport retries and the wait for output.
            Event::ModelRequestPrepared { .. } => match before {
                Phase::Model(_) => before,
                _ => Phase::Model(Instant::now()),
            },
            Event::ModelResponseReceived { .. } if matches!(before, Phase::Model(_)) => {
                Phase::Running
            }
            Event::AssistantReasoningDelta { .. }
            | Event::AssistantReasoningTextDelta { .. }
            | Event::AssistantReasoningMessageCompleted { .. } => Phase::Thinking,
            Event::AssistantTextDelta { .. } | Event::AssistantMessageCompleted { .. } => {
                Phase::Writing
            }
            Event::ToolCallRequested { .. }
            | Event::ToolCallResolved { .. }
            | Event::AssistantToolArgsDelta { .. } => Phase::Tools,
            Event::TurnFinished { .. } | Event::Error { .. } => Phase::Idle,
            _ => before,
        };
        before != self.phase
    }

    #[cfg(test)]
    pub fn thinking(&self, execution: &AppExecutionState, waiting_for_user: bool) -> bool {
        !waiting_for_user && self.active(execution) && self.phase != Phase::Tools
    }

    pub fn active(&self, execution: &AppExecutionState) -> bool {
        execution
            .active
            .as_ref()
            .is_some_and(|run| run.status == AppRunStatus::Running)
            && self.phase != Phase::Idle
    }

    pub fn preparation_caption(&self) -> Option<&'static str> {
        match self.phase {
            Phase::Running => Some("Работаю…"),
            Phase::Preparing => Some("Готовлю контекст…"),
            Phase::Compacting => Some("Сжимаю историю…"),
            Phase::Model(_) => Some(crate::primitives::feedback::MODEL_WAIT),
            _ => None,
        }
    }

    pub fn model_wait_started(&self) -> Option<Instant> {
        match self.phase {
            Phase::Model(start) => Some(start),
            _ => None,
        }
    }

    pub fn preparing_tools(&self) -> bool {
        self.phase == Phase::Tools
    }

    pub fn clear_activity(&mut self) {
        self.phase = Phase::Idle;
        self.run = None;
    }

    pub fn fail_activity(&mut self) {
        // Keep the run identity so an unchanged execution update cannot
        // resurrect a failed indicator before a new run or reconnect.
        self.phase = Phase::Idle;
    }
}

#[cfg(test)]
mod tests;
