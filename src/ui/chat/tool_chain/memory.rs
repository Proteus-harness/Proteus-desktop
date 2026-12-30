//! Only the disclosure crosses a page eviction. The native row keys, tool
//! payloads and result views belong to the resident window, not this cache.

use std::collections::{HashSet, VecDeque};
use std::hash::{BuildHasher, RandomState};
use std::ops::Range;

use super::super::Chat;
use crate::transcript::{Entry, Transcript, tool_run};
use uuid::Uuid;

// More than one normal history window per disclosure. Neither a long run
// nor arbitrarily long provider IDs can increase the retained byte budget.
const MAX_RUNS: usize = 32;
const MAX_CALLS: usize = 256;

type Call = u64;

#[derive(Default)]
pub(in crate::ui::chat) struct ChainMemory {
    hash: RandomState,
    session: Option<(u64, Option<Uuid>)>,
    runs: VecDeque<Run>,
}

#[derive(Default)]
struct Run {
    calls: HashSet<Call>,
    order: VecDeque<Call>,
}

impl Run {
    fn add(&mut self, call: Call) {
        if self.calls.contains(&call) {
            return;
        }
        if self.order.len() == MAX_CALLS {
            // Keep the original anchor as well as recent page/live additions.
            self.calls.remove(&self.order.remove(1).unwrap());
        }
        self.order.push_back(call);
        self.calls.insert(call);
    }
}

// Core gives a live call its ID before the enclosing message is committed.
// Several calls can share that message. Never fall back to text, row number,
// tool name, a reasoning neighbour, or a transient local key.
fn identities<'a>(
    hash: &'a RandomState,
    transcript: &'a Transcript,
    external: bool,
) -> impl FnMut(&Entry) -> Option<Call> + 'a {
    let mut external_id = transcript.external_identity_reader();
    move |entry| {
        if !entry.is_call() {
            return None;
        }
        if external {
            let (turn, item) = external_id(entry.key)?;
            return (!turn.is_empty() && !item.is_empty())
                .then(|| hash.hash_one(("external", turn, item)));
        }
        if let Some(tool) = &entry.tool
            && !tool.call_id.trim().is_empty()
        {
            return Some(hash.hash_one(("tool", &tool.call_id)));
        }
        if let Some(child) = &entry.subagent
            && !child.child_thread_id.trim().is_empty()
        {
            return Some(hash.hash_one(("child", &child.child_thread_id)));
        }
        entry
            .message_id
            .filter(|id| !id.is_nil())
            .map(|id| hash.hash_one(("message", id)))
    }
}

impl Chat {
    // A new snapshot can reuse every local row key, even producing no splice.
    // A reconnect to the same session must not behave like a session switch.
    pub(in crate::ui::chat) fn bind_chain_memory(&mut self) -> bool {
        let durable = self.session.durable_id().or_else(|| {
            self.readonly_target()
                .map(|target| target.session.session_id)
        });
        let memory = &mut self.chain_memory;
        let key = memory.hash.hash_one(&self.session.key);
        let previous = memory.session.replace((key, durable));
        if previous.is_some_and(|(old, id)| old != key || (id.is_some() && id != durable)) {
            memory.runs.clear();
            return !std::mem::take(&mut self.open_chains).is_empty();
        }
        false
    }

    pub(in crate::ui::chat) fn set_chain_open(&mut self, rows: Range<usize>, open: bool) {
        self.bind_chain_memory();
        let transcript = super::super::displayed(self.codex.as_ref(), &self.history, &self.session);
        let entries = &transcript.entries()[rows];
        super::set_open(&mut self.open_chains, entries, open);
        let memory = &mut self.chain_memory;
        let identify = identities(&memory.hash, transcript, self.codex.is_some());
        let calls: Vec<_> = entries.iter().filter_map(identify).collect();
        update(&mut memory.runs, &calls, Some(open));
    }
}

// The first/last visible call can change on *every* page. Remember all
// matching fragments together so closing a clipped run also forgets its
// absent members. Only a user action creates a new disclosure.
fn update(runs: &mut VecDeque<Run>, calls: &[Call], toggle: Option<bool>) -> bool {
    if calls.is_empty() {
        return false;
    }
    let mut matched: Option<Run> = None;
    for index in (0..runs.len()).rev() {
        if calls.iter().any(|call| runs[index].calls.contains(call)) {
            let run = runs.remove(index).unwrap();
            if let Some(previous) = &mut matched {
                for call in run.order {
                    previous.add(call);
                }
            } else {
                matched = Some(run);
            }
        }
    }
    if !toggle.unwrap_or(matched.is_some()) {
        return false;
    }
    let mut run = matched.unwrap_or_default();
    for &call in calls {
        run.add(call);
    }
    if runs.len() == MAX_RUNS {
        runs.pop_front();
    }
    runs.push_back(run);
    true
}

impl ChainMemory {
    /// Run once against the final window, not once per intermediate splice.
    pub(in crate::ui::chat) fn restore(
        &mut self,
        anchors: &mut HashSet<u64>,
        transcript: &Transcript,
        external: bool,
        mut exclude: impl FnMut(Range<usize>),
    ) {
        if self.runs.is_empty() {
            return;
        }
        let entries = transcript.entries();
        let mut identify = identities(&self.hash, transcript, external);
        let mut calls = Vec::new();
        let mut row = 0;
        while row < entries.len() {
            if !entries[row].is_call() {
                row += 1;
                continue;
            }
            let rows = tool_run(entries, row).unwrap();
            row = rows.end;
            let members = &entries[rows.clone()];
            calls.clear();
            calls.extend(members.iter().filter_map(&mut identify));
            if update(&mut self.runs, &calls, None) {
                super::set_open(anchors, members, true);
                exclude(rows);
            }
        }
    }

    /// Only the appended call is new. Do not rescan or copy a long chain on
    /// each live push, or mistake a distant subagent alias for its neighbour.
    pub(in crate::ui::chat) fn extend_tail(
        &mut self,
        transcript: &Transcript,
        external: bool,
        rows: Range<usize>,
    ) {
        let mut identify = identities(&self.hash, transcript, external);
        let Some((last, before)) = transcript.entries()[rows].split_last() else {
            return;
        };
        let Some(added) = identify(last) else { return };
        let previous = before.iter().rev().find_map(&mut identify);
        if let Some(previous) = previous {
            update(&mut self.runs, &[previous, added], None);
        } else {
            update(&mut self.runs, &[added], Some(true));
        }
    }
}

#[cfg(test)]
mod tests;
