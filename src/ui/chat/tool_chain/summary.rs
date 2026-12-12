//! One pass over the calls represented by a folded header.
use super::super::tool_row::is_running;
use crate::transcript::Entry;

pub(super) struct Summary {
    pub count: usize,
    pub status: &'static str,
}

pub(super) fn summarize(entries: &[Entry]) -> Summary {
    let mut count = 0;
    let mut status = Status::Done;
    for entry in entries {
        let Some(tool) = entry.tool.as_deref() else {
            continue;
        };
        count += 1;
        status = status.max(Status::for_call(&tool.status));
    }
    Summary {
        count,
        status: status.as_str(),
    }
}

/// Increasing priority, independent of the order of the calls in the chain.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Status {
    Done,
    Interrupted,
    Failed,
    WaitingApproval,
    Running,
}

impl Status {
    fn for_call(status: &str) -> Self {
        match status {
            status if is_running(status) => Self::Running,
            "waiting_approval" => Self::WaitingApproval,
            "failed" | "denied" => Self::Failed,
            "done" => Self::Done,
            _ => Self::Interrupted,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Done => "done",
            Self::Interrupted => "interrupted",
            Self::Failed => "failed",
            Self::WaitingApproval => "waiting_approval",
            Self::Running => "running",
        }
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
        let waiting = summarize(&calls);
        assert_eq!(waiting.count, 303);
        assert_eq!(waiting.status, "waiting_approval");
        calls.push(tool("read_file", "approved"));
        calls.push(tool("search", "done"));
        let running = summarize(&calls);
        assert_eq!(running.count, 305);
        assert_eq!(running.status, "running");
    }
}
