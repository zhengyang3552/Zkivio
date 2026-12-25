use super::error::AgentFailure;
use crate::model::{FinishKind, ModelError, ModelErrorKind};

#[derive(Clone, Copy)]
pub struct RecoverySnapshot<'a> {
    pub history: &'a [super::history::RuntimeMessage],
    pub tool_records: &'a [super::content::AgentToolCall],
    pub last_step_usage: Option<&'a crate::model::ModelUsage>,
}

pub enum RecoveryInput {
    CompactCurrent,
    Reduced(Vec<super::history::RuntimeMessage>),
}

pub enum RecoveryDecision {
    Surface,
    Complete(String),
    Retry(RecoveryInput),
}

pub enum RecoveryFailure<'a> {
    Blocked,
    Empty,
    Error(&'a ModelError),
}

#[derive(Clone, Copy)]
pub enum FallbackReason {
    EmptySynthesis,
    FailedSynthesis,
    FailedPlanning,
}

pub(crate) fn snapshot(state: &super::loop_::RunState) -> RecoverySnapshot<'_> {
    RecoverySnapshot {
        history: state.history.context(),
        tool_records: &state.tool_records,
        last_step_usage: state.last_step_usage.as_ref(),
    }
}

#[derive(Clone)]
pub(crate) struct StreamRequest<'a> {
    pub call: super::provider_runtime::ModelCall,
    pub policy: super::types::AgentStreamPolicy,
    pub text_segment: Option<super::content::ContentBlock>,
    pub reasoning_segment: Option<super::content::ContentBlock>,
    pub tool_draft_tracker: Option<super::stream::ToolCallDraftTracker>,
    pub web_search_tracker: Option<super::stream::WebSearchCardTracker>,
    pub speculation: Option<(
        &'a dyn super::execute::ToolExecutor,
        &'a super::execute::ToolExecutionContext,
    )>,
}

/// Pi's recoverable length case: a length stop ended below the caller/model's
/// original intended output cap (before any context-based clamping). Includes
/// empty-text / reasoning-only / zero-output stops so context-clamped or
/// provider-truncated responses get one bounded compact-and-retry attempt.
pub(crate) fn is_recoverable_length(
    output: &crate::model::GenerateOutput,
    desired_max_output_tokens: u32,
) -> bool {
    !output.cancelled
        && output
            .finish_reason
            .as_ref()
            .is_some_and(|reason| reason.kind == FinishKind::Length)
        && output.tool_calls.is_empty()
        && output.images.is_empty()
        && desired_max_output_tokens > 0
        && output
            .usage
            .as_ref()
            .and_then(|usage| usage.output_tokens)
            .is_some_and(|tokens| tokens < u64::from(desired_max_output_tokens))
}

/// A model step can cross from planning to tool-free synthesis. Carry its
/// retry state across that boundary so a second overflow cannot compact again.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ContextRetry {
    Available,
    /// History could not shrink, but removing the tool schemas can still help.
    WithoutTools,
    Exhausted,
}

pub(crate) fn overflow_finish(output: &crate::model::GenerateOutput) -> Option<ModelError> {
    let reason = output.finish_reason.as_ref()?;
    (!output.cancelled && reason.kind == FinishKind::ContextOverflow).then(|| {
        ModelError::with_kind(
            format!("Context window exceeded ({})", reason.raw),
            ModelErrorKind::ContextOverflow,
        )
    })
}

pub(crate) fn truncation_recovery_failed() -> ModelError {
    ModelError::with_kind(
        "Truncated response recovery failed after one retry. Please reduce context or switch models.",
        ModelErrorKind::TruncationRecoveryFailed,
    )
}

/// An explicit overflow and a context-clamped length stop share one retry.
/// The rejected response never enters model history.
pub(crate) async fn stream_with_context_recovery(
    env: &super::loop_::LoopEnv<'_>,
    state: &mut super::loop_::RunState,
    mut request: StreamRequest<'_>,
    session: &mut dyn super::session::SessionPolicy,
    retry: &mut ContextRetry,
) -> Result<crate::model::GenerateOutput, AgentFailure> {
    let desired_max_output_tokens = request.call.options.max_tokens;
    let mut recovering_length = false;
    loop {
        let mut call = request.call.clone();
        super::loop_::prepare_model_request(env, state, session, &mut call).await?;
        let result = super::planning::stream_model_call(
            env.config.provider_runtime,
            env.host,
            call,
            desired_max_output_tokens,
            request.policy,
            request.text_segment.clone(),
            request.reasoning_segment.clone(),
            request.tool_draft_tracker.clone(),
            request.web_search_tracker.clone(),
            request.speculation,
        )
        .await;
        let overflow = match result {
            Ok(output) if !is_recoverable_length(&output, desired_max_output_tokens) => {
                return Ok(output)
            }
            Ok(output) => {
                state.merge_usage_with_billing(output.usage, output.billing_usage, env, true);
                if *retry != ContextRetry::Available {
                    return Err(AgentFailure::model(
                        "truncation_recovery",
                        truncation_recovery_failed(),
                    ));
                }
                recovering_length = true;
                None
            }
            Err(failure) => {
                if failure.usage.is_some() || failure.billing_usage.is_some() {
                    state.merge_usage_with_billing(failure.usage, failure.billing_usage, env, true);
                }
                let mut error = failure.error;
                let withdraw_for_recovery = !state.tool_records.is_empty()
                    && error.kind != ModelErrorKind::ToolsUnsupported
                    && !request
                        .tool_draft_tracker
                        .as_ref()
                        .is_some_and(|drafts| drafts.has_started());
                if recovering_length {
                    if withdraw_for_recovery {
                        if let Some(discard) = failure.pending_discard {
                            discard.apply(env.host);
                        }
                    }
                    if matches!(
                        error.kind,
                        ModelErrorKind::OutputTruncated
                            | ModelErrorKind::EmptyResponse
                            | ModelErrorKind::TruncationRecoveryFailed
                    ) {
                        error.message = format!("Truncated response recovery failed: {error}");
                        error.kind = ModelErrorKind::TruncationRecoveryFailed;
                    }
                    return Err(AgentFailure::model("truncation_recovery", error));
                }
                // Synthesis after tools already has a policy-controlled recovery path.
                if error.kind != ModelErrorKind::ContextOverflow
                    || *retry != ContextRetry::Available
                    || request.policy == super::types::AgentStreamPolicy::SynthesisDeferEmpty
                    || request
                        .tool_draft_tracker
                        .as_ref()
                        .is_some_and(|drafts| drafts.has_started())
                {
                    if withdraw_for_recovery {
                        if let Some(discard) = failure.pending_discard {
                            discard.apply(env.host);
                        }
                    }
                    return Err(AgentFailure::model("stream", error));
                }
                Some(error)
            }
        };
        let compacted =
            super::compaction::compact_send_view(env, state, true, &request.call.tools, session)
                .await?;
        if !env.host.control.active() {
            return Ok(crate::model::GenerateOutput::cancelled(String::new(), None));
        }
        *retry = ContextRetry::Exhausted;
        if state.compaction_blocked || compacted == request.call.history {
            if let Some(error) = overflow {
                if !state.compaction_blocked && !request.call.tools.is_empty() {
                    *retry = ContextRetry::WithoutTools;
                }
                return Err(AgentFailure::model("stream", error));
            }
            return Err(AgentFailure::model("truncation_recovery", ModelError::with_kind("Truncated response recovery failed: context could not be compacted. Please reduce context or switch models.", ModelErrorKind::TruncationRecoveryFailed)));
        }
        request.call.history = compacted;
    }
}
