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

#[derive(Clone, Debug, Serialize)]
pub struct State {
    pub connected: bool,
    // Session configuration is immutable after acceptance by a chat.
    #[serde(serialize_with = "serialize_config")]
    pub config: Option<Arc<ConfigSummary>>,
    pub context: Option<Context>,
    pub execution: AppExecutionState,
    pub pending: Option<AppPendingRequests>,
    pub activity: Option<AppSessionActivity>,
}

fn serialize_config<S: Serializer>(
    config: &Option<Arc<ConfigSummary>>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    config.as_deref().serialize(serializer)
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

fn serialize_shared<T: Serialize, S: Serializer>(
    value: &Option<Arc<T>>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    value.as_deref().serialize(serializer)
}

#[derive(Clone, Debug, Serialize)]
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
}
