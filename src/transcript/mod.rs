//! Client-side transcript: the server snapshot plus live runtime events folded
//! the same way the server folds turn progress, so that the next snapshot
//! replaces it without visible jumps.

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

const MAX_SUBAGENT_TOOLS: usize = 64;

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

#[derive(Default, Clone)]
pub struct Transcript {
    entries: Vec<Entry>,
    external_ids: HashMap<(String, String), u64>,
    turn_thread: Option<ThreadId>,
    /// A known snapshot root remains authoritative over child TurnStarted events.
    snapshot_root_known: bool,
    next_key: Arc<AtomicU64>,
    #[cfg(test)]
    text_work: text_run::TextWork,
}

impl Transcript {
    /// A snapshot replaces routing too: its TurnStarted need not be replayed.
    pub fn set_root_thread(&mut self, root: Option<ThreadId>) {
        self.turn_thread = root;
        self.snapshot_root_known = root.is_some();
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// Independent rows in windows of this transcript share one key space.
    pub(crate) fn empty_window(&self) -> Self {
        Self {
            next_key: Arc::clone(&self.next_key),
            ..Self::default()
        }
    }

    pub fn reset(&mut self, messages: Vec<AppTranscriptMessage>) -> Change {
        self.reset_with_display_changes(messages).0
    }

    /// Report one change for subscribers, with in-place footer updates for the list.
    pub(crate) fn reset_with_display_changes(
        &mut self,
        messages: Vec<AppTranscriptMessage>,
    ) -> (Change, Vec<Change>) {
        let old = std::mem::take(&mut self.entries);
        // A snapshot consumes the last old duplicate once; a page can reuse
        // its first match repeatedly. Both index just what a short input needs.
        let previous = matching_rows(&messages, old.iter().rev(), |entry| Cell::new(Some(entry)));
        let mut entries = Vec::with_capacity(messages.len());
        let mut local_rows = old.as_slice();
        for (index, message) in messages.into_iter().enumerate() {
            let role = role_of(&message.role);
            let reused = match wire_identity(&message, role) {
                Some(id) => previous
                    .get(&id)
                    .and_then(Cell::take)
                    .map(|before| (before, before.time)),
                // Rows without identity are matched by position and content.
                None => old
                    .get(index)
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
            let mut entry =
                self.entry_from_message(message, role, reused.map(|(before, _)| before));
            entry.time = entry.time.or_else(|| match reused {
                Some((_, time)) => time,
                None => local_time_of(&mut local_rows, &entry),
            });
            entries.push(entry);
        }
        let mut display = Vec::new();
        let mut splice_start = old.len().min(entries.len());
        for (index, (before, after)) in old.iter().zip(&entries).enumerate() {
            if same_row(before, after) {
                continue;
            }
            if before.turn_metrics != after.turn_metrics && same_row_without_metrics(before, after)
            {
                display.push(Change::Updated(index));
            } else {
                splice_start = index;
                break;
            }
        }
        let splice = |start| Change::Spliced {
            start,
            removed: old.len() - start,
            inserted: entries.len() - start,
        };
        if splice_start < old.len().max(entries.len()) {
            display.push(splice(splice_start));
        }
        let change = match display.as_slice() {
            [] => Change::None,
            [change] => *change,
            [Change::Updated(first), ..] => splice(*first),
            _ => unreachable!("only one structural change is possible in a snapshot"),
        };
        self.entries = entries;
        (change, display)
    }

    pub fn prepend(&mut self, messages: Vec<AppTranscriptMessage>) -> Change {
        let inserted = messages.len();
        if inserted == 0 {
            return Change::None;
        }
        let next_key = &self.next_key;
        let incoming = messages.into_iter().map(|message| {
            let role = role_of(&message.role);
            let key = next_key.fetch_add(1, Ordering::Relaxed) + 1;
            Entry::from_wire(key, message, role, None)
        });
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
        self.reserve_window_rows(messages.len());
        for message in messages {
            let role = role_of(&message.role);
            let old = wire_identity(&message, role).and_then(|id| live.get(&id).copied());
            let mut entry = self.entry_from_message(message, role, old);
            if let Some(old) = old {
                entry.time = entry.time.or(old.time);
            }
            self.entries.push(entry);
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
        let change = Change::Spliced {
            start: range.start,
            removed: range.len(),
            inserted: 0,
        };
        self.entries.drain(range);
        change
    }

    pub fn append_known(&mut self, entries: &[Entry]) -> Change {
        let start = self.entries.len();
        self.reserve_window_rows(entries.len());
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
        self.stop_streaming();
        let key = self.allocate_key();
        self.entries.push(Entry {
            key,
            message_id,
            role: Role::User,
            text: text.into(),
            images,
            tool: None,
            subagent: None,
            turn_metrics: None,
            streaming: false,
            time: None,
        });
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

    pub fn apply_runtime(&mut self, thread_id: ThreadId, event: &Event) -> Change {
        match event {
            Event::TurnStarted { .. }
                if !self.snapshot_root_known || self.is_turn_thread(thread_id) =>
            {
                self.turn_thread = Some(thread_id);
                Change::None
            }
            Event::HistoryCompactionCompleted { report } if self.turn_thread == Some(thread_id) => {
                let Some(message) = AppTranscriptMessage::compaction_notice(report, None) else {
                    return Change::None;
                };
                let entry = self.entry_from_message(message, Role::System, None);
                self.entries.push(entry);
                Change::Pushed
            }
            Event::AssistantTextDelta {
                offset,
                message_id,
                text,
                ..
            } if self.is_turn_thread(thread_id) => {
                self.assistant_text(*message_id, text, Some(*offset))
            }
            Event::AssistantMessageCompleted {
                message_id, text, ..
            } if self.is_turn_thread(thread_id) => self.assistant_text(*message_id, text, None),
            Event::AssistantReasoningTextDelta {
                offset,
                message_id,
                text,
            } if self.is_turn_thread(thread_id) => {
                self.reasoning_text(*message_id, Some(*offset), text)
            }
            Event::AssistantReasoningMessageCompleted { message_id, text }
                if self.is_turn_thread(thread_id) =>
            {
                self.reasoning_text(*message_id, None, text)
            }
            Event::SteeringDelivered {
                message_id,
                text,
                images,
                ..
            } => self.push_user(Some(*message_id), text, images.clone()),
            Event::ToolCallRequested {
                call,
                parent_call_id,
            } => self.request_tool(thread_id, || AppTranscriptTool {
                parent_call_id: parent_call_id.clone(),
                terminal: None,
                call_id: call.id.clone(),
                name: call.name.clone(),
                args: call.args.clone(),
                effective_args: None,
                status: "running".to_owned(),
                result: None,
                metadata: Value::Null,
            }),
            Event::ToolCallResolved { call } => self.update_tool(thread_id, &call.id, |tool| {
                tool.effective_args = Some(call.args.clone());
            }),
            Event::ToolTerminalBound { call_id, terminal } => {
                self.update_tool(thread_id, call_id, |tool| {
                    tool.terminal = Some(terminal.clone());
                })
            }
            Event::ApprovalRequested { call_id, .. } => {
                self.update_tool(thread_id, call_id, |tool| {
                    tool.status = "waiting_approval".to_owned();
                })
            }
            Event::ApprovalResolved { call_id, approved } => {
                self.update_tool(thread_id, call_id, |tool| {
                    tool.status = if *approved { "approved" } else { "denied" }.to_owned();
                })
            }
            Event::ToolFinished { result } => {
                self.update_tool(thread_id, &result.call_id, |tool| finish_tool(tool, result))
            }
            Event::SubagentStarted {
                role,
                description,
                child_thread_id,
            } => {
                self.stop_streaming();
                let key = self.allocate_key();
                self.entries.push(Entry {
                    key,
                    message_id: None,
                    role: Role::System,
                    text: "".into(),
                    images: Vec::new(),
                    tool: None,
                    subagent: Some(Arc::new(AppTranscriptSubagent {
                        child_thread_id: child_thread_id.to_string(),
                        session: None,
                        role: role.clone(),
                        description: description.clone(),
                        status: "running".to_owned(),
                        iterations: None,
                        tools: Vec::new(),
                    })),
                    turn_metrics: None,
                    streaming: false,
                    time: None,
                });
                Change::Pushed
            }
            Event::SubagentSessionBound {
                child_thread_id,
                session_id,
                session_dir,
            } => {
                let child = child_thread_id.to_string();
                let Some(index) = self.entries.iter().rposition(|entry| {
                    entry
                        .subagent
                        .as_ref()
                        .is_some_and(|agent| agent.child_thread_id == child)
                }) else {
                    return Change::None;
                };
                let subagent = self.entries[index].subagent.as_mut().unwrap();
                Arc::make_mut(subagent).session =
                    Some(proteus_contracts::app_protocol::AppSubagentSession {
                        session_id: *session_id,
                        session_dir: session_dir.clone(),
                    });
                Change::Updated(index)
            }
            Event::SubagentFinished {
                status,
                iterations,
                child_thread_id,
                ..
            } => {
                let child = child_thread_id.to_string();
                let Some(index) = self.entries.iter().rposition(|entry| {
                    entry
                        .subagent
                        .as_ref()
                        .is_some_and(|subagent| subagent.child_thread_id == child)
                }) else {
                    return Change::None;
                };
                let subagent = self.entries[index]
                    .subagent
                    .as_mut()
                    .expect("subagent entry");
                let subagent = Arc::make_mut(subagent);
                subagent.status = status.clone();
                subagent.iterations = Some(*iterations);
                Change::Updated(index)
            }
            _ => Change::None,
        }
    }

    /// The live pump owns each decoded event. Move tool arguments and results
    /// into their rows instead of cloning them immediately before dropping the
    /// event. Other events retain the same borrowed fold and routing rules.
    pub fn apply_runtime_owned(&mut self, thread_id: ThreadId, event: Event) -> Change {
        match event {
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
            Event::ToolCallResolved { call } => self.update_tool(thread_id, &call.id, |tool| {
                tool.effective_args = Some(call.args);
            }),
            Event::ToolFinished { mut result } => {
                let call_id = std::mem::take(&mut result.call_id);
                self.update_tool(thread_id, &call_id, |tool| finish_tool_owned(tool, result))
            }
            event => self.apply_runtime(thread_id, &event),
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
            entry.streaming = !completed;
            return Change::Updated(index);
        }
        if text.is_empty() {
            return Change::None;
        }
        #[cfg(test)]
        if !completed {
            self.text_work.delta_row_replacements += 1;
        }
        self.stop_streaming();
        let key = self.allocate_key();
        self.entries.push(Entry {
            key,
            message_id: Some(message_id),
            role: Role::Assistant,
            text: text.into(),
            images: Vec::new(),
            tool: None,
            subagent: None,
            turn_metrics: None,
            streaming: !completed,
            time: None,
        });
        Change::Pushed
    }

    fn subagent_index(&self, thread_id: ThreadId) -> Option<usize> {
        if self.turn_thread == Some(thread_id) {
            return None;
        }
        let thread = thread_id.to_string();
        self.entries.iter().rposition(|entry| {
            entry
                .subagent
                .as_ref()
                .is_some_and(|subagent| subagent.child_thread_id == thread)
        })
    }

    fn request_tool(
        &mut self,
        thread_id: ThreadId,
        prepare_tool: impl FnOnce() -> AppTranscriptTool,
    ) -> Change {
        if let Some(index) = self.subagent_index(thread_id) {
            let subagent = self.entries[index]
                .subagent
                .as_mut()
                .expect("subagent entry");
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
        self.stop_streaming();
        let key = self.allocate_key();
        self.entries.push(Entry {
            key,
            message_id: None,
            role: Role::System,
            text: "".into(),
            images: Vec::new(),
            tool: Some(Arc::new(tool)),
            subagent: None,
            turn_metrics: None,
            streaming: false,
            time: None,
        });
        Change::Pushed
    }

    fn update_tool(
        &mut self,
        thread_id: ThreadId,
        call_id: &str,
        update: impl FnOnce(&mut AppTranscriptTool),
    ) -> Change {
        if self.turn_thread != Some(thread_id) {
            let child = thread_id.to_string();
            let mut child_has_card = false;
            for (index, row) in self.entries.iter_mut().enumerate().rev() {
                let Some(card) = row
                    .subagent
                    .as_mut()
                    .filter(|card| card.child_thread_id == child)
                else {
                    continue;
                };
                child_has_card = true;
                if let Some(tool) = card.tools.iter().rposition(|tool| tool.call_id == call_id) {
                    // Late updates still belong to an existing card after the child ends.
                    update(&mut Arc::make_mut(card).tools[tool]);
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
                    update(Arc::make_mut(tool));
                    return Change::Updated(index);
                }
            }
        }
        Change::None
    }

    fn stop_streaming(&mut self) {
        for entry in &mut self.entries {
            entry.streaming = false;
        }
    }

    fn allocate_key(&mut self) -> u64 {
        self.next_key.fetch_add(1, Ordering::Relaxed) + 1
    }

    fn entry_from_message(
        &mut self,
        message: AppTranscriptMessage,
        role: Role,
        known: Option<&Entry>,
    ) -> Entry {
        Entry::from_wire(self.allocate_key(), message, role, known)
    }
}

impl Entry {
    /// Core reserves this system-row prefix for a user-initiated stop.
    /// Preserve the raw row for reconciliation, search and diagnostics.
    pub(crate) fn display_text(&self) -> &str {
        if self.role == Role::System
            && self.tool.is_none()
            && self.subagent.is_none()
            && self.text.starts_with("AppServer canceled: ")
        {
            "Ответ остановлен"
        } else {
            &self.text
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
    if let Some(id) = message_id {
        return Some(Identity::Message(id, role));
    }
    if let Some(tool) = tool {
        return Some(Identity::Tool(&tool.call_id));
    }
    subagent.map(|subagent| Identity::Subagent(&subagent.child_thread_id))
}

/// Time of a row pushed locally, before the server gave it an identity:
/// the sent message comes back in the snapshot with its id.
fn local_time_of(old: &mut &[Entry], entry: &Entry) -> Option<i64> {
    // A suffix with no provisional timestamps cannot serve any lookup in this
    // reset. Forget it once, without indexing or hashing message bodies.
    while let Some((last, rest)) = old.split_last() {
        if last.message_id.is_none() && last.time.is_some() {
            break;
        }
        *old = rest;
    }
    old.iter()
        .rev()
        .find(|before| {
            before.message_id.is_none()
                && before.role == entry.role
                && before.text == entry.text
                && before.time.is_some()
                && before.images == entry.images
        })
        .and_then(|before| before.time)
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
    let mut text = String::with_capacity(length);
    text.push_str(prefix);
    text.push_str(delta);
    text.into()
}

fn finish_tool(tool: &mut AppTranscriptTool, result: &ToolResult) {
    install_tool_result(
        tool,
        result.ok,
        result.text_or_status(),
        result.metadata.clone(),
    );
}

fn finish_tool_owned(tool: &mut AppTranscriptTool, mut result: ToolResult) {
    // Preserve ToolResult::text_or_status precedence, including a nonempty
    // error on an otherwise successful result. Mixed content and empty output
    // still use the contracts formatter as the authoritative fallback.
    let text = if result.error.as_ref().is_some_and(|error| !error.is_empty()) {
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
    before.key == after.key
        && before.role == after.role
        && Arc::ptr_eq(&before.text, &after.text)
        && before.time == after.time
        && before.streaming == after.streaming
        && before.images == after.images
        && match (&before.tool, &after.tool) {
            (None, None) => true,
            (Some(a), Some(b)) => same_tool(a, b),
            _ => false,
        }
        && match (&before.subagent, &after.subagent) {
            (None, None) => true,
            (Some(a), Some(b)) => {
                a.status == b.status
                    && a.session == b.session
                    && a.iterations == b.iterations
                    && a.tools.len() == b.tools.len()
                    && a.tools.iter().zip(&b.tools).all(|(a, b)| same_tool(a, b))
            }
            _ => false,
        }
}

fn same_tool(a: &AppTranscriptTool, b: &AppTranscriptTool) -> bool {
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

pub(crate) use text_run::{TextRun, TextRunOutcome};

pub(crate) use cache::incoming_bytes;
pub use cache::window_changes;

pub(crate) use chains::{ToolGroup, tool_chain_key, tool_group, tool_run};
pub use chains::{affected_rows, tool_chain};

#[cfg(test)]
mod tests;

#[cfg(test)]
mod owned_tool_call_tests;
