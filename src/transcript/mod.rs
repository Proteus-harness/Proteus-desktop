//! Client-side transcript: the server snapshot plus live runtime events folded
//! the same way the server folds turn progress, so that the next snapshot
//! replaces it without visible jumps.

use std::borrow::Cow;
use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use proteus_contracts::app_protocol::{
    AppTranscriptMessage, AppTranscriptSubagent, AppTranscriptTool, AppTurnMetrics,
};
use proteus_contracts::domain::{Event, ImageRef, MessageId, ThreadId, ToolResult};
use serde::Deserialize;
use serde_json::Value;

#[cfg(test)]
mod streaming_tests;

const MAX_SUBAGENT_TOOLS: usize = 64;
// Match Core's turn_progress snapshot for nested tool previews. The child's
// own transcript remains the source for the complete result.
const MAX_SUBAGENT_TOOL_RESULT_BYTES: usize = 10_000;

pub(crate) fn tool_is_running(status: &str) -> bool {
    matches!(status, "running" | "approved")
}

pub(crate) fn tool_args(tool: &AppTranscriptTool) -> &Value {
    tool.effective_args.as_ref().unwrap_or(&tool.args)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Role {
    User,
    Assistant,
    Reasoning,
    System,
}

#[derive(Clone, Debug)]
pub struct Entry<Tool = Arc<AppTranscriptTool>, Child = Arc<AppTranscriptSubagent>> {
    /// Stable client identity, reused across snapshots for the same message.
    pub key: u64,
    pub message_id: Option<MessageId>,
    pub role: Role,
    pub text: Arc<str>,
    pub images: Vec<ImageRef>,
    /// Display windows share the frozen payload until a live event changes it.
    pub tool: Option<Tool>,
    pub subagent: Option<Child>,
    /// Completed turn summary supplied by the authoritative transcript.
    pub turn_metrics: Option<Arc<AppTurnMetrics>>,
    pub streaming: bool,
    /// Creation time in Unix milliseconds. Canonical history timestamps take
    /// precedence over provisional live/local event times.
    pub time: Option<i64>,
}

/// What a fold step changed, for list virtualization.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    None,
    Spliced {
        start: usize,
        removed: usize,
        inserted: usize,
    },
    Pushed,
    Updated(usize),
}

/// Usually a settled transcript or one live stream. Imports and late events
/// can leave several active rows; fall back to the exact clear in that case.
#[derive(Default, Clone, Copy)]
enum Streaming {
    #[default]
    None,
    One(usize),
    Untracked,
}

impl Streaming {
    fn update(&mut self, index: usize, streaming: bool) {
        match (*self, streaming) {
            (Self::None, true) => *self = Self::One(index),
            (Self::One(previous), true) if previous != index => *self = Self::Untracked,
            (Self::One(previous), false) if previous == index => *self = Self::None,
            _ => {}
        }
    }

    fn append(&mut self, offset: usize, rows: &[Entry]) {
        if matches!(self, Self::Untracked) {
            return;
        }
        for (index, _) in rows.iter().enumerate().filter(|(_, row)| row.streaming) {
            self.update(offset + index, true);
            if matches!(self, Self::Untracked) {
                break;
            }
        }
    }

    fn prepend(&mut self, incoming: Self, count: usize) {
        *self = match (*self, incoming) {
            (Self::None, first) => first,
            (Self::One(index), Self::None) => Self::One(index + count),
            _ => Self::Untracked,
        };
    }

    fn remove(&mut self, range: std::ops::Range<usize>) {
        if let Self::One(index) = *self {
            if range.contains(&index) {
                *self = Self::None;
            } else if range.end <= index {
                *self = Self::One(index - range.len());
            }
        }
    }
}

#[derive(Default, Clone)]
pub struct Transcript {
    entries: Vec<Entry>,
    streaming: Streaming,
    running_tool: Cell<RunningTool>,
    external_ids: HashMap<(Cow<'static, str>, Cow<'static, str>), u64>,
    turn_thread: Option<ThreadId>,
    /// A known snapshot root remains authoritative over child TurnStarted events.
    snapshot_root_known: bool,
    next_key: Arc<AtomicU64>,
    /// The proved first reasoning row, discarded on resident reordering.
    reasoning_row_hint: Option<usize>,
    #[cfg(test)]
    text_work: text_run::TextWork,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum RunningTool {
    #[default]
    Unknown,
    Known(Option<usize>),
}

impl Transcript {
    /// The live caption can be queried many times while only text changes.
    /// Store the row index, not a payload. Rebuild lazily after a splice
    /// or when the newest running tool settles.
    pub(crate) fn latest_running_tool(&self) -> Option<(u64, &AppTranscriptTool)> {
        let row = match self.running_tool.get() {
            RunningTool::Known(row) => row,
            RunningTool::Unknown => {
                let row = self
                    .entries
                    .iter()
                    .rposition(|entry| entry.running_tool().is_some());
                self.running_tool.set(RunningTool::Known(row));
                row
            }
        };
        row.and_then(|row| {
            let entry = &self.entries[row];
            Some((entry.key, entry.running_tool()?))
        })
    }

    fn invalidate_running_tool(&mut self) {
        *self.running_tool.get_mut() = RunningTool::Unknown;
    }

    fn changed_tool_row(&mut self, row: usize) {
        let latest = self.running_tool.get_mut();
        if self.entries[row].running_tool().is_some() {
            if row + 1 == self.entries.len()
                || matches!(*latest, RunningTool::Known(previous) if previous.is_none_or(|i| i < row))
            {
                *latest = RunningTool::Known(Some(row));
            }
        } else if *latest == RunningTool::Known(Some(row)) {
            *latest = RunningTool::Unknown;
        }
    }

    /// A snapshot replaces routing too: its TurnStarted need not be replayed.
    pub fn set_root_thread(&mut self, root: Option<ThreadId>) {
        self.turn_thread = root;
        self.snapshot_root_known = root.is_some();
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// Detect active rows without scanning the normal settled or single-stream transcript.
    pub(crate) fn has_streaming_rows(&self) -> bool {
        match self.streaming {
            Streaming::None => false,
            Streaming::One(_) => true,
            Streaming::Untracked => self.entries.iter().any(|row| row.streaming),
        }
    }

    /// Independent rows in windows of this transcript share one key space.
    pub(crate) fn empty_window(&self) -> Self {
        Self {
            next_key: Arc::clone(&self.next_key),
            ..Self::default()
        }
    }

    pub fn reset(&mut self, messages: Vec<AppTranscriptMessage>) -> Change {
        self.reset_with_display_changes(messages, false).0
    }

    /// Subscribers need one change. A visible list can retain the measured
    /// overlap even when the server slides its entire page at turn end.
    pub(crate) fn reset_with_display_changes(
        &mut self,
        messages: Vec<AppTranscriptMessage>,
        visible: bool,
    ) -> (Change, Vec<Change>, Option<Change>) {
        self.reset_window(messages, visible, None)
    }

    pub(crate) fn reset_window(
        &mut self,
        messages: Vec<AppTranscriptMessage>,
        visible: bool,
        starts: Option<(usize, usize)>,
    ) -> (Change, Vec<Change>, Option<Change>) {
        let old = std::mem::take(&mut self.entries);
        let mut entries = self.snapshot_rows(messages, &old, starts);
        let changes = snapshot_changes(&old, &mut entries, visible);
        self.invalidate_running_tool();
        self.entries = entries;
        self.reasoning_row_hint = None;
        changes
    }

    /// Restore the same row identities without planning edits for a native list.
    pub(crate) fn replace_snapshot(&mut self, messages: Vec<AppTranscriptMessage>) {
        let old = std::mem::take(&mut self.entries);
        self.invalidate_running_tool();
        self.entries = self.snapshot_rows(messages, &old, None);
        self.reasoning_row_hint = None;
    }

    fn snapshot_rows(
        &mut self,
        messages: Vec<AppTranscriptMessage>,
        old: &[Entry],
        starts: Option<(usize, usize)>,
    ) -> Vec<Entry> {
        self.streaming = Streaming::None;
        // A snapshot consumes the last old duplicate once; a page can reuse
        // its first match repeatedly. Both index just what a short input needs.
        let previous = matching_rows(&messages, old.iter().rev(), |entry| Cell::new(Some(entry)));
        let count = messages.len();
        let reuse_wire = count >= 48
            && count == old.len()
            && messages.iter().all(|message| message.message_id.is_some());
        let first_key = self.reserve_keys(count);
        let mut local_clocks = LocalClocks::new(old);
        let rows = messages.into_iter().enumerate().map(|(index, message)| {
            let role = role_of(&message.role);
            // A sliding server page uses document ordinals, not local indices.
            // In particular, a summary has no message ID. The user's live
            // echo also gains its first ID when the turn commits.
            let (old_start, next_start) = starts.unwrap_or_default();
            let aligned = || {
                next_start
                    .checked_add(index)?
                    .checked_sub(old_start)
                    .and_then(|row| old.get(row))
            };
            let reused = match wire_identity(&message, role) {
                Some(id) => previous
                    .get(&id)
                    .and_then(Cell::take)
                    .or_else(|| {
                        if starts.is_none() || role != Role::User {
                            return None;
                        }
                        aligned().filter(|before| {
                            before.role == Role::User
                                && before.message_id.is_none()
                                && before.text.as_ref() == message.text
                                && before.images == message.images
                        })
                    })
                    .map(|before| (before, before.time)),
                // Rows without identity are matched by position and content.
                None => aligned()
                    .filter(|before| {
                        identity_of(before).is_none()
                            && before.role == role
                            && before.text.as_ref() == message.text
                    })
                    .map(|before| {
                        // Positional reuse keeps the row key, not the clock of
                        // a different attachment-only or same-caption message.
                        let time = before.time.filter(|_| before.images == message.images);
                        (before, time)
                    }),
            };
            if message.streaming {
                self.streaming.update(index, true);
            }
            let mut entry = Entry::from_wire(
                first_key + index as u64,
                message,
                role,
                reused.map(|(before, _)| before),
            );
            entry.time = entry.time.or_else(|| match reused {
                Some((_, time)) => time,
                None => local_clocks.time_of(&entry),
            });
            entry
        });
        // A large decoded page can provide the backing allocation for its
        // smaller display rows. Don't retain the unused wire-sized capacity.
        if reuse_wire {
            let mut entries: Vec<_> = rows.collect();
            entries.shrink_to_fit();
            entries
        } else {
            let mut entries = Vec::with_capacity(count);
            for row in rows {
                entries.push(row);
            }
            entries
        }
    }

    pub fn prepend(&mut self, messages: Vec<AppTranscriptMessage>) -> Change {
        let inserted = messages.len();
        if inserted == 0 {
            return Change::None;
        }
        self.reasoning_row_hint = None;
        let first_key = self.reserve_keys(inserted);
        let mut streaming = Streaming::None;
        let incoming = messages.into_iter().enumerate().map(|(index, message)| {
            if message.streaming {
                streaming.update(index, true);
            }
            let role = role_of(&message.role);
            Entry::from_wire(first_key + index as u64, message, role, None)
        });
        self.invalidate_running_tool();
        // Eviction leaves reusable storage in a full paging window. Only
        // reuse an exact fit; a much larger former window must still be freed.
        if self.entries.capacity() - self.entries.len() == inserted {
            drop(self.entries.splice(..0, incoming));
        } else {
            let mut prefix: Vec<_> = incoming.collect();
            // The decoded page can reuse its wire allocation. If the existing
            // rows don't fit in that buffer, reserve just their final count.
            prefix.reserve_exact(self.entries.len());
            prefix.append(&mut self.entries);
            self.entries = prefix;
        }
        self.streaming.prepend(streaming, inserted);
        Change::Spliced {
            start: 0,
            removed: 0,
            inserted,
        }
    }

    // Trimming keeps the row buffer. Avoid doubling a full window for a
    // single page, but retain geometric growth for long protected tool runs.
    fn reserve_window_rows(&mut self, incoming: usize) {
        if incoming >= self.entries.len().div_ceil(2) {
            self.entries.reserve_exact(incoming);
        }
    }

    /// Insert a page, sharing identities with the live tail where they overlap.
    pub fn append_page(&mut self, messages: Vec<AppTranscriptMessage>, known: &Self) -> Change {
        let start = self.entries.len();
        let live = matching_rows(&messages, known.entries.iter(), |entry| entry);
        if !messages.is_empty() {
            self.invalidate_running_tool();
        }
        self.reserve_window_rows(messages.len());
        let first_key = self.reserve_keys(messages.len());
        for (index, message) in messages.into_iter().enumerate() {
            let role = role_of(&message.role);
            let old = wire_identity(&message, role).and_then(|id| live.get(&id).copied());
            let mut entry = Entry::from_wire(first_key + index as u64, message, role, old);
            if let Some(old) = old {
                entry.time = entry.time.or(old.time);
            }
            self.push_entry(entry);
        }
        Change::Spliced {
            start,
            removed: 0,
            inserted: self.entries.len() - start,
        }
    }

    /// A decoded page can leave room for several times as many display rows.
    /// Shrink before eviction so the next equally sized page fits that gap.
    pub(crate) fn prepend_archive_page(&mut self, messages: Vec<AppTranscriptMessage>) -> Change {
        let change = self.prepend(messages);
        self.entries.shrink_to_fit();
        change
    }

    pub fn remove(&mut self, range: std::ops::Range<usize>) -> Change {
        self.reasoning_row_hint = None;
        let change = Change::Spliced {
            start: range.start,
            removed: range.len(),
            inserted: 0,
        };
        if !range.is_empty() {
            self.invalidate_running_tool();
        }
        drop(self.entries.drain(range.clone()));
        self.streaming.remove(range);
        change
    }

    pub fn append_known(&mut self, entries: &[Entry]) -> Change {
        let start = self.entries.len();
        self.reserve_window_rows(entries.len());
        if !entries.is_empty() {
            self.invalidate_running_tool();
        }
        self.streaming.append(start, entries);
        self.entries.extend_from_slice(entries);
        Change::Spliced {
            start,
            removed: 0,
            inserted: entries.len(),
        }
    }

    /// Complete a display window using the same state as a clone of the
    /// live transcript, but never clone live rows already planned for eviction.
    pub(crate) fn complete_history_window(&mut self, live: &Self, keep: usize) {
        debug_assert!(Arc::ptr_eq(&self.next_key, &live.next_key));
        let offset = self.entries.len();
        match live.streaming {
            Streaming::None => {}
            Streaming::One(index) if index < keep => self.streaming.update(offset + index, true),
            Streaming::One(_) => {}
            Streaming::Untracked => self.streaming.append(offset, &live.entries[..keep]),
        }
        if keep != 0 {
            self.invalidate_running_tool();
        }
        self.entries.extend_from_slice(&live.entries[..keep]);
        // The first archive page only reaches its final size after this step.
        self.entries.shrink_to_fit();
        self.external_ids.clone_from(&live.external_ids);
        self.turn_thread = live.turn_thread;
        self.snapshot_root_known = live.snapshot_root_known;
        #[cfg(test)]
        self.text_work.clone_from(&live.text_work);
    }

    pub fn push_user(
        &mut self,
        message_id: Option<MessageId>,
        text: &str,
        images: Vec<ImageRef>,
    ) -> Change {
        let mut row = self.begin_live_row(Role::User, message_id, text);
        row.images = images;
        self.push_entry(row);
        Change::Pushed
    }

    /// Records `at` (Unix milliseconds) for newly inserted runtime rows.
    pub fn stamp(&mut self, change: Change, at: i64) {
        let rows = match change {
            Change::Pushed => self.entries.len().saturating_sub(1)..self.entries.len(),
            Change::Spliced {
                start,
                removed: 0,
                inserted,
            } => start..start + inserted,
            _ => return,
        };
        for entry in &mut self.entries[rows] {
            entry.time.get_or_insert(at);
        }
    }

    /// Fold one decoded event exactly once; owned payloads can move into display rows.
    pub fn apply_runtime_owned(&mut self, thread_id: ThreadId, event: Event) -> Change {
        match event {
            Event::TurnStarted { .. }
                if !self.snapshot_root_known || self.is_turn_thread(thread_id) =>
            {
                self.turn_thread = Some(thread_id);
                Change::None
            }
            Event::HistoryCompactionCompleted { report } if self.turn_thread == Some(thread_id) => {
                let Some(mut message) = AppTranscriptMessage::compaction_notice(&report, None)
                else {
                    return Change::None;
                };
                // Match Core's persisted system row. Do not expose provider
                // metadata or try to read a private replacement message.
                if let Some(summary) = report.summary.filter(|s| !s.trim().is_empty()) {
                    message.text.push('\n');
                    message.text.push_str(&summary);
                }
                let entry = Entry::from_wire(self.allocate_key(), message, Role::System, None);
                self.push_entry(entry);
                Change::Pushed
            }
            Event::AssistantTextDelta {
                offset,
                message_id,
                text,
                ..
            } => self.apply_assistant_delta(thread_id, message_id, offset, &text),
            Event::AssistantMessageCompleted {
                message_id, text, ..
            } if self.is_turn_thread(thread_id) => self.assistant_text(message_id, &text, None),
            Event::AssistantReasoningTextDelta {
                offset,
                message_id,
                text,
            } if self.is_turn_thread(thread_id) => {
                self.reasoning_text(message_id, Some(offset), &text)
            }
            Event::AssistantReasoningMessageCompleted { message_id, text }
                if self.is_turn_thread(thread_id) =>
            {
                self.reasoning_text(message_id, None, &text)
            }
            Event::SteeringDelivered {
                message_id,
                text,
                images,
                ..
            } => self.push_user(Some(message_id), &text, images),
            Event::ToolCallRequested {
                call,
                parent_call_id,
            } => self.request_tool(thread_id, || AppTranscriptTool {
                parent_call_id,
                terminal: None,
                call_id: call.id,
                name: call.name,
                args: call.args,
                effective_args: None,
                status: "running".to_owned(),
                result: None,
                metadata: Value::Null,
            }),
            Event::ToolCallResolved { call } => self.update_tool(thread_id, &call.id, |tool, _| {
                tool.effective_args = Some(call.args);
            }),
            Event::ToolTerminalBound { call_id, terminal } => {
                self.update_tool(thread_id, &call_id, |tool, _| {
                    tool.terminal = Some(terminal);
                })
            }
            Event::ApprovalRequested { call_id, .. } => {
                self.update_tool(thread_id, &call_id, |tool, _| {
                    tool.status = "waiting_approval".to_owned();
                })
            }
            Event::ApprovalResolved { call_id, approved } => {
                self.update_tool(thread_id, &call_id, |tool, _| {
                    tool.status = if approved { "approved" } else { "denied" }.to_owned();
                })
            }
            Event::ToolFinished { mut result } => {
                let call_id = std::mem::take(&mut result.call_id);
                self.update_tool(thread_id, &call_id, |tool, nested| {
                    finish_tool(tool, result, nested)
                })
            }
            Event::SubagentStarted {
                role,
                description,
                child_thread_id,
            } => {
                let mut row = self.begin_live_row(Role::System, None, "");
                row.subagent = Some(Arc::new(AppTranscriptSubagent {
                    child_thread_id: child_thread_id.to_string(),
                    session: None,
                    role,
                    description,
                    status: "running".to_owned(),
                    iterations: None,
                    tools: Vec::new(),
                }));
                self.push_entry(row);
                Change::Pushed
            }
            Event::SubagentSessionBound {
                child_thread_id,
                session_id,
                session_dir,
            } => {
                let Some((index, subagent)) = self.child_cards_mut(child_thread_id).next() else {
                    return Change::None;
                };
                Arc::make_mut(subagent).session =
                    Some(proteus_contracts::app_protocol::AppSubagentSession {
                        session_id,
                        session_dir,
                    });
                Change::Updated(index)
            }
            Event::SubagentFinished {
                status,
                iterations,
                child_thread_id,
                ..
            } => {
                let Some((index, subagent)) = self.child_cards_mut(child_thread_id).next() else {
                    return Change::None;
                };
                let subagent = Arc::make_mut(subagent);
                subagent.status = status;
                subagent.iterations = Some(iterations);
                Change::Updated(index)
            }
            _ => Change::None,
        }
    }

    // Test setup often reuses fixture events to compare other mechanisms.
    #[cfg(test)]
    pub fn apply_runtime(&mut self, thread_id: ThreadId, event: &Event) -> Change {
        self.apply_runtime_owned(thread_id, event.clone())
    }

    fn apply_assistant_delta(
        &mut self,
        thread_id: ThreadId,
        message_id: MessageId,
        offset: usize,
        text: &str,
    ) -> Change {
        if self.is_turn_thread(thread_id) {
            self.assistant_text(message_id, text, Some(offset))
        } else {
            Change::None
        }
    }

    fn is_turn_thread(&self, thread_id: ThreadId) -> bool {
        self.turn_thread.is_none_or(|turn| turn == thread_id)
    }

    fn assistant_text(
        &mut self,
        message_id: MessageId,
        text: &str,
        offset: Option<usize>,
    ) -> Change {
        let completed = offset.is_none();
        #[cfg(test)]
        if !completed {
            self.text_work.delta_lookups += 1;
        }
        if let Some(index) = self.entries.iter().rposition(|entry| {
            entry.message_id == Some(message_id) && entry.role == Role::Assistant
        }) {
            let entry = &mut self.entries[index];
            entry.text = match offset {
                Some(offset) => {
                    let keep = delta_keep(&entry.text, offset);
                    // A repeated suffix still delivers the event, but need not
                    // detach the live text from an unchanged frozen reader.
                    if entry.streaming && &entry.text[keep..] == text {
                        return Change::Updated(index);
                    }
                    #[cfg(test)]
                    {
                        if !text.is_empty() {
                            self.text_work.prior_row_prefix_bytes += keep;
                        }
                        self.text_work.delta_row_replacements += 1;
                    }
                    join_text(&entry.text[..keep], text)
                }
                None if *entry.text == *text => entry.text.clone(),
                None => text.into(),
            };
            self.set_streaming(index, !completed);
            return Change::Updated(index);
        }
        if text.is_empty() {
            return Change::None;
        }
        #[cfg(test)]
        if !completed {
            self.text_work.delta_row_replacements += 1;
        }
        let mut row = self.begin_live_row(Role::Assistant, Some(message_id), text);
        row.streaming = !completed;
        self.push_entry(row);
        Change::Pushed
    }

    /// Newest first. Lifecycle events target the latest card; a late tool
    /// update may belong to an older card for the same child.
    fn child_cards_mut(
        &mut self,
        thread_id: ThreadId,
    ) -> impl Iterator<Item = (usize, &mut Arc<AppTranscriptSubagent>)> {
        let child = thread_id.to_string();
        self.entries
            .iter_mut()
            .enumerate()
            .rev()
            .filter_map(move |(index, row)| {
                let card = row.subagent.as_mut()?;
                (card.child_thread_id == child).then_some((index, card))
            })
    }

    fn request_tool(
        &mut self,
        thread_id: ThreadId,
        prepare_tool: impl FnOnce() -> AppTranscriptTool,
    ) -> Change {
        if self.turn_thread != Some(thread_id)
            && let Some((index, subagent)) = self.child_cards_mut(thread_id).next()
        {
            if subagent.status != "running" {
                return Change::None;
            }
            if subagent.tools.len() < MAX_SUBAGENT_TOOLS {
                let tool = prepare_tool();
                Arc::make_mut(subagent).tools.push(tool);
            }
            return Change::Updated(index);
        }
        if !self.is_turn_thread(thread_id) {
            return Change::None;
        }
        let tool = prepare_tool();
        let mut row = self.begin_live_row(Role::System, None, "");
        row.tool = Some(Arc::new(tool));
        self.push_entry(row);
        self.changed_tool_row(self.entries.len() - 1);
        Change::Pushed
    }

    fn update_tool(
        &mut self,
        thread_id: ThreadId,
        call_id: &str,
        update: impl FnOnce(&mut AppTranscriptTool, bool),
    ) -> Change {
        if self.turn_thread != Some(thread_id) {
            let mut child_has_card = false;
            for (index, card) in self.child_cards_mut(thread_id) {
                child_has_card = true;
                if let Some(tool) = card.tools.iter().rposition(|tool| tool.call_id == call_id) {
                    // Late updates still belong to an existing card after the child ends.
                    update(&mut Arc::make_mut(card).tools[tool], true);
                    return Change::Updated(index);
                }
            }
            if child_has_card {
                return Change::None;
            }
        }
        if self.is_turn_thread(thread_id) {
            for (index, entry) in self.entries.iter_mut().enumerate().rev() {
                if let Some(tool) = entry.tool.as_mut().filter(|tool| tool.call_id == call_id) {
                    update(Arc::make_mut(tool), false);
                    self.changed_tool_row(index);
                    return Change::Updated(index);
                }
            }
        }
        Change::None
    }

    fn push_entry(&mut self, entry: Entry) {
        self.streaming.update(self.entries.len(), entry.streaming);
        self.entries.push(entry);
    }

    fn set_streaming(&mut self, index: usize, streaming: bool) {
        self.entries[index].streaming = streaming;
        self.streaming.update(index, streaming);
    }

    /// Finish previous streams before starting a live row. Snapshot,
    /// compaction and external rows keep their own streaming rules.
    fn begin_live_row(
        &mut self,
        role: Role,
        message_id: Option<MessageId>,
        text: impl Into<Arc<str>>,
    ) -> Entry {
        match std::mem::take(&mut self.streaming) {
            Streaming::None => {}
            Streaming::One(index) => self.entries[index].streaming = false,
            Streaming::Untracked => {
                for entry in &mut self.entries {
                    entry.streaming = false;
                }
            }
        }
        Entry {
            key: self.allocate_key(),
            message_id,
            role,
            text: text.into(),
            images: Vec::new(),
            tool: None,
            subagent: None,
            turn_metrics: None,
            streaming: false,
            time: None,
        }
    }

    fn allocate_key(&self) -> u64 {
        self.reserve_keys(1)
    }

    // Reserve one contiguous block per page across live and archived windows.
    // Reused identities still consume their slot just as a single insert does.
    fn reserve_keys(&self, count: usize) -> u64 {
        self.next_key.fetch_add(count as u64, Ordering::Relaxed) + 1
    }
}

pub(crate) struct Compaction<'a> {
    pub title: &'a str,
    pub summary: Option<&'a str>,
}

impl Entry {
    fn running_tool(&self) -> Option<&AppTranscriptTool> {
        self.tool
            .as_deref()
            .filter(|tool| tool_is_running(&tool.status))
    }

    /// A provider checkpoint may have a caption but no public summary.
    pub(crate) fn compaction(&self) -> Option<Compaction<'_>> {
        if self.role != Role::System || self.tool.is_some() || self.subagent.is_some() {
            return None;
        }
        let mut lines = self.text.splitn(2, '\n');
        let title = lines.next()?;
        matches!(title, "Контекст сжат" | "Контекст автоматически сжат").then(|| Compaction {
            title,
            summary: lines.next().filter(|body| !body.trim().is_empty()),
        })
    }

    /// Preserve the raw row for reconciliation, search and diagnostics.
    pub(crate) fn display_text(&self) -> &str {
        if self.role != Role::System || self.tool.is_some() || self.subagent.is_some() {
            return &self.text;
        }
        // Secondary surfaces such as mobile should only see the caption.
        if let Some(notice) = self.compaction() {
            return notice.title;
        }
        match self.text.as_ref() {
            text if text.starts_with("AppServer canceled: ") => "Ответ остановлен",
            r#"AppServer error: process module "coding.codex_loop": run lost its component: Resource"# => {
                "Ответ прервался из-за лимита ресурсов. Можно продолжить с места остановки."
            }
            text => text,
        }
    }

    fn from_wire(
        key: u64,
        message: AppTranscriptMessage,
        role: Role,
        known: Option<&Self>,
    ) -> Self {
        let text = known
            .filter(|before| before.text.as_ref() == message.text)
            .map_or_else(|| message.text.into(), |before| Arc::clone(&before.text));
        let known_metrics = known.and_then(|before| before.turn_metrics.as_ref());
        let turn_metrics = message.turn_metrics.map(|metrics| match known_metrics {
            Some(previous) if previous.as_ref() == metrics.as_ref() => Arc::clone(previous),
            _ => Arc::from(metrics),
        });
        Self {
            key: known.map_or(key, |before| before.key),
            message_id: message.message_id,
            role,
            text,
            images: message.images,
            tool: message.tool.map(Arc::new),
            subagent: message.subagent.map(Arc::new),
            turn_metrics,
            streaming: message.streaming,
            time: message.timestamp_ms,
        }
    }
}

#[derive(Clone, PartialEq, Eq, Hash)]
enum Identity<'a> {
    Message(MessageId, Role),
    Tool(&'a str),
    Subagent(&'a str),
}

fn role_of(role: &str) -> Role {
    match role {
        "user" => Role::User,
        "assistant" => Role::Assistant,
        "reasoning" => Role::Reasoning,
        _ => Role::System,
    }
}

/// Keep the first identity in the caller's priority order. For a small
/// incoming window index only requested rows, not the whole old transcript.
fn matching_rows<'a, V>(
    messages: &[AppTranscriptMessage],
    known: impl DoubleEndedIterator<Item = &'a Entry> + ExactSizeIterator,
    value: impl Fn(&'a Entry) -> V,
) -> HashMap<Identity<'a>, V> {
    if messages.len().saturating_mul(2) >= known.len() {
        return known
            .rev()
            .filter_map(|entry| Some((identity_of(entry)?, value(entry))))
            .collect();
    }

    let mut wanted: HashSet<_> = messages
        .iter()
        .filter_map(|message| wire_identity(message, role_of(&message.role)))
        .collect();
    let mut overlap = HashMap::new();
    for entry in known {
        if wanted.is_empty() {
            break;
        }
        if let Some(id) = identity_of(entry)
            && wanted.remove(&id)
        {
            overlap.insert(id, value(entry));
        }
    }
    overlap
}

fn wire_identity(message: &AppTranscriptMessage, role: Role) -> Option<Identity<'_>> {
    identity(
        message.message_id,
        role,
        message.tool.as_ref(),
        message.subagent.as_ref(),
    )
}

fn identity_of(entry: &Entry) -> Option<Identity<'_>> {
    identity(
        entry.message_id,
        entry.role,
        entry.tool.as_deref(),
        entry.subagent.as_deref(),
    )
}

fn identity<'a>(
    message_id: Option<MessageId>,
    role: Role,
    tool: Option<&'a AppTranscriptTool>,
    subagent: Option<&'a AppTranscriptSubagent>,
) -> Option<Identity<'a>> {
    // A live tool starts with just its call id. A later history snapshot
    // can supply the enclosing message id (shared by several calls).
    if let Some(tool) = tool.filter(|t| !t.call_id.is_empty()) {
        return Some(Identity::Tool(&tool.call_id));
    }
    if let Some(id) = message_id {
        return Some(Identity::Message(id, role));
    }
    subagent.map(|subagent| Identity::Subagent(&subagent.child_thread_id))
}

/// Time of a row pushed locally, before the server gave it an identity:
/// the sent message comes back in the snapshot with its id.
/// Hidden live tails need only the subscriber change and the real structural
/// splice. Footer-only updates must never mark the parked history as stale.
fn snapshot_changes(
    old: &[Entry],
    entries: &mut [Entry],
    visible: bool,
) -> (Change, Vec<Change>, Option<Change>) {
    let mut display = Vec::new();
    let mut first_footer = None;
    let mut multiple_footers = false;
    let mut splice_start = old.len().min(entries.len());
    for (index, (before, after)) in old.iter().zip(entries.iter_mut()).enumerate() {
        if !same_snapshot_row(before, after) {
            splice_start = index;
            break;
        }
        if before.turn_metrics != after.turn_metrics {
            multiple_footers |= first_footer.is_some();
            first_footer.get_or_insert(index);
            if visible {
                display.push(Change::Updated(index));
            }
        }
    }
    let splice = |start| Change::Spliced {
        start,
        removed: old.len() - start,
        inserted: entries.len() - start,
    };
    let structural = (splice_start < old.len().max(entries.len())).then(|| splice(splice_start));
    let logical = match first_footer {
        Some(first) if multiple_footers || structural.is_some() => splice(first),
        Some(first) => Change::Updated(first),
        None => structural.unwrap_or(Change::None),
    };
    if visible {
        if splice_start < old.len().min(entries.len()) {
            display = cache::window_changes_after_prefix(old, entries, splice_start, display);
        } else {
            display.extend(structural);
        }
    }
    (logical, display, structural)
}

fn has_provisional_clock(row: &Entry) -> bool {
    row.message_id.is_none() && row.time.is_some()
}

// Old clocks are only a fallback for new untimed rows. Start without a
// side index; when misses repeat, skip settled islands between sparse
// provisional rows without hashing (or copying) the messages themselves.
struct LocalClocks<'a> {
    rows: &'a [Entry],
    misses: u8,
    sparse: Option<Vec<&'a Entry>>,
}

impl<'a> LocalClocks<'a> {
    fn new(rows: &'a [Entry]) -> Self {
        Self {
            rows,
            misses: 0,
            sparse: None,
        }
    }

    fn time_of(&mut self, entry: &Entry) -> Option<i64> {
        // The suffix is stable for this snapshot. Trim it once without
        // allocating a side index on ordinary short or successful lookups.
        while let Some((last, rest)) = self.rows.split_last() {
            if has_provisional_clock(last) {
                break;
            }
            self.rows = rest;
        }
        if self.misses == 4 {
            self.misses += 1; // Prepare at most once per snapshot.
            let start = self
                .rows
                .iter()
                .position(has_provisional_clock)
                .unwrap_or(self.rows.len());
            self.rows = &self.rows[start..];
            // Dense histories keep the slice. Even on a large import, at
            // most sixteen borrowed rows survive this preparation.
            const MAX: usize = 16;
            if self.rows.len() >= 4 * MAX {
                let mut rows = self
                    .rows
                    .iter()
                    .rev()
                    .filter(|row| has_provisional_clock(row));
                let sparse: Vec<_> = rows.by_ref().take(MAX).collect();
                if rows.next().is_none() {
                    self.sparse = Some(sparse);
                }
            }
        }
        let matches = |before: &&Entry| {
            before.role == entry.role && before.text == entry.text && before.images == entry.images
        };
        let found = match &self.sparse {
            Some(rows) => rows.iter().copied().find(matches),
            None => self
                .rows
                .iter()
                .rev()
                .filter(|row| has_provisional_clock(row))
                .find(matches),
        }
        .and_then(|row| row.time);
        if found.is_none() && !self.rows.is_empty() && self.misses < 4 {
            self.misses += 1;
        }
        found
    }
}

fn delta_keep(current: &str, offset: usize) -> usize {
    if offset <= current.len() && current.is_char_boundary(offset) {
        offset
    } else {
        current.len()
    }
}

fn join_text(prefix: &str, delta: &str) -> Arc<str> {
    if prefix.is_empty() {
        return delta.into();
    }
    if delta.is_empty() {
        return prefix.into();
    }
    let length = prefix.len().checked_add(delta.len()).expect("text length");
    // Paint and frozen windows share this allocation. Write there directly
    // instead of filling a temporary String and copying the whole row again.
    let mut bytes = Arc::<[u8]>::new_uninit_slice(length);
    let bytes_out = Arc::get_mut(&mut bytes).expect("unique new text");
    let (left, right) = bytes_out.split_at_mut(prefix.len());
    left.write_copy_of_slice(prefix.as_bytes());
    right.write_copy_of_slice(delta.as_bytes());
    // SAFETY: both parts cover every byte and were initialized from UTF-8.
    unsafe { finish_joined_text(bytes) }
}

fn join_text_parts<'a>(length: usize, parts: impl IntoIterator<Item = &'a str>) -> Arc<str> {
    let mut bytes = Arc::<[u8]>::new_uninit_slice(length);
    let mut remaining = Arc::get_mut(&mut bytes).expect("unique new text");
    for part in parts {
        let (out, rest) = remaining.split_at_mut(part.len());
        out.write_copy_of_slice(part.as_bytes());
        remaining = rest;
    }
    assert!(remaining.is_empty(), "joined text length");
    // SAFETY: the disjoint slices cover every byte and contain only UTF-8.
    unsafe { finish_joined_text(bytes) }
}

/// The complete slice must already hold initialized, valid UTF-8.
#[inline(always)]
unsafe fn finish_joined_text(bytes: Arc<[std::mem::MaybeUninit<u8>]>) -> Arc<str> {
    let bytes = unsafe { bytes.assume_init() };
    // str and [u8] share size, alignment and length metadata; from_raw takes
    // back the strong reference transferred by into_raw.
    unsafe { Arc::from_raw(Arc::into_raw(bytes) as *const str) }
}

fn child_tool_preview(result: &ToolResult) -> String {
    // A slice writer stops the structured formatter at the limit. Copy only
    // complete UTF-8 scalars out of the buffer, even for a multi-MiB source.
    let mut bytes = [0; MAX_SUBAGENT_TOOL_RESULT_BYTES];
    let mut remaining = &mut bytes[..];
    if let Err(error) = result.write_text_or_status(&mut remaining) {
        debug_assert_eq!(error.kind(), std::io::ErrorKind::WriteZero);
    }
    let end = MAX_SUBAGENT_TOOL_RESULT_BYTES - remaining.len();
    bytes[..end]
        .utf8_chunks()
        .next()
        .map_or("", |chunk| chunk.valid())
        .to_owned()
}

fn finish_tool(tool: &mut AppTranscriptTool, mut result: ToolResult, nested: bool) {
    // Preserve ToolResult::text_or_status precedence, including a nonempty
    // error on an otherwise successful result. Mixed content and empty output
    // still use the contracts formatter as the authoritative fallback.
    let text = if nested {
        child_tool_preview(&result)
    } else if result.error.as_ref().is_some_and(|error| !error.is_empty()) {
        result.error.take().expect("nonempty error")
    } else if !result.output.is_empty() {
        std::mem::take(&mut result.output)
    } else {
        result.text_or_status()
    };
    install_tool_result(tool, result.ok, text, result.metadata);
}

fn install_tool_result(tool: &mut AppTranscriptTool, ok: bool, text: String, metadata: Value) {
    tool.status = if ok { "done" } else { "failed" }.to_owned();
    tool.result = Some(text);
    tool.metadata = metadata;
    if let Some(terminal) = tool
        .metadata
        .get("tool_terminal")
        .and_then(|value| Deserialize::deserialize(value).ok())
    {
        tool.terminal = Some(terminal);
    }
}

/// Whether a row renders the same after a snapshot replaced it.
fn same_row(before: &Entry, after: &Entry) -> bool {
    before.turn_metrics == after.turn_metrics && same_row_without_metrics(before, after)
}

fn same_row_without_metrics(before: &Entry, after: &Entry) -> bool {
    same_row_fields(before, after) && same_row_payloads(before, after)
}

fn same_snapshot_row(before: &Entry, after: &mut Entry) -> bool {
    if !same_row_fields(before, after) {
        return false;
    }
    // Only try sharing on the prefix the existing snapshot comparison is
    // already visiting. A changed prefix must not force a deep scan of all
    // the later rows when the live tail is hidden behind a parked reader.
    if !after.streaming
        && let (Some(previous), Some(incoming)) = (&before.tool, &mut after.tool)
        && matches!(incoming.status.as_str(), "done" | "failed" | "denied")
        && incoming
            .result
            .as_ref()
            .is_some_and(|text| text.len() >= 16 * 1024)
        && Arc::strong_count(previous) > 1
        && same_wire_tool(previous, incoming)
    {
        *incoming = Arc::clone(previous);
    }
    same_row_payloads(before, after)
}

fn same_row_fields(before: &Entry, after: &Entry) -> bool {
    before.key == after.key
        && before.message_id == after.message_id
        && before.role == after.role
        && Arc::ptr_eq(&before.text, &after.text)
        && before.time == after.time
        && before.streaming == after.streaming
        && before.images == after.images
}

fn same_row_payloads(before: &Entry, after: &Entry) -> bool {
    (match (&before.tool, &after.tool) {
        (None, None) => true,
        (Some(a), Some(b)) => same_tool(a, b),
        _ => false,
    }) && match (&before.subagent, &after.subagent) {
        (None, None) => true,
        (Some(a), Some(b)) => {
            a.role == b.role
                && a.description == b.description
                && a.status == b.status
                && a.session == b.session
                && a.iterations == b.iterations
                && a.tools.len() == b.tools.len()
                && a.tools.iter().zip(&b.tools).all(|(a, b)| same_tool(a, b))
        }
        _ => false,
    }
}

/// Presentation equality below deliberately ignores some wire fields; it
/// must not be used to share data used by details, copy, or later events.
fn same_wire_tool(a: &AppTranscriptTool, b: &AppTranscriptTool) -> bool {
    let AppTranscriptTool {
        parent_call_id,
        terminal,
        call_id,
        name,
        args,
        effective_args,
        status,
        result,
        metadata,
    } = b;
    // Sharing is optional. Do not add an unbounded parse-sized comparison
    // of opaque metadata to the UI thread just to avoid duplicate retention.
    let mut left = 32 * 1024;
    a.parent_call_id == *parent_call_id
        && a.terminal == *terminal
        && a.call_id == *call_id
        && a.name == *name
        && a.status == *status
        && a.result.as_ref().map(String::len) == result.as_ref().map(String::len)
        && same_wire_value(&a.args, args, &mut left)
        && match (&a.effective_args, effective_args) {
            (Some(a), Some(b)) => same_wire_value(a, b, &mut left),
            (None, None) => true,
            _ => false,
        }
        && same_wire_value(&a.metadata, metadata, &mut left)
        && a.result == *result
}

fn same_wire_value(a: &Value, b: &Value, left: &mut usize) -> bool {
    let mut charge = |bytes| {
        let Some(next) = left.checked_sub(bytes) else {
            return false;
        };
        *left = next;
        true
    };
    if !charge(std::mem::size_of::<Value>()) {
        return false;
    }
    match (a, b) {
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same_wire_value(a, b, left))
        }
        (Value::Object(a), Value::Object(b)) => {
            // With preserve_order, equality of a map alone does not prove
            // the same JSON bytes. Keep the exact insertion order as well.
            a.len() == b.len()
                && a.iter().zip(b).all(|((ak, av), (bk, bv))| {
                    let Some(next) = left.checked_sub(ak.len()) else {
                        return false;
                    };
                    *left = next;
                    ak == bk && same_wire_value(av, bv, left)
                })
        }
        (Value::String(a), Value::String(b)) => charge(a.len()) && a == b,
        (Value::Number(a), Value::Number(b)) => {
            // JSON floats preserve -0.0 in the raw presentation.
            a == b && (!a.is_f64() || a.as_f64().map(f64::to_bits) == b.as_f64().map(f64::to_bits))
        }
        (Value::Null, Value::Null) => true,
        (Value::Bool(a), Value::Bool(b)) => a == b,
        _ => false,
    }
}

fn same_tool(a: &AppTranscriptTool, b: &AppTranscriptTool) -> bool {
    if std::ptr::eq(a, b) {
        return true;
    }
    a.call_id == b.call_id
        // The name selects the header and the details renderer independently
        // of the call identity preserved across snapshots.
        && a.name == b.name
        && a.parent_call_id == b.parent_call_id
        && a.status == b.status
        && a.result == b.result
        && a.terminal == b.terminal
        && a.effective_args.is_some() == b.effective_args.is_some()
        // Binding can arrive after the tool result without changing its text
        // or status. Compare only the compact reserved fields, not large raw
        // result metadata on every unchanged snapshot row.
        && ["tool", "child_thread_id", "subagent_session"].iter().all(|key| a.metadata.get(*key) == b.metadata.get(*key))
        // Headers and expanded arguments read the same effective-or-raw source.
        && tool_args(a) == tool_args(b)
}

mod cache;
mod chains;
mod external;
#[cfg(test)]
mod page_reuse_tests;
mod reasoning;
#[cfg(test)]
mod reasoning_tests;
pub(crate) mod subagent;
mod text_run;
mod tool_members;

pub(crate) use text_run::{TextRun, TextRunOutcome};

pub use cache::window_changes;
pub(crate) use cache::{incoming_budget_after, incoming_bytes};

pub(crate) use chains::{ToolGroup, tool_chain_key, tool_group, tool_group_with, tool_run};
pub use chains::{affected_rows, tool_chain};

#[cfg(test)]
mod running_tool_tests;
#[cfg(test)]
mod tests;

#[cfg(test)]
mod owned_tool_call_tests;
