pub mod auth;
pub mod backend;
pub mod policy;
pub mod push;
pub mod server;
pub mod types;

use std::collections::HashMap;
use std::future::Future;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use kivio_host_core::chat_protocol::{ChatConversationEvent, ChatProtocolEvent, ChatRunEvent};
use parking_lot::Mutex;
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio::sync::{broadcast, watch};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::kivio_link::environment::{save_uptime_slot, SLOT_MILLIS};
use crate::kivio_link::ownership::{HostWritePermit, PrimaryLocalBootstrap, ServerOwnershipGuard};
use crate::kivio_link::shell::{ShellAggregateKind, ShellStateStore};
use crate::kivio_link::KivioLinkEngine;

use self::auth::{AuthError, AuthStore};
use self::backend::RemoteBackend;
use self::types::{RemoteWebBindMode, RemoteWebConfig, RemoteWebPairingInfo, RemoteWebSnapshot};

pub const CHANGED_EVENT: &str = "remote-web-changed";

pub type BoxRpcFuture = Pin<Box<dyn Future<Output = Result<Value, String>> + Send>>;
pub type ExtensionRpcHandler = Arc<dyn Fn(&str, &Value) -> Option<BoxRpcFuture> + Send + Sync>;
pub type RemoteWebSnapshotListener = Arc<dyn Fn(&RemoteWebSnapshot) + Send + Sync>;

/// Owns remote access configuration, credentials, multi-device `KivioLinkEngine`,
/// single-directory ownership lock, and HTTP/WS listener state.
///
/// All fields remain strictly private behind domain methods.
pub struct RemoteWebGateway {
    root: PathBuf,
    app_data_dir: PathBuf,
    auth: Mutex<AuthStore>,
    /// Serializes durable `auth.json` writes so `auth` is never held across `fsync`.
    persist_lock: Mutex<()>,
    config: Mutex<RemoteWebConfig>,
    lifecycle: tokio::sync::Mutex<()>,
    runtime: Mutex<GatewayRuntime>,
    events: broadcast::Sender<Arc<ChatProtocolEvent>>,
    kivio_link: Arc<KivioLinkEngine>,
    ownership: Mutex<Option<(ServerOwnershipGuard, &'static str)>>,
    #[cfg(any(test, feature = "test-support"))]
    isolated_test_mode: bool,
    peer_router: Mutex<Option<axum::Router>>,
    hooks_router: Mutex<Option<axum::Router>>,
    extension_rpc: Mutex<Option<ExtensionRpcHandler>>,
    backend: Mutex<Option<Arc<dyn RemoteBackend>>>,
    snapshot_listener: Mutex<Option<RemoteWebSnapshotListener>>,
}

#[derive(Default)]
struct GatewayRuntime {
    bound_addr: Option<SocketAddr>,
    tls_bound_addr: Option<SocketAddr>,
    tls_preferred_port: Option<u16>,
    last_error: Option<String>,
    listener: Option<RunningListener>,
    tls_listener: Option<RunningTlsListener>,
    active_ws_sessions: HashMap<Uuid, ActiveDevice>,
}

struct RunningListener {
    shutdown: CancellationToken,
    task: tokio::task::JoinHandle<()>,
    _mdns: Option<crate::kivio_link::discovery::LanMdnsAdvertiser>,
}

struct RunningTlsListener {
    handle: axum_server::Handle,
    shutdown: CancellationToken,
    task: tokio::task::JoinHandle<()>,
}

struct ActiveDevice {
    count: usize,
    revoked: watch::Sender<Option<&'static str>>,
}

pub(crate) struct Connection {
    gateway: Arc<RemoteWebGateway>,
    session: Uuid,
    revoked: watch::Receiver<Option<&'static str>>,
}

impl Drop for Connection {
    fn drop(&mut self) {
        {
            let mut runtime = self.gateway.runtime.lock();
            if let Some(device) = runtime.active_ws_sessions.get_mut(&self.session) {
                device.count -= 1;
                if device.count == 0 {
                    runtime.active_ws_sessions.remove(&self.session);
                }
            }
        }
        self.gateway.notify_changed();
    }
}

fn derive_app_data_dir(root: &Path) -> PathBuf {
    if root.file_name().is_some_and(|name| name == "remote_web") {
        if let Some(parent) = root.parent() {
            return parent.to_path_buf();
        }
    }
    root.to_path_buf()
}

impl RemoteWebGateway {
    pub fn load_owned(owner: ServerOwnershipGuard, mode: &'static str) -> Result<Self, AuthError> {
        let shell = ShellStateStore::open(&owner).map_err(AuthError::Storage)?;
        let gateway = Self::load_with_shell(owner.state_dir().join("remote_web"), shell, false)?;
        owner.write_permit().check().map_err(AuthError::Storage)?;
        gateway.set_ownership_guard(owner, mode);
        Ok(gateway)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn load_isolated(root: PathBuf) -> Result<Self, AuthError> {
        let shell = ShellStateStore::open_isolated(&derive_app_data_dir(&root))
            .map_err(AuthError::Storage)?;
        Self::load_with_shell(root, shell, true)
    }

    fn load_with_shell(
        root: PathBuf,
        shell: ShellStateStore,
        isolated_test_mode: bool,
    ) -> Result<Self, AuthError> {
        #[cfg(not(any(test, feature = "test-support")))]
        let _ = isolated_test_mode;
        let app_data_dir = derive_app_data_dir(&root);
        let (auth, config) = AuthStore::load_or_init(&root)?;
        let default_label = {
            let host = auth::hostname();
            let trimmed = host.trim();
            if trimmed.is_empty() || trimmed == "host" {
                "Kivio Host".to_owned()
            } else {
                trimmed.to_owned()
            }
        };
        let kivio_link = KivioLinkEngine::load(app_data_dir.clone(), default_label, shell)
            .map_err(AuthError::Storage)?;
        Ok(Self {
            root,
            app_data_dir,
            auth: Mutex::new(auth),
            persist_lock: Mutex::new(()),
            config: Mutex::new(config),
            lifecycle: tokio::sync::Mutex::default(),
            runtime: Mutex::default(),
            events: broadcast::channel(2048).0,
            kivio_link,
            ownership: Mutex::new(None),
            #[cfg(any(test, feature = "test-support"))]
            isolated_test_mode,
            peer_router: Mutex::new(None),
            hooks_router: Mutex::new(None),
            extension_rpc: Mutex::new(None),
            backend: Mutex::new(None),
            snapshot_listener: Mutex::new(None),
        })
    }

    pub fn app_data_dir(&self) -> &Path {
        &self.app_data_dir
    }

    pub fn kivio_link(&self) -> &Arc<KivioLinkEngine> {
        &self.kivio_link
    }

    pub fn set_backend(&self, backend: Arc<dyn RemoteBackend>) {
        *self.backend.lock() = Some(backend);
    }

    pub fn set_snapshot_listener(&self, listener: RemoteWebSnapshotListener) {
        *self.snapshot_listener.lock() = Some(listener);
    }

    /// Wires `KivioLinkHostConnector`'s cross-account / unlink session revocation hook
    /// and idle hidden-loopback teardown hook via weak references (no Arc cycle).
    pub fn install_connector_session_revoker(self: &Arc<Self>) {
        let weak = Arc::downgrade(self);
        self.kivio_link
            .connector()
            .set_session_revoked_listener(Arc::new(move |session_ids, reason| {
                if let Some(gateway) = weak.upgrade() {
                    for &sid in session_ids {
                        gateway.disconnect_ws_session(sid, reason);
                    }
                    gateway.notify_changed();
                }
            }));
        let weak_idle = Arc::downgrade(self);
        self.kivio_link
            .connector()
            .set_idle_listener_stopper(Arc::new(move || {
                if let Some(gateway) = weak_idle.upgrade() {
                    if let Ok(handle) = tokio::runtime::Handle::try_current() {
                        handle.spawn(async move {
                            gateway.stop_hidden_loopback_if_idle().await;
                        });
                    }
                }
            }));
    }

    // Durable work follows the session that authorized it, even after the
    // controller closes. Never use an open socket as proof of continued access.
    pub fn full_session_active(&self, id: Uuid) -> bool {
        let now = Utc::now();
        if self.auth.lock().session_is_valid(id, now) {
            return true;
        }
        self.kivio_link
            .auth()
            .full_session_is_valid(id, now.timestamp_millis())
    }

    fn set_ownership_guard(&self, guard: ServerOwnershipGuard, mode: &'static str) {
        self.kivio_link.auth().bind_owner(guard.owner_id());
        *self.ownership.lock() = Some((guard, mode));
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn attach_ownership_guard(&self, guard: ServerOwnershipGuard, mode: &'static str) {
        self.set_ownership_guard(guard, mode);
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn take_ownership_guard(&self) -> Option<ServerOwnershipGuard> {
        self.ownership.lock().take().map(|(guard, _)| guard)
    }

    pub(crate) fn check_ownership(&self) -> Result<(), String> {
        let owner = self.ownership.lock();
        match owner.as_ref() {
            Some((guard, _)) => guard.write_permit().check(),
            #[cfg(any(test, feature = "test-support"))]
            None if self.isolated_test_mode => Ok(()),
            None => Err("The host has released its data directory".into()),
        }
    }

    /// Local RPC clients discover this listener through the durable descriptor.
    /// Bind alone cannot make the daemon ready.
    fn publish_bound_runtime(&self, addr: SocketAddr) -> Result<HostWritePermit, String> {
        let owner = self.ownership.lock();
        let (guard, mode) = owner
            .as_ref()
            .ok_or("The host has released its data directory")?;
        guard.publish_runtime(
            &addr.ip().to_string(),
            addr.port(),
            self.kivio_link.descriptor_service().environment_id(),
            mode,
            crate::KIVIO_APP_VERSION,
        )?;
        Ok(guard.write_permit())
    }

    pub fn bound_addr(&self) -> Option<SocketAddr> {
        self.runtime.lock().bound_addr
    }

    pub fn tls_bound_addr(&self) -> Option<SocketAddr> {
        self.runtime.lock().tls_bound_addr
    }

    pub fn lan_cookie_web_allowed(&self) -> bool {
        let cfg = self.config.lock();
        cfg.enabled && cfg.bind_mode == RemoteWebBindMode::Lan
    }

    pub fn is_running(&self) -> bool {
        self.runtime.lock().bound_addr.is_some()
    }

    pub fn should_auto_start(&self) -> bool {
        let config = self.config.lock();
        (config.enabled && config.auto_start) || self.kivio_link.connector().snapshot().enabled
    }

    pub fn set_peer_router(&self, router: axum::Router) {
        *self.peer_router.lock() = Some(router);
    }

    pub fn peer_router(&self) -> Option<axum::Router> {
        self.peer_router.lock().clone()
    }

    pub fn set_hooks_router(&self, router: axum::Router) {
        *self.hooks_router.lock() = Some(router);
    }

    pub fn hooks_router(&self) -> Option<axum::Router> {
        self.hooks_router.lock().clone()
    }

    pub fn set_extension_rpc_handler(&self, handler: ExtensionRpcHandler) {
        *self.extension_rpc.lock() = Some(handler);
    }

    pub fn try_dispatch_extension_rpc(&self, cmd: &str, args: &Value) -> Option<BoxRpcFuture> {
        let handler = self.extension_rpc.lock().clone()?;
        handler(cmd, args)
    }

    pub fn snapshot(&self, now: DateTime<Utc>) -> RemoteWebSnapshot {
        let config = self.config.lock().clone();
        let auth = self.auth.lock();
        let (bound_addr, tls_bound_addr, last_error, active_ws_count, mut sessions) = {
            let runtime = self.runtime.lock();
            (
                runtime.bound_addr,
                runtime.tls_bound_addr,
                runtime.last_error.clone(),
                runtime
                    .active_ws_sessions
                    .values()
                    .map(|device| device.count)
                    .sum(),
                auth.sessions(now, |id| runtime.active_ws_sessions.contains_key(&id)),
            )
        };
        let master_token_masked = auth.master_token_masked();
        drop(auth);

        let dpop_sessions = {
            let runtime = self.runtime.lock();
            self.kivio_link
                .auth()
                .dpop_sessions_snapshot(now.timestamp_millis(), |id| {
                    runtime.active_ws_sessions.contains_key(&id)
                })
        };
        if !dpop_sessions.is_empty() {
            sessions.extend(dpop_sessions);
            sessions.sort_by_key(|s| std::cmp::Reverse(s.last_seen_at));
        }

        let tls_ep =
            tls_bound_addr.map(|addr| (addr.port(), self.kivio_link.lan_tls().fingerprint()));
        let network =
            auth::detect_network_info_with_tls(&config, bound_addr.map(|addr| addr.port()), tls_ep);
        RemoteWebSnapshot {
            config,
            running: bound_addr.is_some(),
            bound_addr: bound_addr.map(|addr| addr.to_string()),
            last_error,
            active_ws_count,
            master_token_masked,
            sessions,
            network,
        }
    }

    pub fn emit_snapshot(&self) {
        let _ = self.publish_snapshot();
    }

    pub fn publish_snapshot(&self) -> RemoteWebSnapshot {
        let snapshot = self.snapshot(Utc::now());
        let listener = self.snapshot_listener.lock().clone();
        if let Some(listener) = listener {
            listener(&snapshot);
        }
        snapshot
    }

    pub(crate) fn notify_changed(&self) {
        let _ = self.publish_snapshot();
    }

    pub async fn primary_local_info(&self) -> PrimaryLocalBootstrap {
        let bound = self.runtime.lock().bound_addr;
        let descriptor = self.kivio_link.descriptor_service().descriptor(bound).await;
        let port = bound.map_or(self.config.lock().port, |addr| addr.port());
        PrimaryLocalBootstrap {
            environment_id: descriptor.environment_id.clone(),
            label: descriptor.label.clone(),
            http_base_url: format!("http://127.0.0.1:{port}"),
            ws_base_url: format!("ws://127.0.0.1:{port}"),
            reused_daemon: false,
            descriptor: Some(descriptor),
        }
    }

    /// Returns the currently bound port if listening, or the configured stable port otherwise.
    pub fn active_or_configured_port(&self) -> u16 {
        self.runtime
            .lock()
            .bound_addr
            .map(|a| a.port())
            .filter(|p| *p != 0)
            .unwrap_or_else(|| self.config.lock().port)
    }

    /// Ensures the gateway is actively listening on its configured stable port (default 3773)
    /// so `tailscale serve --bg http://127.0.0.1:<port>` stays valid across restarts.
    pub async fn ensure_stable_port_for_tailscale(self: &Arc<Self>) -> Result<u16, String> {
        let mut cfg = self.config.lock().clone();
        if cfg.port == 0 {
            cfg.port = 3773;
        }
        let current_bound = self.runtime.lock().bound_addr;
        let already_stable =
            cfg.enabled && current_bound.is_some_and(|addr| addr.port() == cfg.port);
        if !already_stable {
            cfg.enabled = true;
            cfg.auto_start = true;
            self.apply_config(cfg.clone())
                .await
                .map_err(|e| e.to_string())?;
        }
        let bound = self.runtime.lock().bound_addr.ok_or_else(|| {
            self.runtime
                .lock()
                .last_error
                .clone()
                .unwrap_or_else(|| "Failed to start local Remote Web listener".to_owned())
        })?;
        Ok(bound.port())
    }

    /// Starts an internal loopback HTTP/WS listener on demand (e.g. when Desktop enables
    /// `Kivio Link` or requests `PrimaryLocal` info) without changing LAN exposure or
    /// clobbering a saved configured port.
    pub async fn ensure_loopback_started(self: &Arc<Self>) {
        let _guard = self.lifecycle.lock().await;
        if self.runtime.lock().bound_addr.is_some() {
            let stored = self.config.lock().clone();
            let kl_enabled = self.kivio_link.connector().snapshot().enabled;
            self.reconcile_tls_listener(&stored, kl_enabled).await;
            return;
        }
        let stored = self.config.lock().clone();
        if stored.enabled {
            self.reconcile_listener_inner(&stored, None).await;
        } else {
            let hidden = RemoteWebConfig {
                enabled: true,
                bind_mode: RemoteWebBindMode::Loopback,
                port: 0,
                ..stored
            };
            self.reconcile_listener_inner(&hidden, None).await;
        }
    }

    /// Ensures BOTH the local HTTP/WS listener and the companion LAN Pinned-TLS listener
    /// are bound BEFORE `KivioLinkHostConnector::update_host_config` generates its initial
    /// `LinkProof` descriptor.
    pub async fn ensure_for_kivio_link(self: &Arc<Self>) {
        let _guard = self.lifecycle.lock().await;
        let stored = self.config.lock().clone();
        self.reconcile_listener_inner(&stored, Some(true)).await;
    }

    /// Reconciles both HTTP and companion LAN TLS listeners against current config and
    /// `KivioLinkHostConnector` enabled state.
    pub async fn reconcile_kivio_link_listeners(self: &Arc<Self>) {
        let _guard = self.lifecycle.lock().await;
        let config = self.config.lock().clone();
        self.reconcile_listener_inner(&config, None).await;
        self.notify_changed();
    }

    /// Stops the hidden loopback listener if both Remote Web and Kivio Link are disabled,
    /// and reconciles the companion LAN TLS listener.
    pub async fn stop_hidden_loopback_if_idle(self: &Arc<Self>) {
        let _guard = self.lifecycle.lock().await;
        let config = self.config.lock().clone();
        let kl_enabled = self.kivio_link.connector().snapshot().enabled;
        if !config.enabled && !kl_enabled {
            self.reconcile_listener_inner(&config, Some(false)).await;
            self.notify_changed();
        } else {
            self.reconcile_tls_listener(&config, kl_enabled).await;
            self.notify_changed();
        }
    }

    /// Starts the gateway explicitly with `config` (used by headless `kivio up`).
    pub async fn start_with_override_config(
        self: &Arc<Self>,
        config: RemoteWebConfig,
    ) -> Result<SocketAddr, String> {
        let _guard = self.lifecycle.lock().await;
        *self.config.lock() = config.clone();
        self.reconcile_listener(&config).await;
        let runtime = self.runtime.lock();
        if let Some(addr) = runtime.bound_addr {
            Ok(addr)
        } else {
            Err(runtime
                .last_error
                .clone()
                .unwrap_or_else(|| "Failed to bind Remote Web listener".into()))
        }
    }

    pub async fn start(self: &Arc<Self>) {
        let _guard = self.lifecycle.lock().await;
        let config = self.config.lock().clone();
        if (config.enabled && config.auto_start) || self.kivio_link.connector().snapshot().enabled {
            self.reconcile_listener(&config).await;
            self.notify_changed();
        }
    }

    pub async fn apply_config(
        self: &Arc<Self>,
        config: RemoteWebConfig,
    ) -> Result<RemoteWebSnapshot, AuthError> {
        let _guard = self.lifecycle.lock().await;
        let root = self.root.clone();
        let config = tokio::task::spawn_blocking(move || auth::save_config(&root, config))
            .await
            .map_err(|error| AuthError::Storage(format!("Save Remote Web config: {error}")))??;
        *self.config.lock() = config.clone();
        self.reconcile_listener(&config).await;
        Ok(self.publish_snapshot())
    }

    async fn reconcile_listener(self: &Arc<Self>, config: &RemoteWebConfig) {
        self.reconcile_listener_inner(config, None).await;
    }

    async fn reconcile_listener_inner(
        self: &Arc<Self>,
        config: &RemoteWebConfig,
        kivio_link_enabled_override: Option<bool>,
    ) {
        let kivio_link_enabled = kivio_link_enabled_override
            .unwrap_or_else(|| self.kivio_link.connector().snapshot().enabled);

        // Reconcile the companion LAN Pinned-TLS listener first so mDNS & initial descriptors
        // immediately see the active TLS port and fingerprint.
        self.reconcile_tls_listener(config, kivio_link_enabled)
            .await;

        let desired = if config.enabled {
            Some(SocketAddr::from((config.bind_mode.address(), config.port)))
        } else if kivio_link_enabled {
            Some(SocketAddr::from((RemoteWebBindMode::Loopback.address(), 0)))
        } else {
            None
        };

        let current_bound = self.runtime.lock().bound_addr;
        match (desired, current_bound) {
            (Some(target), Some(bound))
                if config.enabled && target.port() != 0 && bound == target =>
            {
                return;
            }
            (Some(_), Some(bound))
                if !config.enabled
                    && bound.ip().is_loopback()
                    && (config.port == 0 || bound.port() != config.port) =>
            {
                return;
            }
            _ => {}
        }

        self.stop_http_listener().await;
        self.runtime.lock().last_error = None;
        let Some(addr) = desired else {
            return;
        };

        let Some(backend) = self.backend.lock().clone() else {
            self.runtime.lock().last_error =
                Some("Remote Web host backend not attached".to_owned());
            return;
        };
        let static_root = backend.debug_dist_dir();

        let result = async {
            let listener = TcpListener::bind(addr).await?;
            let bound_addr = listener.local_addr()?;
            let permit = self
                .publish_bound_runtime(bound_addr)
                .map_err(std::io::Error::other)?;
            let shutdown = CancellationToken::new();

            // Periodically record 5-minute uptime slots while the server is active.
            let uptime_dir = self.app_data_dir.clone();
            let uptime_cancel = shutdown.clone();
            tokio::spawn(async move {
                let mut ticker = tokio::time::interval(Duration::from_millis(SLOT_MILLIS as u64));
                loop {
                    tokio::select! {
                        _ = uptime_cancel.cancelled() => break,
                        _ = ticker.tick() => {
                            let dir = uptime_dir.clone();
                            let permit = permit.clone();
                            let _ = tokio::task::spawn_blocking(move || {
                                if permit.check().is_ok() {
                                    let _ = save_uptime_slot(&dir, Utc::now().timestamp_millis());
                                }
                            }).await;
                        }
                    }
                }
            });

            // Build the Axum router and attach it synchronously to KivioLinkHostConnector BEFORE
            // spawning the listener task so `local_router` and `local_bound_addr` are populated
            // the instant `ensure_loopback_started()` or `start_with_override_config()` returns.
            let prepared = server::prepare_server(
                Arc::clone(self),
                backend,
                static_root,
                Some(bound_addr),
                shutdown.clone(),
            );
            let task = tokio::spawn(server::serve_prepared(listener, prepared, shutdown.clone()));
            let mdns = if !bound_addr.ip().is_loopback() {
                let desc = self.kivio_link.descriptor_service();
                let env_id = desc.environment_id().to_owned();
                let label = self
                    .kivio_link
                    .connector()
                    .configured_label()
                    .unwrap_or_else(|| desc.default_label().to_owned());
                let platform = desc.platform().clone();
                let port = bound_addr.port();
                let tailscale_https = tokio::time::timeout(
                    Duration::from_millis(900),
                    desc.tailscale_https_url(port),
                )
                .await
                .ok()
                .flatten();
                let tls_ep = self
                    .runtime
                    .lock()
                    .tls_bound_addr
                    .map(|a| (a.port(), self.kivio_link.lan_tls().fingerprint().to_owned()));
                match crate::kivio_link::discovery::LanMdnsAdvertiser::start(
                    &env_id,
                    &label,
                    port,
                    &platform.os,
                    platform.machine.as_deref(),
                    tailscale_https.as_deref(),
                    tls_ep.as_ref().map(|(p, fp)| (*p, fp.as_str())),
                ) {
                    Ok(advertiser) => Some(advertiser),
                    Err(err) => {
                        eprintln!("Failed to start LAN mDNS advertiser on port {port}: {err}");
                        None
                    }
                }
            } else {
                None
            };
            let mut runtime = self.runtime.lock();
            runtime.bound_addr = Some(bound_addr);
            runtime.listener = Some(RunningListener {
                shutdown,
                task,
                _mdns: mdns,
            });
            Ok::<_, std::io::Error>(())
        }
        .await;
        if let Err(error) = result {
            self.runtime.lock().last_error = Some(format!("Could not listen on {addr}: {error}"));
        }
    }

    async fn reconcile_tls_listener(
        self: &Arc<Self>,
        config: &RemoteWebConfig,
        kivio_link_enabled: bool,
    ) {
        let want_tls =
            kivio_link_enabled || (config.enabled && config.bind_mode == RemoteWebBindMode::Lan);
        if !want_tls {
            self.stop_tls_listener().await;
            return;
        }
        // Derive the preferred TLS port from the persisted config (never from `hidden.port == 0`
        // during `ensure_loopback_started()`) so startup races never pin an ephemeral TLS port.
        let persisted_port = self.config.lock().port;
        let preferred_port = if persisted_port > 0 && persisted_port < u16::MAX {
            persisted_port.saturating_add(1)
        } else {
            0
        };
        let current = {
            let rt = self.runtime.lock();
            (rt.tls_bound_addr, rt.tls_preferred_port)
        };
        if let (Some(_bound), Some(prev_preferred)) = current {
            if prev_preferred == preferred_port {
                return;
            }
            self.stop_tls_listener().await;
        }
        let Some(backend) = self.backend.lock().clone() else {
            return;
        };
        let static_root = backend.debug_dist_dir();

        let std_listener =
            match std::net::TcpListener::bind((std::net::Ipv4Addr::UNSPECIFIED, preferred_port)) {
                Ok(l) => l,
                Err(_) => match std::net::TcpListener::bind((std::net::Ipv4Addr::UNSPECIFIED, 0)) {
                    Ok(l) => l,
                    Err(err) => {
                        eprintln!("Failed to bind companion LAN TLS listener: {err}");
                        return;
                    }
                },
            };
        if let Err(err) = std_listener.set_nonblocking(true) {
            eprintln!("Failed to set LAN TLS listener nonblocking: {err}");
            return;
        }
        let Ok(tls_bound_addr) = std_listener.local_addr() else {
            return;
        };

        let lan_tls = self.kivio_link.lan_tls();
        let rustls_config =
            axum_server::tls_rustls::RustlsConfig::from_config(lan_tls.server_config());
        let handle = axum_server::Handle::new();
        let shutdown = CancellationToken::new();
        let prepared = server::prepare_tls_server(
            Arc::clone(self),
            backend,
            static_root,
            Some(tls_bound_addr),
            shutdown.clone(),
        );
        let task = tokio::spawn(server::serve_prepared_tls(
            std_listener,
            rustls_config,
            handle.clone(),
            prepared,
            shutdown.clone(),
        ));

        self.kivio_link
            .descriptor_service()
            .set_lan_tls_endpoint(Some((
                tls_bound_addr.port(),
                lan_tls.fingerprint().to_owned(),
            )));
        let mut runtime = self.runtime.lock();
        runtime.tls_bound_addr = Some(tls_bound_addr);
        runtime.tls_preferred_port = Some(preferred_port);
        runtime.tls_listener = Some(RunningTlsListener {
            handle,
            shutdown,
            task,
        });
    }

    pub async fn stop(&self) -> Option<ServerOwnershipGuard> {
        let _guard = self.lifecycle.lock().await;
        self.kivio_link.shutdown().await;
        self.stop_listener().await;
        let owner = self.ownership.lock().take().map(|(guard, _)| guard);
        self.notify_changed();
        owner
    }

    async fn stop_listener(&self) {
        self.stop_tls_listener().await;
        self.stop_http_listener().await;
    }

    async fn stop_http_listener(&self) {
        let listener = {
            let mut runtime = self.runtime.lock();
            runtime.bound_addr = None;
            runtime.listener.take()
        };
        self.kivio_link.connector().set_local_bound_addr(None);
        if let Some(RunningListener {
            shutdown,
            mut task,
            _mdns,
        }) = listener
        {
            drop(_mdns);
            shutdown.cancel();
            if tokio::time::timeout(Duration::from_secs(3), &mut task)
                .await
                .is_err()
            {
                task.abort();
                let _ = task.await;
            }
        }
    }

    async fn stop_tls_listener(&self) {
        let tls_listener = {
            let mut runtime = self.runtime.lock();
            runtime.tls_bound_addr = None;
            runtime.tls_preferred_port = None;
            runtime.tls_listener.take()
        };
        self.kivio_link
            .descriptor_service()
            .set_lan_tls_endpoint(None);
        if let Some(RunningTlsListener {
            handle,
            shutdown,
            mut task,
        }) = tls_listener
        {
            shutdown.cancel();
            handle.graceful_shutdown(Some(Duration::from_secs(2)));
            if tokio::time::timeout(Duration::from_secs(3), &mut task)
                .await
                .is_err()
            {
                handle.shutdown();
                task.abort();
                let _ = task.await;
            }
        }
    }

    pub fn observe_protocol(&self, event: &ChatProtocolEvent) {
        self.observe_protocol_with_summary(event, None);
    }

    pub fn observe_protocol_with_summary(
        &self,
        event: &ChatProtocolEvent,
        summary: Option<kivio_host_core::chat_protocol::ChatConversationRunSummary>,
    ) {
        if self.events.receiver_count() > 0 {
            let _ = self.events.send(Arc::new(event.clone()));
        }
        let conv_id = match event {
            ChatProtocolEvent::Run(env) => env.conversation_id.as_str(),
            ChatProtocolEvent::Conversation(env) => env.conversation_id.as_str(),
        };
        if kivio_host_core::shell::is_bot_group_seat_conversation_id(conv_id) {
            return;
        }
        self.kivio_link
            .connector()
            .observe_protocol_for_awareness_with_summary(event, summary);

        // Record sidebar/shell state transitions (skipping per-token stream deltas).
        // Keep `status: "running"` whenever `isRunning: true` so all mobile & desktop
        // consumers see active execution, while exposing `waitKind` separately.
        let now_secs = Utc::now().timestamp();
        match event {
            ChatProtocolEvent::Run(env) => {
                let sibling_still_running = summary.is_some_and(|s| s.is_running);
                let active_wait_kind = summary.and_then(|s| s.wait_kind);
                let (event_type, is_subagent_created, patch_payload) = match &env.event {
                    ChatRunEvent::RunStarted { .. } => (
                        "conversation.run_started",
                        false,
                        json!({
                            "id": env.conversation_id,
                            "conversationId": env.conversation_id,
                            "runId": env.run_id,
                            "isRunning": true,
                            "status": "running",
                            "waitKind": active_wait_kind,
                            "updatedAt": now_secs,
                        }),
                    ),
                    ChatRunEvent::RunCompleted { withdrawn, .. } => {
                        let mut payload = json!({
                            "id": env.conversation_id,
                            "conversationId": env.conversation_id,
                            "runId": env.run_id,
                            "isRunning": sibling_still_running,
                            "status": if sibling_still_running { "running" } else { "idle" },
                            "waitKind": if sibling_still_running { active_wait_kind } else { None },
                        });
                        if *withdrawn != Some(true) {
                            payload["updatedAt"] = json!(now_secs);
                        }
                        ("conversation.run_completed", false, payload)
                    }
                    ChatRunEvent::RunFailed { .. } => (
                        "conversation.run_failed",
                        false,
                        json!({
                            "id": env.conversation_id,
                            "conversationId": env.conversation_id,
                            "runId": env.run_id,
                            "isRunning": sibling_still_running,
                            "status": if sibling_still_running { "running" } else { "idle" },
                            "waitKind": if sibling_still_running { active_wait_kind } else { None },
                            "updatedAt": now_secs,
                        }),
                    ),
                    ChatRunEvent::RunCancelled { .. } => (
                        "conversation.run_cancelled",
                        false,
                        json!({
                            "id": env.conversation_id,
                            "conversationId": env.conversation_id,
                            "runId": env.run_id,
                            "isRunning": sibling_still_running,
                            "status": if sibling_still_running { "running" } else { "idle" },
                            "waitKind": if sibling_still_running { active_wait_kind } else { None },
                            "updatedAt": now_secs,
                        }),
                    ),
                    ChatRunEvent::ToolApprovalRequested { .. } => (
                        "conversation.approval_requested",
                        false,
                        json!({
                            "id": env.conversation_id,
                            "conversationId": env.conversation_id,
                            "isRunning": true,
                            "status": "running",
                            "waitKind": active_wait_kind.or(Some("approval")),
                            "updatedAt": now_secs,
                        }),
                    ),
                    ChatRunEvent::SessionConsentRequested => (
                        "conversation.consent_requested",
                        false,
                        json!({
                            "id": env.conversation_id,
                            "conversationId": env.conversation_id,
                            "isRunning": true,
                            "status": "running",
                            "waitKind": active_wait_kind.or(Some("consent")),
                            "updatedAt": now_secs,
                        }),
                    ),
                    ChatRunEvent::UserPromptRequested { .. } => (
                        "conversation.input_requested",
                        false,
                        json!({
                            "id": env.conversation_id,
                            "conversationId": env.conversation_id,
                            "isRunning": true,
                            "status": "running",
                            "waitKind": active_wait_kind.or(Some("input")),
                            "updatedAt": now_secs,
                        }),
                    ),
                    ChatRunEvent::ToolApprovalWithdrawn { .. }
                    | ChatRunEvent::SessionConsentResolved
                    | ChatRunEvent::UserPromptResolved { .. } => {
                        let is_running = summary.is_none_or(|s| s.is_running);
                        (
                            "conversation.interaction_resolved",
                            false,
                            json!({
                                "id": env.conversation_id,
                                "conversationId": env.conversation_id,
                                "isRunning": is_running,
                                "status": if is_running { "running" } else { "idle" },
                                "waitKind": if is_running { active_wait_kind } else { None },
                                "updatedAt": now_secs,
                            }),
                        )
                    }
                    ChatRunEvent::SubagentUpdated { status, .. } => (
                        "conversation.subagent_updated",
                        status == "started" || status == "running",
                        json!({
                            "id": env.conversation_id,
                            "conversationId": env.conversation_id,
                            "updatedAt": now_secs,
                        }),
                    ),
                    _ => return,
                };
                let _ = self.kivio_link.shell().record_event(
                    ShellAggregateKind::Conversation,
                    &env.conversation_id,
                    event_type,
                    patch_payload,
                    false,
                    is_subagent_created,
                    false,
                );
            }
            ChatProtocolEvent::Conversation(env) => {
                let (event_type, is_subagent_transcript, patch_payload) = match &env.event {
                    ChatConversationEvent::TitleUpdated { title } => (
                        "conversation.title_updated",
                        false,
                        json!({
                            "id": env.conversation_id,
                            "conversationId": env.conversation_id,
                            "title": title,
                            "revision": env.revision,
                            "updatedAt": now_secs,
                        }),
                    ),
                    ChatConversationEvent::SubagentActivityAdded => (
                        "conversation.subagent_activity",
                        true,
                        json!({
                            "id": env.conversation_id,
                            "conversationId": env.conversation_id,
                            "revision": env.revision,
                            "updatedAt": now_secs,
                        }),
                    ),
                    ChatConversationEvent::GoalUpdated { .. } => (
                        "conversation.goal_updated",
                        false,
                        json!({
                            "id": env.conversation_id,
                            "conversationId": env.conversation_id,
                            "revision": env.revision,
                            "updatedAt": now_secs,
                        }),
                    ),
                    ChatConversationEvent::PlanUpdated { .. } => (
                        "conversation.plan_updated",
                        false,
                        json!({
                            "id": env.conversation_id,
                            "conversationId": env.conversation_id,
                            "revision": env.revision,
                            "updatedAt": now_secs,
                        }),
                    ),
                    ChatConversationEvent::TodoUpdated { .. } => (
                        "conversation.todo_updated",
                        false,
                        json!({
                            "id": env.conversation_id,
                            "conversationId": env.conversation_id,
                            "revision": env.revision,
                            "updatedAt": now_secs,
                        }),
                    ),
                    _ => return,
                };
                let _ = self.kivio_link.shell().record_event(
                    ShellAggregateKind::Conversation,
                    &env.conversation_id,
                    event_type,
                    patch_payload,
                    is_subagent_transcript,
                    false,
                    false,
                );
            }
        }
    }

    pub fn reveal_master_token(&self) -> String {
        self.auth.lock().reveal_master_token().to_owned()
    }

    pub fn resolve_single_dpop_thumbprint(&self) -> Result<String, String> {
        let now_ms = Utc::now().timestamp_millis();
        let runtime = self.runtime.lock();
        self.kivio_link
            .auth()
            .single_active_thumbprint(now_ms, |id| runtime.active_ws_sessions.contains_key(&id))
    }

    pub fn create_pairing(
        &self,
        preferred_base_url: Option<&str>,
    ) -> Result<RemoteWebPairingInfo, String> {
        self.create_pairing_with_binding(preferred_base_url, None)
    }

    pub fn create_pairing_with_binding(
        &self,
        preferred_base_url: Option<&str>,
        bound_thumbprint: Option<String>,
    ) -> Result<RemoteWebPairingInfo, String> {
        let now = Utc::now();
        let snapshot = self.snapshot(now);
        let base = match preferred_base_url {
            Some(base) => {
                let url =
                    url::Url::parse(base.trim()).map_err(|_| "Invalid Remote Web base URL")?;
                if !matches!(url.scheme(), "http" | "https")
                    || url.host().is_none()
                    || !url.username().is_empty()
                    || url.password().is_some()
                    || url.query().is_some()
                    || url.fragment().is_some()
                {
                    return Err("Use an HTTP or HTTPS URL for the Remote Web base URL".into());
                }
                if url.path() == "/" {
                    url.origin().ascii_serialization()
                } else {
                    format!(
                        "{}{}",
                        url.origin().ascii_serialization(),
                        url.path().trim_end_matches('/')
                    )
                }
            }
            None if snapshot.config.bind_mode == RemoteWebBindMode::Lan => snapshot
                .network
                .lan_tls_urls
                .first()
                .cloned()
                .or_else(|| snapshot.network.lan_urls.first().cloned())
                .unwrap_or_else(|| snapshot.network.local_url.clone()),
            None => snapshot.network.local_url.clone(),
        };

        let normalized_base = base.trim_end_matches('/');
        let tls_fp_for_qr = snapshot.network.tls_fingerprint.as_deref().filter(|_| {
            snapshot.network.lan_tls_urls.iter().any(|u| {
                u.trim_end_matches('/')
                    .eq_ignore_ascii_case(normalized_base)
            })
        });

        if let Some(bound) = bound_thumbprint {
            let issued = self.kivio_link.auth().issue_pairing_credential_with_fp(
                &base,
                Some(bound),
                None,
                tls_fp_for_qr,
                now,
            )?;
            return Ok(RemoteWebPairingInfo {
                code: issued.code,
                expires_at: issued.expires_at,
                pairing_url: issued.pairing_url,
                qr_svg: issued.qr_svg,
                bound_thumbprint: issued.bound_thumbprint,
            });
        }

        self.auth
            .lock()
            .create_pairing_with_fp(&base, tls_fp_for_qr, now)
            .map_err(|error| error.to_string())
    }

    pub(crate) fn consume_legacy_pairing_or_master(
        &self,
        credential: &str,
        now: DateTime<Utc>,
    ) -> bool {
        self.auth.lock().consume_pairing_or_master(credential, now)
    }

    pub fn disconnect_ws_session(&self, session: Uuid, reason: &'static str) {
        if let Some(device) = self.runtime.lock().active_ws_sessions.get(&session) {
            device.revoked.send_replace(Some(reason));
        }
    }

    pub(crate) fn verify_session_cookie(&self, raw_token: &str, ip: IpAddr) -> Option<Uuid> {
        let now = Utc::now();
        let (session_id, should_flush) = self
            .auth
            .lock()
            .verify_session_cookie_in_memory(raw_token, ip, now);
        if should_flush {
            if let Some(_io) = self.persist_lock.try_lock() {
                let snapshot = self.auth.lock().stored_snapshot();
                let _ = auth::persist_auth(&self.root, &snapshot);
            }
        }
        session_id
    }

    pub(crate) fn login(
        &self,
        credential: &str,
        label: &str,
        ip: IpAddr,
    ) -> Result<String, AuthError> {
        let _io = self.persist_lock.lock();
        let now = Utc::now();
        let prepared = self.auth.lock().prepare_login(credential, label, ip, now)?;
        auth::persist_auth(&self.root, &prepared.candidate)?;
        let mut auth = self.auth.lock();
        let (_, token) = auth.commit_login(prepared);
        // Login can also evict an older device at the session limit.
        let now_ms = now.timestamp_millis();
        self.reconcile_or_expire_ws_sessions(&auth, now, now_ms, "session_expired");
        Ok(token)
    }

    fn reconcile_or_expire_ws_sessions(
        &self,
        cookie_auth: &AuthStore,
        now: DateTime<Utc>,
        now_ms: i64,
        expired_reason: &'static str,
    ) {
        let mut runtime = self.runtime.lock();
        let ids: Vec<Uuid> = runtime.active_ws_sessions.keys().copied().collect();
        for id in ids {
            if cookie_auth.session_is_valid(id, now) {
                continue;
            }
            match self
                .kivio_link
                .auth()
                .find_live_successor_session(id, now_ms)
            {
                Some(successor) if successor == id => {}
                Some(successor) => {
                    if let Some(old) = runtime.active_ws_sessions.remove(&id) {
                        let target =
                            runtime
                                .active_ws_sessions
                                .entry(successor)
                                .or_insert_with(|| ActiveDevice {
                                    count: 0,
                                    revoked: old.revoked.clone(),
                                });
                        target.count += old.count;
                    }
                }
                None => {
                    if let Some(device) = runtime.active_ws_sessions.get(&id) {
                        device.revoked.send_replace(Some(expired_reason));
                    }
                }
            }
        }
    }

    pub fn revoke_session(&self, session: Uuid) -> Result<(), AuthError> {
        let _ = self
            .kivio_link
            .auth()
            .revoke_dpop_session(session)
            .map_err(AuthError::Storage)?;
        let _io = self.persist_lock.lock();
        let candidate = self.auth.lock().prepare_revoke_session(session);
        if let Some(candidate) = candidate {
            auth::persist_auth(&self.root, &candidate)?;
            let mut auth = self.auth.lock();
            auth.commit_revoke_session(session);
        }
        self.disconnect_ws_session(session, "session_revoked");
        Ok(())
    }

    pub fn reset_master_token(&self) -> Result<(), AuthError> {
        let _io = self.persist_lock.lock();
        let candidate = self.auth.lock().prepare_reset_master_token();
        auth::persist_auth(&self.root, &candidate)?;
        let mut auth = self.auth.lock();
        auth.commit_reset_master_token(candidate);
        let now = Utc::now();
        let now_ms = now.timestamp_millis();
        self.reconcile_or_expire_ws_sessions(&auth, now, now_ms, "master_token_reset");
        Ok(())
    }

    pub(crate) fn issue_cookie_ws_ticket(
        &self,
        session: Uuid,
        now: DateTime<Utc>,
    ) -> Option<String> {
        self.auth.lock().issue_ws_ticket(session, now)
    }

    pub(crate) fn consume_cookie_ws_ticket(
        &self,
        ticket: &str,
        now: DateTime<Utc>,
    ) -> Option<Uuid> {
        self.auth.lock().consume_ws_ticket(ticket, now)
    }

    pub(crate) fn subscribe_protocol_events(&self) -> broadcast::Receiver<Arc<ChatProtocolEvent>> {
        self.events.subscribe()
    }

    pub(crate) fn register_connection(self: &Arc<Self>, session: Uuid) -> Option<Connection> {
        let revoked = {
            let now = Utc::now();
            let valid_cookie = self.auth.lock().session_is_valid(session, now);
            let valid_dpop = self
                .kivio_link
                .auth()
                .session_is_valid(session, now.timestamp_millis());
            if !valid_cookie && !valid_dpop {
                return None;
            }
            let mut runtime = self.runtime.lock();
            let device = runtime
                .active_ws_sessions
                .entry(session)
                .or_insert_with(|| ActiveDevice {
                    count: 0,
                    revoked: watch::channel(None).0,
                });
            device.count += 1;
            device.revoked.subscribe()
        };
        self.notify_changed();
        Some(Connection {
            gateway: Arc::clone(self),
            session,
            revoked,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{IpAddr, Ipv4Addr};

    #[test]
    fn listener_requires_a_published_descriptor_and_a_live_owner() {
        use crate::kivio_link::ownership::{
            read_persisted_server_runtime, SERVER_RUNTIME_JSON_FILE,
        };

        let dir = tempfile::tempdir().unwrap();
        let owner = ServerOwnershipGuard::acquire(dir.path()).unwrap();
        let gateway = RemoteWebGateway::load_owned(owner, "headless").unwrap();
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, 3773));
        let path = dir.path().join(SERVER_RUNTIME_JSON_FILE);
        std::fs::create_dir(&path).unwrap();
        assert!(gateway.publish_bound_runtime(addr).is_err());
        std::fs::remove_dir(&path).unwrap();
        let permit = gateway.publish_bound_runtime(addr).unwrap();
        let runtime = read_persisted_server_runtime(dir.path()).unwrap().unwrap();
        assert_eq!(runtime.port, addr.port());
        assert_eq!(runtime.mode, "headless");
        drop(gateway.ownership.lock().take());
        assert!(permit.check().is_err());
        assert!(gateway.publish_bound_runtime(addr).is_err());
        assert!(gateway.check_ownership().is_err());
        assert!(!path.exists());
    }

    #[test]
    fn snapshot_serializes_session_metadata_without_any_credentials() {
        let dir = tempfile::tempdir().unwrap();
        let gateway = RemoteWebGateway::load_isolated(dir.path().to_owned()).unwrap();
        let now = Utc::now();
        let (master, session_id, token) = {
            let mut auth = gateway.auth.lock();
            let master = auth.reveal_master_token().to_owned();
            let (session_id, token) = auth
                .verify_login(&master, "Phone", IpAddr::V4(Ipv4Addr::LOCALHOST), now)
                .unwrap();
            (master, session_id, token)
        };
        let snapshot = gateway.snapshot(now);
        let json = serde_json::to_string(&snapshot).unwrap();
        assert!(!json.contains(&master));
        assert!(!json.contains(&token));
        let fields: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(
            fields["masterTokenMasked"],
            format!("kv_****…{}", &master[master.len() - 4..])
        );
        assert_eq!(fields["sessions"][0]["sessionId"], session_id.to_string());
        assert_eq!(fields["sessions"][0]["deviceLabel"], "Phone");
        assert_eq!(fields["sessions"][0].as_object().unwrap().len(), 7);
        assert_eq!(fields["running"], false);
        assert_eq!(fields["config"]["bindMode"], "loopback");
    }

    #[test]
    fn snapshot_reports_bound_address_and_multiple_connections_per_device() {
        let dir = tempfile::tempdir().unwrap();
        let gateway = RemoteWebGateway::load_isolated(dir.path().to_owned()).unwrap();
        let now = Utc::now();
        let session_id = {
            let mut auth = gateway.auth.lock();
            let master = auth.reveal_master_token().to_owned();
            auth.verify_login(&master, "Laptop", IpAddr::V4(Ipv4Addr::LOCALHOST), now)
                .unwrap()
                .0
        };
        {
            let mut runtime = gateway.runtime.lock();
            runtime.bound_addr = Some("127.0.0.1:4800".parse().unwrap());
            let (revoked, _) = watch::channel(None);
            runtime
                .active_ws_sessions
                .insert(session_id, ActiveDevice { count: 2, revoked });
        }
        let snapshot = gateway.snapshot(now);
        assert!(snapshot.running);
        assert_eq!(snapshot.bound_addr.as_deref(), Some("127.0.0.1:4800"));
        assert_eq!(snapshot.active_ws_count, 2);
        assert!(snapshot.sessions[0].online);
        assert_eq!(snapshot.network.local_url, "http://127.0.0.1:4800");
    }

    struct NoopBackend;

    impl RemoteBackend for NoopBackend {
        fn rpc<'a>(
            &'a self,
            _cmd: String,
            _args: Value,
            _session: &'a crate::kivio_link::auth::AuthenticatedEnvironmentSession,
            _reserved_creation_id: Option<String>,
        ) -> self::backend::BoxFuture<'a, self::backend::ApiResult<self::backend::RpcBody>>
        {
            Box::pin(async { Ok(self::backend::RpcBody::Json("{}".into())) })
        }

        fn listen(
            &self,
            _event: &str,
            _handler: self::backend::EventHandler,
        ) -> self::backend::Unlisten {
            Box::new(|| {})
        }
    }

    #[tokio::test]
    async fn disabling_remote_web_keeps_hidden_loopback_listener_while_kivio_link_is_enabled() {
        use crate::kivio_link::tunnel::KivioLinkHostUpdateInput;

        let dir = tempfile::tempdir().unwrap();
        let owner = ServerOwnershipGuard::acquire(dir.path()).unwrap();
        let gateway = Arc::new(RemoteWebGateway::load_owned(owner, "desktop").unwrap());
        gateway.set_backend(Arc::new(NoopBackend));

        // Enable Kivio Link first, then start Remote Web on loopback port 0.
        gateway
            .kivio_link()
            .connector()
            .update_host_config(KivioLinkHostUpdateInput {
                enabled: Some(true),
                ..Default::default()
            })
            .await
            .unwrap();
        // Pick an available non-privileged port (`save_config` requires >= 1024).
        let probe_port = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        let enabled_snap = gateway
            .apply_config(RemoteWebConfig {
                enabled: true,
                auto_start: true,
                bind_mode: RemoteWebBindMode::Loopback,
                port: probe_port,
                ..Default::default()
            })
            .await
            .unwrap();
        assert!(enabled_snap.running);
        assert_eq!(gateway.bound_addr().unwrap().port(), probe_port);

        // Toggle Remote Web OFF while Kivio Link remains ON: hidden loopback listener must stay live.
        let disabled_rw = gateway
            .apply_config(RemoteWebConfig {
                enabled: false,
                auto_start: false,
                bind_mode: RemoteWebBindMode::Loopback,
                port: probe_port,
                ..Default::default()
            })
            .await
            .unwrap();
        assert!(!disabled_rw.config.enabled);
        assert!(
            disabled_rw.running,
            "hidden loopback listener must stay live while Kivio Link is enabled"
        );
        let bound = gateway.bound_addr().expect("loopback listener bound");
        assert!(bound.ip().is_loopback());
        assert!(
            tokio::net::TcpStream::connect(bound).await.is_ok(),
            "hidden loopback listener must accept TCP connections"
        );

        // Now disable Kivio Link as well: idle hidden loopback listener stops cleanly.
        gateway
            .kivio_link()
            .connector()
            .update_host_config(KivioLinkHostUpdateInput {
                enabled: Some(false),
                ..Default::default()
            })
            .await
            .unwrap();
        gateway.stop_hidden_loopback_if_idle().await;
        assert!(!gateway.is_running());
        assert!(gateway.bound_addr().is_none());
        let _ = gateway.stop().await;
    }

    #[tokio::test]
    async fn ensure_loopback_started_binds_hidden_loopback_without_clobbering_saved_config() {
        let dir = tempfile::tempdir().unwrap();
        let owner = ServerOwnershipGuard::acquire(dir.path()).unwrap();
        let gateway = Arc::new(RemoteWebGateway::load_owned(owner, "desktop").unwrap());
        gateway.set_backend(Arc::new(NoopBackend));

        let saved_port = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        // Saved config is disabled with LAN bind mode + explicit saved_port.
        *gateway.config.lock() = RemoteWebConfig {
            enabled: false,
            auto_start: false,
            bind_mode: RemoteWebBindMode::Lan,
            port: saved_port,
            ..Default::default()
        };

        gateway.ensure_loopback_started().await;
        let bound = gateway.bound_addr().expect("hidden loopback bound");
        assert!(
            bound.ip().is_loopback(),
            "disabled config must bind loopback, never 0.0.0.0 LAN"
        );
        // Saved config in memory remains intact.
        {
            let cfg = gateway.config.lock();
            assert!(!cfg.enabled);
            assert_eq!(cfg.bind_mode, RemoteWebBindMode::Lan);
            assert_eq!(cfg.port, saved_port);
        }

        // Now test enabled=true with saved Loopback port: ensure_loopback_started must preserve port!
        gateway.stop_hidden_loopback_if_idle().await;
        assert!(!gateway.is_running());
        *gateway.config.lock() = RemoteWebConfig {
            enabled: true,
            auto_start: false,
            bind_mode: RemoteWebBindMode::Loopback,
            port: saved_port,
            ..Default::default()
        };
        gateway.ensure_loopback_started().await;
        let bound_enabled = gateway.bound_addr().expect("configured loopback bound");
        assert!(bound_enabled.ip().is_loopback());
        assert_eq!(
            bound_enabled.port(),
            saved_port,
            "ensure_loopback_started must not clobber saved port when enabled"
        );
        let _ = gateway.stop().await;
    }

    #[tokio::test]
    async fn tls_listener_uses_persisted_port_during_ensure_loopback_started_and_rebinds_on_port_change(
    ) {
        use crate::kivio_link::tunnel::KivioLinkHostUpdateInput;

        // Pick adjacent free ports outside the OS sequential ephemeral range (49152..65535)
        // so parallel tests binding `:0` cannot immediately steal `base + 1`.
        let pick_adjacent_pair = |start: u16| {
            for offset in 0..400u16 {
                let base = start.wrapping_add(offset * 2);
                if (20_000..45_000).contains(&base) {
                    if let (Ok(l1), Ok(l2)) = (
                        std::net::TcpListener::bind(("0.0.0.0", base)),
                        std::net::TcpListener::bind(("0.0.0.0", base + 1)),
                    ) {
                        return (base, l1, l2);
                    }
                }
            }
            panic!("could not find adjacent free ports for TLS test");
        };

        let dir = tempfile::tempdir().unwrap();
        let owner = ServerOwnershipGuard::acquire(dir.path()).unwrap();
        let gateway = Arc::new(RemoteWebGateway::load_owned(owner, "desktop").unwrap());
        gateway.set_backend(Arc::new(NoopBackend));

        let seed_base = 31_000 + ((std::process::id() as u16) % 5_000) * 2;
        let (port_a, hold_a1, hold_a2) = pick_adjacent_pair(seed_base);

        // Persist port_a (Remote Web disabled, Kivio Link enabled), then call ensure_loopback_started
        // followed by start() — TLS must bind directly to port_a + 1 (not ephemeral :0).
        *gateway.config.lock() = RemoteWebConfig {
            enabled: false,
            auto_start: false,
            bind_mode: RemoteWebBindMode::Loopback,
            port: port_a,
            ..Default::default()
        };
        gateway
            .kivio_link()
            .connector()
            .update_host_config(KivioLinkHostUpdateInput {
                enabled: Some(true),
                ..Default::default()
            })
            .await
            .unwrap();

        drop((hold_a1, hold_a2));
        gateway.ensure_loopback_started().await;
        assert_eq!(
            gateway.tls_bound_addr().map(|a| a.port()),
            Some(port_a + 1),
            "ensure_loopback_started must derive preferred TLS port from persisted config.port"
        );
        assert_eq!(
            gateway
                .kivio_link()
                .descriptor_service()
                .lan_tls_endpoint()
                .map(|(p, _)| p),
            Some(port_a + 1)
        );

        // Subsequent start() must preserve the stable port_a + 1 TLS binding.
        gateway.start().await;
        assert_eq!(gateway.tls_bound_addr().map(|a| a.port()), Some(port_a + 1));

        let (port_b, hold_b1, hold_b2) = pick_adjacent_pair(port_a + 4);
        drop((hold_b1, hold_b2));

        // Updating RemoteWebConfig.port via apply_config must rebind TLS to port_b + 1
        // and update descriptor_service.lan_tls_endpoint().
        gateway
            .apply_config(RemoteWebConfig {
                enabled: false,
                auto_start: false,
                bind_mode: RemoteWebBindMode::Loopback,
                port: port_b,
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(
            gateway.tls_bound_addr().map(|a| a.port()),
            Some(port_b + 1),
            "changing RemoteWebConfig.port must rebind companion LAN TLS listener"
        );
        assert_eq!(
            gateway
                .kivio_link()
                .descriptor_service()
                .lan_tls_endpoint()
                .map(|(p, _)| p),
            Some(port_b + 1)
        );

        let _ = gateway.stop().await;
    }
}
