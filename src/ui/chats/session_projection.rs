//! Adapter from the current client model to the public extension projection.

use crate::declarative::session::{self, Update};
use crate::transcript::{Change, Role};
use crate::ui::{chat::Session, workspace::Workspace};
use gpui_kit::*;
use proteus_contracts::app_protocol::AppSessionActivity;
use std::path::PathBuf;

pub(in crate::ui) struct SessionChanged {
    pub event_id: u64,
    pub session_dir: PathBuf,
    pub update: Update,
}

impl EventEmitter<SessionChanged> for Workspace {}

pub(in crate::ui) fn state(
    session: &Session,
    activity: Option<AppSessionActivity>,
) -> session::State {
    session::State {
        connected: session.connected,
        config: session.config.clone(),
        context: session.context.map(|context| session::Context {
            used: context.used,
            max: context.max,
            trigger: context.trigger,
        }),
        execution: session.execution.clone(),
        pending: session.pending.clone(),
        activity,
        generation_metrics: session.generation_metrics(),
    }
}

pub(in crate::ui) fn entries(
    session: &Session,
    range: std::ops::Range<usize>,
) -> Vec<session::Entry> {
    if session.key.proteus_dir().is_none() {
        return Vec::new();
    }
    session.transcript.entries()[range]
        .iter()
        .map(|entry| session::Entry {
            role: role_name(entry.role),
            tool: entry.tool.clone(),
            subagent: entry.subagent.clone(),
        })
        .collect()
}

pub(in crate::ui) fn tool_entries(session: &Session, names: &[String]) -> session::SnapshotEntries {
    session::SnapshotEntries::Tools(
        session
            .transcript
            .entries()
            .iter()
            .map(|entry| {
                session::ToolEntry::project(role_name(entry.role), entry.tool.as_ref(), names)
            })
            .collect(),
    )
}

fn role_name(role: Role) -> &'static str {
    match role {
        Role::User => "user",
        Role::Assistant => "assistant",
        Role::Reasoning => "reasoning",
        Role::System => "system",
    }
}

pub(in crate::ui) fn changed(session: &Session, change: Change) -> Option<Update> {
    if session.key.proteus_dir().is_none() {
        return None;
    }
    let length = session.transcript.entries().len();
    let (start, removed, inserted) = match change {
        Change::None => return None,
        Change::Pushed => (length.checked_sub(1)?, 0, 1),
        Change::Spliced {
            start,
            removed,
            inserted,
        } => (start, removed, inserted),
        Change::Updated(row) => {
            let entry = session.transcript.entries().get(row)?;
            // Text deltas leave this projection unchanged.
            if entry.tool.is_none() && entry.subagent.is_none() {
                return None;
            }
            (row, 1, 1)
        }
    };
    Some(Update::Entries {
        start,
        removed,
        entries: entries(session, start..start + inserted),
    })
}
