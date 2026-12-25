//! Authoritative display measurement for one prepared model request.
//!
//! Budget anchors stay in `context_estimate` / `resolve_usage_anchor`. This module
//! only decides what the meter and category breakdown may show: the latest
//! reported main-request measurement for the current lifecycle, never a rebuilt prompt
//! and never an older report with a lower sequence.

use serde_json::Value;

use crate::types::{ContextRequestMeasurement, ContextUsageSegment, Conversation};
use kivio_agent_sdk::agent::history::{RuntimeBody, RuntimeMessage};
use kivio_agent_sdk::context::{
    estimate_runtime_message_tokens, estimate_tokens, estimate_value_tokens, IMAGE_PART_TYPES,
};
use kivio_agent_sdk::model::types::{MessagePart, ModelTool};

pub use kivio_host_core::context::LiveContextMeasurement;

pub fn context_segment_color(id: &str) -> Option<&'static str> {
    match id {
        "system_prompt" => Some("#7A7A7A"),
        "assistant" => Some("#8A6FBD"),
        "set" => Some("#5C9A8B"),
        "runtime_context" => Some("#3E8B60"),
        "memory_l1" => Some("#4F9A9A"),
        "agent_plan" => Some("#8A724C"),
        "tool_definitions" => Some("#7553CF"),
        "skills" => Some("#BD8A3E"),
        "mcp" => Some("#B04B8D"),
        "native_tools" => Some("#4E7FB8"),
        "summarized_conversation" => Some("#BF3F66"),
        "conversation" => Some("#D07652"),
        "attachments" => Some("#6A8FBD"),
        _ => None,
    }
}

#[derive(Debug, Clone)]
pub struct DisplayMeasurement {
    pub reported_tokens: Option<u64>,
    pub segments: Vec<ContextUsageSegment>,
    pub seq: u64,
    pub lifecycle_id: u64,
    pub token_count_source: Option<&'static str>,
    pub persist: Option<ContextRequestMeasurement>,
}

/// UTF-16 length of text the model actually sees. Image and video payloads are
/// skipped in place so base64 is neither copied nor counted.
pub fn utf16_content_chars(value: &Value) -> usize {
    match value {
        Value::String(text) => utf16_text_chars(text),
        Value::Array(items) => items.iter().map(utf16_content_chars).sum(),
        Value::Object(map) => {
            if map
                .get("type")
                .and_then(Value::as_str)
                .is_some_and(|kind| kind == "video_url" || IMAGE_PART_TYPES.contains(&kind))
            {
                return 0;
            }
            map.iter()
                .map(|(key, value)| key.encode_utf16().count() + utf16_content_chars(value))
                .sum()
        }
        _ => 0,
    }
}

fn utf16_text_chars(text: &str) -> usize {
    let trimmed = text.trim_start();
    if trimmed.starts_with("data:") || trimmed.starts_with("kivio-attachment://") {
        0
    } else {
        text.encode_utf16().count()
    }
}

fn push_category(
    segments: &mut Vec<ContextUsageSegment>,
    id: &str,
    label: &str,
    tokens: usize,
    chars: usize,
) {
    if tokens == 0 && chars == 0 {
        return;
    }
    segments.push(ContextUsageSegment {
        id: id.to_string(),
        label: label.to_string(),
        estimated_tokens: tokens,
        chars,
        color: context_segment_color(id).map(str::to_string),
    });
}

/// Three display groups measured from the request that is about to be sent,
/// with image token estimation supplied by the host model-metadata layer.
pub fn measure_prepared_request_with(
    messages: &[RuntimeMessage],
    tools: &[ModelTool],
    image_tokens_for: impl Fn(&RuntimeMessage) -> usize,
) -> Vec<ContextUsageSegment> {
    measure_request(
        messages.iter().map(|message| {
            let tokens = estimate_runtime_message_tokens(message) + image_tokens_for(message);
            let chars = match &message.body {
                RuntimeBody::System(text) => utf16_text_chars(text),
                RuntimeBody::Model(message) => message
                    .content
                    .iter()
                    .map(|part| match part {
                        MessagePart::Text { text }
                        | MessagePart::Reasoning { text }
                        | MessagePart::AnthropicThinking { thinking: text, .. }
                        | MessagePart::ToolResult { content: text, .. } => utf16_text_chars(text),
                        MessagePart::ToolCall {
                            name,
                            arguments_raw,
                            ..
                        } => utf16_text_chars(name) + utf16_text_chars(arguments_raw),
                        MessagePart::AnthropicNativeBlock { block, .. } => {
                            utf16_content_chars(block)
                        }
                        MessagePart::GeminiNativePart { part, .. } => [
                            "text",
                            "toolCall",
                            "toolResponse",
                            "executableCode",
                            "codeExecutionResult",
                        ]
                        .iter()
                        .filter_map(|key| part.get(*key))
                        .map(utf16_content_chars)
                        .sum(),
                        _ => 0,
                    })
                    .sum(),
            };
            (
                matches!(message.body, RuntimeBody::System(_)),
                tokens,
                chars,
            )
        }),
        tools,
    )
}

fn measure_request(
    messages: impl Iterator<Item = (bool, usize, usize)>,
    tools: &[ModelTool],
) -> Vec<ContextUsageSegment> {
    let mut system_tokens = 0usize;
    let mut system_chars = 0usize;
    let mut conversation_tokens = 0usize;
    let mut conversation_chars = 0usize;
    for (system, tokens, chars) in messages {
        if system {
            system_tokens += tokens;
            system_chars += chars;
        } else {
            conversation_tokens += tokens;
            conversation_chars += chars;
        }
    }
    let mut tool_tokens = 0usize;
    let mut tool_chars = 0usize;
    for tool in tools {
        let name = &tool.name;
        tool_tokens += estimate_tokens(name)
            + estimate_tokens(&tool.description)
            + estimate_value_tokens(&tool.input_schema);
        tool_chars += name.encode_utf16().count()
            + tool.description.encode_utf16().count()
            + utf16_content_chars(&tool.input_schema);
    }
    let mut segments = Vec::new();
    push_category(
        &mut segments,
        "system_prompt",
        "System prompt",
        system_tokens,
        system_chars,
    );
    push_category(&mut segments, "tools", "Tools", tool_tokens, tool_chars);
    push_category(
        &mut segments,
        "conversation",
        "Conversation",
        conversation_tokens,
        conversation_chars,
    );
    segments
}

fn legacy_display(conversation: &Conversation) -> DisplayMeasurement {
    let state = &conversation.context_state;
    let reported = (state.token_count_source.as_deref() == Some("provider_context_reported"))
        .then_some(state.reported_context_tokens)
        .flatten();
    DisplayMeasurement {
        reported_tokens: reported,
        segments: if reported.is_some() {
            state.segments.clone()
        } else {
            Vec::new()
        },
        seq: state.measurement_seq,
        lifecycle_id: state.lifecycle_id,
        token_count_source: reported.map(|_| "provider_context_reported"),
        persist: None,
    }
}

/// Last reported request for this lifecycle, retained while a new request waits.
/// Without any report the meter stays unknown; budget anchors are not promoted.
pub fn resolve_display(
    conversation: &Conversation,
    live: Option<&LiveContextMeasurement>,
) -> DisplayMeasurement {
    let disk = conversation.context_state.request_measurement.as_ref();
    let live = live.filter(|live| {
        live.lifecycle_id > conversation.context_state.lifecycle_id
            || !live.request_id.is_empty()
            || live.reported_tokens.is_some()
            || !live.segments.is_empty()
    });
    let live_wins = live.is_some_and(|live| {
        disk.is_none_or(|disk| live.lifecycle_id > disk.lifecycle_id || live.seq >= disk.seq)
    });
    let chosen_seq = if live_wins {
        live.map(|live| live.seq)
    } else {
        disk.map(|disk| disk.seq)
    };
    let Some(seq) = chosen_seq else {
        return legacy_display(conversation);
    };
    let current_lifecycle = if live_wins {
        live.map(|live| live.lifecycle_id)
            .unwrap_or(conversation.context_state.lifecycle_id)
    } else {
        disk.map(|disk| disk.lifecycle_id)
            .unwrap_or(conversation.context_state.lifecycle_id)
    }
    .max(conversation.context_state.lifecycle_id);

    let (provider_id, model, lifecycle_id, reported, segments, request_id) = if live_wins {
        let live = live.expect("live wins only when present").stored();
        (
            live.provider_id.clone(),
            live.model.clone(),
            live.lifecycle_id,
            live.reported_tokens,
            live.segments.clone(),
            live.request_id.clone(),
        )
    } else {
        let disk = disk.expect("disk wins only when present");
        (
            disk.provider_id.clone(),
            disk.model.clone(),
            disk.lifecycle_id,
            disk.reported_tokens,
            disk.segments.clone(),
            disk.request_id.clone(),
        )
    };
    let identity_ok = lifecycle_id == current_lifecycle
        && provider_id == conversation.provider_id
        && model == conversation.model;
    let persist = Some(ContextRequestMeasurement {
        seq,
        lifecycle_id: current_lifecycle,
        request_id,
        provider_id,
        model,
        reported_tokens: if identity_ok { reported } else { None },
        segments: if identity_ok {
            segments.clone()
        } else {
            Vec::new()
        },
    });
    if !identity_ok {
        return DisplayMeasurement {
            reported_tokens: None,
            segments: Vec::new(),
            seq,
            lifecycle_id: current_lifecycle,
            token_count_source: None,
            persist,
        };
    }
    DisplayMeasurement {
        reported_tokens: reported,
        segments,
        seq,
        lifecycle_id: current_lifecycle,
        token_count_source: reported.map(|_| "provider_context_reported"),
        persist,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prepared_request_skips_image_payloads_and_keeps_three_groups() {
        let payload = format!("data:image/png;base64,{}", "A".repeat(4_000));
        let messages = vec![
            serde_json::json!({"role": "system", "content": "rules"}),
            serde_json::json!({"role": "user", "content": [
                {"type": "image_url", "image_url": {"url": payload}},
                {"type": "text", "text": "hi"}
            ]}),
        ];
        let tool = ModelTool {
            name: "read".into(),
            description: String::new(),
            input_schema: serde_json::json!({}),
        };
        let segments = measure_prepared_request_with(
            &kivio_agent_sdk::agent::history::import_history(messages),
            &[tool],
            |_| 85,
        );
        let ids: Vec<_> = segments.iter().map(|segment| segment.id.as_str()).collect();
        assert_eq!(ids, vec!["system_prompt", "tools", "conversation"]);
        let conversation = segments
            .iter()
            .find(|segment| segment.id == "conversation")
            .unwrap();
        assert!(
            conversation.chars < 100,
            "image payload leaked into chars: {}",
            conversation.chars
        );
        assert!(conversation.chars >= "hi".encode_utf16().count());
    }
}
