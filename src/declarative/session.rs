//! Public projection of the active client's session. Transcript text is
//! intentionally left to the agent API; metadata updates are incremental.

use std::{collections::HashSet, fmt, sync::Arc};

use proteus_contracts::app_protocol::config::ConfigSummary;
use proteus_contracts::app_protocol::{
    AppExecutionState, AppPendingRequests, AppSessionActivity, AppTranscriptSubagent,
    AppTranscriptTool,
};
use serde::{Serialize, Serializer};

use crate::context_usage::ContextUsage;
use crate::transcript::{Entry as TranscriptEntry, Role};

/// Live estimates are independent of the provider's final usage totals.
#[derive(Clone, Debug, Serialize)]
pub struct GenerationMetrics {
    pub model: proteus_contracts::domain::ModelRef,
    pub ttft_ms_sum: u64,
    pub ttft_samples: u64,
    pub live_tps: Option<f64>,
}

#[derive(Clone, Debug, Serialize)]
pub struct State<Execution = AppExecutionState, Activity = AppSessionActivity> {
    pub connected: bool,
    // Session configuration is immutable after acceptance by a chat.
    pub config: Option<Arc<ConfigSummary>>,
    pub context: Option<ContextUsage>,
    pub execution: Execution,
    pub pending: Option<Arc<AppPendingRequests>>,
    pub activity: Option<Activity>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub generation_metrics: Option<GenerationMetrics>,
}

pub type SnapshotState<'a> = State<&'a AppExecutionState, &'a AppSessionActivity>;

#[derive(Clone, Debug, Serialize)]
pub struct Entry<Tool = Arc<AppTranscriptTool>, Subagent = Arc<AppTranscriptSubagent>> {
    pub role: &'static str,
    // A pending session update holds the same immutable payload as the
    // transcript. Mutations detach these Arcs only when a reader exists.
    pub tool: Option<Tool>,
    pub subagent: Option<Subagent>,
}

type BorrowedEntry<'a> = Entry<&'a Arc<AppTranscriptTool>, &'a Arc<AppTranscriptSubagent>>;

impl Entry {
    pub fn capture(row: &TranscriptEntry) -> Self {
        let entry = transcript_entry(row);
        Self {
            role: entry.role,
            tool: entry.tool.cloned(),
            subagent: entry.subagent.cloned(),
        }
    }

    fn borrowed(&self) -> BorrowedEntry<'_> {
        Entry {
            role: self.role,
            tool: self.tool.as_ref(),
            subagent: self.subagent.as_ref(),
        }
    }
}

fn transcript_entry(row: &TranscriptEntry) -> BorrowedEntry<'_> {
    Entry {
        role: match row.role {
            Role::User => "user",
            Role::Assistant => "assistant",
            Role::Reasoning => "reasoning",
            Role::System => "system",
        },
        tool: row.tool.as_ref(),
        subagent: row.subagent.as_ref(),
    }
}

/// A synchronous wire view, not a second copy of the transcript. A bootstrap
/// borrows the chat's current rows; a live update borrows its frozen rows.
#[derive(Clone)]
pub struct Entries<'a> {
    source: EntrySource<'a>,
    tools: Option<ToolFilter<'a>>,
}

#[derive(Clone)]
enum EntrySource<'a> {
    Transcript(&'a [TranscriptEntry]),
    Live(&'a [Entry]),
}

#[derive(Clone)]
enum ToolFilter<'a> {
    Slice(&'a [String]),
    Indexed(Arc<HashSet<&'a str>>),
}

impl<'a> ToolFilter<'a> {
    fn new(names: Option<&'a [String]>, rows: usize) -> Option<Self> {
        let names = names?;
        // Multiple serialization passes share one index on broad lists;
        // a one-row delta or the single stock plan tool needs no allocation.
        Some(if names.len() > 16 && rows > 16 {
            Self::Indexed(Arc::new(names.iter().map(String::as_str).collect()))
        } else {
            Self::Slice(names)
        })
    }

    fn contains(&self, name: &str) -> bool {
        match self {
            Self::Slice(names) => names.iter().any(|candidate| candidate == name),
            Self::Indexed(names) => names.contains(name),
        }
    }
}

impl fmt::Debug for Entries<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let len = match self.source {
            EntrySource::Transcript(rows) => rows.len(),
            EntrySource::Live(rows) => rows.len(),
        };
        // A borrowed source also has text and attachments that aren't on wire.
        f.debug_struct("Entries")
            .field("len", &len)
            .field("selected_tools", &self.tools.is_some())
            .finish()
    }
}

impl<'a> Entries<'a> {
    pub fn snapshot(rows: &'a [TranscriptEntry], names: Option<&'a [String]>) -> Self {
        Self {
            source: EntrySource::Transcript(rows),
            tools: ToolFilter::new(names, rows.len()),
        }
    }

    fn serialize_rows<S: Serializer>(
        &self,
        serializer: S,
        rows: impl Iterator<Item = BorrowedEntry<'a>>,
    ) -> Result<S::Ok, S::Error> {
        if let Some(tools) = &self.tools {
            serializer.collect_seq(rows.map(|row| ToolEntry::project(row, tools)))
        } else {
            serializer.collect_seq(rows)
        }
    }
}

impl Serialize for Entries<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self.source {
            EntrySource::Transcript(rows) => {
                self.serialize_rows(serializer, rows.iter().map(transcript_entry))
            }
            EntrySource::Live(rows) => {
                self.serialize_rows(serializer, rows.iter().map(Entry::borrowed))
            }
        }
    }
}

/// Keep user boundaries and input/status of exact tool names; all other
/// rows are null so the extension can apply subsequent edits by index.
#[derive(Serialize)]
struct ToolEntry<'a> {
    role: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool: Option<ToolInput<'a>>,
}

#[derive(Serialize)]
struct ToolInput<'a> {
    call_id: &'a str,
    name: &'a str,
    status: &'a str,
    args: &'a serde_json::Value,
    effective_args: Option<&'a serde_json::Value>,
}

impl<'a> ToolEntry<'a> {
    fn project(row: BorrowedEntry<'a>, tools: &ToolFilter<'_>) -> Option<Self> {
        let tool = row
            .tool
            .filter(|tool| tools.contains(&tool.name))
            .map(|tool| ToolInput {
                call_id: &tool.call_id,
                name: &tool.name,
                status: &tool.status,
                args: &tool.args,
                effective_args: tool.effective_args.as_ref(),
            });
        (row.role == "user" || tool.is_some()).then_some(Self {
            role: row.role,
            tool,
        })
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Update<Rows = Vec<Entry>, SessionState = Box<State>> {
    State {
        state: SessionState,
    },
    Entries {
        start: usize,
        removed: usize,
        entries: Rows,
    },
}

pub type WireUpdate<'a> = Update<Entries<'a>, &'a State>;

impl Update {
    pub fn wire<'a>(&'a self, names: Option<&'a [String]>) -> WireUpdate<'a> {
        match self {
            Self::State { state } => Update::State { state },
            Self::Entries {
                start,
                removed,
                entries,
            } => Update::Entries {
                start: *start,
                removed: *removed,
                entries: Entries {
                    source: EntrySource::Live(entries),
                    tools: ToolFilter::new(names, entries.len()),
                },
            },
        }
    }
}
