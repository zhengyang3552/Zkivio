//! Official model data lifecycle. Downloaded data never shares the user's overlay file.
use std::{sync::Arc, time::Duration};

use crate::host::Emitter;

pub(crate) use kivio_host_core::model_database::Snapshot;
use kivio_host_core::model_database::{install_in_dir, MAX_BYTES};

const URL: &str = "https://raw.githubusercontent.com/ZMGID/kivio-models/main/v1/modelDatabase.json";

pub(crate) fn snapshot() -> Arc<Snapshot> {
    kivio_host_core::model_database::snapshot()
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub(crate) fn get_model_database() -> Snapshot {
    (*snapshot()).clone()
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub(crate) async fn update_model_database(app: crate::host::AppHandle) -> Result<Snapshot, String> {
    static UPDATE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _guard = UPDATE
        .try_lock()
        .map_err(|_| "A model database update is already running")?;
    let client = crate::network_proxy::client_builder()
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|e| e.to_string())?;
    let mut response = client
        .get(URL)
        .header("Cache-Control", "no-cache")
        .send()
        .await
        .map_err(|e| format!("Download model database: {e}"))?
        .error_for_status()
        .map_err(|e| e.to_string())?;
    if response
        .content_length()
        .is_some_and(|len| len > MAX_BYTES as u64)
    {
        return Err("Model database is too large".into());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|e| e.to_string())? {
        if bytes.len() + chunk.len() > MAX_BYTES {
            return Err("Model database is too large".into());
        }
        bytes.extend_from_slice(&chunk);
    }
    let text = String::from_utf8(bytes).map_err(|_| "Model database is not UTF-8")?;
    let dir = crate::app_data::app_data_dir().ok_or("Application data directory is unavailable")?;
    let result = crate::host::async_runtime::spawn_blocking(move || install_in_dir(&text, &dir))
        .await
        .map_err(|e| e.to_string())??;
    // Readers observe the committed snapshot. An IPC response also refreshes the initiating window.
    if let Err(error) = app.emit("model-database-changed", &*result) {
        eprintln!("[model_database] notification: {error}");
    }
    Ok((*result).clone())
}
