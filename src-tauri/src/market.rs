//! Thin Tauri command wrappers for `kivio-tools::market`.

use std::sync::Arc;

use serde_json::Value;

use crate::host::{AppHandle, State};
use crate::mcp::AppSettingsMcpHost;
use crate::state::AppState;

/// 读取清单与本地安装状态。
#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn market_snapshot(app: AppHandle) -> Result<Value, String> {
    let host = Arc::new(AppSettingsMcpHost::new(app));
    kivio_tools::market::market_snapshot(host).await
}

/// Only an explicit refresh contacts the registry. Failed downloads never replace the active catalog.
#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn market_refresh(app: AppHandle) -> Result<Value, String> {
    let host = AppSettingsMcpHost::new(app);
    kivio_tools::market::market_refresh(&host).await
}

/// 安装或修复插件；已就绪时直接返回。完成后返回最新快照。
#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn market_install(app: AppHandle, id: String) -> Result<Value, String> {
    let host = AppSettingsMcpHost::new(app);
    kivio_tools::market::market_install(&host, id).await
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn market_uninstall(app: AppHandle, id: String) -> Result<Value, String> {
    let host = AppSettingsMcpHost::new(app);
    kivio_tools::market::market_uninstall(&host, id).await
}

/// 切换“加载”：控制插件的 Skill 是否在对话中可用。
#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn market_set_enabled(
    app: AppHandle,
    _state: State<'_, AppState>,
    id: String,
    enabled: bool,
) -> Result<Value, String> {
    let host = AppSettingsMcpHost::new(app);
    kivio_tools::market::market_set_enabled(&host, id, enabled).await
}
