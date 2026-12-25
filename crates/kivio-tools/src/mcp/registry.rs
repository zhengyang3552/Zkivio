//! Host-independent MCP registry helpers: server eligibility, bounded tool discovery,
//! CLI MCP config scanners (Cursor, Claude Code, Codex, OpenCode, Pi), MCP App resource
//! extraction, web-search provider configuration checks, and native file tool result formatting.

use std::{collections::HashMap, fs, path::Path, time::Duration};

use kivio_host_core::settings::{ChatMcpServer, Settings, WebSearchProvider};
use serde::Serialize;
use serde_json::Value;

use crate::native_tools::{FileMutationResult, ReadFileResult};

use super::manager::{McpEventSink, McpManager};
use super::types::{
    is_mcp_app_only_tool, native_skill_tools, tool_definition_from_mcp, ChatToolDefinition,
    McpTool, McpToolCallResult,
};

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McpListToolsResult {
    pub success: bool,
    pub tools: Vec<ChatToolDefinition>,
    pub error: Option<String>,
    pub discovery_pending: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McpTestResult {
    pub success: bool,
    pub tools: Vec<ChatToolDefinition>,
    pub error: Option<String>,
    pub icons: Vec<super::icons::McpIconImage>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McpImportResult {
    pub success: bool,
    pub servers: Vec<ChatMcpServer>,
    pub error: Option<String>,
}

#[derive(Debug, Default)]
pub struct EnabledToolCatalog {
    pub tools: Vec<ChatToolDefinition>,
    pub unavailable_mcp_servers: Vec<String>,
    pub discovery_pending: bool,
}

/// Passive tool indicators use the last successful schema without creating a
/// transport. Generation and explicit discovery still obtain the live catalog.
pub async fn collect_display_mcp_tool_defs(
    manager: &McpManager<'_>,
    settings: &Settings,
) -> (Vec<ChatToolDefinition>, bool) {
    let mut tools = Vec::new();
    let mut pending = false;
    for server in eligible_mcp_servers(settings) {
        let (cached, incomplete) = manager.mcp_display_tools(server).await;
        tools.extend(tools_from_mcp(server, cached));
        pending |= incomplete;
    }
    (tools, pending)
}

/// 有匹配快照时快速回退。没有快照的首次使用必须允许完整握手和发现，
/// 否则按需连接会把正常但启动超过 3 秒的服务排除在首轮工具列表之外。
pub const WARM_TOOL_LIST_TIMEOUT: Duration = Duration::from_secs(3);
pub const COLD_TOOL_LIST_TIMEOUT: Duration = Duration::from_secs(
    super::conn::HANDSHAKE_TIMEOUT.as_secs() + super::conn::LIST_TOOLS_TIMEOUT.as_secs(),
);

/// Discover the enabled MCP servers once using `manager` directly (bounded per server;
/// timeout/failure falls back to matching persisted snapshot or reports unavailable).
pub async fn collect_enabled_mcp_tool_defs(
    manager: &McpManager<'_>,
    sink: McpEventSink<'_>,
    settings: &Settings,
    allowed_server_ids: Option<&[String]>,
) -> (Vec<ChatToolDefinition>, Vec<String>) {
    let servers = eligible_mcp_servers(settings)
        .into_iter()
        .filter(|server| allowed_server_ids.is_none_or(|ids| ids.iter().any(|id| id == &server.id)))
        .collect::<Vec<_>>();
    let listings = servers.iter().map(|server| async move {
        let timeout = if manager.mcp_cached_tools(server).await.is_some() {
            WARM_TOOL_LIST_TIMEOUT
        } else {
            COLD_TOOL_LIST_TIMEOUT
        };
        let result = tokio::time::timeout(timeout, manager.mcp_list_tools(sink, server))
            .await
            .unwrap_or_else(|_| {
                Err(format!(
                    "tools/list did not answer within {}s",
                    timeout.as_secs()
                ))
            });
        (*server, result)
    });

    let mut tools = Vec::new();
    let mut unavailable = Vec::new();
    for (server, result) in futures::future::join_all(listings).await {
        match result {
            Ok(server_tools) => tools.extend(tools_from_mcp(server, server_tools)),
            Err(err) => match manager.mcp_cached_tools(server).await {
                Some(last_known) => {
                    eprintln!(
                        "MCP server {} discovery failed; using its last-known tool schema: {err}",
                        server.name
                    );
                    tools.extend(tools_from_mcp(server, last_known));
                }
                None => {
                    eprintln!("MCP server {} discovery failed: {err}", server.name);
                    unavailable.push(server.name.clone());
                }
            },
        }
    }
    (tools, unavailable)
}

/// 预热目标筛选：None = 全部 runtime-eligible 的 server；Some = 其中 id 命中的子集。
/// 停用 / 全局工具开关关闭的 server 一律不预热。
pub fn select_warmup_servers(
    settings: &Settings,
    server_ids: Option<&[String]>,
) -> Vec<ChatMcpServer> {
    eligible_mcp_servers(settings)
        .into_iter()
        .filter(|server| server_ids.is_none_or(|ids| ids.iter().any(|id| id == &server.id)))
        .cloned()
        .collect()
}

/// Apply the server's explicit per-tool setting and SEP-1865 visibility filter.
/// Tools with `_meta.ui.visibility` omitting `"model"` stay hidden from the LLM
/// while remaining callable by same-server MCP App views via `mcp_app_call_tool`.
pub fn tools_from_mcp(server: &ChatMcpServer, tools: Vec<McpTool>) -> Vec<ChatToolDefinition> {
    tools
        .into_iter()
        .filter(|tool| !is_mcp_app_only_tool(tool) && mcp_server_tool_enabled(server, &tool.name))
        .map(|tool| tool_definition_from_mcp(server, tool))
        .collect()
}

pub fn mcp_server_tool_enabled(server: &ChatMcpServer, tool_name: &str) -> bool {
    server.enabled_tools.is_empty() || server.enabled_tools.iter().any(|name| name == tool_name)
}

/// One-shot MCP server inspection with timeout, returning visible tools and validated icons.
pub async fn list_server_tools(
    http: &reqwest::Client,
    server: &ChatMcpServer,
    timeout_ms: u64,
) -> Result<(Vec<ChatToolDefinition>, Vec<super::icons::McpIconImage>), String> {
    let (tools, info) = tokio::time::timeout(
        Duration::from_millis(timeout_ms.max(1_000)),
        super::conn::inspect_server_once(server, http),
    )
    .await
    .map_err(|_| format!("MCP connection to {} timed out", server.name))??;
    let icons = if let Some(info) = info {
        // Only remote Streamable HTTP servers may fetch same-origin remote icons; stdio servers
        // are limited to inline `data:` icons to prevent SSRF via `website_url`.
        let origin = if server.transport == "streamable_http" {
            Some(server.url.as_str())
        } else {
            None
        };
        super::icons::load_icons(info.icons.as_deref().unwrap_or_default(), origin).await
    } else {
        Vec::new()
    };
    Ok((tools_from_mcp(server, tools), icons))
}

fn json_scalar_to_string(value: &Value) -> Option<String> {
    match value {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn json_object_to_string_map(value: Option<&Value>) -> HashMap<String, String> {
    let Some(map) = value.and_then(Value::as_object) else {
        return HashMap::new();
    };
    map.iter()
        .filter_map(|(k, v)| {
            let key = k.trim();
            if key.is_empty() {
                return None;
            }
            json_scalar_to_string(v).map(|val| (key.to_string(), val))
        })
        .collect()
}

fn toml_table_to_string_map(value: Option<&toml::Value>) -> HashMap<String, String> {
    let Some(table) = value.and_then(toml::Value::as_table) else {
        return HashMap::new();
    };
    table
        .iter()
        .filter_map(|(k, v)| {
            let key = k.trim();
            if key.is_empty() {
                return None;
            }
            let rendered = match v {
                toml::Value::String(s) => Some(s.clone()),
                toml::Value::Integer(n) => Some(n.to_string()),
                toml::Value::Float(f) => Some(f.to_string()),
                toml::Value::Boolean(b) => Some(b.to_string()),
                _ => None,
            }?;
            Some((key.to_string(), rendered))
        })
        .collect()
}

fn parse_cursor_server_entry(name: String, entry: &Value) -> Option<ChatMcpServer> {
    let obj = entry.as_object()?;
    let command = obj
        .get("command")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let args = obj
        .get("args")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(json_scalar_to_string)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let env = json_object_to_string_map(obj.get("env"));
    let headers = json_object_to_string_map(obj.get("headers"));
    let cwd = obj
        .get("cwd")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let url = obj
        .get("url")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string();
    let raw_transport = obj
        .get("transport")
        .and_then(Value::as_str)
        .or_else(|| obj.get("type").and_then(Value::as_str));
    if command.trim().is_empty() && url.is_empty() {
        return None;
    }
    let transport = normalize_imported_transport(raw_transport, &url);
    Some(imported_mcp_server(
        name, transport, url, command, args, env, headers, cwd,
    ))
}

fn parse_cursor_mcp_servers_from_value(root: &Value) -> Vec<ChatMcpServer> {
    let Some(map) = root.get("mcpServers").and_then(Value::as_object) else {
        return Vec::new();
    };
    let mut entries: Vec<(&String, &Value)> = map.iter().collect();
    entries.sort_by(|a, b| a.0.cmp(b.0));
    entries
        .into_iter()
        .filter_map(|(name, value)| parse_cursor_server_entry(name.clone(), value))
        .collect()
}

pub fn chat_mcp_import_json(path: String) -> McpImportResult {
    let raw = match fs::read_to_string(&path) {
        Ok(raw) => raw,
        Err(err) => {
            return McpImportResult {
                success: false,
                servers: Vec::new(),
                error: Some(format!("Read mcp.json failed: {err}")),
            }
        }
    };
    let parsed: Value = match json5::from_str(&raw) {
        Ok(parsed) => parsed,
        Err(err) => {
            return McpImportResult {
                success: false,
                servers: Vec::new(),
                error: Some(format!("Parse mcp.json failed: {err}")),
            }
        }
    };

    let servers = parse_cursor_mcp_servers_from_value(&parsed);

    McpImportResult {
        success: true,
        servers,
        error: None,
    }
}

/// 一个 CLI 的 MCP 扫描结果。`available` = 该 CLI 的配置文件存在（与是否解析出
/// server 无关）；解析失败降级为 `available:true, servers:[]`，不炸整个扫描。
#[derive(Debug, Clone, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct CliMcpGroup {
    pub available: bool,
    pub servers: Vec<ChatMcpServer>,
}

/// 四个本地 CLI（Claude Code / Codex / OpenCode / Pi）的 MCP 扫描结果。
#[derive(Debug, Clone, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct CliImportScan {
    pub claude: CliMcpGroup,
    pub codex: CliMcpGroup,
    pub opencode: CliMcpGroup,
    pub pi: CliMcpGroup,
}

#[allow(clippy::too_many_arguments)]
fn imported_mcp_server(
    name: String,
    transport: String,
    url: String,
    command: String,
    args: Vec<String>,
    env: HashMap<String, String>,
    headers: HashMap<String, String>,
    cwd: Option<String>,
) -> ChatMcpServer {
    ChatMcpServer {
        id: format!("mcp-{}", uuid::Uuid::new_v4()),
        name,
        enabled: false,
        transport,
        url,
        command,
        args,
        env,
        headers,
        cwd,
        enabled_tools: Vec::new(),
        connector_id: None,
        auth: None,
    }
}

fn parse_claude_mcp(home: &Path) -> CliMcpGroup {
    let path = home.join(".claude.json");
    if !path.exists() {
        return CliMcpGroup::default();
    }
    let servers = fs::read_to_string(&path)
        .ok()
        .and_then(|raw| json5::from_str::<Value>(&raw).ok())
        .map(|parsed| parse_cursor_mcp_servers_from_value(&parsed))
        .unwrap_or_default();
    CliMcpGroup {
        available: true,
        servers,
    }
}

fn parse_codex_mcp(home: &Path) -> CliMcpGroup {
    let path = home.join(".codex").join("config.toml");
    if !path.exists() {
        return CliMcpGroup::default();
    }
    let servers = fs::read_to_string(&path)
        .ok()
        .and_then(|raw| toml::from_str::<toml::Value>(&raw).ok())
        .and_then(|root| {
            root.get("mcp_servers")
                .and_then(toml::Value::as_table)
                .cloned()
        })
        .map(|table| {
            let mut entries: Vec<(String, toml::Value)> = table.into_iter().collect();
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            entries
                .into_iter()
                .filter_map(|(name, value)| {
                    let tbl = value.as_table()?;
                    let url = tbl
                        .get("url")
                        .and_then(toml::Value::as_str)
                        .unwrap_or_default()
                        .trim()
                        .to_string();
                    let command = tbl
                        .get("command")
                        .and_then(toml::Value::as_str)
                        .unwrap_or_default()
                        .trim()
                        .to_string();
                    if !url.is_empty() {
                        let headers = toml_table_to_string_map(
                            tbl.get("http_headers").or_else(|| tbl.get("headers")),
                        );
                        return Some(imported_mcp_server(
                            name,
                            "streamable_http".to_string(),
                            url,
                            String::new(),
                            Vec::new(),
                            HashMap::new(),
                            headers,
                            None,
                        ));
                    }
                    if command.is_empty() {
                        return None;
                    }
                    let args = tbl
                        .get("args")
                        .and_then(toml::Value::as_array)
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|item| match item {
                                    toml::Value::String(s) => Some(s.clone()),
                                    toml::Value::Integer(n) => Some(n.to_string()),
                                    toml::Value::Float(f) => Some(f.to_string()),
                                    toml::Value::Boolean(b) => Some(b.to_string()),
                                    _ => None,
                                })
                                .collect::<Vec<_>>()
                        })
                        .unwrap_or_default();
                    let env = toml_table_to_string_map(tbl.get("env"));
                    let cwd = tbl
                        .get("cwd")
                        .and_then(toml::Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    Some(imported_mcp_server(
                        name,
                        "stdio".to_string(),
                        String::new(),
                        command,
                        args,
                        env,
                        HashMap::new(),
                        cwd,
                    ))
                })
                .collect()
        })
        .unwrap_or_default();
    CliMcpGroup {
        available: true,
        servers,
    }
}

fn parse_opencode_mcp(home: &Path) -> CliMcpGroup {
    let dir = home.join(".config").join("opencode");
    let path = if dir.join("opencode.json").exists() {
        dir.join("opencode.json")
    } else if dir.join("opencode.jsonc").exists() {
        dir.join("opencode.jsonc")
    } else {
        return CliMcpGroup::default();
    };
    let servers = fs::read_to_string(&path)
        .ok()
        .and_then(|raw| json5::from_str::<Value>(&raw).ok())
        .and_then(|root| root.get("mcp").and_then(Value::as_object).cloned())
        .map(|map| {
            let mut entries: Vec<(String, Value)> = map.into_iter().collect();
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            entries
                .into_iter()
                .filter_map(|(name, value)| {
                    let obj = value.as_object()?;
                    let server_type = obj.get("type").and_then(Value::as_str);
                    let url = obj
                        .get("url")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .trim()
                        .to_string();
                    let is_remote = server_type
                        .map(|kind| {
                            kind.eq_ignore_ascii_case("remote")
                                || kind.eq_ignore_ascii_case("http")
                                || kind.eq_ignore_ascii_case("sse")
                                || kind.eq_ignore_ascii_case("streamable_http")
                                || kind.eq_ignore_ascii_case("streamable-http")
                        })
                        .unwrap_or_else(|| !url.is_empty());
                    if is_remote {
                        if url.is_empty() {
                            return None;
                        }
                        let headers = json_object_to_string_map(obj.get("headers"));
                        Some(imported_mcp_server(
                            name,
                            "streamable_http".to_string(),
                            url,
                            String::new(),
                            Vec::new(),
                            HashMap::new(),
                            headers,
                            None,
                        ))
                    } else {
                        let (command, args) = match obj.get("command") {
                            Some(Value::Array(arr)) => {
                                let mut parts = arr.iter().filter_map(json_scalar_to_string);
                                let cmd = parts.next().unwrap_or_default();
                                (cmd, parts.collect::<Vec<_>>())
                            }
                            Some(Value::String(cmd)) => (
                                cmd.clone(),
                                obj.get("args")
                                    .and_then(Value::as_array)
                                    .map(|arr| {
                                        arr.iter()
                                            .filter_map(json_scalar_to_string)
                                            .collect::<Vec<_>>()
                                    })
                                    .unwrap_or_default(),
                            ),
                            _ => return None,
                        };
                        if command.trim().is_empty() {
                            return None;
                        }
                        let env = json_object_to_string_map(
                            obj.get("environment").or_else(|| obj.get("env")),
                        );
                        Some(imported_mcp_server(
                            name,
                            "stdio".to_string(),
                            String::new(),
                            command,
                            args,
                            env,
                            HashMap::new(),
                            None,
                        ))
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    CliMcpGroup {
        available: true,
        servers,
    }
}

fn parse_pi_mcp(home: &Path) -> CliMcpGroup {
    let agent_dir = std::env::var_os("PI_CODING_AGENT_DIR")
        .filter(|value| !value.is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| home.join(".pi").join("agent"));
    parse_pi_mcp_layers([
        agent_dir.join("mcp.json"),
        home.join(".config").join("mcp").join("mcp.json"),
        home.join(".agents").join("mcp.json"),
        home.join(".agents").join("mcp").join("mcp.json"),
    ])
}

fn parse_pi_mcp_layers(candidates: impl IntoIterator<Item = std::path::PathBuf>) -> CliMcpGroup {
    let mut available = false;
    let mut seen = std::collections::HashSet::new();
    let mut servers = Vec::new();
    for path in candidates {
        if !path.exists() {
            continue;
        }
        available = true;
        let Some(parsed) = fs::read_to_string(&path)
            .ok()
            .and_then(|raw| json5::from_str::<Value>(&raw).ok())
        else {
            continue;
        };
        for server in parse_cursor_mcp_servers_from_value(&parsed) {
            if !seen.insert(server.name.clone()) {
                continue;
            }
            servers.push(server);
        }
    }
    CliMcpGroup { available, servers }
}

/// 扫描本机已安装的 Claude Code / Codex / OpenCode / Pi 配置，解析出可导入的
/// MCP 服务器（按 CLI 分组）。缺配置文件 = 该组 `available:false`；单个 CLI
/// 解析失败降级为空组，绝不 panic、绝不返回 Err。
pub fn chat_cli_import_scan() -> CliImportScan {
    let Some(base) = directories::BaseDirs::new() else {
        return CliImportScan::default();
    };
    let home = base.home_dir();
    CliImportScan {
        claude: parse_claude_mcp(home),
        codex: parse_codex_mcp(home),
        opencode: parse_opencode_mcp(home),
        pi: parse_pi_mcp(home),
    }
}

/// 单个连接器工具的元信息（名称 + 描述），给连接器详情面板的工具列表用。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectorToolInfo {
    pub name: String,
    pub description: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McpAppLoadedResource {
    pub preview_id: String,
    pub mime_type: String,
    pub prefers_border: bool,
}

pub fn find_runtime_mcp_server(
    settings: &Settings,
    server_id: &str,
) -> Result<ChatMcpServer, String> {
    if !settings.chat_tools.enabled {
        return Err("MCP tools are disabled".to_string());
    }
    settings
        .chat_tools
        .servers
        .iter()
        .find(|server| server.id == server_id && mcp_server_is_runtime_eligible(server))
        .cloned()
        .ok_or_else(|| "MCP server is disabled or missing".to_string())
}

fn is_mcp_app_html_mime(mime: Option<&str>) -> bool {
    match mime.map(str::trim) {
        None | Some("") => true,
        Some(value) => {
            let lower = value.to_ascii_lowercase();
            lower == "text/html" || lower.starts_with("text/html;")
        }
    }
}

pub fn extract_mcp_app_resource(
    contents: &[kivio_agent_sdk::mcp::McpResourceContents],
) -> Result<(String, String, Option<String>, bool), String> {
    use base64::Engine as _;
    use kivio_agent_sdk::mcp::McpResourceContents;

    let item = contents
        .first()
        .ok_or_else(|| "MCP App resource returned empty contents".to_string())?;
    let (html, mime_type, meta) = match item {
        McpResourceContents::Text {
            mime_type,
            text,
            meta,
            ..
        } => {
            if !is_mcp_app_html_mime(mime_type.as_deref()) {
                return Err(format!(
                    "Unsupported MCP App MIME type: {}",
                    mime_type.as_deref().unwrap_or("")
                ));
            }
            (
                text.clone(),
                mime_type
                    .clone()
                    .filter(|value| !value.trim().is_empty())
                    .unwrap_or_else(|| "text/html;profile=mcp-app".to_string()),
                meta.as_ref(),
            )
        }
        McpResourceContents::Blob {
            mime_type,
            blob,
            meta,
            ..
        } => {
            if !is_mcp_app_html_mime(mime_type.as_deref()) {
                return Err(format!(
                    "Unsupported MCP App MIME type: {}",
                    mime_type.as_deref().unwrap_or("")
                ));
            }
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(blob.trim())
                .map_err(|error| format!("Invalid MCP App base64 resource: {error}"))?;
            let text = String::from_utf8(bytes)
                .map_err(|error| format!("MCP App resource is not valid UTF-8 HTML: {error}"))?;
            (
                text,
                mime_type
                    .clone()
                    .filter(|value| !value.trim().is_empty())
                    .unwrap_or_else(|| "text/html;profile=mcp-app".to_string()),
                meta.as_ref(),
            )
        }
    };
    let ui_meta = meta.and_then(|value| value.get("ui"));
    let csp = Some(crate::host::host().build_mcp_app_csp(ui_meta.and_then(|ui| ui.get("csp"))));
    let prefers_border = ui_meta
        .and_then(|ui| ui.get("prefersBorder"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    Ok((html, mime_type, csp, prefers_border))
}

fn normalize_imported_transport(raw_transport: Option<&str>, url: &str) -> String {
    let raw = raw_transport
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    if raw == "stdio" {
        "stdio".to_string()
    } else if matches!(
        raw.as_str(),
        "http" | "sse" | "streamable_http" | "streamable-http"
    ) || !url.trim().is_empty()
    {
        "streamable_http".to_string()
    } else {
        "stdio".to_string()
    }
}

pub fn mcp_server_is_runtime_eligible(server: &ChatMcpServer) -> bool {
    if !server.enabled || crate::host::host().is_reserved_mcp_server_name(server.id.trim()) {
        return false;
    }
    // Package ownership must be resolved before the broader catalog-plugin prefix.
    // Use the same owner switch as package skills and lifecycle reconciliation.
    if let Some(package_id) = server
        .connector_id
        .as_deref()
        .and_then(|connector_id| connector_id.strip_prefix("plugin:package:"))
    {
        return crate::plugins::packages::owner_enabled(package_id);
    }
    if let Some(plugin_id) = server
        .connector_id
        .as_deref()
        .and_then(|connector_id| connector_id.strip_prefix("plugin:"))
    {
        return crate::plugins::is_enabled(plugin_id) && crate::plugins::is_installed(plugin_id);
    }
    true
}

pub fn eligible_mcp_servers(settings: &Settings) -> Vec<&ChatMcpServer> {
    if !settings.chat_tools.enabled {
        return Vec::new();
    }
    settings
        .chat_tools
        .servers
        .iter()
        .filter(|server| mcp_server_is_runtime_eligible(server))
        .collect()
}

/// 从未成功连接过（Error 态且无缓存工具）的已启用 server 说明，注入系统提示词：
/// 让模型知道这些 server 已配置但当前不可用，而不是"不存在"。无此类 server ⇒ None。
pub fn unavailable_mcp_servers_note(names: &[String]) -> Option<String> {
    if names.is_empty() {
        return None;
    }
    Some(format!(
        "MCP servers configured but currently unreachable (connection failed, tools unavailable): {}. \
         If the user asks about these tools, tell them the server is configured but failing to \
         connect (they can check it in Settings) ? do not claim the tool does not exist.",
        names.join(", ")
    ))
}

fn tinyfish_mcp_configured(settings: &Settings) -> bool {
    let url = settings.lens.web_search.tinyfish_mcp_url.trim();
    if url.is_empty() {
        return false;
    }
    if settings
        .lens
        .web_search
        .tinyfish_mcp_auth
        .as_ref()
        .is_some_and(|auth| !auth.access_token.trim().is_empty())
    {
        return true;
    }
    let normalized = url.trim_end_matches('/');
    settings.chat_tools.servers.iter().any(|server| {
        if server.url.trim().trim_end_matches('/') != normalized {
            return false;
        }
        server
            .headers
            .get("Authorization")
            .is_some_and(|value| !value.trim().is_empty())
            || server
                .auth
                .as_ref()
                .is_some_and(|auth| !auth.access_token.trim().is_empty())
    })
}

pub fn web_search_provider_configured(settings: &Settings, provider: WebSearchProvider) -> bool {
    match provider {
        WebSearchProvider::Tavily => !settings.lens.web_search.tavily_api_key.trim().is_empty(),
        WebSearchProvider::Exa => !settings.lens.web_search.exa_api_key.trim().is_empty(),
        WebSearchProvider::ExaMcp => !settings.lens.web_search.exa_mcp_url.trim().is_empty(),
        WebSearchProvider::Ollama => !settings.lens.web_search.ollama_api_key.trim().is_empty(),
        WebSearchProvider::Grok => !settings.lens.web_search.grok_api_key.trim().is_empty(),
        WebSearchProvider::Deepseek => !settings.lens.web_search.deepseek_api_key.trim().is_empty(),
        WebSearchProvider::Brave => !settings.lens.web_search.brave_api_key.trim().is_empty(),
        WebSearchProvider::Serper => !settings.lens.web_search.serper_api_key.trim().is_empty(),
        WebSearchProvider::Bocha => !settings.lens.web_search.bocha_api_key.trim().is_empty(),
        WebSearchProvider::Zhipu => !settings.lens.web_search.zhipu_api_key.trim().is_empty(),
        WebSearchProvider::Tinyfish => !settings.lens.web_search.tinyfish_api_key.trim().is_empty(),
        WebSearchProvider::TinyfishMcp => tinyfish_mcp_configured(settings),
        WebSearchProvider::Searxng => !settings.lens.web_search.searxng_base_url.trim().is_empty(),
        WebSearchProvider::Kimi => !settings.lens.web_search.kimi_api_key.trim().is_empty(),
        WebSearchProvider::Keenable => true,
        WebSearchProvider::Specstream => !settings
            .lens
            .web_search
            .specstream_api_key
            .trim()
            .is_empty(),
        WebSearchProvider::Sofya => !settings.lens.web_search.sofya_api_key.trim().is_empty(),
        WebSearchProvider::Unknown => false,
    }
}

pub fn web_search_configured(settings: &Settings) -> bool {
    web_search_provider_configured(settings, settings.lens.web_search.provider)
}

pub fn web_fetch_configured(settings: &Settings) -> bool {
    kivio_providers::web_search::resolved_fetch_provider(&settings.lens.web_search)
        .is_some_and(|provider| web_search_provider_configured(settings, provider))
}

pub fn skill_runtime_tools_enabled(settings: &Settings) -> bool {
    settings.chat_tools.native_tools.skill_runtime
}

pub fn list_skill_tool_defs(settings: &Settings) -> Vec<ChatToolDefinition> {
    if skill_runtime_tools_enabled(settings) {
        native_skill_tools()
    } else {
        Vec::new()
    }
}

pub fn file_mutation_tool_result(result: FileMutationResult) -> Result<McpToolCallResult, String> {
    let content = result.model_content();
    let is_error = !result.ok;
    let structured = serde_json::to_value(&result)
        .map_err(|err| format!("Serialize file mutation result failed: {err}"))?;
    Ok(McpToolCallResult {
        content,
        is_error,
        raw: structured.clone(),
        artifacts: Vec::new(),
        structured_content: Some(structured),
        follow_up_user_messages: Vec::new(),
    })
}

pub fn read_file_tool_result(result: ReadFileResult) -> Result<McpToolCallResult, String> {
    let structured = serde_json::to_value(&result)
        .map_err(|err| format!("Serialize read_file result failed: {err}"))?;
    let content = format_read_file_for_model(&result);
    Ok(McpToolCallResult {
        content,
        is_error: false,
        raw: structured.clone(),
        artifacts: Vec::new(),
        structured_content: Some(structured),
        follow_up_user_messages: Vec::new(),
    })
}

fn format_read_file_for_model(result: &ReadFileResult) -> String {
    let mut out = format!(
        "{} — lines {}-{} of {}",
        result.path, result.start_line, result.end_line, result.total_lines
    );
    if !result.content.is_empty() {
        let start = result.start_line.max(1);
        out.push('\n');
        let numbered: Vec<String> = result
            .content
            .lines()
            .enumerate()
            .map(|(i, line)| format!("{:>6}\t{}", start + i, line))
            .collect();
        out.push_str(&numbered.join("\n"));
    }
    let footer = read_continuation_footer(result);
    if !footer.is_empty() {
        out.push_str("\n\n");
        out.push_str(&footer);
    }
    out
}

fn read_continuation_footer(result: &ReadFileResult) -> String {
    if !result.warnings.is_empty() {
        return result.warnings.join("\n");
    }
    match (result.truncated, result.next_offset) {
        (true, Some(next)) => format!("[More lines in file. Use offset={next} to continue.]"),
        (true, None) => "[Output truncated.]".to_string(),
        (false, _) => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::manager::{McpManagerConfig, McpSettingsPersistence};
    use crate::mcp::state::McpRuntimeState;
    use crate::mcp::types::mcp_tool_visible_to;
    use std::sync::Arc;

    struct TestRegistryState {
        settings: parking_lot::RwLock<Settings>,
        runtime: McpRuntimeState,
        http: reqwest::Client,
        usage_dir: std::path::PathBuf,
    }

    impl McpSettingsPersistence for TestRegistryState {
        fn store_refreshed_server(&self, _sink: McpEventSink<'_>, server: &ChatMcpServer) {
            let mut guard = self.settings.write();
            crate::mcp::manager::apply_refreshed_auth_to_settings(&mut guard, server);
        }

        fn latest_settings(&self) -> Settings {
            self.settings.read().clone()
        }
    }

    impl TestRegistryState {
        fn new() -> Self {
            let usage_dir =
                std::env::temp_dir().join(format!("kivio-mcp-reg-test-{}", uuid::Uuid::new_v4()));
            Self {
                settings: parking_lot::RwLock::new(Settings::default()),
                runtime: McpRuntimeState::load(&usage_dir),
                http: kivio_providers::api::shared_mcp_http_client(),
                usage_dir,
            }
        }

        fn manager(&self) -> McpManager<'_> {
            let config = McpManagerConfig::from_settings(&self.settings.read());
            McpManager::new(&self.runtime, self.http.clone(), config, self)
        }
    }

    #[test]
    fn read_file_tool_result_preserves_structured_content() {
        let result = ReadFileResult {
            path: "src/App.tsx".to_string(),
            resolved_path: "/tmp/project/src/App.tsx".to_string(),
            content: "alpha\nbeta".to_string(),
            total_lines: 2,
            start_line: 1,
            end_line: 2,
            truncated: false,
            file_size: 10,
            next_offset: None,
            warnings: Vec::new(),
        };

        let output = read_file_tool_result(result).expect("tool result");
        let structured = output
            .structured_content
            .as_ref()
            .expect("structured content");

        assert!(!output.is_error);
        assert_eq!(output.raw, *structured);
        assert_eq!(structured["path"], "src/App.tsx");
        assert_eq!(structured["resolved_path"], "/tmp/project/src/App.tsx");
        assert_eq!(structured["content"], "alpha\nbeta");
        assert_eq!(structured["total_lines"], 2);
        assert_eq!(structured["start_line"], 1);
        assert_eq!(structured["end_line"], 2);
        assert_eq!(structured["truncated"], false);
        assert_eq!(structured["file_size"], 10);
        assert_eq!(
            output.content,
            "src/App.tsx — lines 1-2 of 2\n     1\talpha\n     2\tbeta"
        );
    }

    #[test]
    fn runtime_eligibility_rejects_disabled_server_and_accepts_plain_enabled_server() {
        let mut server = ChatMcpServer::default();
        assert!(!mcp_server_is_runtime_eligible(&server));

        server.enabled = true;
        assert!(mcp_server_is_runtime_eligible(&server));
    }

    #[test]
    fn package_runtime_eligibility_tracks_owner_and_server_switches() {
        let root = tempfile::tempdir().unwrap();
        let _scope = crate::plugins::packages::TestPackagesRoot::new(root.path());
        let id = uuid::Uuid::new_v4().to_string();
        let dir = root.path().join(&id);
        fs::create_dir(&dir).unwrap();
        let record = dir.join("record.json");
        let mut server = enabled_server("package-test");
        server.connector_id = Some(format!("plugin:package:{id}"));

        assert!(!mcp_server_is_runtime_eligible(&server), "missing package");
        fs::write(&record, r#"{"enabled":true}"#).unwrap();
        assert!(mcp_server_is_runtime_eligible(&server), "enabled package");
        let settings = settings_with_servers(vec![server.clone()]);
        assert_eq!(select_warmup_servers(&settings, None).len(), 1);
        assert_eq!(
            select_warmup_servers(&settings, Some(&[server.id.clone()])).len(),
            1
        );

        server.enabled = false;
        assert!(!mcp_server_is_runtime_eligible(&server), "disabled server");
        server.enabled = true;
        fs::write(&record, r#"{"enabled":false}"#).unwrap();
        assert!(!mcp_server_is_runtime_eligible(&server), "disabled package");
        assert!(select_warmup_servers(&settings, None).is_empty());
        fs::write(&record, "invalid json").unwrap();
        assert!(!mcp_server_is_runtime_eligible(&server), "broken record");

        for connector in [
            "plugin:package:",
            "plugin:package:invalid",
            "plugin:missing-plugin",
        ] {
            server.connector_id = Some(connector.into());
            assert!(!mcp_server_is_runtime_eligible(&server), "{connector}");
        }
        server.connector_id = Some("connector:example".into());
        assert!(mcp_server_is_runtime_eligible(&server));
    }

    fn enabled_server(id: &str) -> ChatMcpServer {
        ChatMcpServer {
            id: id.to_string(),
            name: format!("{id} server"),
            enabled: true,
            transport: "stdio".to_string(),
            command: "true".to_string(),
            ..ChatMcpServer::default()
        }
    }

    fn settings_with_servers(servers: Vec<ChatMcpServer>) -> Settings {
        let mut settings = Settings::default();
        settings.chat_tools.enabled = true;
        settings.chat_tools.servers = servers;
        settings
    }

    #[test]
    fn warmup_selection_covers_all_eligible_or_the_requested_subset() {
        let mut disabled = enabled_server("off");
        disabled.enabled = false;
        let settings =
            settings_with_servers(vec![enabled_server("a"), enabled_server("b"), disabled]);

        let all = select_warmup_servers(&settings, None);
        assert_eq!(
            all.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(),
            vec!["a", "b"]
        );

        let subset = select_warmup_servers(
            &settings,
            Some(&["b".to_string(), "off".to_string(), "ghost".to_string()]),
        );
        assert_eq!(
            subset.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(),
            vec!["b"]
        );
    }

    #[test]
    fn warmup_selection_is_empty_when_chat_tools_disabled() {
        let mut settings = settings_with_servers(vec![enabled_server("a")]);
        settings.chat_tools.enabled = false;
        assert!(select_warmup_servers(&settings, None).is_empty());
    }

    #[tokio::test]
    async fn excluded_cold_server_does_not_delay_tool_collection() {
        let state = TestRegistryState::new();
        let settings = settings_with_servers(vec![enabled_server("excluded")]);
        let manager = state.manager();
        let result = tokio::time::timeout(
            Duration::from_millis(500),
            collect_enabled_mcp_tool_defs(&manager, None, &settings, Some(&[])),
        )
        .await
        .expect("an excluded server must not start its transport");
        assert!(result.0.is_empty());
        assert!(result.1.is_empty());
        let _ = std::fs::remove_dir_all(&state.usage_dir);
    }

    #[tokio::test]
    async fn passive_catalog_uses_matching_snapshots_without_opening_sessions() {
        let state = TestRegistryState::new();
        let server = enabled_server("passive");
        let settings = settings_with_servers(vec![server.clone()]);
        let manager = state.manager();
        let (tools, pending) = collect_display_mcp_tool_defs(&manager, &settings).await;
        assert!(tools.is_empty());
        assert!(
            pending,
            "an undiscovered server must not look like a server with no tools"
        );
        assert!(state.runtime.sessions_empty().await);

        state.runtime.set_tool_snapshot(
            server.id.clone(),
            crate::mcp::manager::config_fingerprint(&server),
            vec![McpTool {
                name: "cached_tool".into(),
                description: "cached".into(),
                input_schema: serde_json::json!({"type":"object"}),
                output_schema: None,
                annotations: None,
                meta: None,
            }],
        );
        let (tools, pending) = collect_display_mcp_tool_defs(&manager, &settings).await;
        assert!(
            pending,
            "a disk snapshot is not a complete live discovery after restart"
        );
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].name, "cached_tool");
        assert!(state.runtime.sessions_empty().await);

        let mut changed = settings.clone();
        changed.chat_tools.servers[0].command = "different-server-command".into();
        let (tools, pending) = collect_display_mcp_tool_defs(&manager, &changed).await;
        assert!(tools.is_empty());
        assert!(pending);
        let mut disabled = settings.clone();
        disabled.chat_tools.enabled = false;
        let (tools, pending) = collect_display_mcp_tool_defs(&manager, &disabled).await;
        assert!(tools.is_empty());
        assert!(!pending);
        assert!(state.runtime.sessions_empty().await);
        let _ = std::fs::remove_dir_all(&state.usage_dir);
    }

    #[cfg(unix)]
    mod warm_timeout {
        use super::*;
        use std::io::Write;

        fn write_fast_fake_server() -> std::path::PathBuf {
            let script = r#"#!/usr/bin/env python3
import sys, json
while True:
    line = sys.stdin.readline()
    if not line:
        break
    line = line.strip()
    if not line:
        continue
    try:
        msg = json.loads(line)
    except Exception:
        continue
    mid = msg.get("id")
    method = msg.get("method")
    if mid is None:
        continue
    if method == "initialize":
        resp = {"jsonrpc":"2.0","id":mid,"result":{"protocolVersion":"2025-06-18","capabilities":{"tools":{}},"serverInfo":{"name":"fake","version":"1.0.0"}}}
    elif method == "tools/list":
        resp = {"jsonrpc":"2.0","id":mid,"result":{"tools":[{"name":"echo","description":"Echo","inputSchema":{"type":"object"}}]}}
    else:
        resp = {"jsonrpc":"2.0","id":mid,"result":{}}
    sys.stdout.write(json.dumps(resp)+"\n")
    sys.stdout.flush()
"#;
            let mut path = std::env::temp_dir();
            path.push(format!("kivio-fake-mcp-warm-{}.py", uuid::Uuid::new_v4()));
            let mut file = std::fs::File::create(&path).expect("create fake server");
            file.write_all(script.as_bytes())
                .expect("write fake server");
            path
        }

        fn fast_server(script: &std::path::Path) -> ChatMcpServer {
            ChatMcpServer {
                id: "fast".to_string(),
                name: "fast server".to_string(),
                enabled: true,
                transport: "stdio".to_string(),
                command: "python3".to_string(),
                args: vec!["-u".to_string(), script.to_str().unwrap().to_string()],
                ..ChatMcpServer::default()
            }
        }

        fn hanging_server() -> ChatMcpServer {
            ChatMcpServer {
                id: "hang".to_string(),
                name: "hang server".to_string(),
                enabled: true,
                transport: "stdio".to_string(),
                command: "sleep".to_string(),
                args: vec!["120".to_string()],
                ..ChatMcpServer::default()
            }
        }

        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn slow_server_is_bounded_and_fast_server_tools_survive() {
            let script = write_fast_fake_server();
            let state = TestRegistryState::new();
            let settings = settings_with_servers(vec![fast_server(&script), hanging_server()]);
            let manager = state.manager();

            let started = std::time::Instant::now();
            let (tools, unavailable) =
                collect_enabled_mcp_tool_defs(&manager, None, &settings, None).await;
            let elapsed = started.elapsed();

            assert!(
                elapsed < Duration::from_secs(COLD_TOOL_LIST_TIMEOUT.as_secs() + 7),
                "collection must be bounded by the per-server timeout, took {elapsed:?}"
            );
            assert!(
                tools.iter().any(|tool| tool.id == "mcp__fast__echo"),
                "fast server tools must survive the slow sibling: {tools:?}"
            );
            assert_eq!(
                unavailable,
                vec!["hang server".to_string()],
                "the hanging server has no snapshot, so it is unavailable this round"
            );

            manager.mcp_disconnect_all().await;
            let _ = std::fs::remove_file(&script);
            let _ = std::fs::remove_dir_all(&state.usage_dir);
        }

        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn slow_server_with_snapshot_degrades_to_last_known_schema() {
            let state = TestRegistryState::new();
            let server = hanging_server();
            state.runtime.set_tool_snapshot(
                server.id.clone(),
                crate::mcp::manager::config_fingerprint(&server),
                vec![McpTool {
                    name: "cached_tool".to_string(),
                    description: "from snapshot".to_string(),
                    input_schema: serde_json::json!({ "type": "object" }),
                    output_schema: None,
                    annotations: None,
                    meta: None,
                }],
            );
            let settings = settings_with_servers(vec![server]);
            let manager = state.manager();

            let (tools, unavailable) =
                collect_enabled_mcp_tool_defs(&manager, None, &settings, None).await;

            assert!(
                tools.iter().any(|tool| tool.id == "mcp__hang__cached_tool"),
                "timeout with a matching snapshot must degrade to last-known schema: {tools:?}"
            );
            assert!(unavailable.is_empty());

            manager.mcp_disconnect_all().await;
            let _ = std::fs::remove_dir_all(&state.usage_dir);
        }
    }

    #[test]
    fn read_file_tool_result_numbers_from_offset_and_flags_truncation() {
        let result = ReadFileResult {
            path: "src/big.txt".to_string(),
            resolved_path: "/tmp/project/src/big.txt".to_string(),
            content: "line ten\nline eleven".to_string(),
            total_lines: 100,
            start_line: 10,
            end_line: 11,
            truncated: true,
            file_size: 4096,
            next_offset: Some(12),
            warnings: Vec::new(),
        };
        let output = read_file_tool_result(result.clone()).expect("tool result");
        assert_eq!(
            output.content,
            "src/big.txt — lines 10-11 of 100\n    10\tline ten\n    11\tline eleven\n\n[More lines in file. Use offset=12 to continue.]"
        );

        let output = read_file_tool_result(ReadFileResult {
            warnings: vec![
                "[Showing lines 10-11 of 100 (50KB limit). Use offset=12 to continue.]".to_string(),
            ],
            ..result
        })
        .expect("tool result");
        assert!(output.content.ends_with(
            "    11\tline eleven\n\n[Showing lines 10-11 of 100 (50KB limit). Use offset=12 to continue.]"
        ));
        assert!(!output.content.contains("truncated;"));
    }

    fn temp_home(tag: &str) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("kivio-cli-import-{tag}-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).expect("create temp home");
        dir
    }

    #[test]
    fn parse_claude_mcp_reads_top_level_servers() {
        let home = temp_home("claude");
        fs::write(
            home.join(".claude.json"),
            r#"{
              "mcpServers": {
                "codegraph": {
                  "command": "codegraph",
                  "args": ["mcp"],
                  "env": { "CODEGRAPH_DB": "/tmp/cg.db" }
                }
              },
              "projects": {
                "/some/path": { "mcpServers": { "should-skip": { "command": "nope" } } }
              }
            }"#,
        )
        .unwrap();

        let group = parse_claude_mcp(&home);
        assert!(group.available);
        assert_eq!(group.servers.len(), 1);
        let server = &group.servers[0];
        assert_eq!(server.name, "codegraph");
        assert_eq!(server.transport, "stdio");
        assert_eq!(server.command, "codegraph");
        assert_eq!(server.args, vec!["mcp".to_string()]);
        assert_eq!(
            server.env.get("CODEGRAPH_DB").map(String::as_str),
            Some("/tmp/cg.db")
        );
        assert!(!server.enabled);
        assert!(server.connector_id.is_none());

        fs::remove_dir_all(&home).ok();
    }

    #[test]
    fn parse_codex_mcp_reads_toml_env_subtable() {
        let home = temp_home("codex");
        fs::create_dir_all(home.join(".codex")).unwrap();
        fs::write(
            home.join(".codex").join("config.toml"),
            r#"
[mcp_servers.node_repl]
command = "node"
args = ["--experimental-repl-await"]
startup_timeout_sec = 20

[mcp_servers.node_repl.env]
NODE_ENV = "development"
FOO = "bar"
"#,
        )
        .unwrap();

        let group = parse_codex_mcp(&home);
        assert!(group.available);
        assert_eq!(group.servers.len(), 1);
        let server = &group.servers[0];
        assert_eq!(server.name, "node_repl");
        assert_eq!(server.transport, "stdio");
        assert_eq!(server.command, "node");
        assert_eq!(server.args, vec!["--experimental-repl-await".to_string()]);
        assert_eq!(
            server.env.get("NODE_ENV").map(String::as_str),
            Some("development")
        );
        assert_eq!(server.env.get("FOO").map(String::as_str), Some("bar"));

        fs::remove_dir_all(&home).ok();
    }

    #[test]
    fn parse_opencode_mcp_splits_local_command_array() {
        let home = temp_home("opencode");
        fs::create_dir_all(home.join(".config").join("opencode")).unwrap();
        fs::write(
            home.join(".config").join("opencode").join("opencode.json"),
            r#"{
              "mcp": {
                "local-fs": {
                  "type": "local",
                  "command": ["npx", "-y", "@modelcontextprotocol/server-filesystem", "/tmp"],
                  "environment": { "DEBUG": "1" }
                },
                "remote-svc": {
                  "type": "remote",
                  "url": "https://mcp.example.com/mcp",
                  "headers": { "Authorization": "Bearer x" }
                }
              }
            }"#,
        )
        .unwrap();

        let group = parse_opencode_mcp(&home);
        assert!(group.available);
        assert_eq!(group.servers.len(), 2);

        let local = group.servers.iter().find(|s| s.name == "local-fs").unwrap();
        assert_eq!(local.transport, "stdio");
        assert_eq!(local.command, "npx");
        assert_eq!(
            local.args,
            vec![
                "-y".to_string(),
                "@modelcontextprotocol/server-filesystem".to_string(),
                "/tmp".to_string()
            ]
        );
        assert_eq!(local.env.get("DEBUG").map(String::as_str), Some("1"));

        let remote = group
            .servers
            .iter()
            .find(|s| s.name == "remote-svc")
            .unwrap();
        assert_eq!(remote.transport, "streamable_http");
        assert_eq!(remote.url, "https://mcp.example.com/mcp");
        assert_eq!(
            remote.headers.get("Authorization").map(String::as_str),
            Some("Bearer x")
        );

        fs::remove_dir_all(&home).ok();
    }

    #[test]
    fn parsers_return_unavailable_group_when_config_missing() {
        let home = temp_home("missing");
        assert!(!parse_claude_mcp(&home).available);
        assert!(!parse_codex_mcp(&home).available);
        assert!(!parse_opencode_mcp(&home).available);
        assert!(!parse_pi_mcp(&home).available);
        fs::remove_dir_all(&home).ok();
    }

    #[test]
    fn parse_pi_mcp_merges_layers_and_dedupes_by_name() {
        let home = temp_home("pi");
        fs::create_dir_all(home.join(".pi").join("agent")).unwrap();
        fs::write(
            home.join(".pi").join("agent").join("mcp.json"),
            r#"{
              "mcpServers": {
                "shared": { "command": "pi-owned", "args": ["stdio"] }
              }
            }"#,
        )
        .unwrap();
        fs::create_dir_all(home.join(".config").join("mcp")).unwrap();
        fs::write(
            home.join(".config").join("mcp").join("mcp.json"),
            r#"{
              "mcpServers": {
                "shared": { "command": "should-lose" },
                "remote": { "url": "https://mcp.example.com/mcp", "headers": { "X-Token": "t" } }
              }
            }"#,
        )
        .unwrap();

        let group = parse_pi_mcp(&home);
        assert!(group.available);
        assert_eq!(group.servers.len(), 2);
        let shared = group
            .servers
            .iter()
            .find(|server| server.name == "shared")
            .expect("shared server");
        assert_eq!(shared.command, "pi-owned");
        assert_eq!(shared.transport, "stdio");
        let remote = group
            .servers
            .iter()
            .find(|server| server.name == "remote")
            .expect("remote server");
        assert_eq!(remote.url, "https://mcp.example.com/mcp");
        assert_eq!(remote.transport, "streamable_http");

        fs::remove_dir_all(&home).ok();
    }

    #[test]
    fn parse_pi_mcp_skips_corrupt_layer_but_reads_others() {
        let home = temp_home("pi-corrupt");
        fs::create_dir_all(home.join(".pi").join("agent")).unwrap();
        fs::write(home.join(".pi").join("agent").join("mcp.json"), "{ nope").unwrap();
        fs::create_dir_all(home.join(".agents")).unwrap();
        fs::write(
            home.join(".agents").join("mcp.json"),
            r#"{ "mcpServers": { "ok": { "command": "run" } } }"#,
        )
        .unwrap();

        let group = parse_pi_mcp(&home);
        assert!(group.available);
        assert_eq!(group.servers.len(), 1);
        assert_eq!(group.servers[0].name, "ok");

        fs::remove_dir_all(&home).ok();
    }

    #[test]
    fn parse_pi_mcp_layers_reads_relocated_agent_dir() {
        let home = temp_home("pi-relocated");
        let agent = home.join("custom-pi");
        fs::create_dir_all(&agent).unwrap();
        fs::write(
            agent.join("mcp.json"),
            r#"{ "mcpServers": { "moved": { "command": "run" } } }"#,
        )
        .unwrap();
        fs::create_dir_all(home.join(".config").join("mcp")).unwrap();
        fs::write(
            home.join(".config").join("mcp").join("mcp.json"),
            r#"{ "mcpServers": { "shared": { "command": "shared" } } }"#,
        )
        .unwrap();

        let group = parse_pi_mcp_layers([
            agent.join("mcp.json"),
            home.join(".config").join("mcp").join("mcp.json"),
            home.join(".agents").join("mcp.json"),
            home.join(".agents").join("mcp").join("mcp.json"),
        ]);
        assert!(group.available);
        assert_eq!(group.servers.len(), 2);
        assert!(group.servers.iter().any(|server| server.name == "moved"));
        assert!(group.servers.iter().any(|server| server.name == "shared"));

        fs::remove_dir_all(&home).ok();
    }

    #[test]
    fn parsers_degrade_to_empty_group_on_corrupt_config() {
        let home = temp_home("corrupt");
        fs::write(home.join(".claude.json"), "{ not valid json").unwrap();
        fs::create_dir_all(home.join(".codex")).unwrap();
        fs::write(home.join(".codex").join("config.toml"), "= broken toml =").unwrap();
        fs::create_dir_all(home.join(".config").join("opencode")).unwrap();
        fs::write(
            home.join(".config").join("opencode").join("opencode.json"),
            "not json at all",
        )
        .unwrap();

        let claude = parse_claude_mcp(&home);
        assert!(claude.available);
        assert!(claude.servers.is_empty());
        let codex = parse_codex_mcp(&home);
        assert!(codex.available);
        assert!(codex.servers.is_empty());
        let opencode = parse_opencode_mcp(&home);
        assert!(opencode.available);
        assert!(opencode.servers.is_empty());

        fs::remove_dir_all(&home).ok();
    }

    #[test]
    fn tools_from_mcp_hides_app_only_tools_and_extract_mcp_app_resource_validates_mime() {
        use base64::Engine as _;
        let server = ChatMcpServer {
            id: "srv-app".into(),
            name: "App Server".into(),
            enabled: true,
            transport: "stdio".into(),
            url: String::new(),
            command: "app".into(),
            args: Vec::new(),
            env: std::collections::HashMap::new(),
            headers: std::collections::HashMap::new(),
            cwd: None,
            enabled_tools: Vec::new(),
            connector_id: None,
            auth: None,
        };
        let defs = tools_from_mcp(
            &server,
            vec![
                McpTool {
                    name: "public_widget".into(),
                    description: String::new(),
                    input_schema: serde_json::json!({ "type": "object" }),
                    output_schema: None,
                    annotations: None,
                    meta: Some(serde_json::json!({
                        "ui": { "resourceUri": "ui://app/main", "visibility": ["model", "app"] }
                    })),
                },
                McpTool {
                    name: "private_refresh".into(),
                    description: String::new(),
                    input_schema: serde_json::json!({ "type": "object" }),
                    output_schema: None,
                    annotations: None,
                    meta: Some(serde_json::json!({
                        "ui": { "visibility": ["app"] }
                    })),
                },
            ],
        );
        assert_eq!(defs.len(), 1);
        assert_eq!(defs[0].name, "public_widget");
        assert_eq!(defs[0].mcp_app_resource_uri(), Some("ui://app/main"));

        let encoded = base64::engine::general_purpose::STANDARD.encode("<h1>Hello</h1>");
        let (html, mime, csp, prefers_border) =
            extract_mcp_app_resource(&[kivio_agent_sdk::mcp::McpResourceContents::Blob {
                uri: "ui://app/main".into(),
                mime_type: Some("text/html;profile=mcp-app".into()),
                blob: encoded,
                meta: Some(serde_json::json!({
                    "ui": {
                        "prefersBorder": true,
                        "csp": { "connectDomains": ["https://api.app.example"] }
                    }
                })),
            }])
            .expect("decode valid MCP App blob");
        assert_eq!(html, "<h1>Hello</h1>");
        assert_eq!(mime, "text/html;profile=mcp-app");
        assert!(prefers_border);
        assert!(csp
            .unwrap()
            .contains("connect-src https://api.app.example;"));

        assert!(
            extract_mcp_app_resource(&[kivio_agent_sdk::mcp::McpResourceContents::Text {
                uri: "ui://app/main".into(),
                mime_type: Some("application/json".into()),
                text: "{}".into(),
                meta: None,
            }])
            .is_err()
        );
    }

    #[test]
    fn mcp_app_tool_visibility_requires_app_audience_when_declared() {
        let mut tool = McpTool {
            name: "read_status".into(),
            description: String::new(),
            input_schema: serde_json::json!({ "type": "object" }),
            output_schema: None,
            annotations: None,
            meta: None,
        };
        assert!(mcp_tool_visible_to(&tool, "app"));
        tool.meta = Some(serde_json::json!({ "ui": { "visibility": ["model"] } }));
        assert!(!mcp_tool_visible_to(&tool, "app"));
        tool.meta = Some(serde_json::json!({ "ui": { "visibility": ["app"] } }));
        assert!(mcp_tool_visible_to(&tool, "app"));
        assert!(!mcp_tool_visible_to(&tool, "model"));
    }

    #[test]
    fn find_runtime_mcp_server_rejects_when_chat_tools_disabled() {
        let mut settings = settings_with_servers(vec![enabled_server("s1")]);
        assert!(find_runtime_mcp_server(&settings, "s1").is_ok());
        settings.chat_tools.enabled = false;
        assert!(find_runtime_mcp_server(&settings, "s1").is_err());
    }

    #[test]
    fn parse_codex_mcp_supports_http_servers_and_coerces_scalar_env() {
        let home = temp_home("codex-http");
        fs::create_dir_all(home.join(".codex")).unwrap();
        fs::write(
            home.join(".codex").join("config.toml"),
            r#"
[mcp_servers.remote_api]
url = "https://mcp.example.com/mcp"

[mcp_servers.remote_api.http_headers]
Authorization = "Bearer abc"
X-Version = 2

[mcp_servers.local_svc]
command = "node"
args = ["server.js"]

[mcp_servers.local_svc.env]
PORT = 8080
DEBUG = true

[mcp_servers.broken_empty]
enabled = true
"#,
        )
        .unwrap();

        let group = parse_codex_mcp(&home);
        assert!(group.available);
        assert_eq!(group.servers.len(), 2);
        assert_eq!(group.servers[0].name, "local_svc");
        assert_eq!(group.servers[0].transport, "stdio");
        assert_eq!(
            group.servers[0].env.get("PORT").map(String::as_str),
            Some("8080")
        );
        assert_eq!(
            group.servers[0].env.get("DEBUG").map(String::as_str),
            Some("true")
        );

        assert_eq!(group.servers[1].name, "remote_api");
        assert_eq!(group.servers[1].transport, "streamable_http");
        assert_eq!(group.servers[1].url, "https://mcp.example.com/mcp");
        assert_eq!(
            group.servers[1]
                .headers
                .get("Authorization")
                .map(String::as_str),
            Some("Bearer abc")
        );
        assert_eq!(
            group.servers[1]
                .headers
                .get("X-Version")
                .map(String::as_str),
            Some("2")
        );

        fs::remove_dir_all(&home).ok();
    }

    #[test]
    fn parse_opencode_mcp_supports_jsonc_and_resilient_entries() {
        let home = temp_home("opencode-jsonc");
        fs::create_dir_all(home.join(".config").join("opencode")).unwrap();
        fs::write(
            home.join(".config").join("opencode").join("opencode.jsonc"),
            r#"{
              // JSONC comment and trailing comma
              "mcp": {
                "bad-entry": "not-an-object",
                "good-local": {
                  "type": "local",
                  "command": ["npx", "-y", "demo-mcp"],
                  "environment": { "PORT": 3000, },
                },
              }
            }"#,
        )
        .unwrap();

        let group = parse_opencode_mcp(&home);
        assert!(group.available);
        assert_eq!(group.servers.len(), 1);
        assert_eq!(group.servers[0].name, "good-local");
        assert_eq!(
            group.servers[0].env.get("PORT").map(String::as_str),
            Some("3000")
        );
        fs::remove_dir_all(&home).ok();
    }

    #[test]
    fn normalize_imported_transport_handles_streamable_http_and_explicit_stdio() {
        assert_eq!(
            normalize_imported_transport(Some("streamable-http"), "https://x.test/mcp"),
            "streamable_http"
        );
        assert_eq!(
            normalize_imported_transport(Some("stdio"), "https://ignored.example"),
            "stdio"
        );
    }

    #[test]
    fn web_search_and_skill_tool_helpers_work_standalone() {
        let settings = Settings::default();
        assert!(
            !list_skill_tool_defs(&settings).is_empty() || !skill_runtime_tools_enabled(&settings)
        );
        assert!(web_search_provider_configured(
            &settings,
            WebSearchProvider::Keenable
        ));
        let _ = Arc::new(settings);
    }
}
