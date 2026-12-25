use std::collections::HashMap;

use kivio_agent_sdk::model::types::ModelArtifact as ChatToolArtifact;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use ts_rs::TS;

pub const VOICE_ORCHESTRATOR_ASSISTANT_ID: &str = "asst_voice_orchestrator";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, schemars::JsonSchema, ts_rs::TS)]
pub struct PlanDocument {
    pub id: String,
    pub title: String,
    pub path: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(rename_all = "camelCase")]
pub struct TurnDiffFile {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub old_path: Option<String>,
    /// `"A"` | `"M"` | `"D"` | `"R"`
    pub status: String,
    pub additions: usize,
    pub deletions: usize,
    #[serde(default)]
    pub binary: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(rename_all = "camelCase")]
pub struct TurnDiffSummary {
    pub total_files: usize,
    pub additions: usize,
    pub deletions: usize,
    #[serde(default)]
    pub files: Vec<TurnDiffFile>,
    #[serde(default)]
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub diff_id: Option<String>,
}

///
/// 为什么不只发拼好的文本：降级信息此前是一段纯文本塞进 assistant 正文，看起来和
/// 模型的真实回答一模一样，会被复制、会进对话历史再发回模型。结构化后正文归正文、
/// 故障归卡片。`text` 保留同样的纯文本，供旧前端与外部 CLI 回落。
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DegradedAnswer {
    /// 失败归类的稳定标识（`rate_limited` / `context_overflow` / `moderation` /
    /// `empty_response` / `unknown`），前端据此选图标与措辞，不解析文案。
    pub kind: String,
    /// 一行人读的失败原因（已按 kind 精确化，不再笼统说"可能上下文过长"）。
    pub reason: String,
    /// 供应商返回的原始报错（已剥壳裁剪）。`reason` 只是分类话术，真正能排查的是这个。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// Plain-text fallback, also used to identify the notice in older transcripts.
    pub text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema, TS)]
#[serde(rename_all = "snake_case")]
pub enum AgentStatus {
    Running,
    Idle,
    Parked,
    Aborted,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS)]
#[serde(rename_all = "camelCase")]
#[ts(rename_all = "camelCase")]
pub struct SubagentView {
    pub id: String,
    pub parent_id: String,
    pub generation: u64,
    pub display_name: String,
    pub agent_type: String,
    pub status: AgentStatus,
    pub depth: u8,
    pub last_activity: i64,
    pub activity: Option<String>,
    pub model: Option<String>,
    pub progress: Option<Value>,
    pub revivable: bool,
    pub revive_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS)]
#[serde(rename_all = "camelCase")]
#[ts(rename_all = "camelCase")]
pub struct SubagentRoster {
    pub agents: Vec<SubagentView>,
    pub running_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
#[ts(rename_all = "camelCase")]
pub struct SubagentTranscriptCursor {
    pub file_id: String,
    pub offset: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
#[ts(rename_all = "snake_case")]
pub enum SubagentTranscriptKind {
    Message,
    Compaction,
    Init,
    Notice,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS)]
#[serde(rename_all = "camelCase")]
#[ts(rename_all = "camelCase")]
pub struct SubagentTranscriptEntry {
    pub id: String,
    pub kind: SubagentTranscriptKind,
    pub role: String,
    pub content: String,
    pub timestamp: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS)]
#[serde(rename_all = "camelCase")]
#[ts(rename_all = "camelCase")]
pub struct SubagentTranscriptPage {
    pub id: String,
    pub generation: u64,
    pub cursor: SubagentTranscriptCursor,
    pub reset: bool,
    pub entries: Vec<SubagentTranscriptEntry>,
    pub has_more: bool,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, TS, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
#[ts(rename_all = "snake_case")]
pub enum SubagentActivityKind {
    Response,
    Tool,
    Message,
    Lifecycle,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS)]
#[serde(rename_all = "camelCase")]
#[ts(rename_all = "camelCase")]
pub struct SubagentActivity {
    pub agent_id: String,
    pub entry_id: String,
    pub kind: SubagentActivityKind,
    pub summary: String,
    pub timestamp: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS)]
#[serde(rename_all = "camelCase")]
#[ts(rename_all = "camelCase")]
pub struct SubagentSendReceipt {
    pub id: String,
    pub recipient: String,
    pub status: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq)]
#[serde(rename_all = "camelCase")]
#[ts(rename_all = "camelCase")]
pub struct SubagentIrcMessage {
    pub id: String,
    pub conversation_id: String,
    pub from_agent: String,
    pub to_agent: String,
    pub content: String,
    pub reply_to: Option<String>,
    pub progress: bool,
    pub broadcast: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub wake_relay: Option<bool>,
    pub observation: bool,
    pub timestamp: i64,
}

pub const ASK_USER_TOOL_NAME: &str = "ask_user";
pub const ASK_USER_PHASE_AWAITING: &str = "awaiting";
pub const ASK_USER_PHASE_ANSWERED: &str = "answered";
pub const ASK_USER_PHASE_SKIPPED: &str = "skipped";
pub const ASK_USER_PHASE_TIMEOUT: &str = "timeout";
pub const ASK_USER_PHASE_CANCELLED: &str = "cancelled";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AskUserOption {
    pub id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AskUserQuestion {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_secret: bool,
    pub id: String,
    pub prompt: String,
    pub options: Vec<AskUserOption>,
    #[serde(default)]
    pub allow_multiple: bool,
    #[serde(default)]
    pub allow_custom: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_value: Option<String>,
    #[serde(default = "default_required")]
    pub required: bool,
    /// Supported MCP form constraints, retained through history and the generated wire contract.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value_schema: Option<Value>,
}

pub fn default_required() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AskUserPromptPayload {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub questions: Vec<AskUserQuestion>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AskUserAnswer {
    #[serde(default, alias = "selectedOptionIds")]
    pub selected_option_ids: Vec<String>,
    #[serde(default, alias = "customText")]
    pub custom_text: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AskUserResponseResult {
    pub phase: String,
    #[serde(default)]
    pub answers: HashMap<String, AskUserAnswer>,
}

fn default_context_usage_status() -> String {
    "unknown".to_string()
}

pub use crate::context::{ContextRequestMeasurement, ContextUsageSegment};

/// Timeline marker for a context compaction event (user/auto compress or agent-loop L2).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CompactionBoundaryRecord {
    pub id: String,
    /// Last UI message fully covered by the summary (context split point; replay
    /// truth lives in `ConversationContextSummary.source_until_message_id`).
    pub source_until_message_id: String,
    /// Timeline anchor: the divider renders after this message — the last message
    /// at the moment compaction was triggered — so the marker shows *when* the
    /// compaction happened, not where the token split landed. Older records
    /// without it fall back to `source_until_message_id`.
    #[serde(default)]
    pub display_after_message_id: Option<String>,
    pub token_estimate_before: usize,
    pub token_estimate_after: usize,
    pub summary_content: String,
    /// `manual` | `auto` | `agent_loop`
    pub trigger: String,
    pub created_at: i64,
}

/// Timeline marker for a manual context clear. Messages through
/// `source_until_message_id` stay visible in the UI but are dropped from the
/// model replay window and from later compaction.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ContextClearBoundaryRecord {
    pub id: String,
    /// Last UI message discarded from the live model context (inclusive).
    pub source_until_message_id: String,
    pub created_at: i64,
}

/// Deterministic, machine-tracked record of files read/modified by tool calls
/// in the summarized history. Rendered under the LLM summary as a factual floor
/// so compaction can't silently forget which files an agent touched.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FileLedger {
    /// Read-only file paths, oldest→newest, deduped.
    #[serde(default)]
    pub read_files: Vec<String>,
    /// Modified file paths (sticky: once modified, stays modified).
    #[serde(default)]
    pub modified_files: Vec<String>,
    /// Diagnostic count of entries evicted by the render budget.
    #[serde(default)]
    pub omitted_count: usize,
}

impl FileLedger {
    pub fn is_empty(&self) -> bool {
        self.read_files.is_empty() && self.modified_files.is_empty()
    }
}

/// Exact provider-visible tail after compaction; persisted with the summary.
/// The UI transcript stays intact. Old conversations without this field retain cutoff replay.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompactionReplay {
    pub through_message_id: String,
    pub messages: Vec<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConversationContextSummary {
    pub id: String,
    pub content: String,
    #[serde(default)]
    pub source_message_ids: Vec<String>,
    pub source_until_message_id: String,
    pub token_estimate_before: usize,
    pub token_estimate_after: usize,
    pub created_at: i64,
    #[serde(default)]
    pub provider_id: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub stale: bool,
    /// Files touched by tool calls in the summarized region (see [`FileLedger`]).
    #[serde(default)]
    pub file_ledger: Option<FileLedger>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replay: Option<CompactionReplay>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ConversationContextState {
    #[serde(default)]
    pub estimated_input_tokens: usize,
    #[serde(default)]
    pub context_window_tokens: Option<usize>,
    #[serde(default)]
    pub context_window_estimated: bool,
    #[serde(default)]
    pub auto_compact_threshold_tokens: Option<usize>,
    #[serde(default)]
    pub usage_ratio: Option<f32>,
    #[serde(default = "default_context_usage_status")]
    pub status: String,
    #[serde(default)]
    pub segments: Vec<ContextUsageSegment>,
    #[serde(default)]
    pub reported_context_tokens: Option<u64>,
    #[serde(default)]
    pub cache_hit_rate: Option<f64>,
    #[serde(default)]
    pub last_measured_at: i64,
    #[serde(default)]
    pub last_compressed_at: Option<i64>,
    #[serde(default)]
    pub compressed_message_count: usize,
    /// 本会话累计执行压缩的次数（含自动与手动）。
    #[serde(default)]
    pub compression_count: usize,
    #[serde(default)]
    pub summary: Option<ConversationContextSummary>,
    #[serde(default)]
    pub compaction_boundaries: Vec<CompactionBoundaryRecord>,
    /// Manual clear cutoffs, oldest → newest. The last entry is the live floor:
    /// replay and compaction start after it. Earlier entries stay as timeline markers.
    #[serde(default)]
    pub clear_boundaries: Vec<ContextClearBoundaryRecord>,
    #[serde(default)]
    pub warning: Option<String>,
    /// `kivio_builtin` or `external_cli`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_source: Option<String>,
    /// `cli_reported` or `estimated` (external CLI only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_count_source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_input_tokens: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_output_tokens: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_model: Option<String>,
    /// Bumped on model change, compaction, and context clear.
    #[serde(default)]
    pub lifecycle_id: u64,
    /// Monotonic order of `request_measurement`. A lower value must not replace a newer one.
    #[serde(default)]
    pub measurement_seq: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_measurement: Option<ContextRequestMeasurement>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AgentTodoStatus {
    Pending,
    InProgress,
    Completed,
    Cancelled,
}

impl Default for AgentTodoStatus {
    fn default() -> Self {
        Self::Pending
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct AgentTodoItem {
    pub id: String,
    /// 一行 subject（保留字段名 `content` 向后兼容；概念上是任务标题）。
    pub content: String,
    /// 可选的详细描述（subject/description 分离）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default)]
    pub status: AgentTodoStatus,
    /// 本条完成后才能开始的任务 id（正向依赖边）。写侧自动同步对端 blocked_by。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blocks: Vec<String>,
    /// 必须先完成才能开始本条的任务 id（反向依赖边）。写侧自动同步对端 blocks。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blocked_by: Vec<String>,
    /// 认领者（P3 subagent 预留，本期不接消费方）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct AgentTodoState {
    #[serde(default)]
    pub items: Vec<AgentTodoItem>,
    #[serde(default)]
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AgentPlanMode {
    /// Saved conversations from the removed Orchestrate mode load as Act.
    #[serde(alias = "orchestrate")]
    Act,
    Plan,
}

impl Default for AgentPlanMode {
    fn default() -> Self {
        Self::Act
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AgentPlanStatus {
    Empty,
    Draft,
    Approved,
}

impl Default for AgentPlanStatus {
    fn default() -> Self {
        Self::Empty
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct AgentPlanState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub document: Option<PlanDocument>,
    #[serde(default)]
    pub mode: AgentPlanMode,
    #[serde(default)]
    pub status: AgentPlanStatus,
    #[serde(default)]
    pub plan: Option<String>,
    #[serde(default)]
    pub updated_at: i64,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum GoalStatus {
    Active,
    Verifying,
    Waiting,
    Paused,
    Blocked,
    Completed,
    Cancelled,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GoalCriterion {
    pub id: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required_evidence_kind: Option<GoalEvidenceKind>,
    #[serde(default)]
    pub verified: bool,
    #[serde(default)]
    pub evidence: Option<String>,
    #[serde(default)]
    pub evidence_kind: Option<String>,
    #[serde(default)]
    pub evidence_ref: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum GoalEvidenceKind {
    ToolResult,
    Artifact,
    Source,
    ModelSelfCheck,
}

impl GoalEvidenceKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ToolResult => "tool_result",
            Self::Artifact => "artifact",
            Self::Source => "source",
            Self::ModelSelfCheck => "model_self_check",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GoalState {
    pub id: String,
    pub version: u64,
    pub objective: String,
    pub status: GoalStatus,
    #[serde(default)]
    pub criteria: Vec<GoalCriterion>,
    #[serde(default)]
    pub status_reason: Option<String>,
    #[serde(default)]
    pub progress_summary: Option<String>,
    #[serde(default)]
    pub progress_revision: u64,
    #[serde(default)]
    pub last_recorded_progress_revision: u64,
    #[serde(default)]
    pub active_run_id: Option<String>,
    #[serde(default)]
    pub automatic_runs: u64,
    #[serde(default)]
    pub no_progress_runs: u32,
    #[serde(default)]
    pub last_response_fingerprint: Option<String>,
    #[serde(default)]
    pub input_tokens: Option<u64>,
    #[serde(default)]
    pub output_tokens: Option<u64>,
    #[serde(default)]
    pub total_tokens: Option<u64>,
    #[serde(default)]
    pub completed_at: Option<i64>,
    #[serde(default)]
    pub completed_message_id: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

/// 工具调用状态（保存在 assistant message metadata 中）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolCallStatus {
    Pending,
    Running,
    Success,
    Error,
    Cancelled,
    Skipped,
}

/// Chat 工具调用记录。字段保持 snake_case 存储，前端可同时兼容 camelCase 事件。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolCallRecord {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub server_id: Option<String>,
    #[serde(default)]
    pub arguments: String,
    pub status: ToolCallStatus,
    #[serde(default)]
    pub result_preview: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub duration_ms: Option<u64>,
    #[serde(default)]
    pub started_at: Option<i64>,
    #[serde(default)]
    pub completed_at: Option<i64>,
    #[serde(default)]
    pub round: u32,
    #[serde(default)]
    pub sensitive: bool,
    #[serde(default)]
    pub artifacts: Vec<ChatToolArtifact>,
    #[serde(default)]
    pub trace_id: Option<String>,
    #[serde(default)]
    pub span_id: Option<String>,
    #[serde(default)]
    pub structured_content: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ChatMessageSegmentKind {
    Text,
    Reasoning,
    Tool,
    Subagent(crate::chat_protocol::SubagentTimelineEntry),
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ChatMessageSegmentPhase {
    Auxiliary,
    Plain,
    ToolLoop,
    Synthesis,
    /// Final provider answer. Older records also used this for partial answers.
    Answer,
    PartialAnswer,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChatMessageSegment {
    pub id: String,
    pub kind: ChatMessageSegmentKind,
    pub phase: ChatMessageSegmentPhase,
    pub order: u32,
    #[serde(default)]
    pub step_number: Option<u32>,
    #[serde(default)]
    pub round: Option<u32>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub tool_call_id: Option<String>,
}

/// Model selection of an admitted single-model user turn, preserved across history windows.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
pub struct TurnModel {
    pub current: TurnModelSelection,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub previous: Option<TurnModelSelection>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
pub struct TurnModelSelection {
    pub provider: String,
    pub provider_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub model_name: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
}

/// 附件
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Attachment {
    pub id: String,
    #[serde(rename = "type")]
    pub attachment_type: String, // "image" | "file" | "video" | "folder"
    pub name: String,
    pub path: String, // 文件：相对对话附件目录；文件夹：本机绝对路径；`memory://` = 内存虚拟文本附件
    /// 内存虚拟文本附件（粘贴长文本生成的虚拟 txt）正文：随对话消息持久化，不生成独立磁盘文件。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
}

/// Agent 运行时种类：内置 loop 或外部 CLI。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AgentRuntimeKind {
    #[default]
    Builtin,
    /// Built-in conversational runtime: research tools only (search/fetch/KB/read-only MCP).
    Chat,
    External,
}

/// 对话级 Agent 运行时配置。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AgentRuntimeConfig {
    #[serde(default)]
    pub kind: AgentRuntimeKind,
    #[serde(default)]
    pub external_agent_id: Option<String>,
    #[serde(default)]
    pub external_model: Option<String>,
    #[serde(default)]
    pub external_reasoning: Option<String>,
    #[serde(default)]
    pub external_service_tier: Option<String>,
    /// External-CLI sandbox/permission level (claude --permission-mode / codex --sandbox).
    #[serde(default)]
    pub external_sandbox: Option<String>,
    /// dsh Agent preset：`standard` / `code` / `minimal` / `cordis`。其它 CLI 忽略。
    #[serde(default)]
    pub external_agent_preset: Option<String>,
}

impl Default for AgentRuntimeConfig {
    fn default() -> Self {
        Self {
            kind: AgentRuntimeKind::Builtin,
            external_agent_id: None,
            external_model: None,
            external_reasoning: None,
            external_service_tier: None,
            external_sandbox: None,
            external_agent_preset: None,
        }
    }
}

impl AgentRuntimeConfig {
    pub fn is_external(&self) -> bool {
        self.kind == AgentRuntimeKind::External
            && self
                .external_agent_id
                .as_ref()
                .is_some_and(|id| !id.trim().is_empty())
    }

    pub fn is_chat(&self) -> bool {
        self.kind == AgentRuntimeKind::Chat
    }
}

/// Execution identity at a conversation boundary. Names and models are display snapshots.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AgentProvider {
    Builtin { provider_id: String },
    Chat { provider_id: String },
    External { agent_id: String },
}

impl AgentProvider {
    pub fn selected(runtime: &AgentRuntimeConfig, provider_id: &str) -> Self {
        match runtime.kind {
            AgentRuntimeKind::External => Self::External {
                agent_id: runtime
                    .external_agent_id
                    .as_deref()
                    .unwrap_or_default()
                    .trim()
                    .into(),
            },
            AgentRuntimeKind::Chat => Self::Chat {
                provider_id: provider_id.into(),
            },
            AgentRuntimeKind::Builtin => Self::Builtin {
                provider_id: provider_id.into(),
            },
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AgentIdentity {
    #[serde(flatten)]
    pub provider: AgentProvider,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AgentHandoff {
    pub after_message_id: String,
    pub from: AgentIdentity,
    pub to: AgentIdentity,
}

/// 会话级联网搜索模式（任务 07-23）。
/// - `Off`：不联网。
/// - `Builtin`：模型原生内置搜索（仅部分 provider 支持，按 `api_format` 判定）。
/// - `ThirdParty`：既有 `search_web` 工具（复用 Lens 第三方配置 Tavily/Exa/…）。
///
/// `Conversation.web_search_mode` 为 `None` 时运行时回退全局 `nativeTools.webSearch`
/// （on ⇒ ThirdParty，off ⇒ Off），保证旧对话行为逐字节不变。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WebSearchMode {
    Off,
    Builtin,
    ThirdParty,
}

impl WebSearchMode {
    /// Antigravity OAuth cannot use hosted Google Search. Preserve explicit Off.
    pub fn for_provider(self, provider: &crate::settings::ModelProvider) -> Self {
        if self == Self::Builtin
            && crate::oauth::is_antigravity_oauth_provider(provider.request.oauth.as_ref())
        {
            Self::ThirdParty
        } else {
            self
        }
    }

    /// 解析会话的**有效**联网搜索模式（任务 07-23）。
    /// 会话未显式设置（`None`）时回退全局 `native_tools.web_search`：
    /// on ⇒ `ThirdParty`，off ⇒ `Off`，保证旧对话行为逐字节不变。
    pub fn resolve(
        conv_mode: Option<WebSearchMode>,
        settings: &crate::settings::Settings,
    ) -> WebSearchMode {
        conv_mode.unwrap_or({
            if settings.chat_tools.native_tools.web_search {
                WebSearchMode::ThirdParty
            } else {
                WebSearchMode::Off
            }
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum ExternalHistoryMethod {
    NativeRewind,
    ProviderHandoff,
    Replay,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "state")]
pub enum ExternalHistoryDelivery {
    Ready,
    MayHaveSent {
        native_id: String,
        attempt_id: String,
        generation: u64,
    },
}

/// 对话专属的 Git worktree：路径与创建时检出的分支。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ConversationWorktree {
    pub path: String,
    pub branch: String,
}

/// 一次回答所用的 (provider, model) 引用。多模型一问多答的会话级模型集元素。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ModelRef {
    pub provider_id: String,
    pub model: String,
}

/// 对话分支来源（方案 B）：本对话由某条对话在某消息处分叉而来。
/// 全部为分叉时的快照——源对话后续改名/删除都不影响此处显示与回跳。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ForkOrigin {
    /// Last copied message in the fork. The source anchor itself may be excluded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_after_message_id: Option<String>,
    /// 源对话 id（回跳目标）。
    pub conversation_id: String,
    /// 分叉锚点消息 id（源对话中被「建分支」的那条）。
    pub message_id: String,
    /// 分叉时的源对话标题快照（面包屑显示用）。
    pub title: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RestartGoal {
    pub id: String,
    pub version: u64,
    pub status: GoalStatus,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LegacyIndexHeader {
    pub source: String,
    pub goal: Option<RestartGoal>,
}

/// A folder attached to one conversation in addition to the project working directory.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AdditionalDirectory {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

impl AdditionalDirectory {
    pub fn display_name(&self) -> &str {
        if let Some(name) = self
            .name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return name;
        }
        std::path::Path::new(&self.path)
            .file_name()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(self.path.as_str())
    }
}

pub const MAX_ADDITIONAL_DIRECTORIES: usize = 8;

/// Chat 项目。`folder` 保留用于旧对话兼容，真实项目归属使用 `project_id`。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatProject {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub color: Option<String>,
    #[serde(default)]
    pub root_path: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

/// 项目索引文件结构
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ChatProjectIndex {
    pub projects: Vec<ChatProject>,
}

/// Chat 集(Set)：助手之上的人设分组。不带工作目录（区别于项目）；持有自己的系统提示词
/// 和默认助手。集名下的对话通过 `Conversation.set_id` 关联（与 project_id 互斥）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatSet {
    pub id: String,
    pub name: String,
    /// 集级系统提示词，运行时实时注入集内对话（不冻结）。
    #[serde(default)]
    pub system_prompt: String,
    /// 集的默认助手 id；在集下新建对话且未显式指定助手时使用。
    #[serde(default)]
    pub default_assistant_id: Option<String>,
    #[serde(default)]
    pub color: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

/// 集索引文件结构
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ChatSetIndex {
    pub sets: Vec<ChatSet>,
}

/// 一条对话被拖到集/项目里的固定行号。见 storage::set_conversation_pins。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConversationPin {
    pub id: String,
    pub row: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AssistantToolPolicy {
    Allowlist,
    Preferences,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(from = "StoredAssistantDefaults")]
pub struct AssistantDefaults {
    pub tool_policy: AssistantToolPolicy,
    pub knowledge_base_ids: Vec<String>,
}

impl AssistantDefaults {
    pub fn preferences(knowledge_base_ids: Vec<String>) -> Self {
        Self {
            tool_policy: AssistantToolPolicy::Preferences,
            knowledge_base_ids,
        }
    }
}

#[derive(Deserialize)]
struct StoredAssistantDefaults {
    tool_policy: Option<AssistantToolPolicy>,
    knowledge_base_ids: Option<Vec<String>>,
}

impl From<StoredAssistantDefaults> for AssistantDefaults {
    fn from(stored: StoredAssistantDefaults) -> Self {
        // v4 allowlists predate the always-serialized knowledge_base_ids field.
        let tool_policy = stored
            .tool_policy
            .unwrap_or(if stored.knowledge_base_ids.is_some() {
                AssistantToolPolicy::Preferences
            } else {
                AssistantToolPolicy::Allowlist
            });
        Self {
            tool_policy,
            knowledge_base_ids: stored.knowledge_base_ids.unwrap_or_default(),
        }
    }
}

/// 可复用 Chat 助手配置。存储字段保持 snake_case，与 Conversation JSON 一致。
/// 重建后只保留：身份(name/desc/icon/color) + 系统提示词 + 模型 + MCP/技能使用偏好。
/// 旧文件里的 author/tags/quick_commands/data_connectors/knowledge_skills 等字段由 serde 忽略未知字段容错。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChatAssistant {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub icon: String,
    #[serde(default)]
    pub color: String,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub system_prompt: String,
    #[serde(default)]
    pub provider_id: String,
    #[serde(default)]
    pub model: String,
    /// Allowed servers for legacy experts, preferred servers for new experts.
    #[serde(default)]
    pub mcp_server_ids: Vec<String>,
    /// Interpreted with the same tool policy as mcp_server_ids.
    #[serde(default)]
    pub skill_ids: Vec<String>,
    #[serde(flatten)]
    pub defaults: AssistantDefaults,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_true")]
    pub installed: bool,
    #[serde(default)]
    pub archived: bool,
    #[serde(default)]
    pub built_in: bool,
    pub created_at: i64,
    pub updated_at: i64,
}

/// 对话创建时冻结的助手配置，避免后续编辑助手静默改变旧对话行为。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChatAssistantSnapshot {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub system_prompt: String,
    #[serde(default)]
    pub provider_id: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub mcp_server_ids: Vec<String>,
    #[serde(default)]
    pub skill_ids: Vec<String>,
    #[serde(flatten)]
    pub defaults: AssistantDefaults,
    /// Defaults this expert actually added, excluding libraries the user had already mounted.
    // Older snapshots have no ownership evidence. Keep their existing mounts.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mounted_default_ids: Vec<String>,
}

impl ChatAssistantSnapshot {
    pub fn restricts_tools(&self) -> bool {
        self.defaults.tool_policy == AssistantToolPolicy::Allowlist
            && self.id != VOICE_ORCHESTRATOR_ASSISTANT_ID
    }
}

impl From<&ChatAssistant> for ChatAssistantSnapshot {
    fn from(assistant: &ChatAssistant) -> Self {
        Self {
            id: assistant.id.clone(),
            name: assistant.name.clone(),
            description: assistant.description.clone(),
            source: assistant.source.clone(),
            system_prompt: assistant.system_prompt.clone(),
            provider_id: assistant.provider_id.clone(),
            model: assistant.model.clone(),
            mcp_server_ids: assistant.mcp_server_ids.clone(),
            skill_ids: assistant.skill_ids.clone(),
            defaults: assistant.defaults.clone(),
            mounted_default_ids: Vec::new(),
        }
    }
}

/// 助手索引文件结构。
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ChatAssistantIndex {
    pub assistants: Vec<ChatAssistant>,
}

fn default_true() -> bool {
    true
}
