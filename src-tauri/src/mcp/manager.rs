//! Thin host-sink adapter around `kivio_tools::mcp::manager`.

use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;
use tokio::sync::Mutex;

use crate::chat::agent::control::AgentRunHandle;
use crate::host::{AppHandle, Emitter};
use crate::settings::{ChatMcpServer, Settings};

pub use kivio_tools::mcp::manager::{
    apply_refreshed_auth_to_settings, config_fingerprint, preserve_live_oauth, McpManagerConfig,
    McpServerState, McpServerStatusSnapshot, McpSession,
};

use super::resources::McpResourceConnection;
use super::types::{McpTool, McpToolCallResult};
use super::McpRuntimeState;

pub type McpEventSink<'a> = Option<&'a AppHandle>;

impl kivio_tools::McpEventSink for AppHandle {
    fn emit_server_state(&self, payload: Value) {
        let _ = self.emit("mcp-server-state", payload);
    }

    fn as_any(&self) -> Option<&dyn std::any::Any> {
        Some(self)
    }
}

fn to_dyn_sink(sink: McpEventSink<'_>) -> kivio_tools::mcp::manager::McpEventSink<'_> {
    sink.map(|app| app as &dyn kivio_tools::McpEventSink)
}

pub trait McpSettingsPersistence: Send + Sync {
    fn store_refreshed_server(&self, sink: McpEventSink<'_>, server: &ChatMcpServer);
    fn latest_settings(&self) -> Settings;
}

struct PersistenceBridge<'a>(&'a dyn McpSettingsPersistence);

impl kivio_tools::mcp::McpSettingsPersistence for PersistenceBridge<'_> {
    fn store_refreshed_server(
        &self,
        sink: kivio_tools::mcp::manager::McpEventSink<'_>,
        server: &ChatMcpServer,
    ) {
        let app = sink
            .and_then(|s| s.as_any())
            .and_then(|any| any.downcast_ref::<AppHandle>());
        self.0.store_refreshed_server(app, server);
    }

    fn latest_settings(&self) -> Settings {
        self.0.latest_settings()
    }
}

pub struct McpManager<'a> {
    runtime: &'a McpRuntimeState,
    http: reqwest::Client,
    config: McpManagerConfig,
    persistence: PersistenceBridge<'a>,
}

impl<'a> McpManager<'a> {
    pub fn new(
        runtime: &'a McpRuntimeState,
        http: reqwest::Client,
        config: McpManagerConfig,
        persistence: &'a dyn McpSettingsPersistence,
    ) -> Self {
        Self {
            runtime,
            http,
            config,
            persistence: PersistenceBridge(persistence),
        }
    }

    fn inner(&self) -> kivio_tools::mcp::McpManager<'_> {
        kivio_tools::mcp::McpManager::new(
            self.runtime,
            self.http.clone(),
            self.config.clone(),
            &self.persistence,
        )
    }

    pub fn mcp_idle_timeout(&self) -> Duration {
        self.inner().mcp_idle_timeout()
    }

    pub async fn mcp_resource_connection(
        &self,
        sink: McpEventSink<'_>,
        server: &ChatMcpServer,
        allowed_server_ids: &[String],
    ) -> Result<McpResourceConnection, String> {
        self.inner()
            .mcp_resource_connection(to_dyn_sink(sink), server, allowed_server_ids)
            .await
    }

    pub async fn mcp_get_or_connect(
        &self,
        sink: McpEventSink<'_>,
        server: &ChatMcpServer,
    ) -> Result<Arc<Mutex<McpSession>>, String> {
        self.inner()
            .mcp_get_or_connect(to_dyn_sink(sink), server)
            .await
    }

    pub async fn mcp_call_tool(
        &self,
        sink: McpEventSink<'_>,
        server: &ChatMcpServer,
        name: &str,
        arguments: Value,
        control: Option<&AgentRunHandle>,
        on_progress: Option<&(dyn Fn(String) + Sync)>,
    ) -> Result<McpToolCallResult, String> {
        self.inner()
            .mcp_call_tool(
                to_dyn_sink(sink),
                server,
                name,
                arguments,
                control,
                on_progress,
            )
            .await
    }

    pub async fn mcp_list_tools(
        &self,
        sink: McpEventSink<'_>,
        server: &ChatMcpServer,
    ) -> Result<Vec<McpTool>, String> {
        self.inner().mcp_list_tools(to_dyn_sink(sink), server).await
    }

    pub async fn mcp_cached_tools(&self, server: &ChatMcpServer) -> Option<Vec<McpTool>> {
        self.inner().mcp_cached_tools(server).await
    }

    pub async fn mcp_display_tools(&self, server: &ChatMcpServer) -> (Vec<McpTool>, bool) {
        self.inner().mcp_display_tools(server).await
    }

    pub async fn mcp_unreachable_server_ids(&self) -> Vec<String> {
        self.inner().mcp_unreachable_server_ids().await
    }

    pub async fn mcp_server_state(&self, server_id: &str) -> McpServerStatusSnapshot {
        self.inner().mcp_server_state(server_id).await
    }

    pub async fn mcp_reload_server(&self, sink: McpEventSink<'_>, server_id: &str) {
        self.inner()
            .mcp_reload_server(to_dyn_sink(sink), server_id)
            .await;
    }

    pub async fn mcp_reap_idle(
        &self,
        idle_timeout: Duration,
    ) -> Vec<(String, Arc<Mutex<McpSession>>)> {
        self.inner().mcp_reap_idle(idle_timeout).await
    }

    pub async fn mcp_keepalive_http(&self, sink: McpEventSink<'_>) {
        self.inner().mcp_keepalive_http(to_dyn_sink(sink)).await;
    }

    pub async fn mcp_disconnect_all(&self) {
        self.inner().mcp_disconnect_all().await;
    }

    pub async fn mcp_disconnect_server(&self, server_id: &str) {
        self.inner().mcp_disconnect_server(server_id).await;
    }

    pub fn kill_mcp_children_now(&self) -> usize {
        self.inner().kill_mcp_children_now()
    }

    pub async fn prepare_server_for_test(
        &self,
        sink: McpEventSink<'_>,
        server: &ChatMcpServer,
    ) -> ChatMcpServer {
        self.inner()
            .prepare_server_for_test(to_dyn_sink(sink), server)
            .await
    }

    pub async fn refresh_mcp_oauth(
        &self,
        sink: McpEventSink<'_>,
        server: &ChatMcpServer,
        force_refresh: bool,
    ) -> Option<ChatMcpServer> {
        self.inner()
            .refresh_mcp_oauth(to_dyn_sink(sink), server, force_refresh)
            .await
    }
}
