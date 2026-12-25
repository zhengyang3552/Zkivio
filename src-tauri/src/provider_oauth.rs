//! Model provider authorization and protected local credential storage.
//!
//! Pure OAuth protocol and atomic private-JSON credential storage live in `kivio-providers`.
//! This thin host module retains desktop-only legacy read-only credential migration
//! (strictly inside this allowlisted file) and exposes `#[tauri::command]` wrappers.

use std::sync::Arc;
#[cfg(feature = "desktop")]
use std::sync::OnceLock;

use kivio_providers::host::LegacyOAuthMigration;
#[cfg(feature = "desktop")]
use serde::{Deserialize, Serialize};

use crate::settings::{ModelProvider, ProviderProxyMode};
use crate::state::AppState;

pub use kivio_providers::provider_oauth::{
    antigravity, apply_headers, discard_imported_credentials, export_credentials, header_pairs,
    import_credentials, inference_client, is_chatgpt, is_codex, validate_provider, Login,
    OAuthConfig, OAuthModelCatalog, PollResult, CHATGPT_BASE, KIMI_BASE,
};

// Only a desktop process owning the data directory may migrate pre-JSON credentials.
// A packaged `kivio up` uses the same binary but must never access the OS credential store.
#[cfg(feature = "desktop")]
static DESKTOP_LEGACY_MIGRATION: OnceLock<()> = OnceLock::new();

#[cfg(feature = "desktop")]
pub(crate) fn enable_desktop_legacy_migration(_desktop: &tauri::AppHandle) {
    let _ = DESKTOP_LEGACY_MIGRATION.set(());
}

#[cfg(feature = "desktop")]
#[derive(Serialize, Deserialize)]
struct CredentialManifest {
    version: String,
    chunks: usize,
}

#[cfg(feature = "desktop")]
fn legacy_entry(id: &str) -> Result<keyring::Entry, String> {
    uuid::Uuid::parse_str(id).map_err(|_| "Invalid OAuth credential reference".to_string())?;
    keyring::Entry::new(crate::app_data::oauth_service(), id)
        .map_err(|_| "System credential store is unavailable".into())
}

#[cfg(feature = "desktop")]
fn legacy_chunk_entry(id: &str, version: &str, index: usize) -> Result<keyring::Entry, String> {
    uuid::Uuid::parse_str(version).map_err(|_| "Invalid credential version".to_string())?;
    keyring::Entry::new(
        crate::app_data::oauth_service(),
        &format!("{id}/{version}/{index}"),
    )
    .map_err(|_| "System credential store is unavailable".into())
}

#[cfg(feature = "desktop")]
fn legacy_manifest(id: &str) -> Result<CredentialManifest, String> {
    let data = legacy_entry(id)?
        .get_secret()
        .map_err(|error| match error {
            keyring::Error::NoEntry => "OAuth session is missing; sign in again".to_string(),
            _ => "Cannot read legacy OAuth credential store".to_string(),
        })?;
    let m: CredentialManifest = serde_json::from_slice(&data)
        .map_err(|_| "Invalid OAuth credential metadata".to_string())?;
    if m.chunks == 0 || m.chunks > 64 {
        return Err("Invalid OAuth credential size".into());
    }
    Ok(m)
}

#[cfg(feature = "desktop")]
fn delete_legacy_chunks(id: &str, m: &CredentialManifest) {
    for i in 0..m.chunks {
        if let Ok(e) = legacy_chunk_entry(id, &m.version, i) {
            let _ = e.delete_credential();
        }
    }
}

pub(crate) fn legacy_oauth_device_id() -> Option<String> {
    #[cfg(feature = "desktop")]
    {
        return DESKTOP_LEGACY_MIGRATION
            .get()
            .and_then(|_| keyring::Entry::new(crate::app_data::oauth_service(), "device-id").ok())
            .and_then(|entry| entry.get_password().ok());
    }
    #[cfg(not(feature = "desktop"))]
    {
        None
    }
}

pub(crate) fn read_legacy_oauth_tokens(id: &str) -> Result<Option<LegacyOAuthMigration>, String> {
    #[cfg(feature = "desktop")]
    {
        if DESKTOP_LEGACY_MIGRATION.get().is_none() {
            return Ok(None);
        }
        let m = legacy_manifest(id)?;
        let mut data = Vec::new();
        for i in 0..m.chunks {
            data.extend(
                legacy_chunk_entry(id, &m.version, i)?
                    .get_secret()
                    .map_err(|_| "OAuth session is incomplete; sign in again")?,
            );
        }
        let id_owned = id.to_owned();
        let cleanup: Box<dyn FnOnce() + Send> = Box::new(move || {
            if legacy_entry(&id_owned)
                .and_then(|entry| {
                    entry
                        .delete_credential()
                        .map_err(|_| "Cannot remove legacy credential".into())
                })
                .is_ok()
            {
                delete_legacy_chunks(&id_owned, &m);
            }
        });
        return Ok(Some((data, cleanup)));
    }
    #[cfg(not(feature = "desktop"))]
    {
        let _ = id;
        Ok(None)
    }
}

pub(crate) fn delete_legacy_oauth_credential(id: &str) -> Result<(), String> {
    #[cfg(feature = "desktop")]
    {
        if DESKTOP_LEGACY_MIGRATION.get().is_some() {
            if let Ok(previous) = legacy_manifest(id) {
                legacy_entry(id)?
                    .delete_credential()
                    .map_err(|_| "Cannot remove legacy OAuth session")?;
                delete_legacy_chunks(id, &previous);
            }
        }
    }
    #[cfg(not(feature = "desktop"))]
    {
        let _ = id;
    }
    Ok(())
}

pub mod account {
    pub use kivio_providers::provider_oauth::account::AccountIdentity;

    #[cfg_attr(feature = "desktop", tauri::command)]
    pub async fn provider_oauth_account(
        _state: crate::host::State<'_, crate::state::AppState>,
        provider: crate::settings::ModelProvider,
    ) -> Result<AccountIdentity, String> {
        kivio_providers::provider_oauth::account::provider_oauth_account(provider).await
    }
}

pub mod chatgpt {
    pub use kivio_providers::provider_oauth::chatgpt::SavedAccount;

    #[cfg_attr(feature = "desktop", tauri::command)]
    pub fn provider_oauth_chatgpt_accounts() -> Result<Vec<SavedAccount>, String> {
        kivio_providers::provider_oauth::chatgpt::provider_oauth_chatgpt_accounts()
    }
}

pub mod usage {
    pub use kivio_providers::provider_oauth::usage::{AccountUsage, Balance, UsageWindow};

    #[cfg_attr(feature = "desktop", tauri::command)]
    pub async fn provider_oauth_usage(
        _state: crate::host::State<'_, crate::state::AppState>,
        provider: crate::settings::ModelProvider,
    ) -> Result<AccountUsage, String> {
        kivio_providers::provider_oauth::usage::provider_oauth_usage(provider).await
    }
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn provider_oauth_start(
    app: crate::host::AppHandle,
    credential_id: Option<String>,
    provider: String,
    proxy_mode: ProviderProxyMode,
) -> Result<Login, String> {
    let open_external: Arc<dyn Fn(String) -> Result<(), String> + Send + Sync> =
        Arc::new(move |url| crate::commands::open_external(app.clone(), url));
    kivio_providers::provider_oauth::provider_oauth_start(
        credential_id,
        provider,
        proxy_mode,
        open_external,
    )
    .await
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn provider_oauth_poll(login_id: String) -> Result<PollResult, String> {
    kivio_providers::provider_oauth::provider_oauth_poll(login_id).await
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn provider_oauth_cancel(login_id: String) {
    kivio_providers::provider_oauth::provider_oauth_cancel(login_id).await
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn provider_oauth_disconnect(
    credential_id: String,
    proxy_mode: ProviderProxyMode,
) -> Result<Option<String>, String> {
    kivio_providers::provider_oauth::provider_oauth_disconnect(credential_id, proxy_mode).await
}

/// Resolve only into an ephemeral clone, after validating the destination. Never save this clone.
pub async fn resolve_provider(
    _state: &AppState,
    provider: &ModelProvider,
) -> Result<ModelProvider, String> {
    kivio_providers::provider_oauth::resolve_provider(provider).await
}

pub async fn models(
    _state: &AppState,
    provider: &ModelProvider,
) -> Result<OAuthModelCatalog, String> {
    kivio_providers::provider_oauth::models(provider).await
}

pub async fn test_connection(
    state: &AppState,
    provider: &ModelProvider,
    model: Option<&str>,
) -> Result<(), String> {
    let client_for = |p: &ModelProvider| state.client_for(p);
    let record_debug = |args: kivio_providers::model::debug::DebugCaptureArgs<'_>| {
        crate::chat::model::record_debug_for(state, args);
    };
    let record_usage = |input: crate::usage::UsageRecordInput<'_>| {
        crate::usage::record_model_call(state, input);
    };
    let ctx = kivio_providers::model::ModelCallContext {
        runtime: state.provider_runtime(),
        client_for: &client_for,
        debug_enabled: state.request_debug_enabled(),
        record_debug: &record_debug,
        record_usage: &record_usage,
    };
    kivio_providers::provider_oauth::test_connection(&ctx, provider, model).await
}
