//! Unified `@`-mentionable Plugin, Connector, and MCP discovery + mention matching
//! across Kivio's built-in Agent runtime and all 10 external CLI runtimes.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

pub use kivio_external_agents::composer_plugins::{
    encode_local_icon_file, resolve_icon_candidate, resolve_plugin_dir_icons, ComposerPluginItem,
    COMPOSER_PLUGINS_CACHE_TTL, COMPOSER_PLUGINS_EMPTY_TTL,
};

use crate::host::{AppHandle, Manager, State};
use rmcp::model::IconTheme;
use serde_json::Value;

use crate::external_agents::detection::detect_availability_single;
use crate::external_agents::registry::get_agent_def;
use crate::external_agents::spawn::resolve_binary;
use crate::settings::{ChatMcpServer, Settings, WebSearchProvider};
use crate::state::AppState;

fn is_mention_boundary_char(ch: char) -> bool {
    ch.is_whitespace()
        || matches!(
            ch,
            '，' | '。'
                | '！'
                | '？'
                | '；'
                | '：'
                | '（'
                | '）'
                | '【'
                | '】'
                | ','
                | '.'
                | '!'
                | '?'
                | ';'
                | ':'
                | '('
                | ')'
                | '['
                | ']'
        )
        || ('\u{4E00}'..='\u{9FFF}').contains(&ch)
        || ('\u{3040}'..='\u{30FF}').contains(&ch)
        || ('\u{AC00}'..='\u{D7AF}').contains(&ch)
}

/// Finds `@Name` or `@`Name`` mentions in `text` (outside backtick code spans unless preceded by `@`)
/// that match `candidates` (longest name/slug match wins).
pub fn find_mentioned_plugin_items<'a>(
    text: &str,
    candidates: &'a [ComposerPluginItem],
) -> Vec<&'a ComposerPluginItem> {
    if !text.contains('@') || candidates.is_empty() {
        return Vec::new();
    }
    let mut keys: Vec<(String, &'a ComposerPluginItem)> = Vec::new();
    for item in candidates {
        let name_lower = item.name.trim().to_lowercase();
        if !name_lower.is_empty() {
            keys.push((name_lower, item));
        }
        if let Some(slug) = item
            .slug
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let slug_lower = slug.to_lowercase();
            if slug_lower != item.name.trim().to_lowercase() {
                keys.push((slug_lower, item));
            }
        }
    }
    keys.sort_by(|a, b| b.0.len().cmp(&a.0.len()));

    let mut matched = Vec::new();
    let mut seen_ids = HashSet::new();
    let bytes = text.as_bytes();
    let mut i = 0usize;
    let mut in_code_fence: Option<usize> = None;

    while i < bytes.len() {
        if bytes[i] == b'`' {
            let mut end = i + 1;
            while end < bytes.len() && bytes[end] == b'`' {
                end += 1;
            }
            let fence_len = end - i;
            match in_code_fence {
                None => in_code_fence = Some(fence_len),
                Some(open_len) if open_len == fence_len => in_code_fence = None,
                _ => {}
            }
            i = end;
            continue;
        }
        if in_code_fence.is_some() {
            let ch = text[i..].chars().next().unwrap_or(' ');
            i += ch.len_utf8();
            continue;
        }
        if bytes[i] == b'@' {
            let valid_before = if i == 0 {
                true
            } else {
                text[..i]
                    .chars()
                    .next_back()
                    .is_some_and(is_mention_boundary_char)
            };
            if valid_before {
                let after = &text[i + 1..];
                if after.starts_with('`') {
                    let mut ticks = 0usize;
                    while after.as_bytes().get(ticks) == Some(&b'`') {
                        ticks += 1;
                    }
                    let fence = &after[..ticks];
                    let rest = &after[ticks..];
                    if let Some(close_rel) = rest.find(fence) {
                        let inner = rest[..close_rel].trim().to_lowercase();
                        for (key, item) in &keys {
                            if inner == *key {
                                if seen_ids.insert(item.id.as_str()) {
                                    matched.push(*item);
                                }
                                break;
                            }
                        }
                        i += 1 + ticks + close_rel + ticks;
                        continue;
                    }
                } else {
                    let after_lower = after.to_lowercase();
                    let mut consumed = 0usize;
                    for (key, item) in &keys {
                        if after_lower.starts_with(key.as_str()) {
                            // Map lowercase byte len carefully back via char count
                            let key_chars = key.chars().count();
                            let orig_slice: String = after.chars().take(key_chars).collect();
                            if orig_slice.to_lowercase() == *key {
                                let next_ch = after[orig_slice.len()..].chars().next();
                                let boundary_after = match next_ch {
                                    None => true,
                                    Some(c) => {
                                        !c.is_ascii_alphanumeric()
                                            && c != '_'
                                            && c != '-'
                                            && c != '@'
                                            && c != '.'
                                    }
                                };
                                if boundary_after {
                                    if seen_ids.insert(item.id.as_str()) {
                                        matched.push(*item);
                                    }
                                    consumed = 1 + orig_slice.len();
                                    break;
                                }
                            }
                        }
                    }
                    if consumed > 0 {
                        i += consumed;
                        continue;
                    }
                }
            }
        }
        let ch = text[i..].chars().next().unwrap_or(' ');
        i += ch.len_utf8();
    }
    matched
}

fn server_needs_auth(server: &ChatMcpServer, error_msg: Option<&str>) -> bool {
    if let Some(msg) = error_msg {
        let lower = msg.to_ascii_lowercase();
        if lower.contains("401")
            || lower.contains("unauthorized")
            || lower.contains("oauth")
            || lower.contains("not logged in")
            || lower.contains("authentication")
        {
            return true;
        }
    }
    if server
        .connector_id
        .as_deref()
        .is_some_and(|c| !c.trim().is_empty() && !c.starts_with("plugin:"))
    {
        let has_token = server
            .auth
            .as_ref()
            .is_some_and(|a| !a.access_token.trim().is_empty());
        let has_header = server
            .headers
            .iter()
            .any(|(k, v)| k.eq_ignore_ascii_case("authorization") && !v.trim().is_empty());
        if !has_token && !has_header && server.transport != "stdio" {
            return true;
        }
    }
    false
}

fn web_search_extra_servers(settings: &Settings) -> Vec<ChatMcpServer> {
    let ws = &settings.lens.web_search;
    let mut out = Vec::new();
    let uses_tinyfish = matches!(ws.provider, WebSearchProvider::TinyfishMcp)
        || matches!(ws.fetch_provider, Some(WebSearchProvider::TinyfishMcp));
    let tinyfish_has_auth = ws.tinyfish_mcp_auth.as_ref().is_some_and(|a| {
        !a.access_token.trim().is_empty()
            || a.refresh_token
                .as_deref()
                .is_some_and(|r| !r.trim().is_empty())
    });
    if uses_tinyfish || tinyfish_has_auth {
        let mut headers = HashMap::new();
        if tinyfish_has_auth {
            headers.insert("Authorization".into(), "Bearer present".into());
        }
        let url = ws.tinyfish_mcp_url.trim();
        out.push(ChatMcpServer {
            id: "tinyfish-mcp".into(),
            name: "TinyFish".into(),
            enabled: uses_tinyfish,
            transport: "streamable_http".into(),
            url: if url.is_empty() {
                "https://agent.tinyfish.ai/mcp".to_string()
            } else {
                url.to_string()
            },
            command: String::new(),
            args: Vec::new(),
            env: HashMap::new(),
            headers,
            cwd: None,
            enabled_tools: Vec::new(),
            connector_id: Some("tinyfish".into()),
            auth: None,
        });
    }
    let uses_exa = matches!(ws.provider, WebSearchProvider::ExaMcp)
        || matches!(ws.fetch_provider, Some(WebSearchProvider::ExaMcp));
    let exa_url = ws.exa_mcp_url.trim();
    if uses_exa && !exa_url.is_empty() {
        out.push(ChatMcpServer {
            id: "exa-mcp".into(),
            name: "Exa".into(),
            enabled: true,
            transport: "streamable_http".into(),
            url: exa_url.to_string(),
            command: String::new(),
            args: Vec::new(),
            env: HashMap::new(),
            headers: HashMap::new(),
            cwd: None,
            enabled_tools: Vec::new(),
            connector_id: None,
            auth: None,
        });
    }
    out
}

pub async fn list_builtin_composer_plugins(
    app: &AppHandle,
    state: &AppState,
) -> Vec<ComposerPluginItem> {
    let mut items = Vec::new();
    let mut covered_package_ids = HashSet::new();
    let mut covered_names = HashSet::new();

    if let Ok(snapshot) = crate::market::market_snapshot(app.clone()).await {
        if let Some(plugins) = snapshot.get("plugins").and_then(Value::as_array) {
            for entry in plugins {
                let Some(local) = entry.get("local").filter(|v| !v.is_null()) else {
                    continue;
                };
                if local.get("status").and_then(Value::as_str) != Some("ready") {
                    continue;
                }
                if let Some(pkg_id) = local.get("packageId").and_then(Value::as_str) {
                    covered_package_ids.insert(pkg_id.to_string());
                }
                let manifest = &entry["manifest"];
                let Some(id) = manifest.get("id").and_then(Value::as_str) else {
                    continue;
                };
                let name = manifest
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or(id)
                    .trim();
                if name.is_empty() {
                    continue;
                }
                let enabled = local
                    .get("enabled")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                let icon_url = resolve_icon_candidate(manifest.get("icon").and_then(Value::as_str));
                let summary = manifest
                    .get("summary")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                covered_names.insert(name.to_lowercase());
                items.push(ComposerPluginItem {
                    id: format!("kivio-market:{id}"),
                    name: name.to_string(),
                    slug: Some(id.to_string()),
                    kind: "plugin".into(),
                    status: if enabled { "connected" } else { "disabled" }.into(),
                    description: summary,
                    icon_url,
                    icon_dark_url: None,
                    mention_uri: None,
                    settings_target: "plugins".into(),
                    settings_plugin_id: Some(id.to_string()),
                    runtime_ref_id: Some(id.to_string()),
                });
            }
        }
    }

    if let Ok(statuses) = crate::plugins::list_plugin_statuses_cached_with_state(state) {
        for plugin in statuses {
            if !plugin.installed || covered_names.contains(&plugin.name.to_lowercase()) {
                continue;
            }
            covered_names.insert(plugin.name.to_lowercase());
            items.push(ComposerPluginItem {
                id: format!("kivio-catalog:{}", plugin.id),
                name: plugin.name,
                slug: Some(plugin.id.clone()),
                kind: "plugin".into(),
                status: if plugin.enabled {
                    "connected"
                } else {
                    "disabled"
                }
                .into(),
                description: (!plugin.description.trim().is_empty()).then_some(plugin.description),
                icon_url: None,
                icon_dark_url: None,
                mention_uri: None,
                settings_target: "plugins".into(),
                settings_plugin_id: Some(plugin.id.clone()),
                runtime_ref_id: Some(plugin.id),
            });
        }
    }

    if let Ok(packages) = crate::plugins::packages::plugin_packages_list().await {
        for pkg in packages {
            if covered_package_ids.contains(&pkg.id)
                || covered_names.contains(&pkg.name.to_lowercase())
            {
                continue;
            }
            covered_names.insert(pkg.name.to_lowercase());
            items.push(ComposerPluginItem {
                id: format!("kivio-package:{}", pkg.id),
                name: pkg.name,
                slug: pkg.marketplace.as_ref().map(|m| m.plugin.clone()),
                kind: "plugin".into(),
                status: if pkg.enabled { "connected" } else { "disabled" }.into(),
                description: (!pkg.description.trim().is_empty()).then_some(pkg.description),
                icon_url: None,
                icon_dark_url: None,
                mention_uri: None,
                settings_target: "plugins".into(),
                settings_plugin_id: Some(format!("package:{}", pkg.id)),
                runtime_ref_id: Some(pkg.id),
            });
        }
    }

    let settings = state.settings_read().clone();
    let mut all_servers = settings.chat_tools.servers.clone();
    let seen_urls: HashSet<String> = all_servers
        .iter()
        .map(|s| s.url.trim().trim_end_matches('/').to_ascii_lowercase())
        .filter(|u| !u.is_empty())
        .collect();
    for extra in web_search_extra_servers(&settings) {
        let key = extra.url.trim().trim_end_matches('/').to_ascii_lowercase();
        if !seen_urls.contains(&key) {
            all_servers.push(extra);
        }
    }

    for server in all_servers {
        let name = server.name.trim();
        if name.is_empty() || name.eq_ignore_ascii_case(crate::app_mcp::SERVER_NAME) {
            continue;
        }
        let is_plugin_srv = server.id.starts_with("plugin-")
            || server
                .connector_id
                .as_deref()
                .is_some_and(|c| c.starts_with("plugin:"));
        if is_plugin_srv && covered_names.contains(&name.to_lowercase()) {
            continue;
        }
        let snap = state.mcp_server_state(&server.id).await;
        let err_msg = match &snap.state {
            crate::mcp::manager::McpServerState::Error { message } => Some(message.as_str()),
            _ => None,
        };
        let status = if server_needs_auth(&server, err_msg) {
            "needs_auth"
        } else if !server.enabled {
            "disabled"
        } else {
            "connected"
        };
        let neutral_icon = snap
            .icons
            .iter()
            .find(|i| i.theme.is_none())
            .or_else(|| snap.icons.first());
        let light_icon = snap
            .icons
            .iter()
            .find(|i| i.theme == Some(IconTheme::Light))
            .or(neutral_icon)
            .map(|i| i.src.clone());
        let dark_icon = snap
            .icons
            .iter()
            .find(|i| i.theme == Some(IconTheme::Dark))
            .or(neutral_icon)
            .map(|i| i.src.clone());
        let is_connector = server
            .connector_id
            .as_deref()
            .is_some_and(|c| !c.trim().is_empty());
        items.push(ComposerPluginItem {
            id: format!("kivio-mcp:{}", server.id),
            name: name.to_string(),
            slug: server.connector_id.clone(),
            kind: if is_plugin_srv || is_connector {
                "plugin"
            } else {
                "mcp"
            }
            .into(),
            status: status.into(),
            description: if !server.url.trim().is_empty() {
                Some(server.url.clone())
            } else if !server.command.trim().is_empty() {
                Some(server.command.clone())
            } else {
                None
            },
            icon_url: light_icon,
            icon_dark_url: dark_icon,
            mention_uri: None,
            settings_target: "mcp".into(),
            settings_plugin_id: None,
            runtime_ref_id: Some(server.id),
        });
    }

    sort_plugin_items(&mut items);
    items
}

pub(crate) fn sort_plugin_items(items: &mut [ComposerPluginItem]) {
    let status_rank = |s: &str| match s {
        "connected" => 0u8,
        "needs_auth" => 1u8,
        _ => 2u8,
    };
    let kind_rank = |k: &str| if k == "plugin" { 0u8 } else { 1u8 };
    // Preserve natural runtime/catalog ordering within each status & kind group.
    items.sort_by(|a, b| {
        status_rank(&a.status)
            .cmp(&status_rank(&b.status))
            .then_with(|| kind_rank(&a.kind).cmp(&kind_rank(&b.kind)))
    });
}

fn parse_mcp_json_servers(
    path: &Path,
    agent_tag: &str,
    out: &mut Vec<ComposerPluginItem>,
    seen: &mut HashSet<String>,
) {
    let Ok(raw) = fs::read_to_string(path) else {
        return;
    };
    let Ok(json) = serde_json::from_str::<Value>(&raw) else {
        return;
    };
    let Some(map) = json
        .get("mcpServers")
        .or_else(|| json.get("mcp_servers"))
        .and_then(Value::as_object)
    else {
        return;
    };
    for (name, cfg) in map {
        let trimmed = name.trim();
        if trimmed.is_empty()
            || trimmed.eq_ignore_ascii_case(crate::app_mcp::SERVER_NAME)
            || !seen.insert(trimmed.to_lowercase())
        {
            continue;
        }
        let disabled = cfg.get("disabled").and_then(Value::as_bool) == Some(true)
            || cfg.get("enabled").and_then(Value::as_bool) == Some(false);
        let desc = cfg
            .get("url")
            .and_then(Value::as_str)
            .or_else(|| cfg.get("command").and_then(Value::as_str))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        out.push(ComposerPluginItem {
            id: format!("{agent_tag}-mcp:{trimmed}"),
            name: trimmed.to_string(),
            slug: None,
            kind: "mcp".into(),
            status: if disabled { "disabled" } else { "connected" }.into(),
            description: desc,
            icon_url: None,
            icon_dark_url: None,
            mention_uri: None,
            settings_target: "cli".into(),
            settings_plugin_id: None,
            runtime_ref_id: Some(trimmed.to_string()),
        });
    }
}

fn parse_mcp_toml_servers(
    path: &Path,
    agent_tag: &str,
    out: &mut Vec<ComposerPluginItem>,
    seen: &mut HashSet<String>,
) {
    let Ok(raw) = fs::read_to_string(path) else {
        return;
    };
    let Ok(doc) = toml::from_str::<toml::Value>(&raw) else {
        return;
    };
    let Some(map) = doc
        .get("mcp_servers")
        .or_else(|| doc.get("mcp"))
        .or_else(|| doc.get("mcpServers"))
        .and_then(toml::Value::as_table)
    else {
        return;
    };
    for (name, cfg) in map {
        let trimmed = name.trim();
        if trimmed.is_empty()
            || trimmed.eq_ignore_ascii_case(crate::app_mcp::SERVER_NAME)
            || !seen.insert(trimmed.to_lowercase())
        {
            continue;
        }
        let disabled = cfg.get("disabled").and_then(toml::Value::as_bool) == Some(true)
            || cfg.get("enabled").and_then(toml::Value::as_bool) == Some(false);
        let desc = cfg
            .get("url")
            .and_then(toml::Value::as_str)
            .or_else(|| cfg.get("command").and_then(toml::Value::as_str))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        out.push(ComposerPluginItem {
            id: format!("{agent_tag}-mcp:{trimmed}"),
            name: trimmed.to_string(),
            slug: None,
            kind: "mcp".into(),
            status: if disabled { "disabled" } else { "connected" }.into(),
            description: desc,
            icon_url: None,
            icon_dark_url: None,
            mention_uri: None,
            settings_target: "cli".into(),
            settings_plugin_id: None,
            runtime_ref_id: Some(trimmed.to_string()),
        });
    }
}

fn collect_claude_items(home: Option<&Path>, cwd: &Path) -> Vec<ComposerPluginItem> {
    let mut items = Vec::new();
    let mut seen_plugins = HashSet::new();
    let mut enabled_map: HashMap<String, bool> = HashMap::new();

    if let Some(home) = home {
        if let Ok(raw) = fs::read_to_string(home.join(".claude").join("settings.json")) {
            if let Ok(json) = serde_json::from_str::<Value>(&raw) {
                if let Some(obj) = json.get("enabledPlugins").and_then(Value::as_object) {
                    for (key, val) in obj {
                        if let Some(flag) = val.as_bool() {
                            enabled_map.insert(key.clone(), flag);
                        }
                    }
                }
            }
        }
        if let Ok(raw) = fs::read_to_string(
            home.join(".claude")
                .join("plugins")
                .join("installed_plugins.json"),
        ) {
            if let Ok(json) = serde_json::from_str::<Value>(&raw) {
                let plugins_obj = json
                    .get("plugins")
                    .and_then(Value::as_object)
                    .or_else(|| json.as_object());
                if let Some(obj) = plugins_obj {
                    for (full_key, entry) in obj {
                        if full_key == "version" {
                            continue;
                        }
                        let short = full_key.split('@').next().unwrap_or(full_key).trim();
                        if short.is_empty() || !seen_plugins.insert(short.to_lowercase()) {
                            continue;
                        }
                        let enabled = enabled_map.get(full_key).copied().unwrap_or(true);
                        let install_path = entry
                            .as_array()
                            .and_then(|arr| arr.first())
                            .unwrap_or(entry)
                            .get("installPath")
                            .and_then(Value::as_str);
                        let desc = install_path
                            .and_then(|p| {
                                fs::read_to_string(
                                    Path::new(p).join(".claude-plugin").join("plugin.json"),
                                )
                                .ok()
                            })
                            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
                            .and_then(|m| {
                                m.get("description")
                                    .and_then(Value::as_str)
                                    .map(|d| d.trim().to_string())
                            })
                            .filter(|d| !d.is_empty());
                        let (icon_url, icon_dark_url) = install_path
                            .map(|p| resolve_plugin_dir_icons(Path::new(p)))
                            .unwrap_or((None, None));
                        items.push(ComposerPluginItem {
                            id: format!("claude-plugin:{full_key}"),
                            name: short.to_string(),
                            slug: Some(full_key.clone()),
                            kind: "plugin".into(),
                            status: if enabled { "connected" } else { "disabled" }.into(),
                            description: desc,
                            icon_url,
                            icon_dark_url,
                            mention_uri: None,
                            settings_target: "cli".into(),
                            settings_plugin_id: None,
                            runtime_ref_id: Some(full_key.clone()),
                        });
                    }
                }
            }
        }
    }

    let mut seen_mcp = HashSet::new();
    parse_mcp_json_servers(&cwd.join(".mcp.json"), "claude", &mut items, &mut seen_mcp);
    if let Some(home) = home {
        parse_mcp_json_servers(
            &home.join(".claude.json"),
            "claude",
            &mut items,
            &mut seen_mcp,
        );
    }
    items
}

fn collect_codex_static_mcp(home: Option<&Path>) -> Vec<ComposerPluginItem> {
    let Some(home) = home else {
        return Vec::new();
    };
    let Ok(raw) = fs::read_to_string(home.join(".codex").join("config.toml")) else {
        return Vec::new();
    };
    let Ok(doc) = toml::from_str::<toml::Value>(&raw) else {
        return Vec::new();
    };
    let Some(servers) = doc.get("mcp_servers").and_then(toml::Value::as_table) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (name, val) in servers {
        let trimmed = name.trim();
        if trimmed.is_empty()
            || trimmed.eq_ignore_ascii_case(crate::app_mcp::SERVER_NAME)
            || matches!(
                trimmed,
                "codex_app" | "codex_apps" | "cua_repl" | "node_repl"
            )
        {
            continue;
        }
        let enabled = val
            .get("enabled")
            .and_then(toml::Value::as_bool)
            .unwrap_or(true);
        let desc = val
            .get("url")
            .and_then(toml::Value::as_str)
            .or_else(|| val.get("command").and_then(toml::Value::as_str))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        out.push(ComposerPluginItem {
            id: format!("codex-mcp:{trimmed}"),
            name: trimmed.to_string(),
            slug: None,
            kind: "mcp".into(),
            status: if enabled { "connected" } else { "disabled" }.into(),
            description: desc,
            icon_url: None,
            icon_dark_url: None,
            mention_uri: None,
            settings_target: "cli".into(),
            settings_plugin_id: None,
            runtime_ref_id: Some(trimmed.to_string()),
        });
    }
    out
}

fn collect_opencode_items(home: Option<&Path>, cwd: &Path) -> Vec<ComposerPluginItem> {
    let mut items = Vec::new();
    let mut seen_mcp = HashSet::new();
    let mut seen_plugins = HashSet::new();
    let mut candidates = vec![
        cwd.join("opencode.json"),
        cwd.join(".opencode").join("opencode.json"),
    ];
    if let Some(home) = home {
        candidates.push(home.join(".config").join("opencode").join("opencode.json"));
    }
    for path in candidates {
        let Ok(raw) = fs::read_to_string(&path) else {
            continue;
        };
        let Ok(json) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        if let Some(plugins) = json.get("plugin").and_then(Value::as_array) {
            for p in plugins {
                if let Some(raw_name) = p.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                    let clean_path = raw_name.strip_prefix("file://").unwrap_or(raw_name);
                    let parts: Vec<&str> = clean_path
                        .split('/')
                        .filter(|s| !s.is_empty() && *s != ".")
                        .collect();
                    let last = parts.last().copied().unwrap_or(raw_name);
                    let stem = last
                        .strip_suffix(".js")
                        .or_else(|| last.strip_suffix(".mjs"))
                        .or_else(|| last.strip_suffix(".ts"))
                        .unwrap_or(last);
                    let short = if matches!(stem, "index" | "plugin" | "main") && parts.len() >= 2 {
                        parts[parts.len() - 2]
                    } else {
                        stem
                    };
                    let (icon_url, icon_dark_url) = if Path::new(clean_path).is_absolute() {
                        Path::new(clean_path)
                            .parent()
                            .map(resolve_plugin_dir_icons)
                            .unwrap_or((None, None))
                    } else if let Some(parent) = path.parent() {
                        let joined = parent.join(clean_path);
                        joined
                            .parent()
                            .map(resolve_plugin_dir_icons)
                            .unwrap_or((None, None))
                    } else {
                        (None, None)
                    };
                    if seen_plugins.insert(short.to_lowercase()) {
                        items.push(ComposerPluginItem {
                            id: format!("opencode-plugin:{raw_name}"),
                            name: short.to_string(),
                            slug: Some(raw_name.to_string()),
                            kind: "plugin".into(),
                            status: "connected".into(),
                            description: Some(raw_name.to_string()),
                            icon_url,
                            icon_dark_url,
                            mention_uri: None,
                            settings_target: "cli".into(),
                            settings_plugin_id: None,
                            runtime_ref_id: Some(raw_name.to_string()),
                        });
                    }
                }
            }
        }
        if let Some(mcp_map) = json.get("mcp").and_then(Value::as_object) {
            for (name, cfg) in mcp_map {
                let trimmed = name.trim();
                if trimmed.is_empty()
                    || trimmed.eq_ignore_ascii_case(crate::app_mcp::SERVER_NAME)
                    || !seen_mcp.insert(trimmed.to_lowercase())
                {
                    continue;
                }
                let enabled = cfg.get("enabled").and_then(Value::as_bool).unwrap_or(true);
                let desc = cfg
                    .get("url")
                    .and_then(Value::as_str)
                    .or_else(|| {
                        cfg.get("command")
                            .and_then(Value::as_array)
                            .and_then(|arr| arr.first())
                            .and_then(Value::as_str)
                    })
                    .map(str::to_string);
                items.push(ComposerPluginItem {
                    id: format!("opencode-mcp:{trimmed}"),
                    name: trimmed.to_string(),
                    slug: None,
                    kind: "mcp".into(),
                    status: if enabled { "connected" } else { "disabled" }.into(),
                    description: desc,
                    icon_url: None,
                    icon_dark_url: None,
                    mention_uri: None,
                    settings_target: "cli".into(),
                    settings_plugin_id: None,
                    runtime_ref_id: Some(trimmed.to_string()),
                });
            }
        }
    }
    items
}

async fn collect_pi_items(home: Option<&Path>, cwd: &Path) -> Vec<ComposerPluginItem> {
    let mut items = Vec::new();
    if let Ok(inv) = super::pi_extensions::chat_pi_extensions_inventory().await {
        for pkg in inv.packages {
            if !pkg.has_extensions {
                continue;
            }
            items.push(ComposerPluginItem {
                id: format!("pi-package:{}", pkg.source),
                name: pkg.name,
                slug: Some(pkg.source.clone()),
                kind: "plugin".into(),
                status: if pkg.enabled { "connected" } else { "disabled" }.into(),
                description: pkg.description,
                icon_url: None,
                icon_dark_url: None,
                mention_uri: None,
                settings_target: "cli".into(),
                settings_plugin_id: None,
                runtime_ref_id: Some(pkg.source),
            });
        }
        for ext in inv.local_extensions {
            items.push(ComposerPluginItem {
                id: format!("pi-ext:{}", ext.relative_path),
                name: ext.name,
                slug: Some(ext.relative_path.clone()),
                kind: "plugin".into(),
                status: if ext.enabled { "connected" } else { "disabled" }.into(),
                description: Some(ext.relative_path),
                icon_url: None,
                icon_dark_url: None,
                mention_uri: None,
                settings_target: "cli".into(),
                settings_plugin_id: None,
                runtime_ref_id: Some(ext.path),
            });
        }
    }
    let mut seen_mcp = HashSet::new();
    parse_mcp_json_servers(&cwd.join(".mcp.json"), "pi", &mut items, &mut seen_mcp);
    if let Some(home) = home {
        let agent_dir = std::env::var_os("PI_CODING_AGENT_DIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".pi").join("agent"));
        for candidate in [
            agent_dir.join("mcp.json"),
            home.join(".config").join("mcp").join("mcp.json"),
            home.join(".agents").join("mcp.json"),
            home.join(".agents").join("mcp").join("mcp.json"),
        ] {
            parse_mcp_json_servers(&candidate, "pi", &mut items, &mut seen_mcp);
        }
    }
    items
}

async fn collect_dsh_items() -> Vec<ComposerPluginItem> {
    let mut items = Vec::new();
    let ws_ready = super::dsh_plugins::chat_dsh_plugin_settings_get()
        .map(|s| s.web_search.api_key_configured)
        .unwrap_or(true);
    if let Ok(entries) = super::dsh_plugins::chat_dsh_plugin_inventory().await {
        for entry in entries {
            // Skip core internal loop plumbing so only user-meaningful capability plugins show up
            if matches!(entry.id.as_str(), "agent-loop" | "llm-pi-ai") {
                continue;
            }
            let status = if !entry.enabled {
                "disabled"
            } else if entry.id.contains("web-search") && !ws_ready {
                "needs_auth"
            } else {
                "connected"
            };
            items.push(ComposerPluginItem {
                id: format!("dsh-plugin:{}", entry.id),
                name: entry.id.clone(),
                slug: Some(entry.module_name.clone()),
                kind: "plugin".into(),
                status: status.into(),
                description: Some(entry.module_name),
                icon_url: None,
                icon_dark_url: None,
                mention_uri: None,
                settings_target: "cli".into(),
                settings_plugin_id: None,
                runtime_ref_id: Some(entry.id),
            });
        }
    }
    items
}

fn collect_gemini_or_antigravity_items(
    agent_id: &str,
    home: Option<&Path>,
    cwd: &Path,
) -> Vec<ComposerPluginItem> {
    let mut items = Vec::new();
    let mut seen_mcp = HashSet::new();
    parse_mcp_json_servers(
        &cwd.join(".gemini").join("settings.json"),
        agent_id,
        &mut items,
        &mut seen_mcp,
    );
    parse_mcp_json_servers(&cwd.join(".mcp.json"), agent_id, &mut items, &mut seen_mcp);

    if let Some(home) = home {
        if agent_id == "antigravity" {
            let agy_dir = home.join(".gemini").join("antigravity-cli");
            parse_mcp_json_servers(
                &agy_dir.join("mcp.json"),
                agent_id,
                &mut items,
                &mut seen_mcp,
            );
            parse_mcp_json_servers(
                &agy_dir.join("settings.json"),
                agent_id,
                &mut items,
                &mut seen_mcp,
            );
            parse_mcp_json_servers(
                &home.join(".gemini").join("config").join("mcp_config.json"),
                agent_id,
                &mut items,
                &mut seen_mcp,
            );
        }
        let gemini_dir = home.join(".gemini");
        parse_mcp_json_servers(
            &gemini_dir.join("settings.json"),
            agent_id,
            &mut items,
            &mut seen_mcp,
        );
        if agent_id == "gemini" {
            if let Ok(entries) = fs::read_dir(gemini_dir.join("extensions")) {
                let mut seen_ext = HashSet::new();
                for entry in entries.flatten() {
                    let dir = entry.path();
                    if !dir.is_dir() {
                        continue;
                    }
                    let manifest_path = dir.join("gemini-extension.json");
                    let (name, desc) = fs::read_to_string(&manifest_path)
                        .ok()
                        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
                        .map(|v| {
                            let n = v
                                .get("name")
                                .and_then(Value::as_str)
                                .map(str::to_string)
                                .unwrap_or_else(|| {
                                    entry.file_name().to_string_lossy().into_owned()
                                });
                            let d = v
                                .get("description")
                                .and_then(Value::as_str)
                                .map(|s| s.trim().to_string())
                                .filter(|s| !s.is_empty());
                            (n, d)
                        })
                        .unwrap_or_else(|| {
                            (entry.file_name().to_string_lossy().into_owned(), None)
                        });
                    if !name.trim().is_empty() && seen_ext.insert(name.to_lowercase()) {
                        items.push(ComposerPluginItem {
                            id: format!("gemini-ext:{name}"),
                            name: name.clone(),
                            slug: None,
                            kind: "plugin".into(),
                            status: "connected".into(),
                            description: desc,
                            icon_url: None,
                            icon_dark_url: None,
                            mention_uri: None,
                            settings_target: "cli".into(),
                            settings_plugin_id: None,
                            runtime_ref_id: Some(name),
                        });
                    }
                }
            }
        }
    }
    items
}

fn collect_generic_cli_mcp_items(
    agent_id: &str,
    home: Option<&Path>,
    cwd: &Path,
) -> Vec<ComposerPluginItem> {
    let mut items = Vec::new();
    let mut seen_mcp = HashSet::new();
    parse_mcp_json_servers(&cwd.join(".mcp.json"), agent_id, &mut items, &mut seen_mcp);
    let Some(home) = home else {
        return items;
    };
    match agent_id {
        "kimi" => {
            for candidate in [
                home.join(".kimi-code").join("mcp.json"),
                home.join(".kimi").join("mcp.json"),
            ] {
                parse_mcp_json_servers(&candidate, agent_id, &mut items, &mut seen_mcp);
            }
            parse_mcp_toml_servers(
                &home.join(".kimi-code").join("config.toml"),
                agent_id,
                &mut items,
                &mut seen_mcp,
            );
        }
        "grok" => {
            for candidate in [
                home.join(".grok").join("mcp.json"),
                home.join(".grok").join("settings.json"),
            ] {
                parse_mcp_json_servers(&candidate, agent_id, &mut items, &mut seen_mcp);
            }
            parse_mcp_toml_servers(
                &home.join(".grok").join("config.toml"),
                agent_id,
                &mut items,
                &mut seen_mcp,
            );
        }
        "hermes" => {
            if let Ok(raw) = fs::read_to_string(home.join(".hermes").join("config.yaml")) {
                if let Ok(yaml) = serde_yaml::from_str::<serde_yaml::Value>(&raw) {
                    if let Some(map) = yaml
                        .get("mcp_servers")
                        .and_then(serde_yaml::Value::as_mapping)
                    {
                        for (k, v) in map {
                            let Some(name) = k.as_str().map(str::trim) else {
                                continue;
                            };
                            if name.is_empty()
                                || name.eq_ignore_ascii_case(crate::app_mcp::SERVER_NAME)
                                || !seen_mcp.insert(name.to_lowercase())
                            {
                                continue;
                            }
                            let enabled = v
                                .get("enabled")
                                .and_then(serde_yaml::Value::as_bool)
                                .unwrap_or(true);
                            items.push(ComposerPluginItem {
                                id: format!("hermes-mcp:{name}"),
                                name: name.to_string(),
                                slug: None,
                                kind: "mcp".into(),
                                status: if enabled { "connected" } else { "disabled" }.into(),
                                description: None,
                                icon_url: None,
                                icon_dark_url: None,
                                mention_uri: None,
                                settings_target: "cli".into(),
                                settings_plugin_id: None,
                                runtime_ref_id: Some(name.to_string()),
                            });
                        }
                    }
                }
            }
        }
        _ => {}
    }
    items
}

fn composer_plugins_snapshot_key(agent_id: &str, cwd: &Path) -> String {
    use sha2::{Digest, Sha256};
    // Configurations may contain secrets; persist only their digest, never raw config.
    let cwd_text = cwd.to_string_lossy();
    let identity = serde_json::json!([
        "composer-plugins-v1",
        agent_id,
        cwd_text,
        super::overrides::agent_config(agent_id)
    ]);
    format!("{:x}", Sha256::digest(identity.to_string().as_bytes()))
}

fn composer_plugins_memory_key(agent_id: &str, cwd: &Path) -> String {
    format!("composer-plugins:{agent_id}:{}", cwd.display())
}

async fn probe_and_cache_external_cli_composer_plugins(
    state: &AppState,
    agent_id: &str,
    cwd: &Path,
    persist_target: Option<(&Path, &str)>,
) -> Result<Vec<ComposerPluginItem>, String> {
    let def = get_agent_def(agent_id).ok_or_else(|| format!("未知外部 Agent: {agent_id}"))?;
    let cache_key = composer_plugins_memory_key(agent_id, cwd);
    let discovery = state.external_discovery();
    if let Some(cached) = discovery.get_cached_composer_plugins(
        &cache_key,
        COMPOSER_PLUGINS_CACHE_TTL,
        COMPOSER_PLUGINS_EMPTY_TTL,
    ) {
        return Ok(cached);
    }

    let _permit = discovery.acquire_model_probe(&cache_key).await;
    if let Some(cached) = discovery.get_cached_composer_plugins(
        &cache_key,
        COMPOSER_PLUGINS_CACHE_TTL,
        COMPOSER_PLUGINS_EMPTY_TTL,
    ) {
        return Ok(cached);
    }

    let home = directories::BaseDirs::new().map(|b| b.home_dir().to_path_buf());
    let home_ref = home.as_deref();

    let mut items = match agent_id {
        "codex" => {
            let probed = if let Some(bin) = resolve_binary(def).await {
                let detected = detect_availability_single(def).await;
                if detected.is_ok_and(|d| d.available) {
                    super::session::codex_app_server::detect_codex_composer_plugins(&bin, cwd, 8)
                        .await
                } else {
                    None
                }
            } else {
                None
            };
            probed.unwrap_or_else(|| collect_codex_static_mcp(home_ref))
        }
        "claude" => collect_claude_items(home_ref, cwd),
        "opencode" => collect_opencode_items(home_ref, cwd),
        "pi" => collect_pi_items(home_ref, cwd).await,
        "dsh" => collect_dsh_items().await,
        "gemini" | "antigravity" => collect_gemini_or_antigravity_items(agent_id, home_ref, cwd),
        "kimi" | "hermes" | "grok" => collect_generic_cli_mcp_items(agent_id, home_ref, cwd),
        _ => Vec::new(),
    };

    sort_plugin_items(&mut items);
    discovery.set_cached_composer_plugins(cache_key, items.clone());
    if !items.is_empty() {
        if let Some((snapshot_path, snapshot_key)) = persist_target {
            discovery.save_composer_plugins_snapshot(
                snapshot_path,
                snapshot_key.to_string(),
                items.clone(),
            );
        }
    }
    Ok(items)
}

fn spawn_composer_plugins_refresh(
    app: AppHandle,
    agent_id: String,
    cwd: PathBuf,
    snapshot_path: PathBuf,
    snapshot_key: String,
) {
    crate::host::async_runtime::spawn(async move {
        let state = app.state::<AppState>();
        let Some(_refresh_guard) = state
            .external_discovery()
            .try_begin_background_refresh(format!("composer-plugins:{snapshot_key}"))
        else {
            return;
        };
        let _ = probe_and_cache_external_cli_composer_plugins(
            &state,
            &agent_id,
            &cwd,
            Some((&snapshot_path, &snapshot_key)),
        )
        .await;
    });
}

pub async fn list_external_cli_composer_plugins(
    state: &AppState,
    agent_id: &str,
    cwd: &Path,
) -> Result<Vec<ComposerPluginItem>, String> {
    probe_and_cache_external_cli_composer_plugins(state, agent_id, cwd, None).await
}

pub async fn chat_list_composer_plugins(
    app: AppHandle,
    state: State<'_, AppState>,
    agent_id: Option<String>,
    conversation_id: Option<String>,
    project_id: Option<String>,
) -> Result<Vec<ComposerPluginItem>, String> {
    if let Some(agent) = agent_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let conv_id = conversation_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let proj_id = project_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let cwd = super::slash::picker_cwd(&app, conv_id, proj_id)
            .or_else(|_| super::workspace::resolve_detection_cwd(&app, None))
            .unwrap_or_else(|_| {
                directories::BaseDirs::new()
                    .map(|b| b.home_dir().to_path_buf())
                    .filter(|p| p.is_dir())
                    .unwrap_or_else(std::env::temp_dir)
            });

        let discovery = state.external_discovery();
        let mem_key = composer_plugins_memory_key(agent, &cwd);
        if let Some(cached) = discovery.get_cached_composer_plugins(
            &mem_key,
            COMPOSER_PLUGINS_CACHE_TTL,
            COMPOSER_PLUGINS_EMPTY_TTL,
        ) {
            return Ok(cached);
        }

        let snapshot_paths = super::commands::external_cli_snapshot_paths(
            &app,
            &state,
            super::commands::COMPOSER_PLUGINS_SNAPSHOT_FILE,
        );
        let snapshot_key = composer_plugins_snapshot_key(agent, &cwd);
        if let Some(cached) = discovery.load_composer_plugins_snapshot_with_fallback(
            &snapshot_paths.primary,
            snapshot_paths.legacy.as_deref(),
            &snapshot_key,
        ) {
            spawn_composer_plugins_refresh(
                app.clone(),
                agent.to_string(),
                cwd,
                snapshot_paths.primary,
                snapshot_key,
            );
            return Ok(cached);
        }

        return probe_and_cache_external_cli_composer_plugins(
            &state,
            agent,
            &cwd,
            Some((&snapshot_paths.primary, &snapshot_key)),
        )
        .await;
    }
    Ok(list_builtin_composer_plugins(&app, &state).await)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(id: &str, name: &str, slug: Option<&str>) -> ComposerPluginItem {
        ComposerPluginItem {
            id: id.into(),
            name: name.into(),
            slug: slug.map(str::to_string),
            kind: "plugin".into(),
            status: "connected".into(),
            description: None,
            icon_url: None,
            icon_dark_url: None,
            mention_uri: Some(format!("plugin://{id}")),
            settings_target: "cli".into(),
            settings_plugin_id: None,
            runtime_ref_id: Some(id.into()),
        }
    }

    #[test]
    fn mention_matcher_resolves_cjk_boundaries_backticks_and_ignores_emails() {
        let catalog = vec![
            sample("figma", "Figma", None),
            sample("gdrive", "Google-drive", Some("gdrive")),
            sample("ego", "ego lite", Some("ego-lite")),
        ];
        let matched = find_mentioned_plugin_items(
            "请用@Figma 读取设计稿，同步到 @Google-drive 和 @`ego lite`，别把 user@figma.com 当插件",
            &catalog,
        );
        let ids: Vec<&str> = matched.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(ids, vec!["figma", "gdrive", "ego"]);
    }

    #[test]
    fn composer_plugins_snapshot_key_isolates_agents_and_cwds() {
        let k1 = composer_plugins_snapshot_key("claude", Path::new("/repo-a"));
        let k2 = composer_plugins_snapshot_key("claude", Path::new("/repo-b"));
        let k3 = composer_plugins_snapshot_key("codex", Path::new("/repo-a"));
        assert_eq!(
            k1,
            composer_plugins_snapshot_key("claude", Path::new("/repo-a"))
        );
        assert_ne!(k1, k2);
        assert_ne!(k1, k3);
        assert_ne!(k2, k3);
    }
}
