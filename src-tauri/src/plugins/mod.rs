//! Thin Tauri command wrappers and re-exports for `kivio-tools::plugins`.

pub mod marketplaces;
pub mod packages;

#[cfg(feature = "desktop")]
use std::sync::Arc;

#[cfg(feature = "desktop")]
pub use kivio_tools::plugins::stop_all_previews;
pub use kivio_tools::plugins::{
    catalog_plugin, enabled_bin_dirs, enabled_path_env, enabled_skill_roots, enabled_system_prompt,
    get_install_brief, is_enabled, is_installed, list_plugin_statuses, plugin_skill_available,
    plugins_root, resolve_binary, resolve_binary_for_status, run_official_install,
    skill_owned_by_plugin, CatalogPlugin, PluginActionResult, PluginInstallBrief, PluginStatus,
    PLUGIN_CATALOG,
};

use crate::host::{AppHandle, Manager, State};
use crate::mcp::AppSettingsMcpHost;
use crate::state::AppState;

pub fn list_plugin_statuses_with_state(state: &AppState) -> Result<Vec<PluginStatus>, String> {
    kivio_tools::plugins::list_plugin_statuses_with_settings(&state.settings_read())
}

pub fn list_plugin_statuses_cached_with_state(
    state: &AppState,
) -> Result<Vec<PluginStatus>, String> {
    kivio_tools::plugins::list_plugin_statuses_cached_with_settings(&state.settings_read())
}

pub async fn set_plugin_enabled(
    app: &AppHandle,
    _state: &AppState,
    id: &str,
    enabled: bool,
) -> Result<PluginActionResult, String> {
    let host = AppSettingsMcpHost::new(app.clone());
    kivio_tools::plugins::set_plugin_enabled(&host, id, enabled).await
}

pub async fn uninstall_plugin(
    app: &AppHandle,
    _state: &AppState,
    id: &str,
) -> Result<PluginActionResult, String> {
    let host = AppSettingsMcpHost::new(app.clone());
    kivio_tools::plugins::uninstall_plugin(&host, id).await
}

pub fn heal_and_persist_disabled_plugin_mcp(app: &AppHandle, _state: &AppState) {
    let host = AppSettingsMcpHost::new(app.clone());
    kivio_tools::plugins::heal_and_persist_disabled_plugin_mcp(&host);
}

pub fn ensure_officecli_mcp_flush_env(app: &AppHandle, _state: &AppState) {
    let host = AppSettingsMcpHost::new(app.clone());
    kivio_tools::plugins::ensure_officecli_mcp_flush_env(&host);
}

#[cfg(feature = "desktop")]
pub fn note_after_officecli_tool(
    app: &AppHandle,
    _state: &AppState,
    tool: &crate::mcp::types::ChatToolDefinition,
    arguments: &serde_json::Value,
    result: &crate::mcp::types::McpToolCallResult,
) -> Option<String> {
    if !app.is_desktop() {
        return None;
    }
    let host = Arc::new(AppSettingsMcpHost::new(app.clone()));
    kivio_tools::plugins::note_after_officecli_tool(host, tool, arguments, result)
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn plugins_list(app: AppHandle) -> Result<Vec<PluginStatus>, String> {
    crate::host::async_runtime::spawn_blocking(move || {
        list_plugin_statuses_with_state(&app.state::<AppState>())
    })
    .await
    .map_err(|err| format!("Plugin detection failed: {err}"))?
}

/// 无 spawn 的缓存态列表：前端首屏立即渲染，再拉 `plugins_list` 覆盖为精确探测。
#[cfg_attr(feature = "desktop", tauri::command)]
pub fn plugins_list_cached(state: State<'_, AppState>) -> Result<Vec<PluginStatus>, String> {
    list_plugin_statuses_cached_with_state(&state)
}

/// 返回交给 Agent 的安装任务（规范文档 + 用户消息）。前端据此开新对话并自动发送。
#[cfg_attr(feature = "desktop", tauri::command)]
pub fn plugins_install_brief(id: String) -> Result<PluginInstallBrief, String> {
    get_install_brief(&id)
}

/// 运行当前系统对应的 GitHub README 安装命令。
#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn plugins_run_official_install(id: String) -> Result<PluginActionResult, String> {
    run_official_install(&id).await
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn plugins_set_enabled(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
    enabled: bool,
) -> Result<PluginActionResult, String> {
    set_plugin_enabled(&app, &state, &id, enabled).await
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn plugins_uninstall(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
) -> Result<PluginActionResult, String> {
    uninstall_plugin(&app, &state, &id).await
}
