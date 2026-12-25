//! 连接器：目录化 + 一键授权的外部数据源接入。纯 OAuth / 设备流实现位于 `kivio-providers`。

#[cfg(feature = "desktop")]
use tauri::{AppHandle, State};
#[cfg(feature = "desktop")]
use tauri_plugin_shell::ShellExt;

#[cfg(feature = "desktop")]
use crate::settings::ChatMcpServer;
#[cfg(feature = "desktop")]
use crate::state::AppState;

pub use kivio_providers::connectors::{builtin_oauth_url, github_device, slugify, OAuthFlows};

pub mod oauth {
    pub use kivio_providers::connectors::oauth::*;

    #[cfg(feature = "desktop")]
    pub async fn run_oauth_connect(
        app: &tauri::AppHandle,
        http: &reqwest::Client,
        connector_id: &str,
        name: &str,
        resource_url: &str,
        client: Option<&OAuthClientConfig>,
    ) -> Result<crate::settings::ChatMcpServer, String> {
        use tauri_plugin_shell::ShellExt;
        kivio_providers::connectors::oauth::run_oauth_connect(
            http,
            connector_id,
            name,
            resource_url,
            client,
            |authorize_url| {
                #[allow(deprecated)]
                app.shell()
                    .open(authorize_url, None)
                    .map_err(|err| format!("Failed to open browser for authorization: {err}"))
            },
        )
        .await
    }
}

#[cfg(feature = "desktop")]
#[tauri::command]
pub fn connector_oauth_cancel(
    window: tauri::WebviewWindow,
    flows: State<'_, OAuthFlows>,
    request_id: String,
) {
    flows.cancel(window.label(), &request_id);
}

#[cfg(feature = "desktop")]
#[tauri::command]
pub async fn connector_oauth_connect(
    app: AppHandle,
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    flows: State<'_, OAuthFlows>,
    catalog_id: Option<String>,
    url: Option<String>,
    name: Option<String>,
    client: Option<oauth::OAuthClientConfig>,
    request_id: String,
    on_device_code: tauri::ipc::Channel<github_device::DevicePrompt>,
) -> Result<ChatMcpServer, String> {
    let http = state.http();
    kivio_providers::connectors::connect_oauth_connector(
        &http,
        &flows,
        window.label(),
        catalog_id,
        url,
        name,
        client,
        request_id,
        |prompt| {
            on_device_code
                .send(prompt)
                .map_err(|_| "Authorization window closed".to_string())
        },
        |uri| {
            #[allow(deprecated)]
            app.shell()
                .open(uri, None)
                .map_err(|err| format!("Failed to open browser for authorization: {err}"))
        },
    )
    .await
}
