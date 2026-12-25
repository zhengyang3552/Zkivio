//! Thin Tauri commands and host tool-dispatch glue around `kivio_tools::mcp::registry`.

use crate::host::{AppHandle, Manager, State};
use serde::Deserialize;
use serde_json::Value;

use crate::{
    chat::types::ToolCallStatus,
    native_tools::{resolve_tool_write_path, NativeToolWorkspace},
    settings::ChatMcpServer,
    state::AppState,
};

use super::types::{
    list_native_builtin_tool_defs, mcp_tool_visible_to, mixer_generate_image_tool_for,
    tool_definition_from_mcp, ChatToolDefinition, McpToolCallResult,
};

pub use kivio_tools::mcp::registry::{
    eligible_mcp_servers, extract_mcp_app_resource, file_mutation_tool_result,
    find_runtime_mcp_server, list_server_tools, list_skill_tool_defs,
    mcp_server_is_runtime_eligible, mcp_server_tool_enabled, read_file_tool_result,
    select_warmup_servers, skill_runtime_tools_enabled, tools_from_mcp,
    unavailable_mcp_servers_note, web_fetch_configured, web_search_configured,
    web_search_provider_configured, CliImportScan, CliMcpGroup, ConnectorToolInfo,
    EnabledToolCatalog, McpAppLoadedResource, McpImportResult, McpListToolsResult, McpTestResult,
    COLD_TOOL_LIST_TIMEOUT, WARM_TOOL_LIST_TIMEOUT,
};

#[derive(Clone)]
pub struct NativeToolContext<'a> {
    pub run_tools: &'a [ChatToolDefinition],
    pub control: Option<crate::chat::agent::control::AgentRunHandle>,
    pub progress: Option<crate::chat::agent::execute::ToolProgress>,
    pub conversation_id: String,
    pub message_id: String,
    pub provider: &'a crate::settings::ModelProvider,
    pub model: &'a str,
    pub tool_call_id: Option<String>,
    /// Parent run id of the agent loop issuing this call. Used by sub-agent
    /// management tools to address the parent tool card and cascade
    /// cancellation. Empty when not running under an agent loop.
    pub run_id: String,
    /// Generation of the issuing agent loop (for cancellation cascade).
    pub generation: u64,
    /// Agent-loop round of the issuing call. Providers may reuse tool call ids
    /// across responses, so ids are only unique together with the round.
    pub round: u32,
    /// Sub-agent nesting depth of the issuing agent loop (0 = top-level).
    pub depth: u8,
    /// The issuing run's frozen plan and effective MCP permissions.
    pub plan_state: &'a crate::chat::types::AgentPlanState,
    /// Exact (server ID, tool ID) pairs; empty means no MCP tools.
    pub mcp_tool_ids: &'a [(String, String)],
    pub mcp_server_ids: &'a [String],
    pub approval_policy: &'a str,
    pub interactive_host: bool,
    pub(crate) vault_environment: &'a [(String, String)],
    pub(crate) vault_redactions: Option<&'a crate::bots::vault::VaultRedactions>,
}

impl<'a> NativeToolContext<'a> {
    pub(crate) fn from_execution(
        ctx: &crate::chat::tool_runtime::ToolExecutionContext<'a>,
        progress: &crate::chat::agent::execute::ToolProgress,
    ) -> Self {
        Self {
            run_tools: ctx.run_tools,
            control: Some(progress.control.clone()),
            progress: Some(progress.clone()),
            conversation_id: ctx.tool_conversation_id.to_string(),
            message_id: ctx.message_id.to_string(),
            provider: ctx.provider,
            model: ctx.model,
            tool_call_id: Some(ctx.tool_call_id.to_string()),
            run_id: ctx.run_id.to_string(),
            generation: ctx.generation,
            round: ctx.round,
            depth: ctx.depth,
            plan_state: ctx.plan_state,
            mcp_tool_ids: ctx.mcp_tool_ids,
            mcp_server_ids: ctx.mcp_server_ids,
            approval_policy: ctx.bot_tools.map_or(ctx.approval_policy, |bot| {
                bot.effective_approval(ctx.approval_policy)
            }),
            interactive_host: ctx.interactive_host,
            vault_environment: ctx.vault_environment,
            vault_redactions: ctx.vault_redactions,
        }
    }
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn chat_mcp_list_tools(
    app: AppHandle,
    state: State<'_, AppState>,
    cached_only: Option<bool>,
) -> Result<McpListToolsResult, String> {
    let catalog =
        list_enabled_tool_catalog_inner(&app, &state, cached_only.unwrap_or(false), None).await;
    Ok(McpListToolsResult {
        success: true,
        tools: catalog.tools,
        error: None,
        discovery_pending: catalog.discovery_pending,
    })
}

pub async fn list_enabled_tool_catalog(app: &AppHandle, state: &AppState) -> EnabledToolCatalog {
    list_enabled_tool_catalog_inner(app, state, false, None).await
}

pub async fn list_enabled_tool_catalog_for_run(
    app: &AppHandle,
    state: &AppState,
    allowed_mcp_server_ids: Option<&[String]>,
) -> EnabledToolCatalog {
    list_enabled_tool_catalog_inner(app, state, false, allowed_mcp_server_ids).await
}

/// Server authority includes resource-only servers; tool authority remains exact.
pub(crate) fn mcp_grants(
    tools: &[ChatToolDefinition],
    settings: &crate::settings::Settings,
    allowed_server_ids: Option<&[String]>,
) -> (Vec<(String, String)>, Vec<String>) {
    let mut tool_ids = Vec::new();
    for tool in tools.iter().filter(|tool| tool.source == "mcp") {
        if let Some(server_id) = tool.server_id.as_ref() {
            tool_ids.push((server_id.clone(), tool.id.clone()));
        }
    }
    let server_ids = eligible_mcp_servers(settings)
        .into_iter()
        .filter(|server| allowed_server_ids.is_none_or(|ids| ids.contains(&server.id)))
        .map(|server| server.id.clone())
        .collect();
    (tool_ids, server_ids)
}

async fn list_enabled_tool_catalog_inner(
    app: &AppHandle,
    state: &AppState,
    cached_only: bool,
    allowed_mcp_server_ids: Option<&[String]>,
) -> EnabledToolCatalog {
    let settings = state.settings_read().clone();
    let mut tools = list_native_builtin_tool_defs(
        &settings.chat_tools.native_tools,
        web_search_configured(&settings),
        crate::settings::chat_memory_tools_enabled(&settings),
    );
    if let Some((provider_id, model)) = settings.image_generation_model() {
        let provider = settings.get_provider(&provider_id);
        let mut tool = mixer_generate_image_tool_for(Some(&model), provider);
        let provider_name = provider
            .map(|provider| {
                if provider.name.trim().is_empty() {
                    provider.id.clone()
                } else {
                    provider.name.clone()
                }
            })
            .unwrap_or(provider_id);
        tool.server_id = Some(format!("{provider_name} / {model}"));
        tools.push(tool);
    }

    if let Some((provider_id, model)) = settings.advisor_model() {
        let mut tool = super::types::native_advisor_tool();
        let provider_name = settings
            .get_provider(&provider_id)
            .map(|provider| {
                if provider.name.trim().is_empty() {
                    provider.id.clone()
                } else {
                    provider.name.clone()
                }
            })
            .unwrap_or(provider_id);
        tool.server_id = Some(format!("{provider_name} / {model}"));
        tools.push(tool);
    }

    let (mcp_tools, unavailable_mcp_servers, discovery_pending) = if cached_only {
        let (tools, pending) = collect_display_mcp_tool_defs(state, &settings).await;
        (tools, Vec::new(), pending)
    } else {
        let (tools, unavailable) =
            collect_enabled_mcp_tool_defs(state, Some(app), &settings, allowed_mcp_server_ids)
                .await;
        (tools, unavailable, false)
    };
    tools.extend(mcp_tools);
    tools.extend(list_skill_tool_defs(&settings));

    EnabledToolCatalog {
        tools,
        unavailable_mcp_servers,
        discovery_pending,
    }
}

/// Passive tool indicators use the last successful schema without creating a
/// transport. Generation and explicit discovery still obtain the live catalog.
async fn collect_display_mcp_tool_defs(
    state: &AppState,
    settings: &crate::settings::Settings,
) -> (Vec<ChatToolDefinition>, bool) {
    let mut tools = Vec::new();
    let mut pending = false;
    for server in eligible_mcp_servers(settings) {
        let (cached, incomplete) = state.mcp_display_tools(server).await;
        tools.extend(tools_from_mcp(server, cached));
        pending |= incomplete;
    }
    (tools, pending)
}

/// Discover the enabled MCP servers once. A live schema is preferred; when a
/// connection fails, one matching last-known schema is the only fallback.
pub(crate) async fn collect_enabled_mcp_tool_defs(
    state: &AppState,
    sink: super::manager::McpEventSink<'_>,
    settings: &crate::settings::Settings,
    allowed_server_ids: Option<&[String]>,
) -> (Vec<ChatToolDefinition>, Vec<String>) {
    let servers = eligible_mcp_servers(settings)
        .into_iter()
        .filter(|server| allowed_server_ids.is_none_or(|ids| ids.iter().any(|id| id == &server.id)))
        .collect::<Vec<_>>();
    let listings = servers.iter().map(|server| async move {
        let result = list_tools_bounded(state, sink, server).await;
        (*server, result)
    });

    let mut tools = Vec::new();
    let mut unavailable = Vec::new();
    for (server, result) in futures::future::join_all(listings).await {
        match result {
            Ok(server_tools) => tools.extend(tools_from_mcp(server, server_tools)),
            Err(err) => match state.mcp_cached_tools(server).await {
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

async fn list_tools_bounded(
    state: &AppState,
    sink: super::manager::McpEventSink<'_>,
    server: &ChatMcpServer,
) -> Result<Vec<crate::mcp::types::McpTool>, String> {
    let timeout = if state.mcp_cached_tools(server).await.is_some() {
        WARM_TOOL_LIST_TIMEOUT
    } else {
        COLD_TOOL_LIST_TIMEOUT
    };
    match sink {
        Some(app) => {
            let app = app.clone();
            let owned = server.clone();
            let task = crate::host::async_runtime::spawn(async move {
                let state = app.state::<AppState>();
                state.mcp_list_tools(Some(&app), &owned).await
            });
            match tokio::time::timeout(timeout, task).await {
                Ok(Ok(result)) => result,
                Ok(Err(join_err)) => Err(format!("MCP listing task failed: {join_err}")),
                Err(_) => Err(format!(
                    "tools/list did not answer within {}s; connection keeps warming in the background",
                    timeout.as_secs()
                )),
            }
        }
        None => tokio::time::timeout(timeout, state.mcp_list_tools(sink, server))
            .await
            .unwrap_or_else(|_| {
                Err(format!(
                    "tools/list did not answer within {}s",
                    timeout.as_secs()
                ))
            }),
    }
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn chat_mcp_warmup(
    app: AppHandle,
    state: State<'_, AppState>,
    server_ids: Option<Vec<String>>,
) -> Result<(), String> {
    let settings = state.settings_read().clone();
    for server in select_warmup_servers(&settings, server_ids.as_deref()) {
        let app = app.clone();
        crate::host::async_runtime::spawn(async move {
            let state = app.state::<AppState>();
            if let Err(err) = state.mcp_list_tools(Some(&app), &server).await {
                eprintln!("MCP warmup for {} failed: {err}", server.name);
            }
        });
    }
    Ok(())
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn chat_mcp_test_server(
    app: AppHandle,
    state: State<'_, AppState>,
    server: ChatMcpServer,
    timeout_ms: Option<u64>,
) -> Result<McpTestResult, String> {
    let manager = state.mcp_manager();
    let prepared = manager.prepare_server_for_test(Some(&app), &server).await;
    let http = crate::api::shared_mcp_http_client();
    let timeout = timeout_ms.unwrap_or(60_000);
    let outcome = match list_server_tools(&http, &prepared, timeout).await {
        Ok(ok) => Ok(ok),
        Err(err) if super::conn::is_oauth_refreshable_error(&err) => {
            if let Some(refreshed) = manager.refresh_mcp_oauth(Some(&app), &prepared, true).await {
                list_server_tools(&http, &refreshed, timeout).await
            } else {
                Err(err)
            }
        }
        Err(err) => Err(err),
    };
    Ok(match outcome {
        Ok((tools, icons)) => McpTestResult {
            success: true,
            tools,
            error: None,
            icons,
        },
        Err(err) => McpTestResult {
            success: false,
            tools: Vec::new(),
            error: Some(err),
            icons: Vec::new(),
        },
    })
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub fn chat_mcp_import_json(path: String) -> McpImportResult {
    kivio_tools::mcp::registry::chat_mcp_import_json(path)
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub fn chat_cli_import_scan() -> CliImportScan {
    kivio_tools::mcp::registry::chat_cli_import_scan()
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn chat_mcp_list_tool_defs(
    app: AppHandle,
    state: State<'_, AppState>,
    server_id: String,
) -> Result<Vec<ConnectorToolInfo>, String> {
    let settings = state.settings_read().clone();
    let server = settings
        .chat_tools
        .servers
        .iter()
        .find(|server| server.id == server_id)
        .cloned()
        .ok_or_else(|| "MCP server is missing".to_string())?;
    let tools = state.mcp_list_tools(Some(&app), &server).await?;
    Ok(tools
        .into_iter()
        .map(|tool| ConnectorToolInfo {
            name: tool.name,
            description: tool.description,
        })
        .collect())
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn chat_mcp_server_status(
    state: State<'_, AppState>,
    server_id: String,
) -> Result<crate::mcp::manager::McpServerStatusSnapshot, String> {
    Ok(state.mcp_server_state(&server_id).await)
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn chat_mcp_reload_server(
    app: AppHandle,
    state: State<'_, AppState>,
    server_id: String,
) -> Result<(), String> {
    state.mcp_reload_server(Some(&app), &server_id).await;
    Ok(())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct McpAppOrigin {
    conversation_id: String,
    server_id: String,
    resource_uri: String,
    origin_tool_call_id: String,
}

async fn resolve_mcp_app_origin(
    app: &AppHandle,
    state: &AppState,
    origin: &McpAppOrigin,
) -> Result<(ChatMcpServer, String, bool, String), String> {
    let conversation = crate::chat::repository::repository(app)
        .get(app, &origin.conversation_id)
        .await
        .map_err(crate::chat::repository::repository_error)?;
    let matches_call = |call: &&crate::chat::types::ToolCallRecord| {
        call.id == origin.origin_tool_call_id
            && call.source == "mcp"
            && call.status == ToolCallStatus::Success
            && call.server_id.as_deref() == Some(origin.server_id.as_str())
            && call.structured_content.as_ref().is_some_and(|result| {
                result["type"] == "mcp_app"
                    && result["serverId"] == origin.server_id.as_str()
                    && result["resourceUri"] == origin.resource_uri.as_str()
            })
    };
    let tool_name = conversation
        .messages
        .iter()
        .flat_map(|message| &message.tool_calls)
        .find(matches_call)
        .map(|call| call.name.clone())
        .or_else(|| {
            if !state
                .chat_runtime()
                .has_active_reply(&origin.conversation_id)
            {
                return None;
            }
            crate::chat::draft_journal::latest_drafts_for(app, &origin.conversation_id)
                .iter()
                .flat_map(|message| &message.tool_calls)
                .find(matches_call)
                .map(|call| call.name.clone())
        })
        .ok_or("MCP App must belong to a tool result in this conversation")?;
    let settings = state.settings_read().clone();
    if crate::chat::commands::allowed_mcp_server_ids(&conversation, &settings)
        .is_some_and(|allowed| !allowed.contains(&origin.server_id))
    {
        return Err("This conversation does not allow the MCP App server".into());
    }
    let server = find_runtime_mcp_server(&settings, &origin.server_id)?;
    let read_only = conversation.archived
        || conversation.agent_runtime.is_chat()
        || crate::chat::orchestration::is_read_only(&conversation);
    let approval_policy =
        crate::chat::orchestration::builtin_approval_policy_for(app, None, &conversation)?;
    Ok((server, tool_name, read_only, approval_policy))
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub(crate) async fn mcp_app_load_resource(
    app: AppHandle,
    state: State<'_, AppState>,
    origin: McpAppOrigin,
) -> Result<McpAppLoadedResource, String> {
    let uri = origin.resource_uri.as_str();
    if !uri.starts_with("ui://") || uri.len() <= "ui://".len() {
        return Err("MCP App resource URI must start with ui://".to_string());
    }
    let (server, tool_name, _, _) = resolve_mcp_app_origin(&app, &state, &origin).await?;
    let declares_resource = state
        .mcp_list_tools(Some(&app), &server)
        .await?
        .iter()
        .any(|tool| {
            tool.name == tool_name
                && super::types::mcp_app_resource_uri_from_meta(tool.meta.as_ref()).as_deref()
                    == Some(uri)
        });
    if !declares_resource || !mcp_server_tool_enabled(&server, &tool_name) {
        return Err("The MCP App resource is no longer available".into());
    }
    let connection = state
        .mcp_resource_connection(Some(&app), &server, &[server.id.clone()])
        .await?;
    let contents = connection.read_resource_once(uri).await?;
    let (html, mime_type, csp, prefers_border) = extract_mcp_app_resource(&contents)?;
    let preview_id = crate::html_preview::create_html_preview_with_csp(html, csp)?;
    Ok(McpAppLoadedResource {
        preview_id,
        mime_type,
        prefers_border,
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct McpAppToolRequest {
    origin: McpAppOrigin,
    tool_name: String,
    #[serde(default)]
    arguments: serde_json::Map<String, Value>,
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub(crate) async fn mcp_app_call_tool(
    app: AppHandle,
    state: State<'_, AppState>,
    request: McpAppToolRequest,
) -> Result<Value, String> {
    let tool_name = request.tool_name.trim();
    if tool_name.is_empty() {
        return Err("Tool name must not be empty".to_string());
    }
    let (server, origin_tool_name, read_only, approval_policy) =
        resolve_mcp_app_origin(&app, &state, &request.origin).await?;
    if !mcp_server_tool_enabled(&server, &origin_tool_name)
        || !mcp_server_tool_enabled(&server, tool_name)
    {
        return Err("This MCP tool is disabled".into());
    }
    let tools = state.mcp_list_tools(Some(&app), &server).await?;
    let declares_origin_resource = tools.iter().any(|tool| {
        tool.name == origin_tool_name
            && super::types::mcp_app_resource_uri_from_meta(tool.meta.as_ref()).as_deref()
                == Some(request.origin.resource_uri.as_str())
    });
    if !declares_origin_resource {
        return Err("The MCP App resource is no longer available".into());
    }
    let tool = tools
        .into_iter()
        .find(|tool| tool.name == tool_name && mcp_tool_visible_to(tool, "app"))
        .ok_or_else(|| "This tool is not available to MCP Apps".to_string())?;
    let args = Value::Object(request.arguments);
    let tool_def = tool_definition_from_mcp(&server, tool);
    if read_only && !tool_def.is_read_only_call(&args) {
        return Err("This conversation allows only read-only MCP tool calls".into());
    }
    if crate::chat::tool_runtime::tool_requires_approval_for_policy(&approval_policy, &tool_def) {
        return Err(
            "MCP App tool calls require automatic tool approval policy for this conversation"
                .into(),
        );
    }
    let result = state
        .mcp_call_tool(Some(&app), &server, tool_name, args, None)
        .await?;
    Ok(result.raw)
}

pub async fn call_tool(
    app: &AppHandle,
    state: &AppState,
    tool: &ChatToolDefinition,
    arguments: Value,
    skill_context: Option<&crate::skills::SkillRunContext>,
    native_ctx: Option<NativeToolContext<'_>>,
) -> Result<McpToolCallResult, String> {
    #[cfg(all(debug_assertions, target_os = "windows"))]
    crate::chat::probe::log_stack("tool registry entered");
    if tool.source == "native" {
        return call_native_tool(app, state, tool, arguments, native_ctx).await;
    }

    if tool.source == "skill" {
        return call_skill_tool(app, state, tool, arguments, skill_context).await;
    }

    if tool.source == "mixer" {
        return call_mixer_tool(app, state, tool, arguments, native_ctx).await;
    }

    let server_id = tool
        .server_id
        .as_deref()
        .ok_or_else(|| "MCP tool has no server id".to_string())?;
    let settings = state.settings_read().clone();
    let server = settings
        .chat_tools
        .servers
        .iter()
        .find(|server| server.id == server_id && mcp_server_is_runtime_eligible(server))
        .cloned()
        .ok_or_else(|| "MCP server is disabled or missing".to_string())?;
    let progress = native_ctx.as_ref().and_then(|ctx| ctx.progress.as_ref());
    let redactions = native_ctx.as_ref().and_then(|ctx| ctx.vault_redactions);
    let report_progress = |output: String| {
        if let Some(progress) = progress {
            progress.report_output(match redactions {
                Some(redactions) => {
                    crate::chat::tool_runtime::redact_vault_secrets(&output, redactions)
                }
                None => output,
            });
        }
    };
    let mut result = state
        .mcp_manager()
        .mcp_call_tool(
            Some(app),
            &server,
            &tool.name,
            arguments.clone(),
            native_ctx.as_ref().and_then(|ctx| ctx.control.as_ref()),
            progress.map(|_| &report_progress as &(dyn Fn(String) + Sync)),
        )
        .await?;
    crate::chat::tool_output::redact_mcp_output(&mut result, redactions);
    if let Some(ctx) = native_ctx.as_ref() {
        crate::chat::commands::attach_image_artifacts_for_model(
            app,
            &settings,
            &ctx.conversation_id,
            &ctx.message_id,
            ctx.provider,
            ctx.model,
            &mut result,
        )
        .await;
    }
    #[cfg(feature = "desktop")]
    if let Some(note) =
        crate::plugins::note_after_officecli_tool(app, state, tool, &arguments, &result)
    {
        if result.content.trim().is_empty() {
            result.content = note;
        } else {
            result.content = format!("{}\n\n{note}", result.content.trim_end());
        }
    }
    Ok(result)
}

async fn call_mixer_tool(
    app: &AppHandle,
    state: &AppState,
    tool: &ChatToolDefinition,
    arguments: Value,
    native_ctx: Option<NativeToolContext<'_>>,
) -> Result<McpToolCallResult, String> {
    match tool.name.as_str() {
        "mixer_generate_image" => {
            let conversation_id = native_ctx.as_ref().map(|ctx| ctx.conversation_id.as_str());
            crate::chat::image_generation::tool_generate_image(
                app,
                state,
                conversation_id,
                &arguments,
            )
            .await
        }
        other => Err(format!("Unknown mixer tool: {other}")),
    }
}

async fn call_skill_tool(
    app: &AppHandle,
    state: &AppState,
    tool: &ChatToolDefinition,
    arguments: Value,
    skill_context: Option<&crate::skills::SkillRunContext>,
) -> Result<McpToolCallResult, String> {
    let settings = state.settings_read().clone();
    let skill_name = crate::skills::extract_skill_name(&arguments)?;
    if tool.name != "skill" {
        return Err(format!("Unknown skill tool: {}", tool.name));
    }
    let context = if let Some(context) = skill_context {
        context.clone()
    } else {
        let app = app.clone();
        let paths = settings.chat_tools.skill_scan_paths.clone();
        let registry = crate::host::async_runtime::spawn_blocking(move || {
            crate::skills::build_registry(&app, &paths)
        })
        .await
        .map_err(|e| e.to_string())??;
        crate::skills::for_run(std::sync::Arc::new(registry))
    };
    let record = context
        .registry()
        .find(&skill_name)
        .ok_or_else(|| format!("Skill not found: {skill_name}"))?;
    if let Some(err) = crate::skills::skill_global_unavailable_error(
        &settings.chat_tools,
        &record.meta.id,
        &skill_name,
    ) {
        return Err(err);
    }
    let output =
        kivio_agent_sdk::tools::call_typed(&crate::skills::SkillTool::new(context), arguments)
            .await
            .map_err(|error| error.to_string())?;

    Ok(McpToolCallResult {
        content: output.content,
        is_error: output.is_error,
        raw: Value::Null,
        artifacts: output.host_data,
        structured_content: output.structured_content,
        follow_up_user_messages: Vec::new(),
    })
}

async fn call_native_tool(
    app: &AppHandle,
    state: &AppState,
    tool: &ChatToolDefinition,
    arguments: Value,
    native_ctx: Option<NativeToolContext<'_>>,
) -> Result<McpToolCallResult, String> {
    use super::native_registry::{find_entry, text_tool_result, NativeCallCtx, NativeToolCall};

    #[cfg(all(debug_assertions, target_os = "windows"))]
    crate::chat::probe::log_stack("native tool entered");

    let Some(entry) = find_entry(&tool.name) else {
        return Err(format!("Unknown native tool: {}", tool.name));
    };

    if let NativeToolCall::Conversation(handler) = &entry.call {
        let ctx = native_ctx
            .as_ref()
            .ok_or_else(|| format!("{} requires a conversation context", entry.name))?;
        let mut result = handler(app, ctx, &tool.name, arguments).await?;
        if tool.name == crate::html_render::HTML_PREVIEW_TOOL && !result.artifacts.is_empty() {
            let settings = state.settings_read().clone();
            crate::chat::commands::attach_image_artifacts_for_model(
                app,
                &settings,
                &ctx.conversation_id,
                &ctx.message_id,
                ctx.provider,
                ctx.model,
                &mut result,
            )
            .await;
        }
        return Ok(result);
    }
    if let NativeToolCall::SubAgent(handler) = &entry.call {
        let ctx = native_ctx
            .as_ref()
            .ok_or_else(|| format!("{} requires an agent context", entry.name))?;
        return handler(crate::chat::sub_agent::SubAgentCallCtx {
            app,
            state,
            native_ctx: ctx,
            arguments: &arguments,
        })
        .await;
    }
    if matches!(entry.call, NativeToolCall::HostMediated) {
        return Err(format!("Unknown native tool: {}", tool.name));
    }

    if tool.name == "write" {
        if arguments
            .get("path")
            .and_then(Value::as_str)
            .is_some_and(|path| path.starts_with("tool://"))
        {
            return Err("tool:// execution requires the run tool executor".into());
        }
        if let Some(path) = arguments
            .get("path")
            .and_then(Value::as_str)
            .filter(|path| path.starts_with("agent://"))
        {
            let ctx = native_ctx
                .as_ref()
                .ok_or("write agent:// requires an agent context")?;
            let sender = state.sub_agents.owner_for_run(&ctx.run_id);
            if ctx.depth > 0 && sender == crate::chat::sub_agent::MAIN_AGENT_ID {
                return Err("The sending agent is no longer active".into());
            }
            let content = arguments
                .get("content")
                .and_then(Value::as_str)
                .ok_or("Agent messages require text content")?;
            let runtime_conversation = state
                .sub_agents
                .registry
                .find_by_run(&ctx.run_id)
                .filter(|(root, _)| root == &ctx.conversation_id)
                .and_then(|(root, id)| state.sub_agents.registry.get(&root, &id))
                .map_or_else(
                    || ctx.conversation_id.clone(),
                    |record| record.child_conversation_id,
                );
            if !state
                .chat_runtime()
                .is_generation_active(&runtime_conversation, ctx.generation)
            {
                return Err("cancelled".into());
            }
            let receipt = tokio::select! {
                biased;
                _ = state.chat_runtime().wait_for_generation_inactive(&runtime_conversation, ctx.generation) => return Err("cancelled".into()),
                receipt = crate::chat::sub_agent::irc::send(app, &ctx.conversation_id, &sender, path, content) => receipt?,
            };
            return Ok(McpToolCallResult {
                content: serde_json::to_string(&receipt).map_err(|error| error.to_string())?,
                structured_content: Some(
                    serde_json::to_value(&receipt).map_err(|error| error.to_string())?,
                ),
                is_error: receipt.status == "failed",
                ..Default::default()
            });
        }
    }
    if tool.name == "read" {
        let single_internal_path = arguments
            .get("path")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|path| !path.is_empty())
            .or_else(|| {
                let paths = arguments.get("paths").and_then(Value::as_array)?;
                let non_empty: Vec<&str> = paths
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|p| !p.is_empty())
                    .collect();
                (non_empty.len() == 1).then(|| non_empty[0])
            });
        if let Some(path) = single_internal_path {
            if path.starts_with("tool://") {
                let ctx = native_ctx
                    .as_ref()
                    .ok_or("read tool:// requires an agent context")?;
                let content = crate::chat::tool_on_demand::read(ctx.run_tools, path)?;
                return read_file_tool_result(crate::native_tools::read_text_content(
                    path, content, &arguments,
                )?);
            }
            if path.starts_with("mcp://") {
                let ctx = native_ctx
                    .as_ref()
                    .ok_or("read mcp:// requires an agent context")?;
                let content = crate::chat::runtime_injections::mcp::read(app, ctx, path).await?;
                return read_file_tool_result(crate::native_tools::read_text_content(
                    path, content, &arguments,
                )?);
            }
            if path.starts_with("proc://") {
                let ctx = native_ctx
                    .as_ref()
                    .ok_or("read proc:// requires an agent context")?;
                let content = crate::chat::sub_agent::services::read(
                    app,
                    &ctx.conversation_id,
                    &ctx.run_id,
                    path,
                )
                .await?;
                return read_file_tool_result(crate::native_tools::read_text_content(
                    path, content, &arguments,
                )?);
            }
            if path.starts_with("agent://") || path.starts_with("history://") {
                let ctx = native_ctx.as_ref().ok_or_else(|| {
                    "read requires an agent context for internal URLs".to_string()
                })?;
                let content =
                    crate::chat::sub_agent::urls::read(app, &ctx.conversation_id, path).await?;
                return read_file_tool_result(crate::native_tools::read_text_content(
                    path, content, &arguments,
                )?);
            }
        } else if let Some(paths) = arguments.get("paths").and_then(Value::as_array) {
            let non_empty: Vec<&str> = paths
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .collect();
            if non_empty.iter().any(|p| p.starts_with("mcp://")) {
                if !non_empty.iter().all(|p| p.starts_with("mcp://")) {
                    return Err(
                        "Read mcp:// resource URIs separately from local file paths".to_string()
                    );
                }
                let ctx = native_ctx
                    .as_ref()
                    .ok_or("read mcp:// requires an agent context")?;
                let mut sections = Vec::with_capacity(non_empty.len());
                for uri in non_empty {
                    let content = crate::chat::runtime_injections::mcp::read(app, ctx, uri).await?;
                    let formatted =
                        crate::native_tools::read_text_content(uri, content, &arguments)?;
                    sections.push(read_file_tool_result(formatted)?.content);
                }
                return Ok(text_tool_result(sections.join("\n\n")));
            }
        }
    }

    let settings = state.settings_read().clone();
    let workspace = resolve_native_workspace(
        app,
        &settings.chat_tools.native_tools.working_directory,
        native_ctx
            .as_ref()
            .map(|ctx| (ctx.conversation_id.as_str(), ctx.run_id.as_str())),
    )
    .await?;

    let mut result = match &entry.call {
        NativeToolCall::SyncText(call) => Ok(text_tool_result(call(&workspace, &arguments)?)),
        NativeToolCall::SyncResult(call) => call(&workspace, &arguments),
        NativeToolCall::BlockingText(call) => {
            let content = run_blocking_file_mutation(&workspace, &arguments, *call).await?;
            Ok(text_tool_result(content))
        }
        NativeToolCall::BlockingMutation(call) => {
            let result = run_blocking_file_mutation(&workspace, &arguments, *call).await?;
            super::native_registry::notify_lsp_for_mutation(
                &NativeCallCtx {
                    app,
                    state,
                    settings: &settings,
                    workspace: &workspace,
                    arguments: &arguments,
                    native_ctx: native_ctx.as_ref(),
                },
                &result,
            )
            .await;
            file_mutation_tool_result(result)
        }
        NativeToolCall::Async(call) => {
            call(NativeCallCtx {
                app,
                state,
                settings: &settings,
                workspace: &workspace,
                arguments: &arguments,
                native_ctx: native_ctx.as_ref(),
            })
            .await
        }
        NativeToolCall::Conversation(_)
        | NativeToolCall::HostMediated
        | NativeToolCall::SubAgent(_) => unreachable!(),
    }?;
    if tool.name == "write" {
        if let Some(artifact) =
            delivery_artifact_for_write(&workspace, &arguments, native_ctx.as_ref())
        {
            result.artifacts.push(artifact);
        }
    }
    Ok(result)
}

async fn run_blocking_file_mutation<T, F>(
    workspace: &NativeToolWorkspace,
    arguments: &Value,
    mutate: F,
) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce(&NativeToolWorkspace, &Value) -> Result<T, String> + Send + 'static,
{
    let workspace = workspace.clone();
    let arguments = arguments.clone();
    tokio::task::spawn_blocking(move || mutate(&workspace, &arguments))
        .await
        .map_err(|err| format!("File mutation task failed: {err}"))?
}

fn delivery_artifact_for_write(
    workspace: &NativeToolWorkspace,
    arguments: &Value,
    native_ctx: Option<&NativeToolContext<'_>>,
) -> Option<crate::mcp::types::ChatToolArtifact> {
    native_ctx?;
    let raw_path = arguments.get("path").and_then(|v| v.as_str())?;
    let resolved = resolve_tool_write_path(workspace, raw_path).ok()?;
    let directory = workspace.conversation_directory()?;
    if !crate::native_tools::path_under_directory(directory, &resolved) {
        return None;
    }
    crate::native_tools::build_delivery_artifact_for_path(&resolved).ok()
}

pub(crate) async fn resolve_native_workspace(
    app: &AppHandle,
    working_directory: &str,
    run: Option<(&str, &str)>,
) -> Result<NativeToolWorkspace, String> {
    let Some((conversation_id, run_id)) = run else {
        return Ok(NativeToolWorkspace::standalone());
    };
    if let Some(directory) =
        crate::chat::sub_agent::lifecycle::cwd_for_run(&app.state::<AppState>().sub_agents, run_id)
    {
        return Ok(NativeToolWorkspace::conversation(directory));
    }
    if let Some((bot_id, _)) = crate::automation::parse_bot_conversation_id(conversation_id) {
        let home = crate::bots::resolve_bot_home(app, bot_id)?;
        return Ok(NativeToolWorkspace::conversation(home));
    }
    if let Some(workspace) =
        crate::automation::workspace_for_conversation(working_directory, conversation_id)
    {
        return workspace;
    }
    let (owned_app, id) = (app.clone(), conversation_id.to_owned());
    let conversation = tokio::task::spawn_blocking(move || {
        crate::chat::storage::load_conversation(&owned_app, &id)
    })
    .await
    .map_err(|err| err.to_string())
    .and_then(|loaded| loaded)
    .map_err(|err| {
        format!(
            "Resolve native tool workspace failed for conversation {}: {err}",
            conversation_id
        )
    })?;
    let Some(project) = crate::chat::storage::resolve_conversation_project(app, &conversation)?
    else {
        let directory = crate::chat::repository::repository(app)
            .prepare_ordinary_workspace(app, &conversation.id, working_directory)
            .await
            .map_err(crate::chat::repository::repository_error)?;
        return Ok(NativeToolWorkspace::conversation(directory));
    };
    Ok(NativeToolWorkspace::project(
        project.id,
        project.name,
        project.root_path,
    ))
}

#[cfg(test)]
mod tests {
    use std::{collections::HashMap, fs, path::Path};

    use super::*;

    fn enabled_server(id: &str) -> ChatMcpServer {
        ChatMcpServer {
            id: id.into(),
            name: id.into(),
            enabled: true,
            transport: "stdio".into(),
            command: "echo".into(),
            ..Default::default()
        }
    }

    fn settings_with_servers(servers: Vec<ChatMcpServer>) -> crate::settings::Settings {
        crate::host_wiring::install_all_hosts();
        let mut settings = crate::settings::Settings::default();
        settings.chat_tools.enabled = true;
        settings.chat_tools.servers = servers;
        settings
    }

    #[test]
    fn mcp_grants_keep_exposed_tools_separate_from_server_authority() {
        let mut first = crate::mcp::types::native_read_file_tool();
        first.source = "mcp".into();
        first.id = "mcp__allowed__read".into();
        first.server_id = Some("allowed".into());
        let mut second = first.clone();
        second.id = "mcp__allowed__search".into();
        let mut malformed = first.clone();
        malformed.server_id = None;
        let tools = vec![
            first,
            second,
            malformed,
            crate::mcp::types::native_read_file_tool(),
        ];
        let settings =
            settings_with_servers(vec![enabled_server("allowed"), enabled_server("resources")]);
        let (tool_ids, server_ids) = super::mcp_grants(&tools, &settings, None);
        assert_eq!(
            tool_ids,
            vec![
                ("allowed".to_string(), "mcp__allowed__read".to_string()),
                ("allowed".to_string(), "mcp__allowed__search".to_string()),
            ]
        );
        assert_eq!(
            server_ids,
            vec!["allowed".to_string(), "resources".to_string()]
        );
        assert_eq!(
            super::mcp_grants(&[], &settings, Some(&[])),
            (Vec::new(), Vec::new())
        );
    }

    #[test]
    fn resource_only_server_keeps_authority_without_exposing_tools() {
        let settings = settings_with_servers(vec![enabled_server("resources")]);
        let (tools, servers) = super::mcp_grants(&[], &settings, None);
        assert!(tools.is_empty());
        assert_eq!(servers, vec![settings.chat_tools.servers[0].id.clone()]);
    }

    #[test]
    fn mcp_server_authority_obeys_assistant_and_live_configuration_limits() {
        let mut disabled = enabled_server("disabled");
        disabled.enabled = false;
        let mut settings = settings_with_servers(vec![
            enabled_server("resources"),
            enabled_server("other"),
            disabled,
        ]);
        assert_eq!(
            mcp_grants(
                &[],
                &settings,
                Some(&["resources".into(), "disabled".into(), "missing".into()])
            )
            .1,
            vec!["resources"]
        );
        assert!(mcp_grants(&[], &settings, Some(&[])).1.is_empty());
        settings.chat_tools.enabled = false;
        assert!(mcp_grants(&[], &settings, None).1.is_empty());
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn resource_only_server_is_discovered_and_read_by_native_dispatch() {
        let directory = tempfile::tempdir().unwrap();
        let script = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../crates/kivio-agent-sdk/tests/fixtures/resource_server.py");
        let marker = directory.path().join("mcp-requests.txt");
        let server = ChatMcpServer {
            id: "resources-only".into(),
            name: "Resources only".into(),
            enabled: true,
            command: "py".into(),
            args: vec![
                "-X".into(),
                "utf8".into(),
                "-u".into(),
                script.to_string_lossy().into_owned(),
            ],
            env: HashMap::from([
                ("MCP_RESOURCE_ONLY".into(), "1".into()),
                (
                    "MCP_RESOURCE_MARKER".into(),
                    marker.to_string_lossy().into_owned(),
                ),
            ]),
            ..Default::default()
        };
        let state = crate::state::test_app_state();
        crate::state::update_settings_in_memory(&state, |settings| {
            settings.chat_tools.enabled = true;
            settings.chat_tools.servers = vec![server.clone()];
            Ok(())
        })
        .unwrap();
        let app = &crate::host::AppHandle::new(directory.path().to_path_buf());
        app.manage(state);
        crate::host::async_runtime::block_on(async {
            let state = app.state::<AppState>();
            let catalog =
                list_enabled_tool_catalog_for_run(app, &state, Some(&[server.id.clone()])).await;
            assert!(!catalog.tools.iter().any(|tool| tool.source == "mcp"));
            assert!(catalog.unavailable_mcp_servers.is_empty());
            let settings = state.settings_read().clone();
            let (tool_ids, server_ids) =
                mcp_grants(&catalog.tools, &settings, Some(&[server.id.clone()]));
            assert!(tool_ids.is_empty());
            let provider = crate::chat::agent::loop_::tests::test_provider("http://unused");
            let plan_state = Default::default();
            let native = NativeToolContext {
                run_tools: &[],
                control: None,
                progress: None,
                conversation_id: "resource-owner".into(),
                message_id: "message".into(),
                provider: &provider,
                model: "test",
                tool_call_id: None,
                run_id: "resource-run".into(),
                generation: 0,
                round: 0,
                depth: 0,
                plan_state: &plan_state,
                mcp_tool_ids: &tool_ids,
                mcp_server_ids: &server_ids,
                approval_policy: "auto",
                vault_environment: &[],
                vault_redactions: None,
                interactive_host: false,
            };
            state.runtime_injections.queue(
                &native.conversation_id,
                &native.conversation_id,
                state.background_commands_handle(),
            );
            let read = super::super::types::native_read_file_tool();
            let discovery = call_tool(
                app,
                &state,
                &read,
                serde_json::json!({"path":"mcp://"}),
                None,
                Some(native.clone()),
            )
            .await
            .unwrap();
            assert!(
                discovery.content.contains("mcp://resources-only"),
                "{}",
                discovery.content
            );
            let catalog = call_tool(
                app,
                &state,
                &read,
                serde_json::json!({"path":"mcp://resources-only"}),
                None,
                Some(native.clone()),
            )
            .await
            .unwrap();
            assert!(
                catalog.content.contains("test%3A%2F%2Fresource%2Fcurrent"),
                "{}",
                catalog.content
            );
            let resource = call_tool(
                app,
                &state,
                &read,
                serde_json::json!({"path":"mcp://resources-only/test%3A%2F%2Fresource%2Fcurrent"}),
                None,
                Some(native.clone()),
            )
            .await
            .unwrap();
            assert!(
                resource.content.contains("resource-body-1"),
                "{}",
                resource.content
            );
            let requests = fs::read_to_string(&marker).unwrap();
            assert!(requests.contains("resources/list"));
            assert!(requests.contains("resources/read"));
            assert!(!requests.contains("tools/list"));
            assert!(!requests.contains("tools/call"));

            let (_, denied_servers) = mcp_grants(&[], &settings, Some(&[]));
            let denied = NativeToolContext {
                mcp_server_ids: &denied_servers,
                ..native.clone()
            };
            let discovery = call_tool(
                app,
                &state,
                &read,
                serde_json::json!({"path":"mcp://"}),
                None,
                Some(denied.clone()),
            )
            .await
            .unwrap();
            assert!(!discovery.content.contains("resources-only"));
            assert!(call_tool(
                app,
                &state,
                &read,
                serde_json::json!({"path":"mcp://resources-only"}),
                None,
                Some(denied)
            )
            .await
            .is_err());
            crate::state::update_settings_in_memory(&state, |settings| {
                settings.chat_tools.enabled = false;
                Ok(())
            })
            .unwrap();
            assert!(call_tool(
                app,
                &state,
                &read,
                serde_json::json!({"path":"mcp://resources-only"}),
                None,
                Some(native.clone())
            )
            .await
            .is_err());
            crate::state::update_settings_in_memory(&state, |settings| {
                settings.chat_tools.enabled = true;
                settings.chat_tools.servers[0].enabled = false;
                Ok(())
            })
            .unwrap();
            assert!(call_tool(
                app,
                &state,
                &read,
                serde_json::json!({"path":"mcp://resources-only"}),
                None,
                Some(native)
            )
            .await
            .is_err());
            state.runtime_injections.forget("resource-owner");
            state.mcp_disconnect_all().await;
            let _ = fs::remove_dir_all(&state.usage_dir);
        });
    }

    #[tokio::test]
    async fn passive_catalog_uses_matching_snapshots_without_opening_sessions() {
        let state = crate::state::test_app_state();
        let server = enabled_server("passive-catalog");
        let settings = settings_with_servers(vec![server.clone()]);
        let (tools, pending) = collect_display_mcp_tool_defs(&state, &settings).await;
        assert!(tools.is_empty());
        assert!(
            pending,
            "an undiscovered server must not look like a server with no tools"
        );
        assert!(state.mcp_test_sessions_empty().await);

        state.set_mcp_tool_snapshot(
            server.id.clone(),
            crate::mcp::manager::config_fingerprint(&server),
            vec![crate::mcp::types::McpTool {
                name: "cached_tool".into(),
                description: "cached".into(),
                input_schema: serde_json::json!({"type":"object"}),
                output_schema: None,
                annotations: None,
                meta: None,
            }],
        );
        let (tools, pending) = collect_display_mcp_tool_defs(&state, &settings).await;
        assert!(
            pending,
            "a disk snapshot is not a complete live discovery after restart"
        );
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].name, "cached_tool");
        assert!(state.mcp_test_sessions_empty().await);

        let mut changed = settings.clone();
        changed.chat_tools.servers[0].command = "different-server-command".into();
        let (tools, pending) = collect_display_mcp_tool_defs(&state, &changed).await;
        assert!(tools.is_empty());
        assert!(pending);
        let mut disabled = settings.clone();
        disabled.chat_tools.enabled = false;
        let (tools, pending) = collect_display_mcp_tool_defs(&state, &disabled).await;
        assert!(tools.is_empty());
        assert!(!pending);
        assert!(state.mcp_test_sessions_empty().await);
    }
}
