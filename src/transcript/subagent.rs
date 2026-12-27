//! Only reserved, typed Core metadata may turn a tool result into a child link.
use proteus_contracts::app_protocol::{
    AppSubagentSession, AppTranscriptSubagent, AppTranscriptTool,
};
use serde::Deserialize;

mod snapshot;
pub(crate) use snapshot::fold_background;

// A saved task with a folded status is its own visible row, not a second
// progress card that should suppress the owner or another generation.
fn standalone(entry: &super::Entry) -> bool {
    entry.tool.is_none() && entry.subagent.is_some()
}

/// The live overlay is the single visual entry while it exists. A conflicting
/// durable reference is not silently deduplicated into some other child.
pub fn progress_row(entries: &[super::Entry], tool: &AppTranscriptTool) -> Option<usize> {
    let child = task_child(tool)?;
    find_progress(
        tool,
        child,
        entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| standalone(entry))
            .filter_map(|(row, entry)| Some((row, entry.subagent.as_deref()?))),
    )
}

/// Reuse the progress rows discovered while drawing one list element.
/// Keep only indices into that draw's transcript, not session payloads.
/// All lookups in a pass must use the same row sequence.
#[derive(Default)]
pub(crate) struct ProgressRows {
    scanned: usize,
    positions: Vec<usize>,
    lookups: u8,
    revisits: usize,
    indexed: bool,
}

impl ProgressRows {
    /// A live card replaces its matching call. A saved call with progress
    /// already attached is itself the card, never a duplicate.
    pub(crate) fn hides(&mut self, entries: &[super::Entry], entry: &super::Entry) -> bool {
        entry.subagent.is_none()
            && entry
                .tool
                .as_deref()
                .is_some_and(|tool| self.row(entries, tool).is_some())
    }

    pub(crate) fn row(
        &mut self,
        entries: &[super::Entry],
        tool: &AppTranscriptTool,
    ) -> Option<usize> {
        let child = task_child(tool)?;
        // A visible task can match before reaching a long ordinary suffix,
        // leaving a dense cached prefix to scan again for every task card.
        // Finish discovery and index only after revisits have already cost
        // at least one pass over that remaining suffix. Short passes stay lazy.
        if self.lookups >= 32
            && self.positions.len() >= 32
            && self.revisits >= entries.len() - self.scanned
        {
            if self.scanned < entries.len() {
                self.positions
                    .extend((self.scanned..entries.len()).filter(|&row| standalone(&entries[row])));
                self.scanned = entries.len();
            }
            let agent = |row: usize| {
                entries[row]
                    .subagent
                    .as_deref()
                    .expect("indexed progress row")
            };
            if !self.indexed {
                self.positions.sort_unstable_by(|&a, &b| {
                    agent(a)
                        .child_thread_id
                        .cmp(&agent(b).child_thread_id)
                        .then_with(|| a.cmp(&b))
                });
                self.indexed = true;
            }
            let first = self
                .positions
                .partition_point(|&row| agent(row).child_thread_id.as_str() < child);
            let rest = &self.positions[first..];
            let count = rest.partition_point(|&row| agent(row).child_thread_id.as_str() == child);
            return find_progress(
                tool,
                child,
                rest[..count].iter().map(|&row| (row, agent(row))),
            );
        }
        self.lookups = self.lookups.saturating_add(1);
        let known = self.positions.len();
        let mut index = 0;
        let candidates = std::iter::from_fn(|| {
            let row = match self.positions.get(index) {
                Some(&known) => known,
                None => {
                    // Discover more only if this lookup needs to see them.
                    let Some(offset) = entries[self.scanned..].iter().position(standalone) else {
                        self.scanned = entries.len();
                        return None;
                    };
                    let found = self.scanned + offset;
                    self.scanned = found + 1;
                    self.positions.push(found);
                    found
                }
            };
            index += 1;
            Some((row, entries[row].subagent.as_deref()?))
        });
        let matched = find_progress(tool, child, candidates);
        self.revisits = self.revisits.saturating_add(index.min(known));
        matched
    }
}

fn find_progress<'a>(
    tool: &AppTranscriptTool,
    child: &str,
    entries: impl Iterator<Item = (usize, &'a AppTranscriptSubagent)>,
) -> Option<usize> {
    let mut candidates = entries.filter_map(|(row, agent)| {
        (agent.child_thread_id == child).then_some((row, &agent.session))
    });
    // Saved task cards have no live progress row. Do not deserialize (and
    // allocate) a session path just to decide they are not duplicates.
    let (row, live) = candidates.next()?;
    let Some(value) = tool
        .metadata
        .get("subagent_session")
        .filter(|value| !value.is_null())
    else {
        return Some(row);
    };
    // An explicitly invalid binding never deduplicates, even if a live row
    // is unbound. A later compatible overlay can still follow a conflict.
    let bound = decode_session(value)?;
    std::iter::once((row, live))
        .chain(candidates)
        .find_map(|(row, live)| {
            live.as_ref()
                .is_none_or(|live| *live == bound)
                .then_some(row)
        })
}

pub fn status(status: &str) -> &str {
    match status {
        "done" | "completed" | "success" => "completed",
        "failed" | "errored" => "failed",
        "cancelled" | "canceled" | "interrupted" => "cancelled",
        other => other,
    }
}

pub fn is_task(tool: &AppTranscriptTool) -> bool {
    task_child(tool).is_some()
}

fn recorded_child(tool: &AppTranscriptTool) -> Option<&str> {
    tool.metadata.get("child_thread_id")?.as_str()
}

pub(super) fn task_child(tool: &AppTranscriptTool) -> Option<&str> {
    match tool.metadata.get("tool")?.as_str()? {
        "task" | "spawn_agent" | "followup_task" => {
            recorded_child(tool).filter(|id| !id.is_empty())
        }
        _ => None,
    }
}

/// A background spawn/followup result acknowledges the call, not the child's
/// lifecycle. Only the synchronous task result can establish a final status.
pub fn task_status(tool: &AppTranscriptTool) -> &str {
    if tool.metadata.get("tool").and_then(|value| value.as_str()) == Some("task") {
        status(&tool.status)
    } else {
        "unknown"
    }
}

/// Human captions from the resolved tool call. They never identify a session.
pub fn task_caption(tool: &AppTranscriptTool) -> (&str, Option<&str>) {
    let args = super::tool_args(tool);
    let text = |key| {
        args.get(key)
            .and_then(|value| value.as_str())
            .filter(|text| !text.is_empty())
    };
    let role = || {
        text("agent_type")
            .or_else(|| text("role"))
            .unwrap_or("Субагент")
    };
    match tool.metadata.get("tool").and_then(|value| value.as_str()) {
        Some("followup_task") => (text("target").unwrap_or("Продолжение"), text("message")),
        Some("spawn_agent") => (role(), text("task_name").or_else(|| text("description"))),
        _ => (role(), text("description").or_else(|| text("prompt"))),
    }
}

fn task_binding(tool: &AppTranscriptTool) -> Option<(&str, &serde_json::Value)> {
    Some((task_child(tool)?, tool.metadata.get("subagent_session")?))
}

pub(crate) fn task_link(tool: &AppTranscriptTool) -> Option<(&str, AppSubagentSession)> {
    let (child, value) = task_binding(tool)?;
    Some((child, decode_session(value)?))
}

/// Reject sibling ids and paths before allocating. Return a child only after
/// verifying the complete typed session, never from its display id alone.
pub(crate) fn matching_task_child<'a>(
    tool: &'a AppTranscriptTool,
    session: &AppSubagentSession,
    expected: Option<&str>,
) -> Option<&'a str> {
    if expected.is_some_and(|id| recorded_child(tool) != Some(id)) {
        return None;
    }
    let (child, value) = task_binding(tool)?;
    if let Some(dir) = value.get("session_dir").and_then(serde_json::Value::as_str)
        && std::path::Path::new(dir) != session.session_dir
    {
        return None;
    }
    (decode_session(value).as_ref() == Some(session)).then_some(child)
}

fn decode_session(value: &serde_json::Value) -> Option<AppSubagentSession> {
    let session = AppSubagentSession::deserialize(value).ok()?;
    session.session_dir.is_absolute().then_some(session)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn many_late_progress_hits_index_even_before_visiting_the_ordinary_tail() {
        use crate::transcript::{Entry, Role};
        use std::sync::Arc;

        let rows: Vec<_> = (0..4096usize)
            .map(|row| Entry {
                key: row as u64,
                message_id: None,
                role: if row < 128 { Role::System } else { Role::Assistant },
                text: "".into(),
                images: Vec::new(),
                tool: None::<Arc<AppTranscriptTool>>,
                subagent: (row < 128).then(|| Arc::new(AppTranscriptSubagent {
                    child_thread_id: format!("child-{row}"),
                    session: None,
                    role: "worker".into(),
                    description: None,
                    status: "running".into(),
                    iterations: None,
                    tools: Vec::new(),
                })),
                turn_metrics: None,
                streaming: false,
                time: None,
            })
            .collect();
        let mut tool = AppTranscriptTool {
            parent_call_id: None,
            terminal: None,
            call_id: "call".into(),
            name: "task".into(),
            args: json!({}),
            effective_args: None,
            status: "done".into(),
            result: None,
            metadata: json!({"tool":"task","child_thread_id":"child-127"}),
        };
        let mut lookup = ProgressRows::default();
        for _ in 0..8 {
            assert_eq!(lookup.row(&rows, &tool), Some(127));
        }
        assert_eq!(lookup.scanned, 128, "a short draw still stops at its match");
        assert!(!lookup.indexed);

        for _ in 8..80 {
            assert_eq!(lookup.row(&rows, &tool), Some(127));
        }
        assert!(lookup.indexed, "busy draw should stop repeating dense scans");
        assert_eq!(lookup.scanned, rows.len());
        tool.metadata["child_thread_id"] = json!("child-4");
        assert_eq!(lookup.row(&rows, &tool), Some(4));
    }

    #[test]
    fn a_conflicting_overlay_does_not_hide_a_later_compatible_one() {
        use crate::transcript::{Entry, Role};
        use std::sync::Arc;

        let bound = AppSubagentSession {
            session_id: uuid::Uuid::from_u128(2),
            session_dir: "/fixture/bound".into(),
        };
        let make_progress = |key, session| Entry {
            key,
            message_id: None,
            role: Role::System,
            text: "".into(),
            images: Vec::new(),
            tool: None,
            subagent: Some(Arc::new(AppTranscriptSubagent {
                child_thread_id: "child".into(),
                session,
                role: "worker".into(),
                description: None,
                status: "running".into(),
                iterations: None,
                tools: Vec::new(),
            })),
            turn_metrics: None,
            streaming: false,
            time: None,
        };
        let mut conflict = bound.clone();
        conflict.session_dir = "/fixture/conflict".into();
        let rows = [
            make_progress(1, Some(conflict)),
            make_progress(2, Some(bound.clone())),
        ];
        let mut tool = AppTranscriptTool {
            parent_call_id: None,
            terminal: None,
            call_id: "call".into(),
            name: "task".into(),
            args: json!({}),
            effective_args: None,
            status: "done".into(),
            result: None,
            metadata: json!({"tool": "task", "child_thread_id": "child"}),
        };
        let mut lookup = ProgressRows::default();
        assert_eq!(lookup.row(&rows, &tool), Some(0));
        tool.metadata["subagent_session"] = json!(bound);
        assert_eq!(lookup.row(&rows, &tool), Some(1));
        tool.metadata["subagent_session"]["session_dir"] = json!("relative");
        assert_eq!(lookup.row(&rows, &tool), None);
    }

    #[test]
    fn dense_progress_pass_preserves_first_compatible_overlay_after_indexing() {
        let bound = |n| AppSubagentSession {
            session_id: uuid::Uuid::from_u128(n),
            session_dir: format!("/fixture/session-{n}").into(),
        };
        let row = |n: usize, matching: bool| super::super::Entry {
            key: n as u64,
            message_id: None,
            role: super::super::Role::System,
            text: "".into(),
            images: Vec::new(),
            tool: None,
            subagent: Some(std::sync::Arc::new(AppTranscriptSubagent {
                child_thread_id: if matching {
                    "shared".into()
                } else {
                    format!("child-{n}")
                },
                session: matching.then(|| bound(n as u128)),
                role: "worker".into(),
                description: None,
                status: "running".into(),
                iterations: None,
                tools: Vec::new(),
            })),
            turn_metrics: None,
            streaming: false,
            time: None,
        };
        let rows: Vec<_> = (0..256).map(|n| row(n, n == 81 || n == 99)).collect();
        let mut tool = AppTranscriptTool {
            parent_call_id: None,
            terminal: None,
            call_id: "call".into(),
            name: "task".into(),
            args: json!({}),
            effective_args: None,
            status: "done".into(),
            result: None,
            metadata: json!({"tool":"task","child_thread_id":"missing"}),
        };
        let mut lookup = ProgressRows::default();
        for _ in 0..32 {
            assert_eq!(lookup.row(&rows, &tool), None);
        }
        tool.metadata["child_thread_id"] = json!("shared");
        assert_eq!(lookup.row(&rows, &tool), Some(81));
        assert_eq!(lookup.row(&rows, &tool), progress_row(&rows, &tool));
        tool.metadata["subagent_session"] = json!(bound(99));
        assert_eq!(lookup.row(&rows, &tool), Some(99));
        assert_eq!(lookup.row(&rows, &tool), progress_row(&rows, &tool));
        tool.metadata["child_thread_id"] = json!("child-16");
        assert_eq!(lookup.row(&rows, &tool), Some(16));
    }

    #[test]
    fn canonical_task_link_requires_typed_reserved_metadata_not_name_or_uuid() {
        let mut tool = AppTranscriptTool {
            parent_call_id: None,
            terminal: None,
            call_id: "call".into(),
            name: "task".into(),
            args: json!({}),
            effective_args: None,
            status: "done".into(),
            result: None,
            metadata: json!({"child_thread_id": "looks-like-a-thread"}),
        };
        assert!(!is_task(&tool));
        assert!(task_link(&tool).is_none());
        tool.metadata["tool"] = json!("task");
        assert!(is_task(&tool));
        assert!(
            task_link(&tool).is_none(),
            "old task remains a disabled strip"
        );
        tool.metadata["subagent_session"] = json!({
            "session_id": "00000000-0000-0000-0000-000000000001", "session_dir": "/saved/exact-child",
        });
        assert_eq!(
            task_link(&tool).unwrap().1.session_dir.to_str(),
            Some("/saved/exact-child")
        );
        tool.metadata["subagent_session"]["session_dir"] = json!("relative/guess");
        assert!(task_link(&tool).is_none());
    }

    #[test]
    fn typed_child_link_still_rejects_malformed_metadata() {
        let session = AppSubagentSession {
            session_id: uuid::Uuid::from_u128(1),
            session_dir: std::env::current_dir().unwrap().join("synthetic-child"),
        };
        let mut tool = AppTranscriptTool {
            parent_call_id: None,
            terminal: None,
            call_id: "call".into(),
            name: "task".into(),
            args: json!({}),
            effective_args: None,
            status: "done".into(),
            result: None,
            metadata: json!({"tool": "task", "child_thread_id": "child", "subagent_session": session}),
        };
        assert_eq!(matching_task_child(&tool, &session, None), Some("child"));
        assert_eq!(
            matching_task_child(&tool, &session, Some("child")),
            Some("child")
        );
        assert_eq!(matching_task_child(&tool, &session, Some("other")), None);
        assert_eq!(task_link(&tool), Some(("child", session.clone())));
        tool.metadata["subagent_session"]["extra"] = json!({"ignored": false});
        assert_eq!(matching_task_child(&tool, &session, None), None);
        assert!(task_link(&tool).is_none());
        tool.metadata["subagent_session"]
            .as_object_mut()
            .unwrap()
            .remove("extra");
        tool.metadata["subagent_session"]["session_id"] = json!("not-a-uuid");
        assert!(task_link(&tool).is_none());
    }

    #[test]
    fn background_call_success_is_not_a_completed_child() {
        let mut tool = AppTranscriptTool {
            parent_call_id: None,
            terminal: None,
            call_id: "spawn".into(),
            name: "anything".into(),
            args: json!({}),
            effective_args: None,
            status: "done".into(),
            result: None,
            metadata: json!({ "tool": "spawn_agent", "child_thread_id": "exact", "subagent_session": {
                "session_id": "00000000-0000-0000-0000-000000000001", "session_dir": "/saved/child",
            } }),
        };
        for kind in ["spawn_agent", "followup_task"] {
            tool.metadata["tool"] = json!(kind);
            assert!(is_task(&tool));
            assert!(task_link(&tool).is_some());
            assert_eq!(task_status(&tool), "unknown");
        }
        tool.metadata["tool"] = json!("spawn_agent");
        tool.args = json!({"agent_type":"explorer","task_name":"inspect cache"});
        assert_eq!(task_caption(&tool), ("explorer", Some("inspect cache")));
        tool.metadata["tool"] = json!("followup_task");
        tool.args = json!({"target":"/root/cache-audit","message":"check the retained window"});
        assert_eq!(
            task_caption(&tool),
            ("/root/cache-audit", Some("check the retained window"))
        );
        tool.metadata["tool"] = json!("task");
        tool.args = json!({"agent_type":"coder","description":"fix history"});
        assert_eq!(task_caption(&tool), ("coder", Some("fix history")));
        assert_eq!(task_status(&tool), "completed");
    }

    #[test]
    fn task_caption_prefers_the_resolved_call_without_mixing_arguments() {
        let mut tool = AppTranscriptTool {
            parent_call_id: None,
            terminal: None,
            call_id: "call".into(),
            name: "task".into(),
            args: json!({
                "agent_type": "draft",
                "task_name": "old name",
                "description": "old description",
                "target": "draft target",
                "message": "old message",
            }),
            effective_args: None,
            status: "done".into(),
            result: None,
            metadata: json!({"tool": "task", "child_thread_id": "exact"}),
        };
        assert_eq!(task_caption(&tool), ("draft", Some("old description")));
        for (kind, args, caption) in [
            (
                "task",
                json!({"role":"writer","prompt":"resolved text"}),
                ("writer", Some("resolved text")),
            ),
            (
                "spawn_agent",
                json!({"task_name":"resolved name"}),
                ("Субагент", Some("resolved name")),
            ),
            (
                "followup_task",
                json!({"target":"resolved target"}),
                ("resolved target", None),
            ),
        ] {
            tool.metadata["tool"] = json!(kind);
            tool.effective_args = Some(args);
            assert_eq!(task_caption(&tool), caption);
            assert_eq!(task_child(&tool), Some("exact"));
        }
    }
}
