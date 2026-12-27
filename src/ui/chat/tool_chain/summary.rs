//! One pass over the calls represented by a folded header.
use super::super::tool_row::ToolStatus;
use crate::api::ContextProjection;
use crate::transcript::{Entry, Role};

pub(super) struct Summary {
    pub count: usize,
    reasoning: usize,
    pub status: ToolStatus,
    pub excluded: usize,
}

impl Summary {
    pub fn total(&self) -> usize {
        self.count + self.reasoning
    }

    pub fn label(&self) -> String {
        super::super::shared::tool_count(self.count, self.reasoning)
    }
}

pub(super) fn summarize<'a>(
    entries: impl IntoIterator<Item = &'a Entry>,
    connected: bool,
    projection: Option<&ContextProjection>,
) -> Summary {
    let projection = projection.filter(|p| !p.messages.is_empty() || !p.tools.is_empty());
    let ceiling = if connected {
        ToolStatus::Running
    } else {
        ToolStatus::Failed
    };
    let mut count = 0;
    let mut reasoning = 0;
    let mut excluded = 0;
    let mut status = ToolStatus::Done;
    for entry in entries {
        excluded += usize::from(projection.is_some_and(|p| p.excludes(entry)));
        if entry.role == Role::Reasoning {
            reasoning += 1;
            continue;
        }
        count += 1;
        // Continue counting after the definitive icon, but skip status decoding.
        if status != ceiling {
            let member = match (&entry.subagent, &entry.tool) {
                (Some(agent), _) => ToolStatus::from_agent(&agent.status),
                (_, Some(tool)) => ToolStatus::from_wire(&tool.status),
                _ => continue,
            };
            status = status.max(member.visible(connected));
        }
    }
    Summary {
        count,
        status,
        reasoning,
        excluded,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
                None,
            );
            assert_eq!(summary.label(), "Tools · 2");
            assert_eq!(summary.status, ToolStatus::Failed);
        };
        assert_eq!(crate::transcript::tool_chain(&rows, 0), Some(0..3));
        check(&rows);
        rows[0].subagent = rows.remove(1).subagent;
        check(&rows);
    }

    fn tool(name: &str, status: &str) -> Entry {
        Entry {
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
        }
    }

    #[test]
    fn long_chain_counts_every_call_and_keeps_the_highest_priority_status() {
        let mut calls: Vec<_> = (0..300)
            .map(|ix| tool(&format!("background_gui_tool_{ix}"), "done"))
            .collect();
        calls.extend([
            tool("search", "denied"),
            tool("read_file", "unknown"),
            tool("search", "waiting_approval"),
        ]);
        let waiting = summarize(&calls, true, None);
        assert_eq!(waiting.count, 303);
        assert_eq!(waiting.status, ToolStatus::WaitingApproval);
        calls.push(tool("read_file", "approved"));
        calls.push(tool("search", "done"));
        let running = summarize(&calls, true, None);
        assert_eq!(running.count, 305);
        assert_eq!(running.label(), "Tools · 305");
        let mut reason = tool("think", "done");
        reason.tool = None;
        reason.role = Role::Reasoning;
        calls.push(reason);
        assert_eq!(
            summarize(&calls, true, None).label(),
            "Tools · 305   Reasoning · 1"
        );
        assert_eq!(running.status, ToolStatus::Running);
        let offline = summarize(&calls, false, None);
        assert_eq!(offline.count, running.count);
        assert_eq!(offline.status, ToolStatus::Failed);
    }

    #[test]
    fn marks_count_all_members_after_the_icon_is_known() {
        let id = uuid::Uuid::from_u128(42);
        let mut reasoning = tool("reason", "done");
        reasoning.role = Role::Reasoning;
        reasoning.message_id = Some(id);
        reasoning.tool = None;
        let rows = [
            tool("live", "running"),
            reasoning,
            tool("settled-failure", "denied"),
            tool("settled-success", "done"),
        ];
        let projection = ContextProjection {
            messages: [id].into(),
            tools: ["settled-failure".into(), "settled-success".into()].into(),
            ..ContextProjection::default()
        };

        let online = summarize(&rows, true, Some(&projection));
        assert_eq!(online.label(), "Tools · 3   Reasoning · 1");
        assert_eq!(online.status, ToolStatus::Running);
        assert_eq!(online.excluded, 3);
        let offline = summarize(&rows, false, Some(&projection));
        assert_eq!(offline.status, ToolStatus::Failed);
        assert_eq!(
            offline.excluded, 3,
            "count the mark after the last status lookup"
        );
        assert_eq!(summarize(&rows, true, None).excluded, 0);
        assert_eq!(
            summarize(&rows, true, Some(&ContextProjection::default())).excluded,
            0
        );

        let all = ContextProjection {
            tools: [
                "live".into(),
                "settled-failure".into(),
                "settled-success".into(),
            ]
            .into(),
            ..projection
        };
        assert_eq!(summarize(&rows, false, Some(&all)).excluded, rows.len());
    }
}
