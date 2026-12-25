//! Thin host adapter bridging `kivio_remote::remote_web::push::PushService` to
//! `AppHandle`, `AppState`, and `chat::inbox`.

use std::path::Path;
use std::sync::Arc;

use kivio_remote::remote_web::push::{PushHost, PushService};
use parking_lot::Mutex;
use rusqlite::Connection;
use serde_json::Value;

use crate::host::{AppHandle, Manager, Runtime};
use crate::kivio_link::ownership::HostWritePermit;
use crate::state::AppState;

use super::RemoteWebGateway;

pub(crate) use kivio_remote::remote_web::push::{enqueue, enqueue_at, init_queue};

const UNAVAILABLE: &str = "Web Push is unavailable on this host";

struct HostPushHost(AppHandle);

impl PushHost for HostPushHost {
    fn notifications_enabled(&self) -> bool {
        self.0
            .try_state::<AppState>()
            .is_some_and(|state| state.settings_read().chat_completion_notifications)
    }

    fn conversation_is_visible(&self, conversation_id: &str) -> Result<bool, ()> {
        crate::chat::inbox::visible_titles(&self.0, &[conversation_id.to_owned()].into())
            .map(|visible| !visible.is_empty())
            .map_err(|_| ())
    }
}

pub(super) fn rpc(
    app: &AppHandle,
    client_id: &str,
    owner: Option<String>,
    cmd: &str,
    args: Value,
) -> Result<Value, String> {
    let service = app.try_state::<Arc<PushService>>().ok_or(UNAVAILABLE)?;
    service.rpc(client_id, owner, cmd, args)
}

pub(crate) fn install(
    app: &AppHandle,
    root: &Path,
    permit: HostWritePermit,
    db: Arc<Mutex<Connection>>,
) -> Result<(), String> {
    let Some(gateway) = app.try_state::<Arc<RemoteWebGateway>>() else {
        return Ok(());
    };
    let (service, client) = PushService::open(
        Arc::clone(gateway.inner()),
        Arc::new(HostPushHost(app.clone())),
        root,
        permit,
    )?;
    if !app.manage(Arc::clone(&service)) {
        return Err(UNAVAILABLE.into());
    }
    crate::host::async_runtime::spawn(service.run_worker(db, client));
    Ok(())
}

pub(crate) fn targets<R: Runtime>(app: &AppHandle<R>) -> Vec<(String, i64)> {
    let Some(service) = app.try_state::<Arc<PushService>>() else {
        return vec![];
    };
    service.targets()
}

pub(crate) fn wake<R: Runtime>(app: &AppHandle<R>) {
    if let Some(service) = app.try_state::<Arc<PushService>>() {
        service.wake();
    }
}
