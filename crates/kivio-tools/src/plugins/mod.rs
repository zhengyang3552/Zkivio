//! 能力插件（领域 CLI 等）：**优先用官方安装器**；启用开关由插件页统一管理。
//!
//! - 点「安装」→ 运行 catalog 里 GitHub README 的官方命令（按平台）
//! - 「让 AI 代装」可选：前端开对话，把 `install_doc` 交给 Agent
//! - 检测 PATH / 托管目录判断是否已安装
//! - **启用** 后才注入 PATH 提示、Skill 门闸、MCP；关闭则全部卸下
//! - 与独立 Skill 页、连接器 MCP 分离

mod catalog;
mod install;
mod lifecycle;
pub mod marketplaces;
pub mod packages;
pub mod preview;
mod state;
pub mod workflow_hooks;

pub use catalog::{catalog_plugin, CatalogPlugin, PLUGIN_CATALOG};
pub use install::{
    get_install_brief, list_plugin_statuses, list_plugin_statuses_cached,
    list_plugin_statuses_cached_with_settings, list_plugin_statuses_with_settings,
    run_official_install, set_plugin_enabled, uninstall_plugin, PluginActionResult,
    PluginInstallBrief, PluginStatus,
};
pub use lifecycle::{
    apply_disable_side_effects, apply_enable_side_effects, disable_mcp_for_plugins,
    ensure_officecli_mcp_flush_env, heal_and_persist_disabled_plugin_mcp, materialize_mcp_server,
    plugin_mcp_connector_id, plugin_mcp_server_id, plugin_skill_available, skill_owned_by_plugin,
};
pub use preview::{note_after_officecli_tool, stop_all_previews};
pub use state::{
    enabled_bin_dirs, enabled_path_env, enabled_skill_roots, enabled_system_prompt, is_enabled,
    is_installed, plugins_root, resolve_binary, resolve_binary_for_status,
};
