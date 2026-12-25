//! Thin Tauri command wrappers and re-exports for `kivio-tools::plugins::packages`.

use serde_json::Value;

use crate::host::{AppHandle, State};
use crate::mcp::AppSettingsMcpHost;
use crate::state::AppState;

#[cfg(test)]
pub(crate) use kivio_tools::plugins::packages::TestPackagesRoot;
pub use kivio_tools::plugins::packages::{
    active, component_markdown, contained, discover_active, expand_skill_body, hook_runtime,
    import_catalog_package, installed_cli_bin_dir, list, managed_cli_bin_dir, markdown_files,
    owner_enabled, preserve_catalog_data, resolve, Package, PackageMarketplace, Resolved,
};

pub mod details {
    pub use kivio_tools::plugins::packages::details::{
        describe_bundled, describe_installed, describe_source, Details, Group, Item,
    };

    #[cfg_attr(feature = "desktop", tauri::command)]
    pub async fn plugin_packages_describe(id: String) -> Result<Details, String> {
        kivio_tools::plugins::packages::details::plugin_packages_describe(id).await
    }
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn plugin_packages_list() -> Result<Vec<Package>, String> {
    kivio_tools::plugins::packages::plugin_packages_list().await
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn plugin_packages_import(
    source: String,
    subdirectory: Option<String>,
) -> Result<Package, String> {
    kivio_tools::plugins::packages::plugin_packages_import(source, subdirectory).await
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn plugin_packages_set_enabled(
    app: AppHandle,
    _state: State<'_, AppState>,
    id: String,
    enabled: bool,
) -> Result<Package, String> {
    let host = AppSettingsMcpHost::new(app);
    kivio_tools::plugins::packages::plugin_packages_set_enabled(&host, id, enabled).await
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn plugin_packages_remove(
    app: AppHandle,
    _state: State<'_, AppState>,
    id: String,
) -> Result<(), String> {
    let host = AppSettingsMcpHost::new(app);
    kivio_tools::plugins::packages::plugin_packages_remove(&host, id).await
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub fn workflow_hooks_get() -> Result<Value, String> {
    kivio_tools::plugins::packages::workflow_hooks_get()
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub fn workflow_hooks_save(config: Value) -> Result<(), String> {
    kivio_tools::plugins::packages::workflow_hooks_save(config)
}
