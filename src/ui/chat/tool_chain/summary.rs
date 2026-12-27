//! One pass over the calls represented by a folded header.
use super::super::tool_row::ToolStatus;
use crate::transcript::Entry;

pub(super) struct Summary {
    pub count: usize,
    reasoning: usize,
    pub status: ToolStatus,
}

impl Summary {
    pub fn label(&self) -> String {
        super::super::shared::tool_count(self.count, self.reasoning)
    }
}

pub(super) fn summarize<'a>(
    entries: impl IntoIterator<Item = &'a Entry>,
    connected: bool,
) -> Summary {
    let mut count = 0;
    let mut reasoning = 0;
    let mut status = ToolStatus::Done;
    for entry in entries {
        let member = if let Some(agent) = &entry.subagent {
            ToolStatus::from_agent(&agent.status)
        } else if let Some(tool) = &entry.tool {
            ToolStatus::from_wire(&tool.status)
        } else {
            reasoning += usize::from(entry.role == crate::transcript::Role::Reasoning);
            continue;
        };
        count += 1;
        // A stale live state must not mask a settled failure when offline.
        status = status.max(member.visible(connected));
    }
    Summary {
        count,
        status,
        reasoning,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transcript::Role;
    use proteus_contracts::app_protocol::AppTranscriptTool;
    use std::sync::Arc;

    #[test]
    fn live_and_saved_child_count_once_and_report_the_child_status() {
        use crate::transcript::{Transcript, subagent::ProgressRows};
        use serde_json::json;
        let mut transcript = Transcript::default();
        transcript.reset(serde_json::from_value(json!([
            {"role":"system", "text":"", "images":[], "streaming":false,
             "tool":{"name":"spawn_agent", "call_id":"call", "args":{}, "status":"done",
                "metadata":{"tool":"spawn_agent", "child_thread_id":"child"}}},
            {"role":"system", "text":"", "images":[], "streaming":false,
             "subagent":{"child_thread_id":"child", "role":"editor", "status":"errored", "tools":[]}},
            {"role":"system", "text":"", "images":[], "streaming":false,
             "tool":{"name":"shell", "call_id":"other", "args":{}, "status":"done", "metadata":null}}
        ])).unwrap());
        let mut rows = transcript.entries().to_vec();
        let check = |rows: &[Entry]| {
            let mut progress = ProgressRows::default();
            let summary = summarize(
                rows.iter().filter(|entry| !progress.hides(rows, entry)),
                true,
            );
            assert_eq!(summary.label(), "Tools · 2");
            assert_eq!(summary.status, ToolStatus::Failed);
        };
        assert_eq!(crate::transcript::tool_chain(&rows, 0), Some(0..3));
        check(&rows);
        rows[0].subagent = rows.remove(1).subagent;
        check(&rows);
    }

    #[test]
    fn long_chain_counts_every_call_and_keeps_the_highest_priority_status() {
        let tool = |name: &str, status: &str| Entry {
            key: 1,
            message_id: None,
            role: Role::System,
            text: "".into(),
            images: Vec::new(),
            tool: Some(Arc::new(AppTranscriptTool {
                parent_call_id: None,
                call_id: name.into(),
                name: name.into(),
                args: serde_json::Value::Null,
                effective_args: None,
                status: status.into(),
                result: None,
                metadata: serde_json::Value::Null,
                terminal: None,
            })),
            subagent: None,
            turn_metrics: None,
            streaming: false,
            time: None,
        };
        let mut calls: Vec<_> = (0..300)
            .map(|ix| tool(&format!("background_gui_tool_{ix}"), "done"))
            .collect();
        calls.extend([
            tool("search", "denied"),
            tool("read_file", "unknown"),
            tool("search", "waiting_approval"),
        ]);
        let waiting = summarize(&calls, true);
        assert_eq!(waiting.count, 303);
        assert_eq!(waiting.status, ToolStatus::WaitingApproval);
        calls.push(tool("read_file", "approved"));
        calls.push(tool("search", "done"));
        let running = summarize(&calls, true);
        assert_eq!(running.count, 305);
        assert_eq!(running.label(), "Tools · 305");
        let mut reason = tool("think", "done");
        reason.tool = None;
        reason.role = Role::Reasoning;
        calls.push(reason);
        assert_eq!(
            summarize(&calls, true).label(),
            "Tools · 305   Reasoning · 1"
        );
        assert_eq!(running.status, ToolStatus::Running);
        let offline = summarize(&calls, false);
        assert_eq!(offline.count, running.count);
        assert_eq!(offline.status, ToolStatus::Failed);
    }
}
