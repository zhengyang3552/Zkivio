use super::{
    estimate::*, estimate_request_tokens, media::*, CompactOutcome, HistoryBudget, SummaryOptions,
    SummaryProjection,
};
use crate::agent::{
    history::{import_history, RuntimeBody, RuntimeMessage},
    provider_runtime::{DiscardModelSink, ModelCall, ModelDelivery, ModelRuntime},
    session::{CompactionPlan, PolicyFuture, PolicyProgress},
};
use crate::model::{FinishKind, ModelError, ModelErrorKind, ModelRole, ModelTool};
use serde_json::{json, Value};
pub const PERSISTED_SUMMARY_PREFIX: &str = "Previous conversation summary:";
const SUMMARY_MARKER_PREFIX: &str = "[context summary]";
pub const SUMMARY_OUTPUT_TOKENS: u32 = 16_384;
const KEEP_RECENT_TOKENS: usize = 20_000;
const MAX_SUMMARY_ATTEMPTS: usize = 3;
const MIN_SUMMARY_OUTPUT_TOKENS: usize = 16;
const SUMMARY_PROMPT: &str = include_str!("summary_prompt.txt");

/// OMP-style reserve: proportional headroom on large windows, with a 16K
/// floor unless it would consume a small model's usable context.
pub fn auto_compact_budget(window: usize) -> usize {
    let window = if window == 0 { 200_000 } else { window };
    let proportional = (window.saturating_mul(15) / 100).max(1);
    let reserve = proportional.max(16_384);
    let reserve = if reserve >= window.saturating_sub(proportional) {
        proportional
    } else {
        reserve
    };
    window.saturating_sub(reserve)
}

/// Output room every request keeps below the window. A larger model output cap is
/// fitted per request instead of shrinking the compaction budget (Pi
/// `clampMaxTokensToContext`, OMP `fitOutputTokensToContextWindow`).
pub const MIN_REQUEST_OUTPUT_TOKENS: u32 = 4_096;

/// Largest prompt that still leaves the minimum output room.
pub fn hard_context_limit(window: usize, max_output_tokens: u32) -> usize {
    let window = if window == 0 { 200_000 } else { window };
    let output = if max_output_tokens == 0 {
        MIN_REQUEST_OUTPUT_TOKENS
    } else {
        max_output_tokens.min(MIN_REQUEST_OUTPUT_TOKENS)
    };
    window.saturating_sub(output as usize)
}

/// Automatic compaction threshold. The configured output cap only matters when it
/// would not otherwise fit beside the prompt (small windows).
pub fn request_context_budget(window: usize, max_output_tokens: u32) -> usize {
    auto_compact_budget(window).min(hard_context_limit(window, max_output_tokens))
}

/// Output cap for one request so prompt plus output stays inside the window.
/// `prompt_tokens` should already include tool schemas and estimation margin.
pub fn fit_output_tokens(window: usize, prompt_tokens: usize, max_output_tokens: u32) -> u32 {
    if max_output_tokens == 0 || window == 0 {
        return max_output_tokens;
    }
    let room = window.saturating_sub(prompt_tokens);
    if room >= max_output_tokens as usize {
        return max_output_tokens;
    }
    (room as u32).max(MIN_REQUEST_OUTPUT_TOKENS.min(max_output_tokens))
}

/// Each new user turn may start the retained tail, even after a plain answer.
/// Adjacent user inputs and tool follow-ups stay together.
/// A synthetic previous summary belongs to the history, never to the immutable prefix
/// (replayed summaries are user messages; the system-role check stays defensive).
pub fn group_starts(messages: &[Value]) -> (usize, Vec<usize>) {
    message_groups(messages.iter().enumerate())
}

fn message_groups<'a>(messages: impl Iterator<Item = (usize, &'a Value)>) -> (usize, Vec<usize>) {
    let mut prefix = 0;
    let mut groups = Vec::new();
    let mut after_assistant = false;
    let mut tool_owner = None;
    for (index, message) in messages {
        let role = message["role"].as_str();
        if groups.is_empty()
            && role == Some("system")
            && !message["content"]
                .as_str()
                .unwrap_or("")
                .starts_with(PERSISTED_SUMMARY_PREFIX)
        {
            prefix = index + 1;
            continue;
        }
        let owner = message["_ui_message_id"].as_str();
        // Older desktop sessions bound each tool follow-up to its assistant UI message.
        let tool_follow_up =
            message["_tool_follow_up"] == true || (tool_owner.is_some() && owner == tool_owner);
        let is_turn_input = matches!(role, Some("user" | "developer"));
        if groups.is_empty()
            || role == Some("assistant")
            || (after_assistant && is_turn_input && !tool_follow_up)
        {
            groups.push(index);
        }
        if role == Some("tool") {
            after_assistant = true;
            tool_owner = owner;
        } else if role == Some("assistant") {
            after_assistant = true;
            tool_owner = None;
        } else if role == Some("user") && !tool_follow_up {
            after_assistant = false;
            tool_owner = None;
        } else if !tool_follow_up && role != Some("developer") {
            after_assistant = false;
            tool_owner = None;
        }
    }
    (prefix, groups)
}

pub fn summary_text(raw: &str) -> Option<String> {
    let text = if let Some((_, rest)) = raw.split_once("<summary>") {
        rest.split_once("</summary>")?.0
    } else if let Some((_, rest)) = raw.split_once("</analysis>") {
        rest
    } else if raw.contains("<analysis>") {
        return None;
    } else {
        raw
    };
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_string())
}

const SUMMARY_CONTEXT: &str =
    "This session continues from earlier conversation. The summary covers the earlier history.";
const SUMMARY_RESUME: &str = "Resume the user's unfinished task directly. Do not acknowledge or recap this summary. Preserve the user's instructions and constraints.";

pub fn summary_message(text: &str) -> Value {
    json!({"role":"user", "content":format!(
        "{SUMMARY_MARKER_PREFIX}\n{SUMMARY_CONTEXT}\n\n{text}\n\n{SUMMARY_RESUME}")})
}

/// Only the selected history is data for the summarizer. Never replay a live
/// tool, provider signature, reasoning item or attachment in its model session.
fn summary_transcript(messages: &[Value]) -> String {
    use std::fmt::Write;
    let mut data = String::new();
    for message in messages {
        let role = message["role"].as_str().unwrap_or("message");
        let text = match &message["content"] {
            Value::String(t) => std::borrow::Cow::Borrowed(t.as_str()),
            Value::Array(_) => {
                std::borrow::Cow::Owned(render_multimodal_content(&message["content"]))
            }
            _ => std::borrow::Cow::Borrowed(""),
        };
        let previous = match role {
            "user" => text
                .strip_prefix(SUMMARY_MARKER_PREFIX)
                .and_then(|s| s.trim_start().strip_prefix(SUMMARY_CONTEXT))
                .and_then(|s| s.strip_suffix(SUMMARY_RESUME)),
            "system" => text.strip_prefix(PERSISTED_SUMMARY_PREFIX),
            _ => None,
        };
        if let Some(previous) = previous {
            let _ = writeln!(data, "[previous summary]\n{}", previous.trim());
            continue;
        }
        if role == "tool" {
            let id = message["tool_call_id"].as_str().unwrap_or_default();
            let _ = writeln!(data, "[tool {id}]\n[Tool result]\n{text}");
            continue;
        }
        let _ = writeln!(data, "[{role}]\n{text}");
        for call in message["tool_calls"].as_array().into_iter().flatten() {
            let id = call["id"].as_str().unwrap_or_default();
            let name = call["function"]["name"].as_str().unwrap_or_default();
            let args = call["function"]["arguments"].as_str().unwrap_or_default();
            let _ = writeln!(data, "[Tool call] {name} {args} (id: {id})");
        }
    }
    data
}

/// Reload notices are context, not an activation cache. Carry them across repeated
/// compactions until a complete skill result is preserved in the recent tail.
pub fn skill_reload_reminders(old: &[Value], kept: &[Value], mut budget: usize) -> Vec<Value> {
    fn entries(messages: &[Value]) -> Vec<(String, bool)> {
        let mut calls = std::collections::HashMap::new();
        let mut entries = Vec::new();
        for message in messages {
            if let Some(name) = message["_skill_reload"].as_str() {
                entries.push((name.to_string(), true));
            }
            if let Some(tool_calls) = message["tool_calls"].as_array() {
                for call in tool_calls {
                    if !call["function"]["name"].as_str().is_some_and(|name| {
                        name.eq_ignore_ascii_case("skill")
                            || name.eq_ignore_ascii_case("skill_activate")
                    }) {
                        continue;
                    }
                    let args = call["function"]["arguments"]
                        .as_str()
                        .and_then(|raw| serde_json::from_str::<Value>(raw).ok());
                    if let (Some(id), Some(name)) = (
                        call["id"].as_str(),
                        args.as_ref().and_then(|args| args["name"].as_str()),
                    ) {
                        calls.insert(id.to_string(), name.to_string());
                    }
                }
            }
            if message["role"] != "tool" {
                continue;
            }
            let Some(name) = message["tool_call_id"]
                .as_str()
                .and_then(|id| calls.get(id))
            else {
                continue;
            };
            let Some(content) = message["content"].as_str() else {
                continue;
            };
            if content.starts_with("<skill_content name=") {
                entries.push((
                    name.clone(),
                    content.ends_with("</skill_content>")
                        && !content.contains("[Tool output truncated:"),
                ));
            }
        }
        entries
    }
    let mut covered: std::collections::HashSet<_> = entries(kept)
        .into_iter()
        .filter(|(_, complete_or_notice)| *complete_or_notice)
        .map(|(name, _)| name)
        .collect();
    let mut notices: Vec<_> = entries(old).into_iter().rev().filter(|(name, _)| covered.insert(name.clone()))
        .take(5).filter_map(|(name, _)| {
            let notice = json!({"role":"user", "content":format!(
                "Previously used skill {}: its earlier instructions are no longer preserved in full here. If still needed and allowed by the current skill policy, load it again with the skill tool before continuing its workflow. A summary or earlier activation is not the full skill instructions.",
                serde_json::to_string(&name).unwrap_or_default()), "_skill_reload":name});
            let tokens = estimate_message_tokens(&notice);
            if tokens > budget { return None; }
            budget -= tokens;
            Some(notice)
        }).collect();
    notices.reverse();
    notices
}

/// Keep whole recent assistant/tool groups, not an arbitrary message count.
/// The newest group always survives, even when it alone exceeds the budget.
pub fn initial_kept_groups(messages: &[Value], groups: &[usize], budget: usize) -> usize {
    kept_groups(messages, groups, budget, estimate_messages_tokens)
}

fn kept_groups(
    messages: &[Value],
    groups: &[usize],
    budget: usize,
    estimate: impl Fn(&[Value]) -> usize,
) -> usize {
    let mut kept = 0;
    let mut tokens = 0usize;
    let mut end = messages.len();
    for &start in groups.iter().rev() {
        let group_tokens = estimate(&messages[start..end]);
        if kept > 0 && tokens.saturating_add(group_tokens) > budget {
            break;
        }
        tokens = tokens.saturating_add(group_tokens);
        kept += 1;
        end = start;
    }
    kept
}

/// Whether automatic compaction has anything to summarize.
pub fn has_compactable_history(messages: &[RuntimeMessage]) -> bool {
    let mut body = messages.iter().skip_while(|message| {
        matches!(&message.body, RuntimeBody::System(text) if !text.starts_with(PERSISTED_SUMMARY_PREFIX))
    });
    let mut previous = body.next().and_then(RuntimeMessage::role);
    for message in body {
        let role = message.role();
        if role == Some(ModelRole::Assistant)
            || (matches!(
                previous,
                Some(ModelRole::Tool | ModelRole::Assistant | ModelRole::Developer)
            ) && matches!(role, Some(ModelRole::User | ModelRole::Developer)))
        {
            return true;
        }
        previous = role;
    }
    false
}

pub async fn summarize_history(
    runtime: &dyn ModelRuntime,
    options: &SummaryOptions,
    history: &[RuntimeMessage],
    _tools: &[ModelTool],
    cancel: Option<PolicyFuture<'_, ()>>,
    host: Option<&dyn PolicyProgress>,
    projection: Option<&dyn SummaryProjection>,
) -> CompactOutcome {
    match summarize_history_with_budget(runtime, options, history, cancel, host, projection, None)
        .await
    {
        Ok(Some((plan, text))) => CompactOutcome::Compacted(plan, text),
        Ok(None) => CompactOutcome::Skipped,
        Err(error) if error.is_cancelled() => CompactOutcome::Cancelled,
        Err(_) => CompactOutcome::Failed,
    }
}

/// The retained context must fit the main request. The summary model's window
/// independently limits each generation batch. The caller has reserved tool schemas.
pub async fn summarize_history_with_budget(
    runtime: &dyn ModelRuntime,
    options: &SummaryOptions,
    history: &[RuntimeMessage],
    mut cancel: Option<PolicyFuture<'_, ()>>,
    host: Option<&dyn PolicyProgress>,
    projection: Option<&dyn SummaryProjection>,
    history_budget: Option<HistoryBudget<'_>>,
) -> super::SummaryResult {
    let mut messages = Vec::new();
    let mut offsets = vec![0];
    for message in history {
        messages.extend(message.to_legacy());
        offsets.push(messages.len());
    }
    let messages = &messages;
    let model = &options.model;
    let automatic = options.automatic;
    let max_output = options.options.max_tokens;
    let estimator = |messages: &[Value]| {
        projection.map_or_else(
            || estimate_request_tokens(messages, model),
            |p| p.estimate_request_tokens(messages, model),
        )
    };
    // A single runtime entry can project to multiple wire messages (parallel tool results).
    // Pick cuts in runtime-entry coordinates; only token accounting uses the expanded sequence.
    let (mut runtime_prefix, runtime_groups) = message_groups(
        offsets
            .windows(2)
            .enumerate()
            .filter_map(|(index, span)| (span[0] < span[1]).then(|| (index, &messages[span[0]]))),
    );
    let mut prefix = offsets[runtime_prefix];
    let groups: Vec<_> = runtime_groups.iter().map(|index| offsets[*index]).collect();
    let group_end = |kept: usize| {
        if kept == 0 {
            messages.len()
        } else {
            groups[groups.len() - kept]
        }
    };
    if groups.is_empty() {
        return Ok(None);
    }
    let window = options.window;
    let budget = request_context_budget(window, max_output);
    let reserve = (if window == 0 { 200_000 } else { window }).saturating_sub(budget);
    let max_output = (if max_output == 0 {
        SUMMARY_OUTPUT_TOKENS
    } else {
        max_output
    })
    .min(SUMMARY_OUTPUT_TOKENS)
    .min((reserve.saturating_mul(4) / 5).max(1) as u32);
    let main = history_budget.unwrap_or(HistoryBudget {
        request: budget,
        limit: usize::MAX,
        estimate: &estimator,
    });
    let estimate = main.estimate;
    let prefix_tokens = estimate(&messages[..prefix]);
    let mut available = main.limit.saturating_sub(prefix_tokens);
    let request_room = main.request.saturating_sub(prefix_tokens);
    let summary_overhead = estimate_message_tokens(&summary_message(""));
    let recent_budget = KEEP_RECENT_TOKENS
        .min(request_room / 2)
        .min(available.saturating_sub(summary_overhead + MIN_SUMMARY_OUTPUT_TOKENS));
    let mut initial_kept = kept_groups(messages, &groups, recent_budget, estimate);
    if automatic && estimate(&messages[prefix..group_end(initial_kept)]) <= summary_overhead + 1 {
        // A gateway can reject an input even when its local estimate fits the
        // normal retention target. Leave a meaningful prefix for the summary.
        let reduced = estimate(&messages[prefix..]) / 2;
        initial_kept = kept_groups(messages, &groups, reduced.min(recent_budget), estimate);
    }
    let mut runtime_end = runtime_groups[runtime_groups.len() - initial_kept];
    // A completed tool round, or a final answer after switching to a smaller
    // model, can exceed the whole window. Keep pending input, including tool
    // follow-ups (e.g. images the main model has not yet seen).
    if initial_kept == 1 {
        let last = &messages[group_end(1)..];
        let tool_round = last.iter().any(|m| m["role"] == "tool");
        let last_tokens = estimate(last);
        let too_large =
            last_tokens.saturating_add(summary_overhead + MIN_SUMMARY_OUTPUT_TOKENS) > available;
        // A relay can reject one large tool result even below our local 20k
        // target. Summarizing just its short question cannot free any space.
        let preceding = &messages[prefix..group_end(1)];
        let input_tokens = estimate(preceding);
        let keep_task = automatic
            && tool_round
            && input_tokens <= recent_budget
            && input_tokens < last_tokens
            && preceding.iter().all(|m| m["role"] == "user");
        if last[0]["role"] == "assistant"
            && ((too_large && (!automatic || tool_round)) || keep_task)
        {
            if keep_task {
                // Preserve the exact task alongside the summary of the completed work.
                runtime_prefix = runtime_end;
                prefix = offsets[runtime_prefix];
                available = main.limit.saturating_sub(estimate(&messages[..prefix]));
            }
            let follow_ups = history[runtime_end..]
                .iter()
                .rev()
                .take_while(|message| {
                    matches!(message.role(), Some(ModelRole::User | ModelRole::Developer))
                })
                .count();
            runtime_end = history.len() - follow_ups;
        }
    }
    if runtime_end <= runtime_prefix {
        return Ok(None);
    }
    let end = offsets[runtime_end];
    let source_tokens = estimate(&messages[prefix..end]);
    let kept = &messages[end..];
    let summary_room = available.saturating_sub(estimate(kept));
    // Automatic candidates must fit the post-compaction target. If the
    // immutable tail leaves no space, even an empty summary cannot pass.
    if automatic && summary_room.saturating_sub(summary_overhead) < MIN_SUMMARY_OUTPUT_TOKENS {
        return Ok(None);
    }
    let max_output = if summary_room > summary_overhead {
        (max_output as usize).min(summary_room - summary_overhead) as u32
    } else {
        max_output
    };
    let summary_target = source_tokens.saturating_sub(summary_overhead + 1);
    if summary_target == 0 {
        return Ok(None);
    }
    let no_reduction = if automatic {
        Err(ModelError::with_kind(String::new(), ModelErrorKind::Other))
    } else {
        Ok(None)
    };
    let mut instructions = SUMMARY_PROMPT.to_owned();
    if summary_target < max_output as usize {
        instructions.push_str(&format!("\nAim for at most {summary_target} tokens of summary text, including headings. Use a short paragraph or bullets when the history is brief."));
    }
    if kept.first().is_some_and(|m| m["role"] == "assistant") {
        instructions.push_str("\nThe retained conversation starts partway through a turn. Include the original user request, work already completed and the next pending step for that turn.");
    }
    let transcript = summary_transcript(&messages[prefix..end]);
    let mut failures = 0;
    let mut overflow_attempts = 0;
    let mut covered = 0;
    let mut carried_summary = String::new();
    let mut batch_budget = budget;
    let mut fold_restarts = 0;
    let mut fold_output_ceiling = max_output;
    for _ in 0..64 {
        let make_request = |end: usize, prior: &str| {
            vec![
                json!({"role":"system", "content": instructions}),
                json!({"role":"user", "content":format!(
                    "Update the handoff from this historical data. Preserve prior decisions and unfinished work. A fragment can continue a prior message.\nPrevious summary:\n{prior}\nConversation fragment:\n{}",
                    &transcript[covered..end]
                )}),
            ]
        };
        let text = &transcript;
        let mut batch_end = text.len();
        let mut request_max_output = max_output;
        let mut carry_capacity = usize::MAX;
        // A single call needs no space for a rolling summary on the next batch.
        // After a gateway rejection, every accepted byte still participates exactly once.
        let single = if covered == 0 && batch_budget == budget {
            let full = make_request(batch_end, "");
            if estimator(&full) <= batch_budget {
                Some(full)
            } else {
                batch_budget = batch_budget.saturating_mul(3) / 4;
                None
            }
        } else {
            None
        };
        let request = if let Some(full) = single {
            full
        } else {
            let fixed_input = estimator(&make_request(covered, ""));
            carry_capacity = batch_budget.saturating_sub(fixed_input) / 2;
            if carry_capacity == 0 {
                return Err(ModelError::with_kind(
                    String::new(),
                    ModelErrorKind::ContextOverflow,
                ));
            }
            if estimate_tokens(&carried_summary) > carry_capacity {
                // A gateway may shrink the allowance after earlier batches.
                // Reprocess from the original source with a smaller output cap;
                // never truncate the carry or commit partial coverage.
                if fold_restarts >= MAX_SUMMARY_ATTEMPTS {
                    return Err(ModelError::with_kind(
                        String::new(),
                        ModelErrorKind::ContextOverflow,
                    ));
                }
                fold_restarts += 1;
                fold_output_ceiling = fold_output_ceiling.min(carry_capacity as u32) / 2;
                if fold_output_ceiling == 0 {
                    return Err(ModelError::with_kind(
                        String::new(),
                        ModelErrorKind::ContextOverflow,
                    ));
                }
                covered = 0;
                carried_summary.clear();
                continue;
            }
            request_max_output = fold_output_ceiling.min(carry_capacity as u32);
            let mut low = covered;
            let mut high = text.len();
            while low < high {
                let mut mid = low + (high - low).div_ceil(2);
                while !text.is_char_boundary(mid) {
                    mid += 1;
                }
                if estimator(&make_request(mid, &carried_summary)) <= batch_budget {
                    low = mid;
                } else {
                    high = mid - 1;
                    while !text.is_char_boundary(high) {
                        high -= 1;
                    }
                }
            }
            if low == covered {
                return Err(ModelError::with_kind(
                    String::new(),
                    ModelErrorKind::ContextOverflow,
                ));
            }
            batch_end = if low < text.len() {
                text[covered..low]
                    .rfind("\n[")
                    .map(|offset| covered + offset + 1)
                    // A log line such as "[INFO]" or the tool header can be
                    // near the beginning. Never spend a batch on that alone.
                    .filter(|boundary| *boundary - covered >= (low - covered).div_ceil(2))
                    .unwrap_or(low)
            } else {
                low
            };
            make_request(batch_end, &carried_summary)
        };
        let sent_input_tokens = estimator(&request);
        let mut generate_options = options.options.clone();
        // Responses does not accept a sub-16 token output cap.
        if (request_max_output as usize) < MIN_SUMMARY_OUTPUT_TOKENS {
            return Err(ModelError::with_kind(
                String::new(),
                ModelErrorKind::ContextOverflow,
            ));
        }
        generate_options.max_tokens = request_max_output;
        generate_options.temperature = None;
        if let Some(extra) = generate_options.provider_options.as_object_mut() {
            for sampling_key in ["temperature", "top_p", "top_k"] {
                extra.remove(sampling_key);
            }
        }
        generate_options.tool_choice = crate::model::ToolChoice::None;
        generate_options.builtin_web_search = false;
        let call = ModelCall {
            provider_id: options.provider_id.clone(),
            model: model.clone(),
            capabilities: options.capabilities.clone(),
            history: import_history(request),
            tools: Vec::new(),
            options: generate_options,
            metadata: options.metadata.clone(),
            delivery: ModelDelivery::Collected,
        };
        let mut sink = DiscardModelSink;
        let call = runtime.generate(call, &mut sink);
        let result = if let Some(ref mut cancellation) = cancel {
            tokio::select! {
                result = call => result,
                _ = cancellation.as_mut() => return Err(ModelError::with_kind(String::new(), ModelErrorKind::Cancelled)),
            }
        } else {
            call.await
        };
        let error = match result {
            Ok(output) => {
                if output.cancelled {
                    return Err(ModelError::with_kind(
                        String::new(),
                        ModelErrorKind::Cancelled,
                    ));
                }
                let reason = output.finish_reason.as_ref();
                let finish = reason.map(|reason| reason.kind);
                let raw = output.text.trim();
                // Some Chat Completions relays use a bare `length` for input overflow.
                // A Responses `max_output_tokens` stop already identifies output truncation.
                let empty_length = raw.is_empty()
                    && reason.is_some_and(|reason| {
                        reason.kind == FinishKind::Length
                            && reason.raw == "length"
                            && reason.detail.is_none()
                    });
                if finish == Some(FinishKind::ContextOverflow) || empty_length {
                    ModelError::with_kind(String::new(), ModelErrorKind::ContextOverflow)
                } else if matches!(
                    finish,
                    Some(
                        FinishKind::Length
                            | FinishKind::Cancelled
                            | FinishKind::ContentFilter
                            | FinishKind::ToolCalls
                            | FinishKind::PauseTurn
                    )
                ) || !output.tool_calls.is_empty()
                {
                    return Err(ModelError::with_kind(
                        String::new(),
                        match finish {
                            Some(FinishKind::Length) => ModelErrorKind::OutputTruncated,
                            Some(FinishKind::Cancelled) => ModelErrorKind::Cancelled,
                            Some(FinishKind::ContentFilter) => ModelErrorKind::ContentModeration,
                            _ => ModelErrorKind::InvalidRequest,
                        },
                    ));
                } else if let Some(text) = summary_text(raw) {
                    if batch_end < transcript.len() {
                        if estimate_tokens(&text) > carry_capacity {
                            // Provider tokenization can differ from our local
                            // estimate even on a complete normal-stop response.
                            if fold_restarts >= MAX_SUMMARY_ATTEMPTS {
                                return Err(ModelError::with_kind(
                                    String::new(),
                                    ModelErrorKind::ContextOverflow,
                                ));
                            }
                            fold_restarts += 1;
                            fold_output_ceiling = request_max_output / 2;
                            if fold_output_ceiling == 0 {
                                return Err(ModelError::with_kind(
                                    String::new(),
                                    ModelErrorKind::ContextOverflow,
                                ));
                            }
                            covered = 0;
                            carried_summary.clear();
                            continue;
                        }
                        carried_summary = text;
                        covered = batch_end;
                        overflow_attempts = 0;
                        failures = 0;
                        continue;
                    }
                    let summary = summary_message(&text);
                    let summary_tokens = estimate(std::slice::from_ref(&summary));
                    if summary_tokens >= source_tokens {
                        return no_reduction;
                    }
                    let reminder_budget = 2_000usize
                        .min((source_tokens - summary_tokens) / 4)
                        .min(summary_room.saturating_sub(summary_tokens));
                    let skill_notices =
                        skill_reload_reminders(&messages[prefix..end], kept, reminder_budget);
                    let mut handoff = RuntimeMessage::from_legacy(summary).unwrap();
                    handoff
                        .source
                        .insert("_compaction_summary".into(), true.into());
                    let mut replacement = vec![handoff];
                    if let Some(p) = projection {
                        replacement.extend(import_history(
                            p.supplemental(
                                &messages[prefix..end],
                                kept,
                                reminder_budget
                                    .saturating_sub(estimate_messages_tokens(&skill_notices)),
                            ),
                        ));
                    }
                    replacement.extend(import_history(skill_notices));
                    let replacement_tokens =
                        estimate(&crate::agent::history::export_history(&replacement));
                    if replacement_tokens >= source_tokens {
                        return no_reduction;
                    }
                    return Ok(Some((
                        CompactionPlan {
                            covered: runtime_prefix..runtime_end,
                            replacement,
                        },
                        text,
                    )));
                } else {
                    ModelError::with_kind(String::new(), ModelErrorKind::EmptyResponse)
                }
            }
            Err(error) => error,
        };
        match error.kind {
            ModelErrorKind::ContextOverflow => {
                overflow_attempts += 1;
                if overflow_attempts >= MAX_SUMMARY_ATTEMPTS {
                    return Err(error);
                }
                batch_budget = batch_budget.min(sent_input_tokens) / 2;
            }
            ModelErrorKind::EmptyResponse if automatic => {
                failures += 1;
                if failures >= MAX_SUMMARY_ATTEMPTS {
                    return Err(error);
                }
            }
            _ => return Err(error),
        }
        if let Some(host) = host {
            host.compaction("retrying", Some("agent_loop"), None);
        }
    }
    Err(ModelError::with_kind(
        String::new(),
        ModelErrorKind::ContextOverflow,
    ))
}

/// Bound image bytes like a normal turn and drop images for a model known to lack vision.
pub fn project_summary_media(messages: &mut [Value], supports_vision: Option<bool>) {
    prune_image_parts(messages, IMAGE_BYTES_BUDGET);
    if supports_vision == Some(false) {
        strip_media_parts(messages);
    }
}

fn strip_media_parts(messages: &mut [Value]) {
    for message in messages {
        if message["content"].is_array() {
            message["content"] = json!(render_multimodal_content(&message["content"]));
        }
    }
}

/// Some providers reject tool-call history in a request without tool definitions, so
/// such a summary request carries the calls and their results as plain text.
pub fn tool_history_as_text(messages: &mut [Value]) {
    for message in messages.iter_mut() {
        let content = match &message["content"] {
            Value::String(text) => text.clone(),
            Value::Null => String::new(),
            other => render_multimodal_content(other),
        };
        if message["role"] == "tool" {
            *message = json!({"role":"user", "content": format!("[Tool result]\n{content}")});
            continue;
        }
        let calls = message["tool_calls"]
            .as_array()
            .filter(|calls| !calls.is_empty())
            .map(|calls| {
                calls
                    .iter()
                    .map(|call| {
                        format!(
                            "[Tool call] {} {}",
                            call["function"]["name"].as_str().unwrap_or_default(),
                            call["function"]["arguments"].as_str().unwrap_or_default()
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            });
        if let Some(calls) = calls {
            let text = if content.trim().is_empty() {
                calls
            } else {
                format!("{content}\n{calls}")
            };
            *message = json!({"role":"assistant", "content": text});
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn large_output_cap_does_not_halve_the_compaction_budget() {
        // qwen3.8-flash-next: 262144 window, 131072 output cap. The old budget fired at 131072.
        let budget = request_context_budget(262_144, 131_072);
        assert_eq!(budget, auto_compact_budget(262_144));
        assert!(budget > 220_000, "{budget}");
        // The request then fits its output beside the prompt instead.
        assert_eq!(fit_output_tokens(262_144, 200_000, 131_072), 62_144);
        assert_eq!(fit_output_tokens(262_144, 100_000, 131_072), 131_072);
        assert_eq!(
            fit_output_tokens(262_144, 261_000, 131_072),
            MIN_REQUEST_OUTPUT_TOKENS
        );
        assert_eq!(fit_output_tokens(262_144, 261_000, 0), 0);
    }

    #[test]
    fn small_windows_still_reserve_their_output() {
        assert!(request_context_budget(8_000, 4_096) + 4_096 <= 8_000);
        assert!(hard_context_limit(32_000, 16_384) <= 32_000 - MIN_REQUEST_OUTPUT_TOKENS as usize);
        assert_eq!(hard_context_limit(32_000, 1_000), 31_000);
    }
    use crate::agent::provider_runtime::{ModelOutputSink, ProviderFuture};
    use crate::model::{GenerateOutput, MessagePart, ModelError, ModelMessage};

    struct Summary;
    impl ModelRuntime for Summary {
        fn generate<'a>(
            &'a self,
            _call: ModelCall,
            _sink: &'a mut dyn ModelOutputSink,
        ) -> ProviderFuture<'a, Result<GenerateOutput, ModelError>> {
            Box::pin(async { Ok(GenerateOutput::text("covered history".into(), None)) })
        }
    }
    struct CancelledSummary;
    impl ModelRuntime for CancelledSummary {
        fn generate<'a>(
            &'a self,
            _call: ModelCall,
            _sink: &'a mut dyn ModelOutputSink,
        ) -> ProviderFuture<'a, Result<GenerateOutput, ModelError>> {
            Box::pin(async {
                let mut output = GenerateOutput::text("partial summary".into(), None);
                output.cancelled = true;
                Ok(output)
            })
        }
    }

    #[tokio::test]
    async fn summary_request_is_an_isolated_update_without_any_replay_or_live_tools() {
        struct Inspect;
        impl ModelRuntime for Inspect {
            fn generate<'a>(
                &'a self,
                call: ModelCall,
                _sink: &'a mut dyn ModelOutputSink,
            ) -> ProviderFuture<'a, Result<GenerateOutput, ModelError>> {
                assert_eq!(call.history.len(), 2);
                assert!(matches!(call.history[0].body, RuntimeBody::System(_)));
                assert_eq!(call.history[1].role(), Some(ModelRole::User));
                assert!(call.tools.is_empty());
                assert_eq!(call.options.tool_choice, crate::model::ToolChoice::None);
                assert!(!call.options.builtin_web_search);
                let data = call.history[1].text_content();
                assert!(data.contains("previous summary"));
                assert!(data.contains("keep port 7421"));
                assert!(data.contains("older observation"));
                assert!(!data.contains("Resume the user's unfinished task"));
                let wire = serde_json::to_string(&call.history).unwrap();
                for forbidden in ["HIDDEN", "ACTIVE_TASK", "PROJECT_RULES"] {
                    assert!(!wire.contains(forbidden));
                }
                Box::pin(async { Ok(GenerateOutput::text("updated summary".into(), None)) })
            }
        }
        let history = import_history(vec![
            json!({"role":"system","content":"PROJECT_RULES"}),
            summary_message("keep port 7421"),
            json!({"role":"user","content":[{"type":"image_url","image_url":{"url":"data:image/png;base64,HIDDEN"}}]}),
            json!({"role":"assistant","content":"older observation ".repeat(1300),
                "reasoning_content":"HIDDEN","reasoning_items":[{"type":"reasoning","encrypted_content":"HIDDEN"}]}),
            json!({"role":"user","content":"ACTIVE_TASK"}),
        ]);
        let mut options = SummaryOptions::new("provider", "model", 200_000);
        options.options.builtin_web_search = true;
        assert!(matches!(
            summarize_history(&Inspect, &options, &history, &[], None, None, None).await,
            CompactOutcome::Compacted(..)
        ));
    }

    #[tokio::test]
    async fn large_previous_answer_does_not_pin_the_current_question() {
        let question = RuntimeMessage::from("只检查第二项，别改文件。");
        let history = vec![
            RuntimeMessage::from("old task"),
            RuntimeMessage::text(ModelRole::Assistant, "log ".repeat(25_000)),
            question.clone(),
        ];
        for automatic in [true, false] {
            let mut options = SummaryOptions::new("provider", "model", 200_000);
            options.automatic = automatic;
            let CompactOutcome::Compacted(plan, _) =
                summarize_history(&Summary, &options, &history, &[], None, None, None).await
            else {
                panic!("a completed answer can be summarized independently of the new question");
            };
            assert_eq!(plan.covered, 0..2);
            assert_eq!(history[plan.covered.end], question);
        }
    }

    #[tokio::test]
    async fn triggered_compaction_can_shrink_history_below_the_default_tail() {
        // A gateway or a smaller main model can run out of space far below 20k.
        let history = vec![
            RuntimeMessage::from("earlier request"),
            RuntimeMessage::text(ModelRole::Assistant, "log ".repeat(5_000)),
            RuntimeMessage::from("current question"),
        ];
        let options = SummaryOptions::new("provider", "large-summary-model", 200_000);
        let CompactOutcome::Compacted(plan, _) =
            summarize_history(&Summary, &options, &history, &[], None, None, None).await
        else {
            panic!("an actual overflow must not keep every message");
        };
        assert_eq!(plan.covered, 0..2);
    }

    #[tokio::test]
    async fn manual_compaction_after_a_model_switch_can_cover_an_oversized_final_answer() {
        let mut options = SummaryOptions::new("provider", "large-summary-model", 200_000);
        options.automatic = false;
        let history = vec![
            RuntimeMessage::from("old question"),
            RuntimeMessage::text(ModelRole::Assistant, "old answer ".repeat(5_000)),
        ];
        let Ok(Some((plan, _))) = summarize_history_with_budget(
            &Summary,
            &options,
            &history,
            None,
            None,
            None,
            Some(HistoryBudget::new(6000, 6000, 0, &estimate_messages_tokens)),
        )
        .await
        else {
            panic!("the last completed answer alone exceeds the new model's window");
        };
        assert_eq!(plan.covered, 0..2);
    }

    #[tokio::test]
    async fn large_tool_log_uses_each_batch_and_covers_every_character() {
        use std::sync::Mutex;

        #[derive(Default)]
        struct Batches(Mutex<Vec<usize>>);
        impl ModelRuntime for Batches {
            fn generate<'a>(
                &'a self,
                call: ModelCall,
                _sink: &'a mut dyn ModelOutputSink,
            ) -> ProviderFuture<'a, Result<GenerateOutput, ModelError>> {
                let text = call.history.last().unwrap().text_content();
                self.0.lock().unwrap().push(text.matches('界').count());
                Box::pin(async { Ok(GenerateOutput::text("progress ".repeat(85), None)) })
            }
        }
        let mut messages = vec![json!({"role":"user","content":"read all 32 logs"})];
        for i in 0..32 {
            messages.push(json!({"role":"assistant","tool_calls":[{
                "id":i.to_string(), "type":"function", "function":{"name":"read","arguments":"{}"}
            }]}));
            messages.push(
                json!({"role":"tool","tool_call_id":i.to_string(),"content":"界".repeat(3000)}),
            );
        }
        messages.push(json!({"role":"user","content":"what failed?"}));
        let history = import_history(messages);
        let batches = Batches::default();
        let options = SummaryOptions::new("provider", "model", 8192);
        let result = summarize_history_with_budget(
            &batches,
            &options,
            &history,
            None,
            None,
            None,
            Some(HistoryBudget::new(4096, 4096, 0, &estimate_messages_tokens)),
        )
        .await;
        let counts = batches.0.into_inner().unwrap();
        assert!(
            counts[0] > 1000,
            "first batch should carry log data: {counts:?}"
        );
        let (plan, _) = result.unwrap().unwrap();
        assert_eq!(plan.covered, 0..history.len() - 1);
        assert_eq!(counts.iter().sum::<usize>(), 32 * 3000);
        assert!(counts.len() < 64);
    }

    #[tokio::test]
    async fn rejected_tool_round_below_local_retention_target_keeps_the_task() {
        let mut history = crate::agent::SessionHistory::from(import_history(vec![
            json!({"role":"system","content":"rules"}),
            json!({"role":"user","content":"diagnose the failure"}),
            json!({"role":"user","content":"workspace metadata ".repeat(120),"_host_context":true}),
            json!({"role":"assistant","tool_calls":[
                {"id":"a","type":"function","function":{"name":"read","arguments":"{}"}}
            ]}),
            json!({"role":"tool","tool_call_id":"a","content":"log ".repeat(12_000)}),
        ]));
        let options = SummaryOptions::new("provider", "model", 200_000);
        let (plan, _) = summarize_history_with_budget(
            &Summary,
            &options,
            history.context(),
            None,
            None,
            None,
            Some(HistoryBudget::new(
                160_000,
                160_000,
                0,
                &estimate_messages_tokens,
            )),
        )
        .await
        .unwrap()
        .expect("a short question alone cannot shrink, summarize the completed tool round");
        assert_eq!(plan.covered, 3..5);
        history.compact(plan).unwrap();
        assert_eq!(history.context()[1].text_content(), "diagnose the failure");
        assert!(history
            .context()
            .last()
            .unwrap()
            .text_content()
            .contains("covered history"));
    }

    #[tokio::test]
    async fn oversized_final_tool_batch_is_summarized_as_a_unit_when_it_cannot_fit() {
        let mut history = crate::agent::SessionHistory::from(import_history(vec![
            json!({"role":"system","content":"rules"}),
            json!({"role":"user","content":"check logs"}),
            json!({"role":"assistant","tool_calls":[
                {"id":"a","type":"function","function":{"name":"read","arguments":"{}"}},
                {"id":"b","type":"function","function":{"name":"read","arguments":"{}"}}
            ]}),
            json!({"role":"tool","tool_call_id":"a","content":"log ".repeat(9_000)}),
            json!({"role":"tool","tool_call_id":"b","content":"end of logs"}),
        ]));
        let original = history.entries().to_vec();
        let options = SummaryOptions::new("provider", "model", 200_000);
        let Ok(Some((plan, _))) = summarize_history_with_budget(
            &Summary,
            &options,
            history.context(),
            None,
            None,
            None,
            Some(HistoryBudget::new(6000, 6000, 0, &estimate_messages_tokens)),
        )
        .await
        else {
            panic!("a tool batch larger than the main window must not block recovery");
        };
        assert_eq!(plan.covered, 2..5);
        history.compact(plan).unwrap();
        let restored = history.snapshot().unwrap().into_history();
        assert_eq!(&restored.entries()[..original.len()], &original);
        assert_eq!(restored.context().len(), 3);
        assert_eq!(restored.context()[1].text_content(), "check logs");
        assert!(restored.context()[2]
            .text_content()
            .contains("covered history"));
    }

    #[tokio::test]
    async fn oversized_tool_output_retains_the_unseen_image_after_its_result() {
        let mut history = crate::agent::SessionHistory::from(import_history(vec![
            json!({"role":"user","content":"Describe the chart"}),
            json!({"role":"assistant","tool_calls":[
                {"id":"chart","type":"function","function":{"name":"read","arguments":"{}"}}
            ]}),
            json!({"role":"tool","tool_call_id":"chart","content":"report ".repeat(9_000)}),
            json!({"role":"user","_tool_follow_up":true,"content":[
                {"type":"image_url","image_url":{"url":"file:///chart.png"}}
            ]}),
        ]));
        let image = history.context()[3].clone();
        let options = SummaryOptions::new("provider", "model", 200_000);
        let (plan, _) = summarize_history_with_budget(
            &Summary,
            &options,
            history.context(),
            None,
            None,
            None,
            Some(HistoryBudget::new(6000, 6000, 0, &estimate_messages_tokens)),
        )
        .await
        .unwrap()
        .expect("the tool call and its result can be summarized");
        assert_eq!(plan.covered, 1..3);
        history.compact(plan).unwrap();
        assert_eq!(history.context().last(), Some(&image));
    }

    #[tokio::test]
    async fn historical_images_count_towards_the_cut_and_savings() {
        let images: Vec<_> = (0..40)
            .map(|i| {
                json!({
                    "type":"image_url", "image_url":{"url":format!("https://example.org/{i}.png")}
                })
            })
            .collect();
        let history = import_history(vec![
            json!({"role":"user","content":images}),
            json!({"role":"assistant","content":"image observations"}),
            json!({"role":"user","content":"latest question"}),
        ]);
        let mut options = SummaryOptions::new("provider", "model", 16_000);
        options.options.max_tokens = 1024;
        let CompactOutcome::Compacted(plan, _) =
            summarize_history(&Summary, &options, &history, &[], None, None, None).await
        else {
            panic!("old image-heavy input must be eligible even with little text");
        };
        assert_eq!(plan.covered, 0..1);
    }

    #[tokio::test]
    async fn summary_batches_do_not_depend_on_the_main_models_system_prompt_fitting() {
        let history = vec![
            RuntimeMessage::system("project instructions ".repeat(3_000)),
            RuntimeMessage::from("old ".repeat(20_000)),
            RuntimeMessage::text(ModelRole::Assistant, "recent"),
        ];
        let mut options = SummaryOptions::new("provider", "small-summary-model", 8192);
        options.options.max_tokens = 1024;
        let CompactOutcome::Compacted(plan, _) =
            summarize_history(&Summary, &options, &history, &[], None, None, None).await
        else {
            panic!("the immutable system prompt is never part of what needs summarizing");
        };
        assert_eq!(plan.covered, 1..2);
    }
    #[tokio::test]
    async fn manual_compaction_skips_when_the_old_prefix_is_smaller_than_a_summary() {
        let history = vec![
            RuntimeMessage::from("Use port 7421."),
            RuntimeMessage::text(
                ModelRole::Assistant,
                "Recent diagnostic record. ".repeat(7500),
            ),
        ];
        let mut options = SummaryOptions::new("provider", "model", 500_000);
        options.automatic = false;

        let outcome = summarize_history(&Summary, &options, &history, &[], None, None, None).await;

        assert!(matches!(outcome, CompactOutcome::Skipped));
    }
    #[tokio::test]
    async fn cancelled_output_is_never_installed_without_a_finish_reason() {
        let history = vec![
            RuntimeMessage::from("old ".repeat(40_000)),
            RuntimeMessage::text(ModelRole::Assistant, "recent"),
        ];
        let options = SummaryOptions::new("provider", "model", 200_000);
        assert!(matches!(
            summarize_history(&CancelledSummary, &options, &history, &[], None, None, None).await,
            CompactOutcome::Cancelled
        ));
    }
    #[tokio::test]
    async fn nonfinal_summary_stop_does_not_commit_or_retry_as_input_overflow() {
        use crate::model::FinishReason;
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct TerminalSummary {
            finish: FinishReason,
            text: &'static str,
            attempts: AtomicUsize,
        }
        impl ModelRuntime for TerminalSummary {
            fn generate<'a>(
                &'a self,
                _call: ModelCall,
                _sink: &'a mut dyn ModelOutputSink,
            ) -> ProviderFuture<'a, Result<GenerateOutput, ModelError>> {
                self.attempts.fetch_add(1, Ordering::Relaxed);
                Box::pin(async {
                    let mut output = GenerateOutput::text(self.text.into(), None);
                    output.finish_reason = Some(self.finish.clone());
                    Ok(output)
                })
            }
        }

        let history = vec![
            RuntimeMessage::from("old ".repeat(40_000)),
            RuntimeMessage::text(ModelRole::Assistant, "recent"),
        ];
        let mut options = SummaryOptions::new("provider", "model", 500_000);
        options.automatic = false;
        let mut output_limit = FinishReason::new(FinishKind::Length, "incomplete");
        output_limit.detail = Some("max_output_tokens".into());
        for (finish, text) in [
            (output_limit, ""),
            (FinishReason::from_openai("tool_calls"), "partial summary"),
            (FinishReason::from_openai("pause_turn"), "partial summary"),
        ] {
            let model = TerminalSummary {
                finish,
                text,
                attempts: AtomicUsize::new(0),
            };
            let result = summarize_history(&model, &options, &history, &[], None, None, None).await;
            assert!(
                matches!(result, CompactOutcome::Failed),
                "{:?}",
                model.finish
            );
            assert_eq!(
                model.attempts.load(Ordering::Relaxed),
                1,
                "{:?}",
                model.finish
            );
        }
    }

    #[tokio::test]
    async fn projected_range_uses_runtime_entries_when_one_tool_message_expands() {
        let mut history = import_history(vec![
            json!({"role":"system","content":"rules"}),
            json!({"role":"user","content":"old task ".repeat(4000)}),
            json!({"role":"assistant","tool_calls":[
                {"id":"a","type":"function","function":{"name":"read","arguments":"{}"}},
                {"id":"b","type":"function","function":{"name":"read","arguments":"{}"}}
            ]}),
        ]);
        history.push(RuntimeMessage::model(ModelMessage {
            role: ModelRole::Tool,
            content: ["a", "b"]
                .into_iter()
                .map(|id| MessagePart::ToolResult {
                    tool_call_id: id.into(),
                    content: "old result ".repeat(800),
                    is_error: false,
                    artifacts: Vec::new(),
                })
                .collect(),
        }));
        history.push(RuntimeMessage::from_legacy(json!({
            "role":"user", "_tool_follow_up":true, "content":"auxiliary image report from the tool"
        })).unwrap());
        let retained = RuntimeMessage::from_legacy(json!({"role":"user",
            "content":[{"type":"image_url","image_url":{"url":"file:///attachment.png"}}]
        }))
        .unwrap();
        history.push(retained.clone());
        let correction = RuntimeMessage::from("Also mention which one changed.");
        history.push(correction.clone());
        assert_eq!(history[3].to_legacy().len(), 2);
        let mut options = SummaryOptions::new("summary-provider", "model", 8000);
        options.options.max_tokens = 1024;
        let CompactOutcome::Compacted(plan, _) =
            summarize_history(&Summary, &options, &history, &[], None, None, None).await
        else {
            panic!("summary should fit")
        };
        assert_eq!(plan.covered, 1..5);
        assert_eq!(history[plan.covered.end], retained);
        let original = history.clone();
        history.splice(plan.covered, plan.replacement);
        assert!(history.ends_with(&[retained, correction]));
        assert_eq!(original.len(), 7);
    }

    #[tokio::test]
    async fn developer_notice_after_large_assistant_turn_does_not_fuse_next_user_turn() {
        let history = vec![
            RuntimeMessage::system("system"),
            RuntimeMessage::from("first task"),
            RuntimeMessage::text(ModelRole::Assistant, "large answer ".repeat(1_200)),
            RuntimeMessage::text(
                ModelRole::Developer,
                "<subagent-result>done</subagent-result>",
            ),
            RuntimeMessage::from("next user question"),
        ];
        let mut options = SummaryOptions::new("summary-provider", "model", 8_000);
        options.automatic = true;
        options.options.max_tokens = 1_024;
        let budget = HistoryBudget::new(6_976, 6_000, 0, &|messages| {
            estimate_request_tokens(messages, "model")
        });
        let result = summarize_history_with_budget(
            &Summary,
            &options,
            &history,
            None,
            None,
            None,
            Some(budget),
        )
        .await
        .expect("compaction succeeds");
        let (plan, _) = result.expect("history must be compactable across developer notice");
        assert!(plan.covered.end <= 4);
        assert_eq!(history.last().unwrap().text_content(), "next user question");
    }
}
