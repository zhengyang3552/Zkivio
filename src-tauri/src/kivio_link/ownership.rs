//! Desktop/daemon discovery and local proof issuance.
use std::path::Path;
use std::time::Duration;

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use rand::{rngs::OsRng, RngCore};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use super::environment::ExecutionEnvironmentDescriptor;
use super::storage::{
    ensure_private_dir, kivio_link_dir, read_environment_id, read_private_json, write_private_json,
};
pub use kivio_host_core::ownership::*;

pub const LOCAL_ADMIN_TOKEN_JSON_FILE: &str = "local_admin_token.json";

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct StoredLocalAdminToken {
    token: String,
    created_at: i64,
}

#[derive(Clone, Debug, Deserialize, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(rename_all = "camelCase")]
pub struct PrimaryLocalBootstrap {
    pub environment_id: String,
    pub label: String,
    pub http_base_url: String,
    pub ws_base_url: String,
    pub reused_daemon: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub descriptor: Option<ExecutionEnvironmentDescriptor>,
}

impl PrimaryLocalBootstrap {
    /// Only available through the local desktop IPC. The frontend cannot select
    /// a signing host or use this command to retrieve the daemon's admin token.
    pub(crate) fn primary_local_proof(
        &self,
        app_data_dir: &Path,
        method: &str,
        url: &str,
    ) -> Result<String, String> {
        if !self.reused_daemon {
            return Err("No local daemon selected".into());
        }
        let runtime = read_persisted_server_runtime(app_data_dir)?
            .ok_or("Local daemon is no longer running")?;
        let host = format!("http://127.0.0.1:{}", runtime.port);
        if self.environment_id != runtime.environment_id
            || runtime.version != env!("CARGO_PKG_VERSION")
            || self.http_base_url != host
            || runtime.owner_id.is_empty()
        {
            return Err("Local daemon changed. Reconnect before continuing.".into());
        }
        let path = url.strip_prefix(&host).ok_or("Local daemon URL mismatch")?;
        if !matches!(
            (method, path),
            ("POST", "/api/v1/auth/ws-ticket" | "/api/v1/rpc")
                | ("GET", "/api/v1/shell" | "/api/v1/host-resources")
        ) {
            return Err("Unsupported local daemon operation".into());
        }
        let token = read_local_admin_token(app_data_dir)
            .filter(|token| token.len() >= 32)
            .ok_or("Local daemon authentication unavailable")?;
        Ok(crate::kivio_link::auth::sign_local_request(
            &token,
            &runtime.owner_id,
            method,
            url,
            chrono::Utc::now().timestamp_millis(),
        ))
    }
}

pub fn load_or_init_local_admin_token(app_data_dir: &Path) -> Result<String, String> {
    let dir = kivio_link_dir(app_data_dir);
    ensure_private_dir(&dir)?;
    let path = dir.join(LOCAL_ADMIN_TOKEN_JSON_FILE);
    if let Some(stored) = read_private_json::<StoredLocalAdminToken>(&path, "local_admin_token")? {
        if stored.token.len() >= 32 {
            return Ok(stored.token);
        }
    }
    let mut raw = [0u8; 32];
    OsRng.fill_bytes(&mut raw);
    let token = format!("kva_{}", URL_SAFE_NO_PAD.encode(raw));
    write_private_json(
        &path,
        &StoredLocalAdminToken {
            token: token.clone(),
            created_at: chrono::Utc::now().timestamp_millis(),
        },
        "local_admin_token",
    )?;
    Ok(token)
}

pub fn read_local_admin_token(app_data_dir: &Path) -> Option<String> {
    let path = kivio_link_dir(app_data_dir).join(LOCAL_ADMIN_TOKEN_JSON_FILE);
    read_private_json::<StoredLocalAdminToken>(&path, "local_admin_token")
        .ok()
        .flatten()
        .map(|s| s.token)
}

pub(super) async fn probe_descriptor(
    port: u16,
    expected_env_id: &str,
) -> Option<ExecutionEnvironmentDescriptor> {
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_millis(1500))
        .build()
        .ok()?;
    let url = format!("http://127.0.0.1:{port}/api/v1/descriptor");
    let resp = client.get(&url).send().await.ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let descriptor: ExecutionEnvironmentDescriptor = resp.json().await.ok()?;
    (descriptor.environment_id == expected_env_id).then_some(descriptor)
}

/// Probes an already-running same-version local `kivio up` daemon owning `app_data_dir`
/// so Desktop Kivio can seamlessly reuse it as `PrimaryLocal` instead of crashing or killing jobs.
pub async fn probe_reusable_local_daemon(app_data_dir: &Path) -> Option<PrimaryLocalBootstrap> {
    let runtime = read_persisted_server_runtime(app_data_dir).ok().flatten()?;
    if runtime.version != env!("CARGO_PKG_VERSION") || runtime.port == 0 {
        return None;
    }
    let expected_env_id = read_environment_id(app_data_dir).ok().flatten()?;
    if runtime.environment_id != expected_env_id {
        return None;
    }
    let descriptor = probe_descriptor(runtime.port, &expected_env_id).await?;
    if descriptor.server_version != env!("CARGO_PKG_VERSION") {
        return None;
    }
    // Never reinitialize an active owner's credential or send it to the renderer.
    read_local_admin_token(app_data_dir).filter(|token| token.len() >= 32)?;
    Some(PrimaryLocalBootstrap {
        environment_id: descriptor.environment_id.clone(),
        label: descriptor.label.clone(),
        http_base_url: format!("http://127.0.0.1:{}", runtime.port),
        ws_base_url: format!("ws://127.0.0.1:{}", runtime.port),
        reused_daemon: true,
        descriptor: Some(descriptor),
    })
}
