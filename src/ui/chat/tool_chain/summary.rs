//! One pass over the calls represented by a folded header.
use super::super::tool_row::ToolStatus;
use crate::transcript::Entry;

pub(super) struct Summary {
    pub count: usize,
    pub status: ToolStatus,
}

pub(super) fn summarize(entries: &[Entry]) -> Summary {
    let mut count = 0;
    let mut status = ToolStatus::Done;
    for entry in entries {
        let Some(tool) = entry.tool.as_deref() else {
            continue;
        };
        count += 1;
        status = status.max(ToolStatus::from_wire(&tool.status));
    }
    Summary { count, status }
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
        let waiting = summarize(&calls);
        assert_eq!(waiting.count, 303);
        assert_eq!(waiting.status, ToolStatus::WaitingApproval);
        calls.push(tool("read_file", "approved"));
        calls.push(tool("search", "done"));
        let running = summarize(&calls);
        assert_eq!(running.count, 305);
        assert_eq!(running.status, ToolStatus::Running);
    }
}
