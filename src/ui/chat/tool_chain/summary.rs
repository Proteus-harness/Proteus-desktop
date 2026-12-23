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

pub(super) fn summarize(entries: &[Entry], connected: bool) -> Summary {
    let mut count = 0;
    let mut reasoning = 0;
    let mut status = ToolStatus::Done;
    for entry in entries {
        let Some(tool) = entry.tool.as_deref() else {
            reasoning += usize::from(entry.role == crate::transcript::Role::Reasoning);
            continue;
        };
        count += 1;
        // A stale live state must not mask a settled failure when offline.
        status = status.max(ToolStatus::from_wire(&tool.status).visible(connected));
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
