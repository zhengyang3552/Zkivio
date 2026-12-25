//! App-wide outbound proxy. Implementation lives in `kivio-providers`.

pub use kivio_providers::network_proxy::{
    browser_proxy_args, bypass_entries, client_builder, connect_websocket, generation, install,
    is_safe_bypass_entry, parse_url, sanitize, validate, webview_browser_args,
    NetworkProxySettings, NetworkProxyTestResult, ProxiedWsStream, SharedHttp, MODE_CUSTOM,
    MODE_NONE, MODE_SYSTEM,
};

/// Probe a (possibly unsaved) setting with one request to an external endpoint.
#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn network_proxy_test(
    settings: NetworkProxySettings,
) -> Result<NetworkProxyTestResult, String> {
    kivio_providers::network_proxy::network_proxy_test(settings).await
}
