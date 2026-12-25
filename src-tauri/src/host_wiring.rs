//! Centralized process-wide `*Host` and `OutboundNetwork` implementations for
//! workspace domain crates (`kivio-remote`, `kivio-providers`, `kivio-chat-core`,
//! `kivio-tools`, `kivio-work`, `kivio-external-agents`).
//!
//! Installed once at process startup (`lib::run`, `main`, `daemon::run_headless_daemon`,
//! `host_lifecycle`) and in test harnesses (`AppState::base`, `AppHandle`, standalone tests).
//! Legacy OAuth credential migration stays inside `crate::provider_oauth` (zero `keyring`
//! references in this module).

use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, OnceLock};

use serde_json::Value;

use crate::settings::{ChatNativeToolsConfig, ModelProvider, Settings};

struct HostOutboundNetwork;

impl kivio_remote::network::OutboundNetwork for HostOutboundNetwork {
    fn http_client_builder(&self) -> reqwest::ClientBuilder {
        crate::network_proxy::client_builder()
    }

    fn connect_websocket(
        &self,
        request: tokio_tungstenite::tungstenite::http::Request<()>,
    ) -> kivio_remote::network::BoxWsConnectFuture {
        Box::pin(crate::network_proxy::connect_websocket(request))
    }
}

struct KivioProvidersHost;

impl kivio_providers::ProvidersHost for KivioProvidersHost {
    fn legacy_oauth_device_id(&self) -> Option<String> {
        crate::provider_oauth::legacy_oauth_device_id()
    }

    fn read_legacy_oauth_tokens(
        &self,
        id: &str,
    ) -> Result<Option<kivio_providers::host::LegacyOAuthMigration>, String> {
        crate::provider_oauth::read_legacy_oauth_tokens(id)
    }

    fn delete_legacy_oauth_credential(&self, id: &str) -> Result<(), String> {
        crate::provider_oauth::delete_legacy_oauth_credential(id)
    }

    fn has_known_direct_image_generation_route(
        &self,
        provider: &ModelProvider,
        model: &str,
    ) -> bool {
        crate::chat::image_generation::has_known_direct_image_generation_route(provider, model)
    }

    fn is_dashscope_native_image_route(&self, provider: &ModelProvider, model: &str) -> bool {
        crate::chat::image_generation::resolve_image_route(provider, model)
            == crate::chat::image_generation::ImageRoute::DashScopeNative
    }

    fn load_input_image_data_url(&self, path: &Path) -> Result<String, String> {
        crate::chat::image_generation::load_input_image_from_path(path).map(|img| img.data_url())
    }

    fn probe_log_stack(&self, label: &str) {
        #[cfg(all(debug_assertions, target_os = "windows"))]
        crate::chat::probe::log_stack(label);
        #[cfg(not(all(debug_assertions, target_os = "windows")))]
        let _ = label;
    }

    fn spawn_task(&self, fut: Pin<Box<dyn Future<Output = ()> + Send>>) {
        crate::host::async_runtime::spawn(fut);
    }
}

struct KivioChatCoreHost;

impl kivio_chat_core::ChatCoreHost for KivioChatCoreHost {
    fn configured_working_directory(&self) -> String {
        String::new()
    }

    fn conversation_workspace_directory(
        &self,
        configured_root: &str,
        conversation_id: &str,
    ) -> Result<PathBuf, String> {
        crate::native_tools::conversation_workspace_directory(configured_root, conversation_id)
    }

    fn ordinary_workspace_directory(
        &self,
        configured_root: &str,
        conversation_id: &str,
    ) -> Result<PathBuf, String> {
        crate::native_tools::ordinary_workspace_directory(configured_root, conversation_id)
    }

    fn legacy_outputs_dir(&self, conversation_id: &str) -> Result<PathBuf, String> {
        crate::native_tools::legacy_outputs_dir(conversation_id)
    }

    fn remove_sandbox_exports_for_conversation(&self, conversation_id: &str) {
        crate::native_tools::remove_sandbox_exports_for_conversation(conversation_id);
    }

    fn resolve_bot_home(
        &self,
        app_data_dir: &Path,
        bot_id: &str,
    ) -> Result<Option<PathBuf>, String> {
        let bots_root = app_data_dir.join("bots");
        if !bots_root.join("bots.sqlite").is_file() {
            return Ok(None);
        }
        Ok(crate::bots::store::BotStore::open(bots_root)
            .ok()
            .and_then(|store| store.bot_home_dir_by_id(bot_id).ok()))
    }

    fn prettify_conversation_mentions(&self, text: &str) -> String {
        crate::chat::conversation_mentions::prettify_conversation_mentions(text)
    }

    fn html_to_text(&self, html: &str) -> String {
        crate::native_tools::html_to_text(html)
    }

    fn normalize_history_message(&self, message: &mut crate::chat::ChatMessage) {
        crate::chat::commands::catalog::normalize_history_message(message);
    }

    fn history_boundary_directory(
        &self,
        metadata: &crate::chat::Conversation,
        indices: &HashMap<String, usize>,
    ) -> Vec<Value> {
        crate::chat::commands::catalog::history_boundary_directory(metadata, indices)
    }

    fn apply_pending_subagent_progress(
        &self,
        app_data_dir: &Path,
        conversation: &mut crate::chat::Conversation,
    ) -> Vec<String> {
        let root = app_data_dir.to_path_buf();
        let Ok(pending) = crate::chat::sub_agent::progress::pending(&root, &conversation.id) else {
            return Vec::new();
        };
        crate::chat::sub_agent::progress::apply(conversation, &pending)
            .into_iter()
            .filter_map(|p| p.into_os_string().into_string().ok())
            .collect()
    }

    fn clear_applied_subagent_progress(
        &self,
        _app_data_dir: &Path,
        _conversation_id: &str,
        applied: &[String],
    ) {
        let paths: Vec<PathBuf> = applied.iter().map(PathBuf::from).collect();
        crate::chat::sub_agent::progress::clear_applied(&paths);
    }

    fn merge_subagent_message(
        &self,
        previous: &crate::chat::ChatMessage,
        next: &mut crate::chat::ChatMessage,
    ) {
        crate::chat::sub_agent::progress::merge_message(previous, next);
    }

    fn restore_subagent_snapshot(
        &self,
        message: &mut crate::chat::ChatMessage,
        update: kivio_host_core::chat_protocol::ChatSubagentSnapshot,
    ) {
        use crate::chat::sub_agent::progress::{merge_tool, TaskProgressRecord};
        let kivio_host_core::chat_protocol::ChatSubagentSnapshot::SubagentUpdated {
            parent_tool_call_id,
            external_session_id,
            task_id,
            name,
            model,
            generation,
            child_run_id,
            progress,
            depth,
            status,
            preview,
            steps,
        } = update;
        let interrupted = matches!(status.as_str(), "pending" | "running");
        let status = if interrupted {
            "aborted".into()
        } else {
            status
        };
        if external_session_id.is_none() {
            if let Some(tool) = message
                .tool_calls
                .iter_mut()
                .find(|tool| tool.source == "native" && tool.id == parent_tool_call_id)
            {
                merge_tool(
                    tool,
                    &TaskProgressRecord {
                        timeline: None,
                        message_id: Some(message.id.clone()),
                        tool_call_id: parent_tool_call_id,
                        task_id,
                        name,
                        model,
                        generation,
                        run_id: child_run_id,
                        progress,
                        depth,
                        status,
                        preview,
                        steps,
                    },
                    interrupted,
                );
            }
        }
    }

    fn apply_run_compaction(
        &self,
        conversation: &mut crate::chat::Conversation,
        boundaries: Vec<kivio_host_core::chat_types::CompactionBoundaryRecord>,
        summary: Option<kivio_host_core::chat_types::ConversationContextSummary>,
    ) {
        crate::chat::commands::context::apply_run_compaction(conversation, boundaries, summary);
    }

    fn build_recovered_assistant_message(
        &self,
        message_id: String,
        content: String,
        reasoning: Option<String>,
        artifacts: Vec<kivio_agent_sdk::model::types::ModelArtifact>,
        tool_calls: Vec<kivio_host_core::chat_types::ToolCallRecord>,
        segments: Vec<kivio_host_core::chat_types::ChatMessageSegment>,
        stream_outcome: Option<&str>,
        group_meta: Option<(String, String, String)>,
    ) -> crate::chat::ChatMessage {
        crate::chat::commands::build_assistant_message(
            message_id,
            content,
            reasoning,
            artifacts,
            tool_calls,
            Vec::new(),
            segments,
            None,
            None,
            stream_outcome,
            None,
            None,
            None,
            group_meta,
        )
    }

    fn has_import_record(&self, app_data_dir: &Path, conversation_id: &str) -> bool {
        kivio_chat_core::host::default_has_import_record(app_data_dir, conversation_id)
    }

    fn has_native_context(
        &self,
        app_data_dir: &Path,
        conversation: &crate::chat::Conversation,
    ) -> bool {
        kivio_chat_core::host::default_has_native_context(app_data_dir, conversation)
    }

    fn remove_all_external_bindings(
        &self,
        app_data_dir: &Path,
        conversation_id: &str,
    ) -> Vec<String> {
        kivio_chat_core::host::default_remove_all_external_bindings(app_data_dir, conversation_id)
    }

    fn external_runtime_locked(
        &self,
        app_data_dir: &Path,
        conversation: &crate::chat::Conversation,
    ) -> bool {
        kivio_chat_core::host::default_external_runtime_locked(app_data_dir, conversation)
    }

    fn is_placeholder_title(&self, title: &str) -> bool {
        crate::chat::commands::title::is_placeholder_title(title)
    }

    fn subagent_irc_model_input(
        &self,
        incoming: &kivio_host_core::chat_types::SubagentIrcMessage,
    ) -> Value {
        crate::chat::sub_agent::view::model_input(incoming)
    }

    fn subagent_report_input(&self, content: &str) -> Value {
        crate::chat::sub_agent::delivery::report_input(content)
    }

    fn native_branch_owner(
        &self,
        chat: &crate::chat::Conversation,
    ) -> kivio_host_core::chat_types::AgentIdentity {
        crate::chat::agent_handoff::native_branch_owner(chat)
    }

    fn restore_native_branch(
        &self,
        chat: &mut crate::chat::Conversation,
        owner: Option<kivio_host_core::chat_types::AgentIdentity>,
    ) -> Result<(), String> {
        crate::chat::agent_handoff::restore_native_branch(chat, owner)
    }

    fn restore_after_truncation(
        &self,
        chat: &mut crate::chat::Conversation,
        before: &crate::chat::Conversation,
        prefix_end: usize,
    ) -> Result<(), String> {
        crate::chat::agent_handoff::restore_after_truncation(chat, before, prefix_end)
    }
}

struct VaultSecretRedactor(crate::bots::vault::VaultRedactions);

impl kivio_tools::SecretRedactor for VaultSecretRedactor {
    fn max_len(&self) -> usize {
        self.0.max_len()
    }

    fn has_partial_prefix(&self, bytes: &[u8]) -> bool {
        self.0.has_partial_prefix(bytes)
    }

    fn match_at<'a>(&'a self, bytes: &'a [u8]) -> Option<(usize, &'a [u8])> {
        self.0.match_at(bytes)
    }

    fn redact(&self, text: &str) -> String {
        self.0.redact(text)
    }
}

struct KivioToolsHost;

impl kivio_tools::ToolsHost for KivioToolsHost {
    fn bundled_skills_dir(&self) -> Option<PathBuf> {
        self.resources_dir()
            .map(|dir| dir.join("skills"))
            .filter(|dir| dir.is_dir())
    }

    fn resources_dir(&self) -> Option<PathBuf> {
        crate::host::resolve_exe_resource_dir().ok()
    }

    fn probe_log_stack(&self, label: &str) {
        #[cfg(all(debug_assertions, target_os = "windows"))]
        crate::chat::probe::log_stack(label);
        #[cfg(not(all(debug_assertions, target_os = "windows")))]
        let _ = label;
    }

    fn build_shell_redactor(
        &self,
        environment: &[(String, String)],
        playwright_token: Option<&str>,
    ) -> Result<Arc<dyn kivio_tools::SecretRedactor>, String> {
        let mut redactions = crate::bots::vault::VaultRedactions::new(
            environment
                .iter()
                .map(|(name, value)| (name.clone(), value.as_str())),
        );
        redactions.extend(crate::bots::vault::all_redactions(None)?);
        if let Some(token) = playwright_token {
            redactions = redactions.with_playwright_token(token);
        }
        Ok(Arc::new(VaultSecretRedactor(redactions)))
    }

    fn is_reserved_mcp_server_name(&self, name: &str) -> bool {
        crate::app_mcp::is_reserved_server_name(name)
    }

    fn is_tool_on_demand(&self, tool: &kivio_tools::mcp::ChatToolDefinition) -> bool {
        crate::chat::tool_on_demand::is_on_demand(tool)
    }

    fn tool_requires_approval(
        &self,
        settings: &Settings,
        tool: &kivio_tools::mcp::ChatToolDefinition,
    ) -> bool {
        crate::chat::tool_runtime::tool_requires_approval(settings, tool)
    }

    fn native_tool_meta(&self, name: &str) -> Option<kivio_tools::NativeToolMeta> {
        crate::mcp::native_registry::find_entry(name).map(|entry| kivio_tools::NativeToolMeta {
            parallel_safe: entry.parallel_safe,
            timeout: entry.timeout,
            arguments: entry.arguments,
            read_only: entry.read_only,
            read_only_actions: entry.read_only_actions,
        })
    }

    fn list_native_builtin_tool_defs(
        &self,
        native: &ChatNativeToolsConfig,
        web_search_configured: bool,
        memory_enabled: bool,
    ) -> Vec<kivio_tools::mcp::ChatToolDefinition> {
        crate::mcp::native_registry::NATIVE_TOOLS
            .iter()
            .filter(|entry| (entry.enabled)(native, web_search_configured, memory_enabled))
            .map(|entry| (entry.def)())
            .collect()
    }

    fn image_generation_output_limit(&self, provider: &ModelProvider, model: &str) -> u64 {
        crate::chat::image_generation::output_image_limit(provider, model)
    }

    fn image_generation_timeout_ms(&self) -> u64 {
        crate::chat::image_generation::IMAGE_GENERATION_TIMEOUT_MS
    }

    fn automation_upsert_schema_hint(&self) -> String {
        crate::automation::upsert_schema_hint()
    }

    fn html_tool_definitions(&self) -> Vec<kivio_tools::mcp::ChatToolDefinition> {
        crate::html_render::tool_definitions()
            .into_iter()
            .filter_map(|mut definition| {
                let name = definition["name"].as_str()?.to_owned();
                Some(kivio_tools::mcp::ChatToolDefinition {
                    id: format!("native__{name}"),
                    name,
                    description: definition["description"]
                        .as_str()
                        .unwrap_or_default()
                        .to_owned(),
                    source: "native".to_owned(),
                    server_id: None,
                    server_name: Some("Kivio".to_owned()),
                    input_schema: definition["inputSchema"].take(),
                    sensitive: false,
                    annotations: None,
                    output_schema: None,
                })
            })
            .collect()
    }

    fn build_mcp_app_csp(&self, csp: Option<&Value>) -> String {
        crate::html_preview::build_mcp_app_csp(csp)
    }

    fn open_external_url(&self, url: &str) -> Result<(), String> {
        kivio_tools::host::default_open_external_url(url)
    }

    fn is_desktop_runtime(&self) -> bool {
        crate::native_tools::is_desktop_runtime()
    }

    fn spawn_task(&self, fut: kivio_tools::host::BoxFuture<'static, ()>) {
        crate::host::async_runtime::spawn(fut);
    }
}

struct KivioWorkHost;

impl kivio_work::WorkHost for KivioWorkHost {
    fn ordinary_workspace_directory(
        &self,
        configured_root: &str,
        conversation_id: &str,
    ) -> Result<PathBuf, String> {
        crate::native_tools::ordinary_workspace_directory(configured_root, conversation_id)
    }

    fn parse_skill_meta(&self, raw: &str, path: &str) -> Option<kivio_work::host::ParsedSkillMeta> {
        crate::skills::parse_skill_markdown(raw, "project", Some(path.to_string()), Vec::new())
            .ok()
            .map(|detail| kivio_work::host::ParsedSkillMeta {
                name: detail.meta.name,
                description: detail.meta.description,
            })
    }

    fn max_page_bytes(&self) -> usize {
        crate::html_render::MAX_PAGE_BYTES
    }

    fn validate_automation_prompt(&self, content: &str) -> Result<(), String> {
        crate::chat::commands::send::validate_automation_prompt(content)
    }

    fn validate_queue_submission(&self, text: &str) -> Result<(), String> {
        crate::chat::orchestration_queue::OrchestrationQueue::validate_submission(text, None)
    }

    fn validate_peer_queue_submission(&self, text: &str, message_id: &str) -> Result<(), String> {
        crate::chat::orchestration_queue::OrchestrationQueue::validate_peer_submission(
            text, message_id,
        )
    }
}

struct KivioExternalAgentHost;

impl kivio_external_agents::ExternalAgentHost for KivioExternalAgentHost {
    fn refreshed_path(&self) -> String {
        crate::path_env::refreshed_path()
    }

    fn apply_plugin_bin_path(&self, cmd: &mut tokio::process::Command) {
        crate::native_tools::apply_plugin_bin_path(cmd);
    }

    fn build_shell_command(&self, command: &str) -> tokio::process::Command {
        crate::native_tools::build_shell_command(command)
    }

    fn context_window_for_model(&self, model: &str) -> (usize, bool) {
        crate::chat::model_metadata::context_window_for_model(None, model)
    }

    fn ensure_skill_source(&self, path: &Path) -> Result<(), String> {
        crate::skills::ensure_skill_source(path)
    }
}

/// Registers every workspace domain crate's `*Host` and `OutboundNetwork` bridge once per process.
///
/// Idempotent and lock-free after the first call.
pub fn install_all_hosts() {
    static INSTALLED: OnceLock<()> = OnceLock::new();
    INSTALLED.get_or_init(|| {
        kivio_remote::network::install_outbound_network(Arc::new(HostOutboundNetwork));
        kivio_providers::install_host(Arc::new(KivioProvidersHost));
        kivio_chat_core::install_host(Arc::new(KivioChatCoreHost));
        kivio_tools::install_host(Arc::new(KivioToolsHost));
        kivio_work::install_host(Arc::new(KivioWorkHost));
        kivio_external_agents::install_host(Arc::new(KivioExternalAgentHost));
    });
}
