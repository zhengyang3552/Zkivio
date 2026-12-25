//! First-party `Kivio-server` MCP identity helpers and host-agnostic credential handle.
//!
//! Keeps external CLI protocol drivers decoupled from `src-tauri/src/app_mcp.rs` while
//! preserving identical server naming, tool qualification matching, and RAII lease revocation.

use std::any::Any;
use std::collections::HashSet;

use serde_json::Value;

pub const SERVER_NAME: &str = "Kivio-server";
pub const STDIO_MCP_BRIDGE_ARG: &str = "--kivio-acp-mcp-bridge";
pub const URL_ENV: &str = "KIVIO_ACP_MCP_URL";
pub const AUTH_ENV: &str = "KIVIO_ACP_MCP_AUTHORIZATION";

pub mod stdio {
    pub use super::{AUTH_ENV, STDIO_MCP_BRIDGE_ARG, URL_ENV};
}

/// Host-agnostic handle to an issued first-party `Kivio-server` MCP credential.
///
/// Dropping this handle drops its opaque lease token, revoking the host's
/// server-side MCP session immediately.
pub struct McpCredentialHandle {
    pub url: String,
    pub authorization: String,
    tool_names: HashSet<String>,
    listed_tool_names: Vec<String>,
    _lease: Option<Box<dyn Any + Send + Sync>>,
}

impl McpCredentialHandle {
    pub fn new(
        url: String,
        authorization: String,
        tool_names: HashSet<String>,
        listed_tool_names: Vec<String>,
        lease: impl Any + Send + Sync + 'static,
    ) -> Self {
        Self {
            url,
            authorization,
            tool_names,
            listed_tool_names,
            _lease: Some(Box::new(lease)),
        }
    }

    pub fn new_unleased(
        url: String,
        authorization: String,
        tool_names: HashSet<String>,
        listed_tool_names: Vec<String>,
    ) -> Self {
        Self {
            url,
            authorization,
            tool_names,
            listed_tool_names,
            _lease: None,
        }
    }

    pub fn tool_names(&self) -> HashSet<String> {
        self.tool_names.clone()
    }

    pub fn listed_tool_names(&self) -> Vec<String> {
        self.listed_tool_names.clone()
    }
}

/// Returns true when `name` refers to Kivio's first-party MCP server (`Kivio-server`).
pub fn is_server_name(name: &str) -> bool {
    name.eq_ignore_ascii_case(SERVER_NAME)
}

pub fn is_reserved_server_name(name: &str) -> bool {
    is_server_name(name) || name.eq_ignore_ascii_case("kivio_server")
}

/// Extracts the bare tool name from a qualified first-party `Kivio-server` tool identifier.
pub fn kivio_server_tool_name(raw: &str) -> Option<&str> {
    let mut s = raw.trim();
    for prefix in ["Run ", "Running ", "Calling "] {
        if let Some(rest) = s
            .get(..prefix.len())
            .filter(|head| head.eq_ignore_ascii_case(prefix))
            .map(|_| &s[prefix.len()..])
        {
            s = rest.trim_start();
            break;
        }
    }
    if let Some(rest) = s
        .len()
        .checked_sub(" (MCP)".len())
        .filter(|&i| s.is_char_boundary(i) && s[i..].eq_ignore_ascii_case(" (MCP)"))
        .map(|i| &s[..i])
    {
        s = rest.trim_end();
    }
    for prefix in ["mcp__", "mcp_"] {
        if let Some(rest) = s
            .get(..prefix.len())
            .filter(|head| head.eq_ignore_ascii_case(prefix))
            .map(|_| &s[prefix.len()..])
        {
            s = rest;
            break;
        }
    }
    let server_len = SERVER_NAME.len();
    let head = s.get(..server_len)?;
    if !is_reserved_server_name(head) {
        return None;
    }
    let suffix = &s[server_len..];
    let tool = suffix
        .strip_prefix("__")
        .or_else(|| suffix.strip_prefix(['_', '.', '/', ':']))?;
    (!tool.is_empty()
        && tool
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')))
    .then_some(tool)
}

fn mcp_identity_fields<'a>(
    params: &'a Value,
    keys: &'static [&'static str],
) -> impl Iterator<Item = &'a Value> {
    [Some(params), params.get("_meta")]
        .into_iter()
        .flatten()
        .flat_map(move |input| keys.iter().filter_map(move |key| input.get(*key)))
}

const MCP_SERVER_FIELDS: &[&str] = &[
    "serverName",
    "server_name",
    "serverId",
    "server_id",
    "mcpServer",
    "mcp_server",
    "mcpServerName",
    "mcp_server_name",
];
const MCP_TOOL_FIELDS: &[&str] = &["toolName", "tool_name", "name"];

pub fn kivio_mcp_server_identity(params: &Value) -> Option<bool> {
    let mut found = false;
    for server in mcp_identity_fields(params, MCP_SERVER_FIELDS) {
        if !server.as_str().is_some_and(is_server_name) {
            return None;
        }
        found = true;
    }
    Some(found)
}

pub fn has_mcp_tool_name(params: &Value) -> bool {
    mcp_identity_fields(params, MCP_TOOL_FIELDS)
        .next()
        .is_some()
}

/// Require the injected server's identity and agreement across every declared tool name.
pub fn is_granted_kivio_mcp_approval_params(
    params: &Value,
    granted_tools: &HashSet<String>,
) -> bool {
    let Some(has_server) = kivio_mcp_server_identity(params) else {
        return false;
    };
    let mut names = mcp_identity_fields(params, MCP_TOOL_FIELDS).peekable();
    names.peek().is_some()
        && names.all(|name| {
            name.as_str().is_some_and(|name| {
                kivio_server_tool_name(name).is_some_and(|tool| granted_tools.contains(tool))
                    || (has_server && granted_tools.contains(name))
            })
        })
}
