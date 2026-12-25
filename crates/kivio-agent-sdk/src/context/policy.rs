use super::*;
use crate::agent::{
    control::AgentRunHandle,
    history::{export_history, RuntimeMessage},
    provider_runtime::ModelRuntime,
    session::{
        ContextPreparation, ContextReason, ContextSnapshot, ContextUpdate, PolicyFuture,
        PolicyProgress, RunSnapshot, SessionPolicy,
    },
};
use std::sync::Arc;

#[derive(Default)]
pub struct BudgetState {
    pub failures: u32,
    pub initial_anchor_total_tokens: Option<u64>,
    pub initial_anchor_trailing_estimate: usize,
    last_compacted_round: Option<u32>,
    rapid_refills: u32,
}
#[derive(Clone, Copy)]
pub struct BudgetDecision {
    pub summarize: bool,
    pub blocked: bool,
    pub before: usize,
    pub anchored: bool,
    pub budget: usize,
    pub trigger: &'static str,
    pub rapid_refills: u32,
}

fn post_compaction_limit(budget: usize) -> usize {
    budget.saturating_mul(9) / 10
}

/// Room for history on the main request, independent of the summarizer's model.
/// A custom threshold can trigger early without proportionally shrinking the tail.
#[derive(Clone, Copy)]
pub struct HistoryBudget<'a> {
    pub(super) request: usize,
    pub(super) limit: usize,
    pub(super) estimate: &'a (dyn Fn(&[Value]) -> usize + Sync),
}

impl<'a> HistoryBudget<'a> {
    pub fn new(
        request_budget: usize,
        threshold: usize,
        schema_tokens: usize,
        estimate: &'a (dyn Fn(&[Value]) -> usize + Sync),
    ) -> Self {
        Self {
            request: request_budget.saturating_sub(schema_tokens),
            limit: post_compaction_limit(threshold).saturating_sub(schema_tokens),
            estimate,
        }
    }
}

impl BudgetState {
    pub fn new(
        failures: u32,
        initial_anchor_total_tokens: Option<u64>,
        initial_anchor_trailing_estimate: usize,
    ) -> Self {
        Self {
            failures,
            initial_anchor_total_tokens,
            initial_anchor_trailing_estimate,
            ..Self::default()
        }
    }

    pub fn assess(
        &self,
        reason: ContextReason,
        run: &ContextSnapshot<'_>,
        window: usize,
        max_output: u32,
        threshold: Option<usize>,
        api_format: &str,
        full: usize,
        pruned: bool,
    ) -> BudgetDecision {
        let window = if window == 0 { 200_000 } else { window };
        let hard_limit = hard_context_limit(window, max_output);
        let budget = threshold
            .unwrap_or_else(|| request_context_budget(window, max_output))
            .min(hard_limit);
        let force = matches!(reason, ContextReason::Overflow);
        let (anchor, trailing) = if pruned {
            (None, 0)
        } else if let Some(usage) = run.last_step_usage {
            (
                crate::model::context_usage::anchor_total_tokens(usage, api_format),
                run.history[run.runtime_len_at_last_call.min(run.history.len())..]
                    .iter()
                    .map(estimate_runtime_message_tokens)
                    .sum(),
            )
        } else if run.initial_anchor_valid {
            (
                self.initial_anchor_total_tokens,
                self.initial_anchor_trailing_estimate,
            )
        } else {
            (None, 0)
        };
        let (before, anchored) =
            crate::model::context_usage::effective_context_tokens(anchor, trailing, full);
        let hard_pressure = before > hard_limit;
        let rapid_refills = if self
            .last_compacted_round
            .is_some_and(|round| run.completed_tool_rounds.saturating_sub(round) < 3)
        {
            self.rapid_refills.saturating_add(1)
        } else {
            0
        };
        let summarize = (force || before >= budget)
            && (force || hard_pressure || self.failures < 3)
            && has_compactable_history(run.history)
            && (force || rapid_refills < 3);
        BudgetDecision {
            summarize,
            // Frequent refills pause speculative summaries. Crossing the early
            // threshold alone says nothing about whether the request can fit.
            blocked: hard_pressure,
            before,
            anchored,
            budget,
            trigger: if force || hard_pressure {
                "reactive"
            } else {
                "agent_loop"
            },
            rapid_refills,
        }
    }
    pub fn accepts(&self, before: usize, after: usize, budget: usize) -> bool {
        after < before && after <= budget
    }
    pub fn failed(&mut self) {
        self.failures = self.failures.saturating_add(1);
    }
    pub fn applied(&mut self, round: u32, rapid_refills: u32) {
        self.failures = 0;
        self.initial_anchor_total_tokens = None;
        self.initial_anchor_trailing_estimate = 0;
        self.last_compacted_round = Some(round);
        self.rapid_refills = rapid_refills;
    }
}

/// Ready-to-use session policy. Model selection and persistence remain with the host.
pub struct BudgetContextPolicy {
    runtime: Arc<dyn ModelRuntime>,
    /// Main request model used for budget estimates. Defaults to the summary model.
    pub model: String,
    pub summary: SummaryOptions,
    pub threshold: Option<usize>,
    pub window: usize,
    pub max_output_tokens: u32,
    pub api_format: String,
    pub state: BudgetState,
    pub projection: Option<Arc<dyn SummaryProjection>>,
    candidate: Option<(u32, u32)>,
    tool_schema_tokens: usize,
    started: bool,
}
impl BudgetContextPolicy {
    pub fn new(model: Arc<dyn ModelRuntime>, summary: SummaryOptions) -> Self {
        Self {
            window: summary.window,
            max_output_tokens: summary.options.max_tokens,
            model: summary.model.clone(),
            runtime: model,
            summary,
            threshold: None,
            api_format: String::new(),
            state: BudgetState::default(),
            projection: None,
            candidate: None,
            tool_schema_tokens: 0,
            started: false,
        }
    }
    fn estimate(&self, history: &[RuntimeMessage]) -> usize {
        self.estimate_messages(&export_history(history))
    }
    fn estimate_messages(&self, messages: &[Value]) -> usize {
        self.projection.as_ref().map_or_else(
            || estimate_request_tokens(messages, &self.model),
            |p| p.estimate_request_tokens(messages, &self.model),
        )
    }
}
impl SessionPolicy for BudgetContextPolicy {
    fn start<'a>(
        &'a mut self,
        _run: RunSnapshot<'a>,
        _control: AgentRunHandle,
    ) -> PolicyFuture<'a, Result<Vec<RuntimeMessage>, String>> {
        if self.started {
            self.state.initial_anchor_total_tokens = None;
            self.state.initial_anchor_trailing_estimate = 0;
        }
        self.started = true;
        self.state.last_compacted_round = None;
        self.state.rapid_refills = 0;
        self.candidate = None;
        Box::pin(async { Ok(Vec::new()) })
    }

    fn transform_context<'a>(
        &'a mut self,
        history: &'a [RuntimeMessage],
        _control: AgentRunHandle,
    ) -> PolicyFuture<'a, Result<Vec<RuntimeMessage>, String>> {
        Box::pin(async move {
            let mut view = history.to_vec();
            prune_runtime_images(&mut view, IMAGE_BYTES_BUDGET);
            Ok(view)
        })
    }
    fn prepare_context<'a>(
        &'a mut self,
        reason: ContextReason,
        run: ContextSnapshot<'a>,
        control: AgentRunHandle,
        progress: &'a dyn PolicyProgress,
    ) -> PolicyFuture<'a, Result<ContextPreparation, String>> {
        Box::pin(async move {
            let mut view = run.history.to_vec();
            let pruned = prune_runtime_images(&mut view, IMAGE_BYTES_BUDGET) > 0;
            let schemas: usize = run
                .tools
                .iter()
                .map(|tool| estimate_value_tokens(&tool.to_openai_tool()))
                .sum();
            let full = self.estimate(&view).saturating_add(schemas);
            self.tool_schema_tokens = schemas;
            let decision = self.state.assess(
                reason,
                &run,
                self.window,
                self.max_output_tokens,
                self.threshold,
                &self.api_format,
                full,
                pruned,
            );
            let mut result = ContextPreparation {
                update: None,
                blocked: control.active() && decision.blocked,
            };
            if !decision.summarize {
                return Ok(result);
            }
            progress.compaction("started", Some(decision.trigger), None);
            match summarize_history_with_budget(
                self.runtime.as_ref(),
                &self.summary,
                &view,
                Some(Box::pin(control.wait_inactive())),
                Some(progress),
                self.projection.as_deref(),
                Some(HistoryBudget::new(
                    request_context_budget(self.window, self.max_output_tokens),
                    decision.budget,
                    schemas,
                    &|messages| self.estimate_messages(messages),
                )),
            )
            .await
            {
                Ok(Some((plan, _))) => {
                    let mut projected = run.history.to_vec();
                    projected.splice(plan.covered.clone(), plan.replacement.clone());
                    prune_runtime_images(&mut projected, IMAGE_BYTES_BUDGET);
                    let after = self.estimate(&projected).saturating_add(schemas);
                    if self.state.accepts(full, after, decision.budget) {
                        self.candidate = Some((run.completed_tool_rounds, decision.rapid_refills));
                        result.update = Some(ContextUpdate::Compacted(plan));
                        result.blocked = false;
                    } else {
                        self.state.failed();
                        progress.compaction("failed", Some(decision.trigger), None);
                    }
                }
                Err(error) if !error.is_cancelled() => {
                    self.state.failed();
                    progress.compaction_failed(
                        Some(decision.trigger),
                        (!error.message.is_empty()).then_some(error.message.as_str()),
                    );
                }
                Err(_) => {
                    progress.compaction("interrupted", Some(decision.trigger), None);
                    result.blocked = false;
                }
                Ok(None) => progress.compaction("skipped", Some(decision.trigger), None),
            }
            result.blocked &= control.active();
            Ok(result)
        })
    }
    fn context_applied<'a>(
        &'a mut self,
        history: &'a [RuntimeMessage],
        _control: AgentRunHandle,
        progress: &'a dyn PolicyProgress,
    ) -> PolicyFuture<'a, (Vec<RuntimeMessage>, bool)> {
        Box::pin(async move {
            if let Some((round, refills)) = self.candidate.take() {
                self.state.applied(round, refills);
                progress.context_reset(Some(self.window as u64));
                progress.compaction("completed", None, None);
            }
            let mut view = history.to_vec();
            prune_runtime_images(&mut view, IMAGE_BYTES_BUDGET);
            let window = if self.window == 0 {
                200_000
            } else {
                self.window
            };
            let blocked = self.estimate(&view).saturating_add(self.tool_schema_tokens)
                > hard_context_limit(window, self.max_output_tokens);
            (Vec::new(), blocked)
        })
    }
    fn context_rejected(&mut self, phase: &str, progress: &dyn PolicyProgress) {
        if self.candidate.take().is_some() {
            progress.compaction(phase, None, None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rapid_refills_pause_early_compaction_but_do_not_turn_a_threshold_into_a_limit() {
        let mut state = BudgetState::default();
        state.applied(3, 2);
        let history = [
            RuntimeMessage::from("task"),
            RuntimeMessage::text(crate::model::ModelRole::Assistant, "answer"),
        ];
        let run = ContextSnapshot {
            history: &history,
            tools: &[],
            last_step_usage: None,
            runtime_len_at_last_call: 0,
            initial_anchor_valid: false,
            completed_tool_rounds: 4,
        };
        let assess = |reason, full| {
            state.assess(
                reason,
                &run,
                64_000,
                4096,
                Some(8_000),
                "openai_responses",
                full,
                false,
            )
        };
        let soft = assess(ContextReason::BeforeRequest, 9_000);
        assert!(!soft.summarize);
        assert!(!soft.blocked);
        assert!(assess(ContextReason::BeforeRequest, 61_000).blocked);
        assert!(assess(ContextReason::Overflow, 9_000).summarize);
    }

    #[test]
    fn provider_reported_anchor_past_hard_limit_forces_compaction_despite_low_char_estimate_and_prior_failures(
    ) {
        let mut state = BudgetState::new(3, Some(292_200), 0);
        let history = [
            RuntimeMessage::from("task"),
            RuntimeMessage::text(crate::model::ModelRole::Assistant, "answer"),
            RuntimeMessage::from("follow-up"),
        ];
        let run = ContextSnapshot {
            history: &history,
            tools: &[],
            last_step_usage: None,
            runtime_len_at_last_call: 0,
            initial_anchor_valid: true,
            completed_tool_rounds: 0,
        };
        // Mirrors real 272k overflow where provider-reported usage is 292.2k (107.4%)
        // while local character heuristic (`full = 267_600`) stays below `hard_limit` (267_904).
        let decision = state.assess(
            ContextReason::BeforeRequest,
            &run,
            272_000,
            128_000,
            Some(231_200),
            "openai_responses",
            267_600,
            false,
        );
        assert!(decision.blocked);
        assert!(decision.summarize);
        assert_eq!(decision.trigger, "reactive");
        assert_eq!(decision.before, 292_200);
        assert!(decision.anchored);
        state.applied(0, decision.rapid_refills);
        assert_eq!(state.failures, 0);
    }

    #[test]
    fn valid_reported_usage_strictly_wins_over_inflated_char_estimate_and_zero_falls_back() {
        let history = [
            RuntimeMessage::from("task"),
            RuntimeMessage::text(crate::model::ModelRole::Assistant, "answer"),
            RuntimeMessage::from("follow-up"),
        ];
        let anchored_run = ContextSnapshot {
            history: &history,
            tools: &[],
            last_step_usage: None,
            runtime_len_at_last_call: 0,
            initial_anchor_valid: true,
            completed_tool_rounds: 0,
        };
        let state = BudgetState::new(0, Some(120_000), 1_500);
        let decision = state.assess(
            ContextReason::BeforeRequest,
            &anchored_run,
            272_000,
            16_384,
            Some(231_200),
            "openai_responses",
            310_000,
            false,
        );
        assert!(decision.anchored);
        assert_eq!(decision.before, 121_500);
        assert!(!decision.summarize);
        assert!(!decision.blocked);

        let zero_state = BudgetState::new(0, Some(0), 0);
        let fallback = zero_state.assess(
            ContextReason::BeforeRequest,
            &anchored_run,
            272_000,
            16_384,
            Some(231_200),
            "openai_responses",
            245_000,
            false,
        );
        assert!(!fallback.anchored);
        assert_eq!(fallback.before, 245_000);
        assert!(fallback.summarize);
    }
}
