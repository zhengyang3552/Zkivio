//! Thin Tauri command wrappers for `kivio-tools::plugins::marketplaces`.

pub use kivio_tools::plugins::marketplaces::{Marketplace, MarketplacePlugin};

use super::packages::{details::Details, Package};

#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn plugin_marketplaces_list() -> Result<Vec<Marketplace>, String> {
    kivio_tools::plugins::marketplaces::plugin_marketplaces_list().await
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn plugin_marketplaces_add(source: String) -> Result<Vec<Marketplace>, String> {
    kivio_tools::plugins::marketplaces::plugin_marketplaces_add(source).await
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn plugin_marketplaces_refresh(id: String) -> Result<Vec<Marketplace>, String> {
    kivio_tools::plugins::marketplaces::plugin_marketplaces_refresh(id).await
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn plugin_marketplaces_remove(id: String) -> Result<Vec<Marketplace>, String> {
    kivio_tools::plugins::marketplaces::plugin_marketplaces_remove(id).await
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn plugin_marketplaces_install(id: String, plugin: String) -> Result<Package, String> {
    kivio_tools::plugins::marketplaces::plugin_marketplaces_install(id, plugin).await
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn plugin_marketplaces_describe(id: String, plugin: String) -> Result<Details, String> {
    kivio_tools::plugins::marketplaces::plugin_marketplaces_describe(id, plugin).await
}
