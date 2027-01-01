//! Public data the Desktop exposes to authorized phones. Also consumed by
//! the standalone GPUI phone client. Keep new fields optional on the wire.
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Clone, Serialize, Deserialize)]
pub struct Folder {
    pub id: Uuid,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Folders {
    pub current: Option<Folder>,
    pub folders: Vec<Folder>,
    pub truncated: bool,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Setting {
    pub id: String,
    pub name: String,
    pub value: String,
    pub options: Vec<SettingChoice>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct SettingChoice {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    pub value: String,
    pub name: String,
    pub description: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Chat {
    pub id: String,
    pub title: String,
    pub workspace: String,
    /// An opaque, service-local ID distinguishes folders with the same name.
    pub project: Uuid,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub archived: bool,
    pub running: bool,
    pub pending: usize,
    pub updated_at_ms: u64,
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct State {
    pub chat: String,
    pub title: String,
    pub run_id: Option<String>,
    /// Age, not a wall-clock timestamp or retry count. Absent on older hosts
    /// and whenever the active root request is not waiting for the model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_wait_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<ContextUsage>,
    /// Latest provider sample from the active root run, not a completed turn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live_usage: Option<TurnInfo>,
    /// Full session counters; absent on older Desktop/Core versions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_usage: Option<TurnInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache: Option<CacheStats>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quota: Option<Quota>,
    pub messages: Vec<Message>,
    pub requests: Vec<Prompt>,
    /// Present only for live, addressable queue rows. An older host can still
    /// show the same localized labels without supporting queue operations.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub queue_controls: std::collections::BTreeMap<Uuid, QueueControl>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub older: Option<HistoryCursor>,
    pub truncated: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueControl {
    pub editable: bool,
    pub retained: bool,
}

/// Edit removes the original only if the phone has the complete text. No
/// attachment bytes or filesystem locations travel back through this API.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum QueueOp {
    Edit { bytes: usize },
    Discard,
    Resend,
}

/// Provider-reported limits, without account diagnostics or model configuration.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Quota {
    /// Time the provider response was obtained, including when served from cache.
    pub observed_at: u64,
    pub plan: Option<String>,
    pub buckets: Vec<QuotaBucket>,
    pub credits: Option<QuotaCredits>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct QuotaBucket {
    pub id: String,
    pub name: Option<String>,
    pub allowed: Option<bool>,
    pub limit_reached: Option<bool>,
    pub windows: Vec<QuotaWindow>,
    /// Additional account resources whose applicability to the active model is
    /// unknown. They must not determine its remaining allowance.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub informational: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct QuotaWindow {
    pub id: String,
    /// May exceed 100 when the provider reports overage; never inferred from tokens.
    pub used_percent: f64,
    pub duration_seconds: Option<u64>,
    /// Unix timestamp in seconds; null means the provider did not report it.
    pub resets_at: Option<u64>,
    /// Absolute usage in a provider-reported unit, when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub amount: Option<QuotaAmount>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct QuotaAmount {
    pub used: f64,
    pub limit: f64,
    /// For example, USD. No currency conversion or token-based estimation.
    pub unit: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct QuotaCredits {
    pub available: bool,
    pub unlimited: bool,
    /// Provider-denominated decimal amount. No currency conversion or cost estimate.
    pub balance: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextUsage {
    pub used: u32,
    pub max: Option<u32>,
    pub trigger: Option<u32>,
    /// From the same usage sample. Older desktops only send the totals.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub breakdown: Option<ContextBreakdown>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextBreakdown {
    pub estimated: bool,
    pub categories: Vec<ContextCategory>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextCategory {
    pub name: String,
    pub tokens: u32,
}

/// Only addresses a currently open watch. Session paths and archive revision
/// names stay on the desktop, just like tool detail handles.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct HistoryCursor {
    pub watch: Uuid,
    pub epoch: Uuid,
    pub before: usize,
    /// Only present in a Message::prefix, never in an ordinary row cursor.
    /// Fetch display text ending at this UTF-8 byte offset of row before - 1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_end: Option<usize>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct HistoryPage {
    pub messages: Vec<Message>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub older: Option<HistoryCursor>,
    pub clipped: bool,
}

/// Read-only saved document under a live root chat watch. Neither UUID is a
/// session or thread identifier, and neither can be used to address a writer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChildLink {
    pub watch: Uuid,
    pub id: Uuid,
    pub title: String,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct ChildPage {
    pub messages: Vec<Message>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub older: Option<usize>,
    /// Poll the latest page while the saved document is open and active.
    pub active: bool,
    pub clipped: bool,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Message {
    pub id: String,
    pub role: Role,
    pub text: String,
    pub streaming: bool,
    /// Core excluded this row from the last model request. A display hint only.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub outside_context: bool,
    /// Older clients see the original bounded suffix and ignore this capability.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefix: Option<HistoryCursor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub child: Option<ChildLink>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timestamp_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_layout: Option<ToolLayout>,
    /// Half-open raw positions covered by this member of a candidate tool
    /// run, in the same coordinate space as HistoryCursor::before. Adjacent
    /// spans can join even if two pages have different local disclosure IDs.
    /// This is presentation data, never permission to fetch tool details.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_span: Option<std::ops::Range<usize>>,
    /// Only on the final visible row of a completed turn. Older peers ignore it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn: Option<TurnInfo>,
}

impl Message {
    /// Only compare neighbours in one verified watch/revision. A missing
    /// span is not an invitation to join a legacy and a modern row.
    pub fn continues_tool_run(&self, next: &Self) -> bool {
        let member =
            |row: &Self| matches!(row.role, Role::Tool | Role::Reasoning) && row.prefix.is_none();
        matches!((&self.tool_span, &next.tool_span), (Some(a), Some(b))
            if a.end == b.start && !a.is_empty() && !b.is_empty())
            && self.turn.is_none()
            && member(self)
            && member(next)
    }
}

/// Only requests with a measured cache counter contribute to `input`.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct CacheStats {
    pub requests: u64,
    pub input: u64,
    pub hits: u64,
    pub unmeasured: u64,
    pub mean: Option<f64>,
    pub recent: Option<f64>,
    pub last: Option<f64>,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct TurnInfo {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cached_input_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tps: Option<f64>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub model: String,
}

/// Bounded display text, fetched on disclosure of one visible tool.
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct ToolDetail {
    pub subject: String,
    pub output: String,
    pub truncated: bool,
}

/// Local transcript row IDs, never the provider's call IDs or raw tool payloads.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ToolLayout {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub watch: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chain: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub calls: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub patch: Option<(usize, usize)>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lines: Option<usize>,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    User,
    Assistant,
    /// Provider-visible summary, only on watches that negotiated this role.
    Reasoning,
    Tool,
    System,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Prompt {
    Desktop {
        id: String,
        title: String,
    },
    Approval {
        id: String,
        title: String,
        detail: String,
    },
    Input {
        id: String,
        title: String,
        questions: Vec<Question>,
    },
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Question {
    pub id: String,
    pub header: String,
    pub question: String,
    pub multi_select: bool,
    pub is_other: bool,
    pub options: Vec<Choice>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Choice {
    pub label: String,
    pub description: String,
}

/// A separate editor snapshot, never a fallback list of selectable routes.
/// Names here are display names. Edits carry no paths, credentials or config.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct PickerCatalog {
    pub revision: String,
    pub providers: Vec<PickerProvider>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct PickerProvider {
    pub name: String,
    pub models: Vec<PickerModel>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct PickerModel {
    pub id: String,
    pub visible: bool,
    pub efforts: Vec<PickerEffort>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct PickerEffort {
    pub name: String,
    pub visible: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PickerEdit {
    pub revision: String,
    pub provider: usize,
    pub model: usize,
    pub change: PickerChange,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum PickerChange {
    Visible {
        visible: bool,
    },
    Effort {
        index: usize,
        visible: bool,
    },
    /// Final position in this provider, after removing the old entry.
    Move {
        to: usize,
    },
}

pub fn valid_picker_revision(revision: &str) -> bool {
    revision.len() == 64 && revision.bytes().all(|c| c.is_ascii_hexdigit())
}

impl PickerEdit {
    pub fn valid(&self) -> bool {
        // Even the shortest serialized row cannot exceed this count in a
        // 4 MiB frame. The server also resolves each index in a fresh snapshot.
        const MAX: usize = 1 << 17;
        valid_picker_revision(&self.revision)
            && self.provider < MAX
            && self.model < MAX
            && match self.change {
                PickerChange::Visible { .. } => true,
                PickerChange::Effort { index, .. } => index < MAX,
                PickerChange::Move { to } => to < MAX,
            }
    }
}
