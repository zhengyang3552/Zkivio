//! Shared pure protocol helpers used across external CLI drivers, context meters, and session bindings.

use kivio_agent_sdk::model::types::ModelUsage;

use crate::mcp_protocol::SERVER_NAME;
use crate::types::{RuntimeAgentDef, SlashStrategy, StreamFormat};

pub const INSTRUCTIONS_OPEN: &str = "<kivio_instructions>";
pub const INSTRUCTIONS_CLOSE: &str = "</kivio_instructions>";
pub const USER_REQUEST_OPEN: &str = "<user_request>";
pub const USER_REQUEST_CLOSE: &str = "</user_request>";

pub fn is_cli_slash_input(content: &str) -> bool {
    content.trim_start().starts_with('/')
}

/// Prepend fallback standing instructions onto an already-composed first-turn prompt when an ACP
/// server did not advertise native session-level system prompt append at `initialize`.
pub fn prepend_fallback_instructions(instructions: &str, prompt: &str) -> String {
    let instructions = instructions.trim();
    if instructions.is_empty() {
        return prompt.to_string();
    }
    let open_line = format!("{INSTRUCTIONS_OPEN}\n");
    if let Some(rest) = prompt.strip_prefix(&open_line) {
        return format!("{INSTRUCTIONS_OPEN}\n{instructions}\n\n---\n\n{rest}");
    }
    format!(
        "{INSTRUCTIONS_OPEN}\n{instructions}\n{INSTRUCTIONS_CLOSE}\n\n{USER_REQUEST_OPEN}\n{}\n{USER_REQUEST_CLOSE}",
        prompt.trim()
    )
}

pub fn requires_advertised_compact(def: &RuntimeAgentDef) -> bool {
    def.slash_strategy == SlashStrategy::Acp && def.compact_prompt.is_none()
}

pub fn persistent_protocol_tag(protocol: StreamFormat) -> &'static str {
    match protocol {
        StreamFormat::ClaudeStreamJson => "claude_stream_json",
        StreamFormat::CodexAppServer => "codex_app_server",
        StreamFormat::AcpJsonRpc => "acp_json_rpc",
        StreamFormat::PiRpc => "pi_rpc",
        StreamFormat::DshJsonRpc => "dsh_json_rpc",
        StreamFormat::AntigravityAcp => "antigravity_acp",
    }
}

/// Returns whether billing usage counters are all zero; standalone `context_tokens` snapshots
/// do not participate in billing field merges.
pub fn usage_tokens_all_zero(usage: &ModelUsage) -> bool {
    usage.input_tokens.unwrap_or(0) == 0
        && usage.output_tokens.unwrap_or(0) == 0
        && usage.total_tokens.unwrap_or(0) == 0
        && usage.cached_input_tokens.unwrap_or(0) == 0
        && usage.cache_creation_input_tokens.unwrap_or(0) == 0
        && usage.reasoning_tokens.unwrap_or(0) == 0
}

pub fn is_qualified_html_render_name(tool_name: &str) -> bool {
    let server = SERVER_NAME;
    let underscored = server.replace('-', "_");
    // Keep old names readable in persisted CLI history and accept OpenCode's single-underscore
    // (`Kivio-server_html_render`) and hyphen-normalized (`Kivio_server*`) server prefixes.
    [
        format!("mcp__{server}__html_render"),
        format!("mcp_{server}_html_render"),
        format!("{server}.html_render"),
        format!("{server}/html_render"),
        format!("{server}__html_render"),
        format!("{server}_html_render"),
        format!("mcp__{underscored}__html_render"),
        format!("mcp_{underscored}_html_render"),
        format!("{underscored}.html_render"),
        format!("{underscored}/html_render"),
        format!("{underscored}__html_render"),
        format!("{underscored}_html_render"),
        "mcp__kivio__html_render".to_string(),
        "kivio.html_render".to_string(),
        "kivio/html_render".to_string(),
        "kivio__html_render".to_string(),
    ]
    .iter()
    .any(|name| {
        tool_name
            .match_indices(name.as_str())
            .any(|(start, matched)| {
                let is_name_char = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
                !tool_name[..start]
                    .chars()
                    .next_back()
                    .is_some_and(is_name_char)
                    && !tool_name[start + matched.len()..]
                        .chars()
                        .next()
                        .is_some_and(is_name_char)
            })
    })
}
