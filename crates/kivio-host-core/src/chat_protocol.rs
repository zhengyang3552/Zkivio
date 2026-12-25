use kivio_agent_sdk::model::types::ModelArtifact as ChatToolArtifact;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use ts_rs::TS;

pub const CHAT_PROTOCOL_VERSION: u32 = 1;
/// 旧全局事件名。debug probe 改为进程内 sink，不再 `app.emit` 到每个 WebView。
#[allow(dead_code)]
pub const CHAT_PROTOCOL_EVENT: &str = "chat-protocol";
/// Channel 投递失败但窗口还在时，请该 WebView 重建通道并 `chat_sync_state`。
pub const CHAT_PROTOCOL_CHANNEL_RESET_EVENT: &str = "chat-protocol-channel-reset";

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, TS, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
#[ts(rename_all = "snake_case")]
pub enum ChatProtocolScope {
    Run,
    Conversation,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
#[ts(rename_all = "snake_case")]
pub enum ChatSegmentKind {
    Text,
    Reasoning,
    Tool,
    Subagent(SubagentTimelineEntry),
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, TS, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SubagentTimelineStatus {
    Started,
    Completed,
    Failed,
    Interrupted,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
#[ts(rename_all = "camelCase")]
pub struct SubagentTimelineEntry {
    pub agent_id: String,
    pub name: String,
    pub status: SubagentTimelineStatus,
    pub parent_tool_call_id: String,
    pub after_segment_id: Option<String>,
    pub after_order: Option<u32>,
    pub text_chars: Option<u32>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, TS, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
#[ts(rename_all = "snake_case")]
pub enum ChatSegmentPhase {
    Auxiliary,
    Plain,
    ToolLoop,
    Synthesis,
    /// Final provider answer. Older records also used this for partial answers.
    Answer,
    PartialAnswer,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(rename_all = "camelCase")]
pub struct ChatSegmentPayload {
    pub id: String,
    pub kind: ChatSegmentKind,
    pub phase: ChatSegmentPhase,
    pub order: u32,
    pub step_number: Option<u32>,
    pub round: Option<u32>,
    pub text: Option<String>,
    pub tool_call_id: Option<String>,
}

impl From<&crate::chat_types::ChatMessageSegment> for ChatSegmentPayload {
    fn from(segment: &crate::chat_types::ChatMessageSegment) -> Self {
        let mut payload = Self::for_delta(segment);
        payload.text = segment.text.clone();
        payload
    }
}

impl ChatSegmentPayload {
    pub fn for_delta(segment: &crate::chat_types::ChatMessageSegment) -> Self {
        Self {
            id: segment.id.clone(),
            kind: match &segment.kind {
                crate::chat_types::ChatMessageSegmentKind::Text => ChatSegmentKind::Text,
                crate::chat_types::ChatMessageSegmentKind::Reasoning => ChatSegmentKind::Reasoning,
                crate::chat_types::ChatMessageSegmentKind::Tool => ChatSegmentKind::Tool,
                crate::chat_types::ChatMessageSegmentKind::Subagent(entry) => {
                    ChatSegmentKind::Subagent(entry.clone())
                }
            },
            phase: match segment.phase {
                crate::chat_types::ChatMessageSegmentPhase::Auxiliary => {
                    ChatSegmentPhase::Auxiliary
                }
                crate::chat_types::ChatMessageSegmentPhase::Plain => ChatSegmentPhase::Plain,
                crate::chat_types::ChatMessageSegmentPhase::ToolLoop => ChatSegmentPhase::ToolLoop,
                crate::chat_types::ChatMessageSegmentPhase::Synthesis => {
                    ChatSegmentPhase::Synthesis
                }
                crate::chat_types::ChatMessageSegmentPhase::Answer => ChatSegmentPhase::Answer,
                crate::chat_types::ChatMessageSegmentPhase::PartialAnswer => {
                    ChatSegmentPhase::PartialAnswer
                }
            },
            order: segment.order,
            step_number: segment.step_number,
            round: segment.round,
            text: None,
            tool_call_id: segment.tool_call_id.clone(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(rename_all = "camelCase")]
pub struct ChatToolArtifactPayload {
    pub id: Option<String>,
    pub name: String,
    pub mime_type: String,
    pub data_url: String,
    pub size_bytes: Option<u64>,
    pub path: Option<String>,
}

impl From<&ChatToolArtifact> for ChatToolArtifactPayload {
    fn from(artifact: &ChatToolArtifact) -> Self {
        Self {
            id: artifact.id.clone(),
            name: artifact.name.clone(),
            mime_type: artifact.mime_type.clone(),
            data_url: artifact.data_url.clone(),
            size_bytes: artifact.size_bytes,
            path: artifact.path.clone(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(rename_all = "camelCase")]
pub struct ChatToolPayload {
    pub id: String,
    pub name: String,
    pub source: String,
    pub server_id: Option<String>,
    pub status: String,
    pub arguments_preview: String,
    pub result_preview: Option<String>,
    pub error: Option<String>,
    pub started_at: Option<i64>,
    pub completed_at: Option<i64>,
    pub duration_ms: Option<u64>,
    pub round: u32,
    pub sensitive: bool,
    pub artifacts: Vec<ChatToolArtifactPayload>,
    pub trace_id: Option<String>,
    pub span_id: Option<String>,
    #[ts(type = "unknown")]
    pub structured_content: Option<Value>,
}

impl ChatToolPayload {
    pub fn from_record(
        record: &crate::chat_types::ToolCallRecord,
        arguments_preview: String,
    ) -> Self {
        let status = serde_json::to_value(&record.status)
            .ok()
            .and_then(|value| value.as_str().map(str::to_owned))
            .unwrap_or_else(|| "pending".to_string());
        Self {
            id: record.id.clone(),
            name: record.name.clone(),
            source: record.source.clone(),
            server_id: record.server_id.clone(),
            status,
            arguments_preview,
            result_preview: record.result_preview.clone(),
            error: record.error.clone(),
            started_at: record.started_at,
            completed_at: record.completed_at,
            duration_ms: record.duration_ms,
            round: record.round,
            sensitive: record.sensitive,
            artifacts: record.artifacts.iter().map(Into::into).collect(),
            trace_id: record.trace_id.clone(),
            span_id: record.span_id.clone(),
            structured_content: record.structured_content.clone(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(rename_all = "camelCase")]
pub struct ChatContextUsagePayload {
    pub used_tokens: u64,
    pub context_window_tokens: Option<u64>,
    #[serde(default)]
    pub token_count_source: Option<String>,
    #[serde(default)]
    pub cache_input_tokens: Option<u64>,
    #[serde(default)]
    pub cache_read_tokens: Option<u64>,
    /// Monotonic per conversation. A lower value must not replace a newer meter.
    #[serde(default)]
    pub measurement_seq: u64,
    /// Bumped on model change, compaction, and context clear.
    #[serde(default)]
    pub lifecycle_id: u64,
    /// Request-bound categories. Null leaves the previous categories; an empty array clears them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub segments: Option<Vec<ChatContextUsageSegmentPayload>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(rename_all = "camelCase")]
pub struct ChatRunRecoveryMetadata {
    pub group_id: String,
    pub group_size: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub active_arm_count: Option<u32>,
    pub arm_index: u32,
    pub provider_id: String,
    pub model: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
#[ts(rename_all = "snake_case")]
pub enum ChatTodoStatus {
    Pending,
    InProgress,
    Completed,
    Cancelled,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(rename_all = "camelCase")]
pub struct ChatTodoItemPayload {
    pub id: String,
    pub content: String,
    pub description: Option<String>,
    pub status: ChatTodoStatus,
    pub blocks: Vec<String>,
    pub blocked_by: Vec<String>,
    pub owner: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(rename_all = "camelCase")]
pub struct ChatTodoStatePayload {
    pub items: Vec<ChatTodoItemPayload>,
    pub updated_at: i64,
}

impl From<&crate::chat_types::AgentTodoState> for ChatTodoStatePayload {
    fn from(state: &crate::chat_types::AgentTodoState) -> Self {
        Self {
            items: state
                .items
                .iter()
                .map(|item| ChatTodoItemPayload {
                    id: item.id.clone(),
                    content: item.content.clone(),
                    description: item.description.clone(),
                    status: match item.status {
                        crate::chat_types::AgentTodoStatus::Pending => ChatTodoStatus::Pending,
                        crate::chat_types::AgentTodoStatus::InProgress => {
                            ChatTodoStatus::InProgress
                        }
                        crate::chat_types::AgentTodoStatus::Completed => ChatTodoStatus::Completed,
                        crate::chat_types::AgentTodoStatus::Cancelled => ChatTodoStatus::Cancelled,
                    },
                    blocks: item.blocks.clone(),
                    blocked_by: item.blocked_by.clone(),
                    owner: item.owner.clone(),
                })
                .collect(),
            updated_at: state.updated_at,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
#[ts(rename_all = "snake_case")]
pub enum ChatPlanMode {
    #[serde(alias = "orchestrate")]
    Act,
    Plan,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
#[ts(rename_all = "snake_case")]
pub enum ChatPlanStatus {
    Empty,
    Draft,
    Approved,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(rename_all = "camelCase")]
pub struct ChatPlanStatePayload {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional, inline)]
    pub document: Option<crate::chat_types::PlanDocument>,
    pub mode: ChatPlanMode,
    pub status: ChatPlanStatus,
    pub plan: Option<String>,
    pub updated_at: i64,
}

impl From<&crate::chat_types::AgentPlanState> for ChatPlanStatePayload {
    fn from(state: &crate::chat_types::AgentPlanState) -> Self {
        Self {
            mode: match state.mode {
                crate::chat_types::AgentPlanMode::Act => ChatPlanMode::Act,
                crate::chat_types::AgentPlanMode::Plan => ChatPlanMode::Plan,
            },
            status: match state.status {
                crate::chat_types::AgentPlanStatus::Empty => ChatPlanStatus::Empty,
                crate::chat_types::AgentPlanStatus::Draft => ChatPlanStatus::Draft,
                crate::chat_types::AgentPlanStatus::Approved => ChatPlanStatus::Approved,
            },
            document: state.document.clone(),
            plan: state.plan.clone(),
            updated_at: state.updated_at,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
#[ts(rename_all = "snake_case")]
pub enum ChatGoalStatus {
    Active,
    Verifying,
    Waiting,
    Paused,
    Blocked,
    Completed,
    Cancelled,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(rename_all = "camelCase")]
pub struct ChatGoalCriterionPayload {
    pub id: String,
    pub text: String,
    pub verified: bool,
    pub evidence: Option<String>,
    pub evidence_kind: Option<String>,
    pub evidence_ref: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(rename_all = "camelCase")]
pub struct ChatGoalStatePayload {
    pub id: String,
    pub version: u64,
    pub objective: String,
    pub status: ChatGoalStatus,
    pub criteria: Vec<ChatGoalCriterionPayload>,
    pub status_reason: Option<String>,
    pub progress_summary: Option<String>,
    pub progress_revision: u64,
    pub active_run_id: Option<String>,
    pub automatic_runs: u64,
    pub no_progress_runs: u32,
    pub last_response_fingerprint: Option<String>,
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub total_tokens: Option<u64>,
    pub created_at: i64,
    pub updated_at: i64,
    #[serde(default)]
    pub completed_at: Option<i64>,
    #[serde(default)]
    pub completed_message_id: Option<String>,
}

impl From<&crate::chat_types::GoalState> for ChatGoalStatePayload {
    fn from(g: &crate::chat_types::GoalState) -> Self {
        Self {
            id: g.id.clone(),
            version: g.version,
            objective: g.objective.clone(),
            status: match g.status {
                crate::chat_types::GoalStatus::Active => ChatGoalStatus::Active,
                crate::chat_types::GoalStatus::Verifying => ChatGoalStatus::Verifying,
                crate::chat_types::GoalStatus::Waiting => ChatGoalStatus::Waiting,
                crate::chat_types::GoalStatus::Paused => ChatGoalStatus::Paused,
                crate::chat_types::GoalStatus::Blocked => ChatGoalStatus::Blocked,
                crate::chat_types::GoalStatus::Completed => ChatGoalStatus::Completed,
                crate::chat_types::GoalStatus::Cancelled => ChatGoalStatus::Cancelled,
            },
            criteria: g
                .criteria
                .iter()
                .map(|c| ChatGoalCriterionPayload {
                    id: c.id.clone(),
                    text: c.text.clone(),
                    verified: c.verified,
                    evidence: c.evidence.clone(),
                    evidence_kind: c.evidence_kind.clone(),
                    evidence_ref: c.evidence_ref.clone(),
                })
                .collect(),
            status_reason: g.status_reason.clone(),
            progress_summary: g.progress_summary.clone(),
            progress_revision: g.progress_revision,
            active_run_id: g.active_run_id.clone(),
            automatic_runs: g.automatic_runs,
            no_progress_runs: g.no_progress_runs,
            last_response_fingerprint: g.last_response_fingerprint.clone(),
            input_tokens: g.input_tokens,
            output_tokens: g.output_tokens,
            total_tokens: g.total_tokens,
            created_at: g.created_at,
            updated_at: g.updated_at,
            completed_at: g.completed_at,
            completed_message_id: g.completed_message_id.clone(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(rename_all = "camelCase")]
pub struct ChatCompactionBoundaryPayload {
    pub id: String,
    pub source_until_message_id: String,
    pub display_after_message_id: Option<String>,
    pub token_estimate_before: u64,
    pub token_estimate_after: u64,
    pub summary_content: String,
    pub trigger: String,
    pub created_at: i64,
}

impl From<&crate::chat_types::CompactionBoundaryRecord> for ChatCompactionBoundaryPayload {
    fn from(value: &crate::chat_types::CompactionBoundaryRecord) -> Self {
        Self {
            id: value.id.clone(),
            source_until_message_id: value.source_until_message_id.clone(),
            display_after_message_id: value.display_after_message_id.clone(),
            token_estimate_before: value.token_estimate_before as u64,
            token_estimate_after: value.token_estimate_after as u64,
            summary_content: value.summary_content.clone(),
            trigger: value.trigger.clone(),
            created_at: value.created_at,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(rename_all = "camelCase")]
pub struct ChatContextClearBoundaryPayload {
    pub id: String,
    pub source_until_message_id: String,
    pub created_at: i64,
}

impl From<&crate::chat_types::ContextClearBoundaryRecord> for ChatContextClearBoundaryPayload {
    fn from(value: &crate::chat_types::ContextClearBoundaryRecord) -> Self {
        Self {
            id: value.id.clone(),
            source_until_message_id: value.source_until_message_id.clone(),
            created_at: value.created_at,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(rename_all = "camelCase")]
pub struct ChatContextUsageSegmentPayload {
    pub id: String,
    pub label: String,
    pub estimated_tokens: u64,
    pub chars: u64,
    pub color: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(rename_all = "camelCase")]
pub struct ChatFileLedgerPayload {
    pub read_files: Vec<String>,
    pub modified_files: Vec<String>,
    pub omitted_count: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(rename_all = "camelCase")]
pub struct ChatContextSummaryPayload {
    pub id: String,
    pub content: String,
    pub source_message_ids: Vec<String>,
    pub source_until_message_id: String,
    pub token_estimate_before: u64,
    pub token_estimate_after: u64,
    pub created_at: i64,
    pub provider_id: String,
    pub model: String,
    pub stale: bool,
    pub file_ledger: Option<ChatFileLedgerPayload>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(rename_all = "camelCase")]
pub struct ChatContextStatePayload {
    pub auto_compact_threshold_tokens: Option<u64>,
    pub estimated_input_tokens: u64,
    pub context_window_tokens: Option<u64>,
    pub context_window_estimated: bool,
    pub usage_ratio: Option<f32>,
    pub status: String,
    pub segments: Vec<ChatContextUsageSegmentPayload>,
    pub reported_context_tokens: Option<u64>,
    pub cache_hit_rate: Option<f64>,
    pub last_measured_at: i64,
    pub last_compressed_at: Option<i64>,
    pub compressed_message_count: u64,
    pub compression_count: u64,
    pub summary: Option<ChatContextSummaryPayload>,
    pub compaction_boundaries: Vec<ChatCompactionBoundaryPayload>,
    pub clear_boundaries: Vec<ChatContextClearBoundaryPayload>,
    pub warning: Option<String>,
    pub context_source: Option<String>,
    pub token_count_source: Option<String>,
    pub session_input_tokens: Option<u64>,
    pub session_output_tokens: Option<u64>,
    pub external_agent_id: Option<String>,
    pub external_model: Option<String>,
    #[serde(default)]
    pub measurement_seq: u64,
    #[serde(default)]
    pub lifecycle_id: u64,
}

impl From<&crate::chat_types::ConversationContextState> for ChatContextStatePayload {
    fn from(state: &crate::chat_types::ConversationContextState) -> Self {
        Self {
            estimated_input_tokens: state.estimated_input_tokens as u64,
            auto_compact_threshold_tokens: state.auto_compact_threshold_tokens.map(|v| v as u64),
            context_window_tokens: state.context_window_tokens.map(|value| value as u64),
            context_window_estimated: state.context_window_estimated,
            usage_ratio: state.usage_ratio,
            status: state.status.clone(),
            reported_context_tokens: state.reported_context_tokens,
            cache_hit_rate: state.cache_hit_rate,
            segments: state
                .segments
                .iter()
                .map(|segment| ChatContextUsageSegmentPayload {
                    id: segment.id.clone(),
                    label: segment.label.clone(),
                    estimated_tokens: segment.estimated_tokens as u64,
                    chars: segment.chars as u64,
                    color: segment.color.clone(),
                })
                .collect(),
            last_measured_at: state.last_measured_at,
            last_compressed_at: state.last_compressed_at,
            compressed_message_count: state.compressed_message_count as u64,
            compression_count: state.compression_count as u64,
            summary: state
                .summary
                .as_ref()
                .map(|summary| ChatContextSummaryPayload {
                    id: summary.id.clone(),
                    content: summary.content.clone(),
                    source_message_ids: summary.source_message_ids.clone(),
                    source_until_message_id: summary.source_until_message_id.clone(),
                    token_estimate_before: summary.token_estimate_before as u64,
                    token_estimate_after: summary.token_estimate_after as u64,
                    created_at: summary.created_at,
                    provider_id: summary.provider_id.clone(),
                    model: summary.model.clone(),
                    stale: summary.stale,
                    file_ledger: summary
                        .file_ledger
                        .as_ref()
                        .map(|ledger| ChatFileLedgerPayload {
                            read_files: ledger.read_files.clone(),
                            modified_files: ledger.modified_files.clone(),
                            omitted_count: ledger.omitted_count as u64,
                        }),
                }),
            compaction_boundaries: state.compaction_boundaries.iter().map(Into::into).collect(),
            clear_boundaries: state.clear_boundaries.iter().map(Into::into).collect(),
            warning: state.warning.clone(),
            context_source: state.context_source.clone(),
            token_count_source: state.token_count_source.clone(),
            session_input_tokens: state.session_input_tokens.map(|value| value as u64),
            session_output_tokens: state.session_output_tokens.map(|value| value as u64),
            external_agent_id: state.external_agent_id.clone(),
            external_model: state.external_model.clone(),
            measurement_seq: state.measurement_seq,
            lifecycle_id: state.lifecycle_id,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(rename_all = "camelCase")]
pub struct ChatAskUserOptionPayload {
    pub id: String,
    pub label: String,
    pub description: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(rename_all = "camelCase")]
pub struct ChatAskUserQuestionPayload {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub is_secret: Option<bool>,
    pub id: String,
    pub prompt: String,
    pub options: Vec<ChatAskUserOptionPayload>,
    pub allow_multiple: bool,
    pub allow_custom: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub default_value: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub required: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "Record<string, unknown>")]
    pub value_schema: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(rename_all = "camelCase")]
pub struct ChatAskUserPromptPayload {
    pub title: Option<String>,
    pub questions: Vec<ChatAskUserQuestionPayload>,
}

impl From<&crate::chat_types::AskUserPromptPayload> for ChatAskUserPromptPayload {
    fn from(prompt: &crate::chat_types::AskUserPromptPayload) -> Self {
        Self {
            title: prompt.title.clone(),
            questions: prompt
                .questions
                .iter()
                .map(|question| ChatAskUserQuestionPayload {
                    is_secret: question.is_secret.then_some(true),
                    id: question.id.clone(),
                    prompt: question.prompt.clone(),
                    options: question
                        .options
                        .iter()
                        .map(|option| ChatAskUserOptionPayload {
                            id: option.id.clone(),
                            label: option.label.clone(),
                            description: option.description.clone(),
                        })
                        .collect(),
                    allow_multiple: question.allow_multiple,
                    allow_custom: question.allow_custom,
                    default_value: question.default_value.clone(),
                    required: Some(question.required),
                    value_schema: question.value_schema.clone(),
                })
                .collect(),
        }
    }
}

/// Retry state is transient and run-scoped. An absolute deadline keeps countdowns
/// correct when a window is reopened or receives a replayed snapshot.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(rename_all = "camelCase")]
pub struct ChatRetryStatusPayload {
    pub attempt: u32,
    pub max_retries: u32,
    pub retry_at_ms: u64,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
#[ts(tag = "type", rename_all = "snake_case")]
pub enum ChatRunEvent {
    RunStarted {
        recovery: Option<ChatRunRecoveryMetadata>,
    },
    TextDelta {
        delta: String,
        segment: Option<ChatSegmentPayload>,
    },
    /// A provider's completed message can revise previously streamed text.
    TextSegmentReplaced {
        segment_id: String,
        text: String,
        content: String,
    },
    ReasoningDelta {
        delta: String,
        segment: Option<ChatSegmentPayload>,
    },
    /// Remove only uncommitted output from the model request being retried.
    /// Counts are Unicode scalar values, not UTF-8 bytes or UTF-16 code units.
    StreamAttemptDiscarded {
        text_chars: u32,
        reasoning_chars: u32,
        segment_ids: Vec<String>,
        tool_ids: Vec<String>,
    },
    ToolUpdated {
        tool: ChatToolPayload,
    },
    SubagentUpdated {
        parent_tool_call_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        external_session_id: Option<String>,
        task_id: String,
        name: String,
        model: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        generation: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        child_run_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        progress: Option<Value>,
        depth: u8,
        status: String,
        preview: Option<String>,
        steps: Vec<String>,
    },
    ContextUsageUpdated {
        usage: ChatContextUsagePayload,
    },
    CompactionUpdated {
        phase: String,
        trigger: Option<String>,
        boundary: Option<ChatCompactionBoundaryPayload>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        error: Option<String>,
    },
    TodoUpdated {
        todo_state: ChatTodoStatePayload,
    },
    PlanUpdated {
        plan_state: ChatPlanStatePayload,
    },
    SessionConsentRequested,
    SessionConsentResolved,
    ToolApprovalRequested {
        interaction_id: String,
        tool_call_id: String,
        name: String,
        source: String,
        server_id: Option<String>,
        target: Option<String>,
        arguments_preview: String,
        sensitivity: String,
    },
    ToolApprovalWithdrawn {
        interaction_id: String,
    },
    UserPromptResolved {
        interaction_id: String,
    },
    UserPromptRequested {
        interaction_id: String,
        tool_call_id: String,
        name: String,
        source: String,
        prompt: ChatAskUserPromptPayload,
        #[ts(type = "unknown")]
        structured_content: Option<Value>,
    },
    HookFailed {
        hook_name: String,
        event: String,
        message: String,
    },
    /// 生成过程的**瞬态状态一行字**（claude `api_retry`、codex 重连进度等）。
    /// 挂在流状态行（StreamStatusLine）上而不是消息正文——正文一恢复流动前端就清掉。
    /// `note: None` = 显式清除。
    StatusNoteUpdated {
        note: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        retry: Option<ChatRetryStatusPayload>,
    },
    CliConnectionUpdated {
        agent: Option<String>,
    },
    /// Pi `clear_queue` 在取消时退回的立刻引导 / follow-up 原文，前端写回输入框。
    /// 只在直播路径消费；快照回放忽略（避免打开旧对话时污染输入框）。
    QueuedTextsRestored {
        texts: Vec<String>,
    },
    RunCompleted {
        full: String,
        conversation_revision: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        withdrawn: Option<bool>,
    },
    RunFailed {
        error: String,
        full: String,
        conversation_revision: u64,
    },
    RunCancelled {
        full: String,
        conversation_revision: u64,
    },
}

impl ChatRunEvent {
    pub fn is_terminal(&self) -> bool {
        matches!(
            self,
            Self::RunCompleted { .. } | Self::RunFailed { .. } | Self::RunCancelled { .. }
        )
    }

    pub fn is_hook_failed(&self) -> bool {
        matches!(self, Self::HookFailed { .. })
    }

    /// Token / 工具卡 / 子代理进度：弹出窗独占该对话时主窗 `All` 订阅者不应再收。
    /// 生命周期边沿（started/completed/failed/cancelled）和审批询问仍给主窗，侧栏生成中指示才准。
    pub fn is_high_frequency(&self) -> bool {
        matches!(
            self,
            Self::TextDelta { .. }
                | Self::TextSegmentReplaced { .. }
                | Self::ReasoningDelta { .. }
                | Self::StreamAttemptDiscarded { .. }
                | Self::ToolUpdated { .. }
                | Self::SubagentUpdated { .. }
                | Self::ContextUsageUpdated { .. }
                | Self::CompactionUpdated { .. }
                | Self::TodoUpdated { .. }
                | Self::PlanUpdated { .. }
                | Self::StatusNoteUpdated { .. }
                | Self::CliConnectionUpdated { .. }
                | Self::QueuedTextsRestored { .. }
                | Self::HookFailed { .. }
        )
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ChatConversationRunSummary {
    pub is_running: bool,
    pub wait_kind: Option<&'static str>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(rename_all = "camelCase")]
pub struct ChatRunEventEnvelope {
    #[ts(type = "typeof CHAT_PROTOCOL_VERSION")]
    pub protocol_version: u32,
    #[ts(type = "\"run\"")]
    pub scope: ChatProtocolScope,
    pub conversation_id: String,
    pub run_id: String,
    pub message_id: String,
    pub seq: u64,
    pub base_revision: u64,
    #[serde(flatten)]
    #[ts(flatten)]
    pub event: ChatRunEvent,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
#[ts(tag = "type", rename_all = "snake_case")]
pub enum ChatConversationEvent {
    TurnModelUpdated {
        message_id: String,
        turn_model: crate::chat_types::TurnModel,
    },
    SubagentActivityAdded,
    TitleUpdated {
        title: String,
    },
    ContextUpdated {
        context_state: ChatContextStatePayload,
    },
    TodoUpdated {
        todo_state: ChatTodoStatePayload,
    },
    PlanUpdated {
        plan_state: ChatPlanStatePayload,
    },
    GoalUpdated {
        goal_state: Option<ChatGoalStatePayload>,
    },
    ConversationUpdated {
        archived: bool,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(rename_all = "camelCase")]
pub struct ChatConversationEventEnvelope {
    #[ts(type = "typeof CHAT_PROTOCOL_VERSION")]
    pub protocol_version: u32,
    #[ts(type = "\"conversation\"")]
    pub scope: ChatProtocolScope,
    pub conversation_id: String,
    pub revision: u64,
    #[serde(flatten)]
    #[ts(flatten)]
    pub event: ChatConversationEvent,
}

#[derive(Debug, Clone, Serialize, JsonSchema, TS, PartialEq)]
#[serde(untagged)]
#[ts(untagged)]
pub enum ChatProtocolEvent {
    Run(ChatRunEventEnvelope),
    Conversation(ChatConversationEventEnvelope),
}

impl ChatProtocolEvent {
    pub fn conversation_id(&self) -> &str {
        match self {
            Self::Run(event) => &event.conversation_id,
            Self::Conversation(event) => &event.conversation_id,
        }
    }

    pub fn is_high_frequency(&self) -> bool {
        match self {
            Self::Run(event) => event.event.is_high_frequency(),
            Self::Conversation(_) => true,
        }
    }
}

/// 协议通道过滤：主聊天窗订全部；弹出窗只订自己那条对话。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChatProtocolFilter {
    All,
    Conversation(String),
}

impl ChatProtocolFilter {
    /// `exclusive_live`：此刻已有窗口以 `Conversation(id)` 订了这条对话。
    /// 不能用「弹出窗是否存在」代替——窗口已建但通道订成 `All`、或 Channel 已死时，
    /// 再按窗口集合跳过 All 会把 token 投进黑洞，弹出窗表现为生成直接断。
    pub fn accepts(
        &self,
        conversation_id: &str,
        high_frequency: bool,
        exclusive_live: bool,
    ) -> bool {
        match self {
            Self::Conversation(id) => id == conversation_id,
            Self::All => !(high_frequency && exclusive_live),
        }
    }
}

impl<'de> Deserialize<'de> for ChatProtocolEvent {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct RawRunEnvelope {
            protocol_version: u32,
            scope: ChatProtocolScope,
            conversation_id: String,
            run_id: String,
            message_id: String,
            seq: u64,
            base_revision: u64,
            #[serde(flatten)]
            event: ChatRunEvent,
        }

        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct RawConversationEnvelope {
            protocol_version: u32,
            scope: ChatProtocolScope,
            conversation_id: String,
            revision: u64,
            #[serde(flatten)]
            event: ChatConversationEvent,
        }

        let value = Value::deserialize(deserializer)?;
        let scope = value
            .get("scope")
            .and_then(Value::as_str)
            .ok_or_else(|| serde::de::Error::custom("chat protocol scope is missing"))?;
        let event = match scope {
            "run" => {
                let raw: RawRunEnvelope =
                    serde_json::from_value(value.clone()).map_err(serde::de::Error::custom)?;
                if raw.protocol_version != CHAT_PROTOCOL_VERSION {
                    return Err(serde::de::Error::custom(format!(
                        "chat protocol version mismatch: expected {}, received {}",
                        CHAT_PROTOCOL_VERSION, raw.protocol_version
                    )));
                }
                if raw.scope != ChatProtocolScope::Run {
                    return Err(serde::de::Error::custom("invalid run scope"));
                }
                Self::Run(ChatRunEventEnvelope {
                    protocol_version: raw.protocol_version,
                    scope: raw.scope,
                    conversation_id: raw.conversation_id,
                    run_id: raw.run_id,
                    message_id: raw.message_id,
                    seq: raw.seq,
                    base_revision: raw.base_revision,
                    event: raw.event,
                })
            }
            "conversation" => {
                let raw: RawConversationEnvelope =
                    serde_json::from_value(value.clone()).map_err(serde::de::Error::custom)?;
                if raw.protocol_version != CHAT_PROTOCOL_VERSION {
                    return Err(serde::de::Error::custom(format!(
                        "chat protocol version mismatch: expected {}, received {}",
                        CHAT_PROTOCOL_VERSION, raw.protocol_version
                    )));
                }
                if raw.scope != ChatProtocolScope::Conversation {
                    return Err(serde::de::Error::custom("invalid conversation scope"));
                }
                Self::Conversation(ChatConversationEventEnvelope {
                    protocol_version: raw.protocol_version,
                    scope: raw.scope,
                    conversation_id: raw.conversation_id,
                    revision: raw.revision,
                    event: raw.event,
                })
            }
            _ => return Err(serde::de::Error::custom("unknown chat protocol scope")),
        };
        let canonical = serde_json::to_value(&event).map_err(serde::de::Error::custom)?;
        if canonical != value {
            return Err(serde::de::Error::custom(
                "chat protocol event contains unknown or non-canonical fields",
            ));
        }
        Ok(event)
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, TS, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
#[ts(rename_all = "snake_case")]
pub enum ChatRunStatus {
    Running,
    Completed,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
#[ts(tag = "type", rename_all = "snake_case")]
pub enum ChatSubagentSnapshot {
    SubagentUpdated {
        parent_tool_call_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        external_session_id: Option<String>,
        task_id: String,
        name: String,
        model: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        generation: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        child_run_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        progress: Option<Value>,
        depth: u8,
        status: String,
        preview: Option<String>,
        steps: Vec<String>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
#[ts(tag = "type", rename_all = "snake_case")]
pub enum ChatCompactionSnapshot {
    CompactionUpdated {
        phase: String,
        trigger: Option<String>,
        boundary: Option<ChatCompactionBoundaryPayload>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        error: Option<String>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
#[ts(tag = "type", rename_all = "snake_case")]
pub enum ChatPendingInteractionSnapshot {
    SessionConsentRequested,
    ToolApprovalRequested {
        interaction_id: String,
        tool_call_id: String,
        name: String,
        source: String,
        server_id: Option<String>,
        target: Option<String>,
        arguments_preview: String,
        sensitivity: String,
    },
    UserPromptRequested {
        interaction_id: String,
        tool_call_id: String,
        name: String,
        source: String,
        prompt: ChatAskUserPromptPayload,
        #[ts(type = "unknown")]
        structured_content: Option<Value>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq, Eq)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
#[ts(tag = "type", rename_all = "snake_case")]
pub enum ChatWarningSnapshot {
    HookFailed {
        hook_name: String,
        event: String,
        message: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq, Eq)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
#[ts(tag = "type", rename_all = "snake_case")]
pub enum ChatTerminalSnapshot {
    RunCompleted {
        full: String,
        conversation_revision: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        withdrawn: Option<bool>,
    },
    RunFailed {
        error: String,
        full: String,
        conversation_revision: u64,
    },
    RunCancelled {
        full: String,
        conversation_revision: u64,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(rename_all = "camelCase")]
pub struct ChatRunSnapshot {
    #[ts(type = "typeof CHAT_PROTOCOL_VERSION")]
    pub protocol_version: u32,
    pub conversation_id: String,
    pub run_id: String,
    pub message_id: String,
    pub last_seq: u64,
    pub base_revision: u64,
    pub recovery: Option<ChatRunRecoveryMetadata>,
    pub status: ChatRunStatus,
    pub content: String,
    pub reasoning: String,
    pub segments: Vec<ChatSegmentPayload>,
    pub tools: Vec<ChatToolPayload>,
    pub context_usage: Option<ChatContextUsagePayload>,
    pub subagents: Vec<ChatSubagentSnapshot>,
    pub compaction: Option<ChatCompactionSnapshot>,
    pub todo_state: Option<ChatTodoStatePayload>,
    pub plan_state: Option<ChatPlanStatePayload>,
    pub pending_interactions: Vec<ChatPendingInteractionSnapshot>,
    pub warnings: Vec<ChatWarningSnapshot>,
    /// 流状态行上的瞬态一行字（上游重试等）。见 `ChatRunEvent::StatusNoteUpdated`。
    pub status_note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub retry_status: Option<ChatRetryStatusPayload>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub cli_connecting_agent: Option<String>,
    pub terminal: Option<ChatTerminalSnapshot>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(rename_all = "camelCase")]
pub struct ChatRunCursor {
    pub run_id: String,
    pub last_seq: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(rename_all = "camelCase")]
pub struct ChatHistoryCursor {
    pub revision: u64,
    pub source: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(rename_all = "camelCase")]
pub struct ChatRevisionPatch {
    pub revision: u64,
    pub updated_at: i64,
    pub events: Vec<ChatConversationEvent>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(rename_all = "camelCase")]
pub struct ChatHistoryReplay {
    pub after: ChatHistoryCursor,
    pub through: ChatHistoryCursor,
    pub patches: Vec<ChatRevisionPatch>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(rename_all = "camelCase")]
pub struct ChatSyncRequest {
    #[ts(type = "typeof CHAT_PROTOCOL_VERSION")]
    pub protocol_version: u32,
    pub conversation_id: String,
    pub cursors: Vec<ChatRunCursor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub after: Option<ChatHistoryCursor>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
#[ts(tag = "kind", rename_all = "snake_case")]
pub enum ChatRunSync {
    Events {
        run_id: String,
        from_seq: u64,
        through_seq: u64,
        events: Vec<ChatRunEventEnvelope>,
    },
    Snapshot {
        snapshot: ChatRunSnapshot,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, TS, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(rename_all = "camelCase")]
pub struct ChatSyncResult {
    #[ts(type = "typeof CHAT_PROTOCOL_VERSION")]
    pub protocol_version: u32,
    pub conversation_revision: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub history_replay: Option<ChatHistoryReplay>,
    pub missing_run_ids: Vec<String>,
    pub runs: Vec<ChatRunSync>,
}
