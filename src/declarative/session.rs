//! Public projection of the active client's session. Transcript text is
//! intentionally left to the agent API; metadata updates are incremental.

use std::sync::Arc;

use proteus_contracts::app_protocol::config::ConfigSummary;
use proteus_contracts::app_protocol::{
    AppExecutionState, AppPendingRequests, AppSessionActivity, AppTranscriptSubagent,
    AppTranscriptTool,
};
use serde::{Serialize, Serializer};

#[derive(Clone, Debug, Serialize)]
pub struct Context {
    pub used: u32,
    pub max: u32,
    pub trigger: Option<u32>,
}

/// Live estimates are independent of the provider's final usage totals.
#[derive(Clone, Debug, Serialize)]
pub struct GenerationMetrics {
    pub model: proteus_contracts::domain::ModelRef,
    pub ttft_ms_sum: u64,
    pub ttft_samples: u64,
    pub live_tps: Option<f64>,
}

#[derive(Clone, Debug, Serialize)]
pub struct State {
    pub connected: bool,
    // Session configuration is immutable after acceptance by a chat.
    #[serde(serialize_with = "serialize_shared")]
    pub config: Option<Arc<ConfigSummary>>,
    pub context: Option<Context>,
    pub execution: AppExecutionState,
    #[serde(serialize_with = "serialize_shared")]
    pub pending: Option<Arc<AppPendingRequests>>,
    pub activity: Option<AppSessionActivity>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub generation_metrics: Option<GenerationMetrics>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Entry {
    pub role: &'static str,
    // A session update captures the same immutable payload as the transcript.
    // Subscribers can clone it without recopying tool output or every child's
    // previous tool. Transcript mutations already detach these Arcs on write.
    #[serde(serialize_with = "serialize_shared")]
    pub tool: Option<Arc<AppTranscriptTool>>,
    #[serde(serialize_with = "serialize_shared")]
    pub subagent: Option<Arc<AppTranscriptSubagent>>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(untagged)]
pub enum SnapshotEntries {
    All(Vec<Entry>),
    Tools(Vec<Option<ToolEntry>>),
}

/// The input and status of a selected tool, or a user boundary. Other rows
/// are null so run boundaries and subsequent patch indices stay aligned.
#[derive(Clone, Debug, Serialize)]
pub struct ToolEntry {
    role: &'static str,
    #[serde(
        skip_serializing_if = "Option::is_none",
        serialize_with = "serialize_tool_input"
    )]
    tool: Option<Arc<AppTranscriptTool>>,
}

impl ToolEntry {
    pub fn project(
        role: &'static str,
        tool: Option<&Arc<AppTranscriptTool>>,
        names: &[String],
    ) -> Option<Self> {
        let tool = tool.filter(|tool| names.contains(&tool.name));
        (role == "user" || tool.is_some()).then(|| Self {
            role,
            tool: tool.cloned(),
        })
    }
}

fn serialize_tool_input<S: Serializer>(
    tool: &Option<Arc<AppTranscriptTool>>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    // The same wire fields as AppToolState, borrowing the payload for the
    // synchronous encoder instead of copying its potentially large inputs.
    #[derive(Serialize)]
    struct ToolInput<'a> {
        call_id: &'a str,
        name: &'a str,
        status: &'a str,
        args: &'a serde_json::Value,
        effective_args: Option<&'a serde_json::Value>,
    }
    tool.as_ref()
        .map(|tool| ToolInput {
            call_id: &tool.call_id,
            name: &tool.name,
            status: &tool.status,
            args: &tool.args,
            effective_args: tool.effective_args.as_ref(),
        })
        .serialize(serializer)
}

pub(super) fn serialize_shared<T: Serialize, S: Serializer>(
    value: &Option<Arc<T>>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    value.as_deref().serialize(serializer)
}

#[derive(Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Update {
    State {
        state: Box<State>,
    },
    Entries {
        start: usize,
        removed: usize,
        entries: Vec<Entry>,
    },
    // Pushes and individual updates fit in the space of the batch Vec.
    // Keep even a filtered-out row as [null] so subsequent indices agree.
    #[serde(rename = "entries")]
    SingleToolEntry {
        start: usize,
        removed: usize,
        entries: [Option<ToolEntry>; 1],
    },
    #[serde(rename = "entries")]
    ToolEntries {
        start: usize,
        removed: usize,
        entries: Vec<Option<ToolEntry>>,
    },
}

impl Update {
    pub fn only_tools(&self, names: &[String]) -> Option<Self> {
        let Self::Entries {
            start,
            removed,
            entries,
        } = self
        else {
            return None;
        };
        let project = |entry: &Entry| ToolEntry::project(entry.role, entry.tool.as_ref(), names);
        Some(match entries.as_slice() {
            [entry] => Self::SingleToolEntry {
                start: *start,
                removed: *removed,
                entries: [project(entry)],
            },
            _ => Self::ToolEntries {
                start: *start,
                removed: *removed,
                entries: entries.iter().map(project).collect(),
            },
        })
    }
}
