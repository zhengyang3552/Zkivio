use std::sync::Arc;

use crate::host::{AppHandle, Manager, State};
use chrono::Utc;
use uuid::Uuid;

use super::types::{RemoteWebConfig, RemoteWebPairingInfo, RemoteWebSnapshot};
use super::RemoteWebGateway;

pub(crate) fn remote_web_snapshot(
    gateway: State<'_, Arc<RemoteWebGateway>>,
) -> Result<RemoteWebSnapshot, String> {
    Ok(gateway.snapshot(Utc::now()))
}

pub(crate) async fn remote_web_update_config(
    _app: AppHandle,
    gateway: State<'_, Arc<RemoteWebGateway>>,
    config: RemoteWebConfig,
) -> Result<RemoteWebSnapshot, String> {
    gateway
        .apply_config(config)
        .await
        .map_err(|error| error.to_string())
}

pub(crate) fn remote_web_create_pairing(
    gateway: State<'_, Arc<RemoteWebGateway>>,
    preferred_base_url: Option<String>,
    bind_to_session_key: Option<bool>,
    bound_thumbprint: Option<String>,
) -> Result<RemoteWebPairingInfo, String> {
    let bind = if bound_thumbprint.is_some() {
        bound_thumbprint
    } else if bind_to_session_key == Some(true) {
        Some(gateway.resolve_single_dpop_thumbprint()?)
    } else {
        None
    };
    gateway.create_pairing_with_binding(preferred_base_url.as_deref(), bind)
}

pub(crate) fn remote_web_copy_master_token(app: AppHandle) -> Result<(), String> {
    let token = if let Some(gateway) = app.try_state::<Arc<RemoteWebGateway>>() {
        gateway.reveal_master_token()
    } else if app
        .try_state::<crate::kivio_link::ownership::PrimaryLocalBootstrap>()
        .is_some()
    {
        let root = app
            .path()
            .app_data_dir()
            .map_err(|error| error.to_string())?;
        super::auth::AuthStore::read_master_token(&root.join("remote_web"))
            .map_err(|error| error.to_string())?
    } else {
        return Err("Local host unavailable".into());
    };
    crate::host::write_clipboard_text(token)
}

pub(crate) fn remote_web_revoke_session(
    _app: AppHandle,
    gateway: State<'_, Arc<RemoteWebGateway>>,
    session_id: Uuid,
) -> Result<RemoteWebSnapshot, String> {
    gateway
        .revoke_session(session_id)
        .map_err(|error| error.to_string())?;
    Ok(gateway.publish_snapshot())
}

pub(crate) fn remote_web_reset_master_token(
    _app: AppHandle,
    gateway: State<'_, Arc<RemoteWebGateway>>,
) -> Result<RemoteWebSnapshot, String> {
    gateway
        .reset_master_token()
        .map_err(|error| error.to_string())?;
    Ok(gateway.publish_snapshot())
}
