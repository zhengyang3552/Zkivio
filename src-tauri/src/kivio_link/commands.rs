//! Desktop Tauri IPC & Host RPC commands for Multi-Device Runtime & Kivio Link.

use std::path::PathBuf;
use std::sync::Arc;

use crate::host::{AppHandle, Emitter, Manager, State};
use chrono::Utc;

use crate::remote_web::RemoteWebGateway;

use super::assets::SignedAssetUrlResult;
use super::discovery::{discover_nearby_devices, DiscoveredDevice, DEFAULT_DISCOVERY_TIMEOUT};
use super::environment::{
    inspect_tailscale_status, sample_host_resources, set_tailscale_serve, HostResourcesSnapshot,
    TailscaleStatusInfo,
};
use super::lan_tls::DesktopPinnedTlsProxyInfo;
use super::ownership::PrimaryLocalBootstrap;
use super::ssh_and_preview::{
    DesktopSshEnvironmentConnection, DesktopSshEnvironmentTarget, PreviewTunnelInfo,
    RemotePreviewDialConfig,
};
use super::storage::{client_store_read, client_store_write};
use super::tunnel::{KivioLinkHostSnapshot, KivioLinkHostUpdateInput};

pub const KIVIO_LINK_CHANGED_EVENT: &str = "kivio-link-changed";
pub const KIVIO_LINK_HOST_CHANGED_EVENT: &str = "kivio-link-host-changed";

pub(crate) fn emit_kivio_link_snapshot(app: &AppHandle, snap: &KivioLinkHostSnapshot) {
    let _ = app.emit(KIVIO_LINK_CHANGED_EVENT, snap);
    let _ = app.emit(KIVIO_LINK_HOST_CHANGED_EVENT, snap);
}

fn resolve_app_data_dir(app: &AppHandle) -> Result<PathBuf, String> {
    app.path()
        .app_data_dir()
        .map_err(|e| format!("app_data_dir unavailable: {e}"))
}

pub fn kivio_client_store_read(app: AppHandle, key: String) -> Result<Option<String>, String> {
    let dir = resolve_app_data_dir(&app)?;
    client_store_read(&dir, &key)
}

pub fn kivio_client_store_write(
    app: AppHandle,
    key: String,
    value: Option<String>,
) -> Result<(), String> {
    let dir = resolve_app_data_dir(&app)?;
    client_store_write(&dir, &key, value.as_deref())
}

pub async fn kivio_primary_local_info(app: AppHandle) -> Result<PrimaryLocalBootstrap, String> {
    if let Some(client) = app.try_state::<PrimaryLocalBootstrap>() {
        return Ok(client.inner().clone());
    }
    let gateway = app
        .try_state::<Arc<RemoteWebGateway>>()
        .ok_or("Local host not ready")?;
    if !gateway.is_running() {
        gateway.ensure_loopback_started().await;
    }
    Ok(gateway.primary_local_info().await)
}

pub fn kivio_primary_local_proof(
    app: AppHandle,
    client: State<'_, PrimaryLocalBootstrap>,
    method: String,
    url: String,
) -> Result<String, String> {
    client.primary_local_proof(&resolve_app_data_dir(&app)?, &method, &url)
}

pub fn kivio_link_host_snapshot(
    gateway: State<'_, Arc<RemoteWebGateway>>,
) -> Result<KivioLinkHostSnapshot, String> {
    Ok(gateway.kivio_link().connector().snapshot())
}

pub async fn kivio_link_host_update(
    app: AppHandle,
    gateway: State<'_, Arc<RemoteWebGateway>>,
    config: KivioLinkHostUpdateInput,
) -> Result<KivioLinkHostSnapshot, String> {
    // Ensure local router and companion LAN TLS listener are bound BEFORE `update_host_config`
    // generates its initial signed `LinkProof` descriptor.
    let should_ensure_server = config.enabled == Some(true)
        || (config.enabled.is_none()
            && (config.cloud_token.is_some() || config.for_email.is_some()));
    if should_ensure_server {
        gateway.ensure_for_kivio_link().await;
    }
    let res = gateway
        .kivio_link()
        .connector()
        .update_host_config(config)
        .await;
    if res.is_err() || matches!(&res, Ok(s) if !s.enabled) {
        gateway.stop_hidden_loopback_if_idle().await;
    } else {
        gateway.reconcile_kivio_link_listeners().await;
    }
    let snap = res?;
    emit_kivio_link_snapshot(&app, &snap);
    Ok(snap)
}

pub fn kivio_link_approve_device(
    app: AppHandle,
    gateway: State<'_, Arc<RemoteWebGateway>>,
    thumbprint_or_code: String,
) -> Result<KivioLinkHostSnapshot, String> {
    let _ = gateway
        .kivio_link()
        .auth()
        .approve_connect_device(&thumbprint_or_code)?;
    let snap = gateway.kivio_link().connector().snapshot();
    emit_kivio_link_snapshot(&app, &snap);
    Ok(snap)
}

pub fn kivio_link_revoke_device(
    app: AppHandle,
    gateway: State<'_, Arc<RemoteWebGateway>>,
    thumbprint: String,
) -> Result<KivioLinkHostSnapshot, String> {
    let revoked_sessions = gateway
        .kivio_link()
        .auth()
        .revoke_connect_device(&thumbprint)?;
    for sid in revoked_sessions {
        gateway.disconnect_ws_session(sid, "device_revoked");
    }
    let snap = gateway.kivio_link().connector().snapshot();
    emit_kivio_link_snapshot(&app, &snap);
    gateway.emit_snapshot();
    Ok(snap)
}

pub async fn kivio_ssh_environments_list(
    client: State<'_, super::ClientTunnels>,
) -> Result<Vec<DesktopSshEnvironmentConnection>, String> {
    Ok(client.ssh().list().await)
}

pub async fn kivio_ssh_environment_connect(
    client: State<'_, super::ClientTunnels>,
    target: DesktopSshEnvironmentTarget,
) -> Result<DesktopSshEnvironmentConnection, String> {
    client.ssh().connect(target).await
}

pub async fn kivio_ssh_environment_disconnect(
    client: State<'_, super::ClientTunnels>,
    connection_id: String,
) -> Result<bool, String> {
    Ok(client.ssh().disconnect(&connection_id).await)
}

pub fn kivio_preview_tunnels_list(
    client: State<'_, super::ClientTunnels>,
) -> Result<Vec<PreviewTunnelInfo>, String> {
    Ok(client.preview().list())
}

#[allow(clippy::too_many_arguments)]
pub async fn kivio_preview_tunnel_open(
    client: State<'_, super::ClientTunnels>,
    environment_id: String,
    remote_port: Option<u16>,
    local_port: Option<u16>,
    mode: Option<String>,
    preview_ws_url: Option<String>,
    bearer_token: Option<String>,
    dpop_token: Option<String>,
) -> Result<PreviewTunnelInfo, String> {
    let ws_url = match preview_ws_url.filter(|u| !u.trim().is_empty()) {
        Some(url) => url,
        None => {
            // Try matching an active Desktop SSH tunnel for `environment_id`!
            let ssh_list = client.ssh().list().await;
            if let Some(ssh_conn) = ssh_list
                .into_iter()
                .find(|c| c.environment_id == environment_id)
            {
                format!(
                    "{}/api/v1/preview/tunnel",
                    ssh_conn.ws_base_url.trim_end_matches('/')
                )
            } else {
                return Err(
                    "previewWsUrl is required for non-SSH remote environment preview tunnel".into(),
                );
            }
        }
    };
    let dial = RemotePreviewDialConfig {
        preview_ws_url: ws_url,
        bearer_token,
        dpop_token,
        cookie: None,
    };
    let use_socks5 = mode.as_deref() == Some("socks5") || remote_port.is_none();
    if use_socks5 {
        client
            .preview()
            .open_socks5_tunnel(environment_id, local_port, dial)
            .await
    } else {
        client
            .preview()
            .open_port_forward(
                environment_id,
                remote_port.unwrap_or(3000),
                local_port,
                dial,
            )
            .await
    }
}

pub async fn kivio_preview_tunnel_close(
    client: State<'_, super::ClientTunnels>,
    tunnel_id: String,
) -> Result<bool, String> {
    Ok(client.preview().close(&tunnel_id).await)
}

pub async fn kivio_pinned_tls_connect(
    client: State<'_, super::ClientTunnels>,
    remote_http_base_url: String,
    tls_fingerprint: String,
) -> Result<DesktopPinnedTlsProxyInfo, String> {
    client
        .pinned_tls()
        .connect(&remote_http_base_url, &tls_fingerprint)
        .await
}

pub async fn kivio_pinned_tls_disconnect(
    client: State<'_, super::ClientTunnels>,
    proxy_id: String,
) -> Result<bool, String> {
    Ok(client.pinned_tls().disconnect(&proxy_id).await)
}

pub fn host_resources_snapshot() -> HostResourcesSnapshot {
    sample_host_resources()
}

pub async fn kivio_tailscale_status(
    gateway: State<'_, Arc<RemoteWebGateway>>,
) -> Result<TailscaleStatusInfo, String> {
    let port = gateway.active_or_configured_port();
    let env_id = gateway
        .kivio_link()
        .descriptor_service()
        .environment_id()
        .to_owned();
    Ok(inspect_tailscale_status(Some(port), Some(&env_id)).await)
}

pub async fn kivio_tailscale_serve_set(
    _app: AppHandle,
    gateway: State<'_, Arc<RemoteWebGateway>>,
    enabled: bool,
) -> Result<TailscaleStatusInfo, String> {
    let port = if enabled {
        gateway.ensure_stable_port_for_tailscale().await?
    } else {
        gateway.active_or_configured_port()
    };
    let env_id = gateway
        .kivio_link()
        .descriptor_service()
        .environment_id()
        .to_owned();
    let status = set_tailscale_serve(port, enabled, Some(&env_id)).await?;
    gateway
        .kivio_link()
        .descriptor_service()
        .invalidate_tailscale_cache();
    gateway.emit_snapshot();
    Ok(status)
}

pub async fn kivio_discover_nearby_devices(
    gateway: State<'_, Arc<RemoteWebGateway>>,
) -> Result<Vec<DiscoveredDevice>, String> {
    let local_env_id = gateway
        .kivio_link()
        .descriptor_service()
        .environment_id()
        .to_owned();
    Ok(discover_nearby_devices(Some(&local_env_id), DEFAULT_DISCOVERY_TIMEOUT).await)
}

pub fn remote_sign_asset_url(
    app: AppHandle,
    gateway: State<'_, Arc<RemoteWebGateway>>,
    path: String,
    download: Option<bool>,
) -> Result<SignedAssetUrlResult, String> {
    let workspace_roots: Vec<PathBuf> = crate::chat::storage::get_projects(&app)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|p| p.root_path)
        .filter(|p| !p.trim().is_empty())
        .map(PathBuf::from)
        .collect();
    gateway.kivio_link().sign_asset_url(
        &path,
        &workspace_roots,
        download.unwrap_or(false),
        Utc::now().timestamp_millis(),
    )
}
