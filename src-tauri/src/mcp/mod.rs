use std::path::PathBuf;

use serde_json::Value;

use crate::host::{AppHandle, Emitter, Manager};
use crate::settings::Settings;
use crate::state::AppState;

pub use kivio_tools::mcp::conn;
pub mod manager;
pub mod native_registry;
pub mod registry;
pub(crate) use kivio_tools::mcp::resources;
pub use kivio_tools::mcp::result;
pub use kivio_tools::mcp::types;

pub(crate) use kivio_tools::mcp::McpRuntimeState;
pub(crate) use manager::{McpManager, McpManagerConfig, McpSettingsPersistence};
pub use types::ChatToolDefinition;

/// Shared [`kivio_tools::SettingsMcpHost`] bridge backed by `AppHandle` + `AppState`.
pub(crate) struct AppSettingsMcpHost {
    app: AppHandle,
}

impl AppSettingsMcpHost {
    pub(crate) fn new(app: AppHandle) -> Self {
        Self { app }
    }
}

impl kivio_tools::SettingsMcpHost for AppSettingsMcpHost {
    fn settings_snapshot(&self) -> Settings {
        self.app.state::<AppState>().settings_read().clone()
    }

    fn update_settings(
        &self,
        change: Box<dyn FnOnce(&mut Settings) -> Result<(), String> + Send>,
    ) -> Result<Settings, String> {
        let state = self.app.state::<AppState>();
        crate::state::update_settings(&self.app, &state, change)
            .map(|snapshot| snapshot.settings)
            .map_err(|err| err.to_string())
    }

    fn mcp_disconnect_server<'a>(
        &'a self,
        server_id: &'a str,
    ) -> kivio_tools::host::BoxFuture<'a, ()> {
        Box::pin(async move {
            self.app
                .state::<AppState>()
                .mcp_disconnect_server(server_id)
                .await;
        })
    }

    fn spawn_mcp_disconnect(&self, server_id: String) {
        let app = self.app.clone();
        crate::host::async_runtime::spawn(async move {
            app.state::<AppState>()
                .mcp_disconnect_server(&server_id)
                .await;
        });
    }

    fn spawn_mcp_warmup(&self, server_id: String) {
        let app = self.app.clone();
        crate::host::async_runtime::spawn(async move {
            let state = app.state::<AppState>();
            let server = {
                let settings = state.settings_read();
                settings
                    .chat_tools
                    .servers
                    .iter()
                    .find(|s| s.id == server_id && s.enabled)
                    .cloned()
            };
            let Some(server) = server else {
                return;
            };
            if let Err(err) = state.mcp_list_tools(Some(&app), &server).await {
                eprintln!("[plugins] MCP warmup for {} failed: {err}", server.id);
            }
        });
    }

    fn invalidate_chat_resources(&self) {
        self.app.state::<AppState>().chat_resources().invalidate();
    }

    fn list_mcp_tool_defs<'a>(
        &'a self,
        server_id: &'a str,
    ) -> kivio_tools::host::BoxFuture<
        'a,
        Result<Vec<kivio_tools::mcp::registry::ConnectorToolInfo>, String>,
    > {
        let app = self.app.clone();
        let server_id = server_id.to_string();
        Box::pin(async move {
            let state = app.state::<AppState>();
            registry::chat_mcp_list_tool_defs(app.clone(), state, server_id).await
        })
    }

    fn emit_event(&self, event: &str, payload: Value) {
        let _ = self.app.emit(event, payload);
    }

    fn resources_dir(&self) -> Option<PathBuf> {
        self.app.path().resource_dir().ok()
    }

    fn bundled_skills_dir(&self) -> Option<PathBuf> {
        self.app
            .path()
            .resource_dir()
            .ok()
            .map(|dir| dir.join("skills"))
            .filter(|dir| dir.is_dir())
    }

    fn open_external_url(&self, url: &str) -> Result<(), String> {
        #[cfg(feature = "desktop")]
        {
            use tauri_plugin_shell::ShellExt;
            #[allow(deprecated)]
            self.app
                .desktop()
                .map_err(|err| err.to_string())?
                .shell()
                .open(url, None)
                .map_err(|err| err.to_string())
        }
        #[cfg(not(feature = "desktop"))]
        {
            let _ = url;
            Err("Desktop shell browser opener is unavailable".to_string())
        }
    }
}
