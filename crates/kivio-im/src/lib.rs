//! Kivio IM Gateway: standalone multi-platform external messaging gateway bound to Kivio Bots.
//!
//! Architecture:
//! - Global channel registry (`im.sqlite`, 1 Bot <-> N Channels, 1 Channel -> 1 Bot).
//! - Protected local JSON secret isolation (`credentials.rs`) + duplicate-account fingerprint protection.
//! - Platform-specific transports behind the shared outbound interface (`adapters`).
//! - Real-time protocol observer (`observe_protocol`) bridging streaming deltas, tool approvals,
//!   and media artifacts between Kivio's chat engine and every connected IM channel via [`ImBotHost`].

pub mod adapters;
pub mod credentials;
pub mod format;
pub mod host;
pub(crate) mod media;
pub mod router;
pub mod store;
mod stt;
pub mod t2i;
pub mod types;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use kivio_host_core::chat_protocol::ChatProtocolEvent;
use parking_lot::Mutex;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

pub use host::{
    BoxFuture, ImBotHost, ImBotInfo, ImSendOutcome, ImSendRequest, ImTurnLease, WsStream,
};

use adapters::{feishu, qq, wechat, AdapterEvent, ChannelRuntimeContext, ImOutboundClient};
use router::{ImActiveTurns, ImInboundDebouncer, ImInboundUx};
use store::{new_channel_id, normalize_senders, now_secs, ImStore};
use types::{
    ImChannelConfig, ImChannelCreateInput, ImChannelHealth, ImChannelSecrets, ImChannelStatus,
    ImChannelSummary, ImChannelUpdateInput, ImOutboundTarget, ImPlatform, ImPlatformOptions,
    ImQrPollResult, ImQrStartResult, ImSnapshot, ImTestResult,
};

pub const IM_CHANGED_EVENT: &str = "im-changed";

#[derive(Clone)]
pub(crate) struct RunningChannel {
    pub(crate) generation: u64,
    pub(crate) cancel: CancellationToken,
    pub(crate) outbound: Arc<dyn ImOutboundClient>,
}

struct StoppingChannel {
    generation: u64,
    restart: bool,
}

#[derive(Default)]
pub(crate) struct ChannelRuntime {
    pub(crate) running: HashMap<String, RunningChannel>,
    stopping: HashMap<String, StoppingChannel>,
    health: HashMap<String, ImChannelHealth>,
    has_credentials: HashMap<String, bool>,
    shutdown: bool,
}

impl ChannelRuntime {
    fn health_entry(&mut self, channel_id: &str) -> &mut ImChannelHealth {
        self.health
            .entry(channel_id.to_owned())
            .or_insert_with(|| ImChannelHealth::disconnected(channel_id.to_owned()))
    }

    fn stop_channel(&mut self, channel_id: &str, restart: bool, gateway: &ImGateway) {
        if let Some(running) = self.running.remove(channel_id) {
            running.cancel.cancel();
            self.stopping.insert(
                channel_id.to_owned(),
                StoppingChannel {
                    generation: running.generation,
                    restart,
                },
            );
        }
        gateway.inner.debouncer.clear_channel(channel_id);
        gateway.inner.inbound_ux.lock().clear_channel(channel_id);
        if let Some(stopping) = self.stopping.get_mut(channel_id) {
            stopping.restart = restart;
        }
        if let Some(health) = self.health.get_mut(channel_id) {
            health.status = ImChannelStatus::Disconnected;
            health.reconnect_attempt = 0;
        }
    }
}

#[derive(Clone)]
enum QrPendingSession {
    Wechat {
        qrcode_token: String,
        options: ImPlatformOptions,
        expires_at: i64,
    },
    Feishu {
        device_code: String,
        options: ImPlatformOptions,
        expires_at: i64,
    },
    Qq {
        task_id: String,
        key_b64: String,
        expires_at: i64,
    },
}

impl QrPendingSession {
    fn expires_at(&self) -> i64 {
        match self {
            Self::Wechat { expires_at, .. }
            | Self::Feishu { expires_at, .. }
            | Self::Qq { expires_at, .. } => *expires_at,
        }
    }
}

struct GatewayInner {
    debouncer: ImInboundDebouncer,
    inbound_ux: Mutex<ImInboundUx>,
    runtime: Mutex<ChannelRuntime>,
    next_generation: AtomicU64,
    qr_sessions: Mutex<HashMap<String, QrPendingSession>>,
}

#[derive(Clone)]
pub struct ImGateway {
    pub store: ImStore,
    pub active_turns: ImActiveTurns,
    inner: Arc<GatewayInner>,
}

impl ImGateway {
    pub fn load(root: PathBuf) -> Result<Self, String> {
        let store = ImStore::open(root)?;
        let has_credentials = store
            .list_channels()?
            .into_iter()
            .map(|channel| {
                (
                    channel.id,
                    !channel.platform.requires_secrets()
                        || credentials::has_secrets(store.root_dir(), &channel.credential_ref),
                )
            })
            .collect();
        Ok(Self {
            store,
            active_turns: ImActiveTurns::default(),
            inner: Arc::new(GatewayInner {
                debouncer: ImInboundDebouncer::default(),
                inbound_ux: Mutex::default(),
                runtime: Mutex::new(ChannelRuntime {
                    has_credentials,
                    ..Default::default()
                }),
                next_generation: AtomicU64::new(1),
                qr_sessions: Mutex::new(HashMap::new()),
            }),
        })
    }

    pub fn emit_changed(&self, host: &dyn ImBotHost) {
        let _ = self.publish_snapshot(host);
    }

    pub fn publish_snapshot(&self, host: &dyn ImBotHost) -> Result<ImSnapshot, String> {
        let snapshot = {
            let runtime = self.inner.runtime.lock();
            self.snapshot_locked(host, &runtime)?
        };
        host.emit_im_changed(&snapshot);
        Ok(snapshot)
    }

    pub fn channel_health(&self, channel_id: &str) -> ImChannelHealth {
        self.inner
            .runtime
            .lock()
            .health
            .get(channel_id)
            .cloned()
            .unwrap_or_else(|| ImChannelHealth::disconnected(channel_id.to_string()))
    }

    pub(crate) fn running_channel(&self, channel_id: &str) -> Option<RunningChannel> {
        self.inner.runtime.lock().running.get(channel_id).cloned()
    }

    #[cfg(test)]
    pub(crate) fn runtime_lock(&self) -> parking_lot::MutexGuard<'_, ChannelRuntime> {
        self.inner.runtime.lock()
    }

    pub(crate) fn debouncer(&self) -> &ImInboundDebouncer {
        &self.inner.debouncer
    }

    pub(crate) fn inbound_ux(&self) -> &Mutex<ImInboundUx> {
        &self.inner.inbound_ux
    }

    pub fn is_channel_connected(&self, channel_id: &str) -> bool {
        let runtime = self.inner.runtime.lock();
        runtime.running.contains_key(channel_id)
            && runtime
                .health
                .get(channel_id)
                .is_some_and(|health| health.status == ImChannelStatus::Connected)
    }

    pub(crate) fn with_generation<T>(
        &self,
        channel_id: &str,
        generation: u64,
        action: impl FnOnce() -> T,
    ) -> Option<T> {
        let runtime = self.inner.runtime.lock();
        let running = runtime.running.get(channel_id)?;
        (running.generation == generation).then(action)
    }

    pub(crate) fn admit_message(
        &self,
        msg: &types::ImInboundMessage,
        generation: u64,
    ) -> Option<ImChannelConfig> {
        let channel_id = msg.channel_id.as_str();
        let mut runtime = self.inner.runtime.lock();
        if runtime.running.get(channel_id)?.generation != generation {
            return None;
        }
        // Telegram message numbers are chat-local. Preserve the raw ID for replies and reactions.
        let scoped_id;
        let message_id = if msg.platform == ImPlatform::Telegram && msg.action_payload.is_none() {
            scoped_id = format!("{}:{}", msg.chat_id, msg.platform_message_id);
            &scoped_id
        } else {
            &msg.platform_message_id
        };
        if !self.store.mark_message_seen(channel_id, message_id) {
            return None;
        }
        let channel = self
            .store
            .get_channel(channel_id)
            .ok()
            .flatten()
            .filter(|ch| ch.enabled)?;
        runtime.health_entry(channel_id).last_message_at = Some(now_secs());
        Some(channel)
    }

    pub fn snapshot(&self, host: &dyn ImBotHost) -> Result<ImSnapshot, String> {
        self.snapshot_locked(host, &self.inner.runtime.lock())
    }

    fn snapshot_locked(
        &self,
        host: &dyn ImBotHost,
        runtime: &ChannelRuntime,
    ) -> Result<ImSnapshot, String> {
        let channels = self.store.list_channels()?;
        let pairings = self.store.list_active_pairings()?;
        let mut summaries = Vec::with_capacity(channels.len());
        for config in channels {
            let (bot_name, bot_paused) = host
                .get_bot(&config.bot_id)
                .ok()
                .map(|b| (Some(b.name), b.paused))
                .unwrap_or((None, false));
            let mut health = runtime
                .health
                .get(&config.id)
                .cloned()
                .unwrap_or_else(|| ImChannelHealth::disconnected(config.id.clone()));
            let has_credentials = runtime
                .has_credentials
                .get(&config.id)
                .copied()
                .unwrap_or(false);
            if bot_paused && config.enabled {
                health.status = ImChannelStatus::Paused;
            }
            summaries.push(ImChannelSummary {
                config,
                health,
                has_credentials,
                bot_name,
                bot_paused,
            });
        }
        Ok(ImSnapshot {
            channels: summaries,
            pairings,
        })
    }

    /// Replace the running transport only after its event channel has closed.
    pub fn reconcile_channel(&self, host: &Arc<dyn ImBotHost>, channel_id: &str) {
        self.reconcile_locked(host, channel_id, &mut self.inner.runtime.lock());
        self.emit_changed(host.as_ref());
    }

    pub fn reconnect_channel(
        &self,
        host: &Arc<dyn ImBotHost>,
        channel_id: &str,
    ) -> Result<ImSnapshot, String> {
        self.reconcile_channel(host, channel_id);
        self.snapshot(host.as_ref())
    }

    fn reconcile_locked(
        &self,
        host: &Arc<dyn ImBotHost>,
        channel_id: &str,
        runtime: &mut ChannelRuntime,
    ) {
        if runtime.shutdown {
            return;
        }
        runtime.stop_channel(channel_id, true, self);
        let Ok(Some(config)) = self.store.get_channel(channel_id) else {
            runtime.health.remove(channel_id);
            return;
        };
        if !config.enabled {
            return;
        }
        let Ok(bot) = host.get_bot(&config.bot_id) else {
            Self::set_health_error(runtime, channel_id, "绑定的 Bot 不存在，已停止连接");
            return;
        };
        if bot.paused {
            let health = runtime.health_entry(channel_id);
            health.status = ImChannelStatus::Paused;
            health.last_error = None;
            return;
        }
        let health = runtime.health_entry(channel_id);
        health.status = ImChannelStatus::Connecting;
        health.last_error = None;
        health.connected_at = None;
        health.bot_username = None;
        if runtime.stopping.contains_key(channel_id) {
            return;
        }

        let secrets = credentials::load_secrets(self.store.root_dir(), &config.credential_ref);
        runtime.has_credentials.insert(
            channel_id.to_owned(),
            !config.platform.requires_secrets()
                || matches!(&secrets, Ok(Some(secrets)) if !secrets.is_empty()),
        );
        let secrets = match secrets {
            Ok(secrets) if !config.platform.requires_secrets() => secrets.unwrap_or_default(),
            Ok(Some(secrets)) if !secrets.is_empty() => secrets,
            Ok(_) => {
                Self::set_health_error(runtime, channel_id, "缺少渠道凭据，请重新填写或扫码登录");
                return;
            }
            Err(err) => {
                Self::set_health_error(runtime, channel_id, &err);
                return;
            }
        };

        let http = host.http_client();
        let inbox_dir = bot
            .inbox_dir
            .unwrap_or_else(|| self.store.root_dir().join("inbox").join(channel_id));
        let initial_cursor = match config.platform {
            ImPlatform::Wechat => self.store.get_cursor(channel_id, "get_updates_buf"),
            ImPlatform::Telegram => self.store.get_cursor(channel_id, "tg_offset"),
            ImPlatform::Matrix => self
                .store
                .get_cursor(channel_id, "matrix_since")
                .filter(|value| !value.is_empty()),
            ImPlatform::Imessage => self
                .store
                .get_cursor(channel_id, "imessage_rowid")
                .filter(|value| !value.is_empty()),
            _ => None,
        };
        let (events_tx, events_rx) = mpsc::unbounded_channel();
        let cancel = CancellationToken::new();
        let generation = self.inner.next_generation.fetch_add(1, Ordering::Relaxed);
        let ctx = ChannelRuntimeContext {
            config,
            secrets,
            http,
            inbox_dir,
            initial_cursor,
            host: Arc::clone(host),
        };
        match adapters::spawn_adapter(ctx, events_tx, cancel.clone()) {
            Ok(outbound) => {
                runtime.running.insert(
                    channel_id.to_owned(),
                    RunningChannel {
                        generation,
                        cancel,
                        outbound,
                    },
                );
                host.runtime_handle().spawn(Self::pump_adapter_events(
                    self.clone(),
                    Arc::clone(host),
                    channel_id.to_owned(),
                    generation,
                    events_rx,
                ));
            }
            Err(err) => Self::set_health_error(runtime, channel_id, &err),
        }
    }

    async fn pump_adapter_events(
        gateway: ImGateway,
        host: Arc<dyn ImBotHost>,
        channel_id: String,
        generation: u64,
        mut events: mpsc::UnboundedReceiver<AdapterEvent>,
    ) {
        while let Some(event) = events.recv().await {
            let changed = {
                let mut runtime = gateway.inner.runtime.lock();
                let Some(running) = runtime
                    .running
                    .get(&channel_id)
                    .filter(|running| running.generation == generation)
                else {
                    continue;
                };
                match event {
                    AdapterEvent::Status {
                        status,
                        error,
                        bot_username,
                        reconnect_attempt,
                    } => {
                        let health = runtime.health_entry(&channel_id);
                        health.status = status;
                        health.last_error = error;
                        health.reconnect_attempt = reconnect_attempt;
                        if bot_username.is_some() {
                            health.bot_username = bot_username;
                        }
                        if status == ImChannelStatus::Connected {
                            health.connected_at = Some(now_secs());
                        }
                        true
                    }
                    AdapterEvent::CursorUpdate { key, value } => {
                        gateway.store.set_cursor(&channel_id, &key, &value);
                        false
                    }
                    AdapterEvent::Inbound(inbound) => {
                        let outbound = Arc::clone(&running.outbound);
                        let cancel = running.cancel.clone();
                        drop(runtime);
                        router::handle_inbound(
                            gateway.clone(),
                            Arc::clone(&host),
                            outbound,
                            inbound,
                            generation,
                            cancel,
                        );
                        continue;
                    }
                }
            };
            if changed {
                gateway.emit_changed(host.as_ref());
            }
        }

        // Only the adapter loop and its in-flight adapter handlers own event senders.
        let changed = {
            let mut runtime = gateway.inner.runtime.lock();
            if runtime
                .stopping
                .get(&channel_id)
                .is_some_and(|old| old.generation == generation)
            {
                let old = runtime
                    .stopping
                    .remove(&channel_id)
                    .expect("matching transport");
                if old.restart {
                    gateway.reconcile_locked(&host, &channel_id, &mut runtime);
                }
                old.restart
            } else if runtime
                .running
                .get(&channel_id)
                .is_some_and(|live| live.generation == generation)
            {
                // 适配器主动汇报致命 Error 后退出（如登录过期/机器人被封禁），保留 Error 态不覆盖为 Disconnected。
                let preserve_error = runtime
                    .health
                    .get(&channel_id)
                    .is_some_and(|health| health.status == ImChannelStatus::Error);
                runtime.stop_channel(&channel_id, false, &gateway);
                runtime.stopping.remove(&channel_id);
                if preserve_error {
                    if let Some(health) = runtime.health.get_mut(&channel_id) {
                        health.status = ImChannelStatus::Error;
                    }
                }
                true
            } else {
                false
            }
        };
        if changed {
            gateway.emit_changed(host.as_ref());
        }
    }

    fn set_health_error(runtime: &mut ChannelRuntime, channel_id: &str, err: &str) {
        let health = runtime.health_entry(channel_id);
        health.status = ImChannelStatus::Error;
        health.last_error = Some(err.to_owned());
    }

    pub fn create_channel(
        &self,
        host: &Arc<dyn ImBotHost>,
        input: ImChannelCreateInput,
    ) -> Result<ImChannelSummary, String> {
        let bot_id = input.bot_id.trim();
        let bot = host.get_bot(bot_id)?;
        let display_name = if input.display_name.trim().is_empty() {
            format!("{} · {}", input.platform.display_label(), bot.name)
        } else {
            input.display_name.trim().to_string()
        };
        input.secrets.validate_for(input.platform)?;
        input
            .platform_options
            .validate_options_for(input.platform)?;

        let id = new_channel_id();
        let credential_ref = credentials::new_credential_ref(&id);
        let fingerprint = credentials::compute_identity_fingerprint(
            input.platform,
            &input.secrets,
            &input.platform_options,
        );

        let mut allowed_senders = normalize_senders(&input.allowed_senders);
        // Auto-allowlist the scanned WeChat owner user ID so the owner can chat immediately.
        if input.platform == ImPlatform::Wechat {
            if let Some(owner_uid) = input
                .platform_options
                .wechat_owner_user_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if !allowed_senders
                    .iter()
                    .any(|s| s.eq_ignore_ascii_case(owner_uid))
                {
                    allowed_senders.push(owner_uid.to_string());
                }
            }
        }

        let mut runtime = self.inner.runtime.lock();
        self.store
            .check_fingerprint_conflict(input.platform, fingerprint.as_deref(), None)?;
        if !input.secrets.is_empty() {
            credentials::save_secrets(self.store.root_dir(), &credential_ref, &input.secrets)?;
        }

        let now = now_secs();
        let config = ImChannelConfig {
            id: id.clone(),
            platform: input.platform,
            bot_id: bot.id,
            display_name,
            enabled: input.enabled,
            credential_ref: credential_ref.clone(),
            identity_fingerprint: fingerprint,
            session_routing: input.session_routing,
            group_policy: input.group_policy,
            allowed_senders,
            require_pairing: input.require_pairing,
            stream_reply: input.stream_reply,
            proactive_push: input.proactive_push,
            proactive_chat_id: input
                .proactive_chat_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            platform_options: input.platform_options,
            created_at: now,
            updated_at: now,
        };

        if let Err(err) = self.store.insert_channel(&config) {
            credentials::delete_secrets(self.store.root_dir(), &credential_ref);
            return Err(err);
        }

        runtime.has_credentials.insert(id.clone(), true);
        self.reconcile_locked(host, &id, &mut runtime);
        drop(runtime);
        self.publish_snapshot(host.as_ref())?
            .channels
            .into_iter()
            .find(|c| c.config.id == id)
            .ok_or_else(|| "创建渠道后读取快照失败".to_string())
    }

    pub fn update_channel(
        &self,
        host: &Arc<dyn ImBotHost>,
        id: &str,
        patch: ImChannelUpdateInput,
    ) -> Result<ImChannelSummary, String> {
        let mut runtime = self.inner.runtime.lock();
        let existing = self
            .store
            .get_channel(id)?
            .ok_or_else(|| format!("消息渠道不存在: {id}"))?;
        if let Some(target_bot_id) = patch.bot_id.as_deref() {
            host.get_bot(target_bot_id.trim())?;
        }

        let options = patch
            .platform_options
            .as_ref()
            .unwrap_or(&existing.platform_options);
        options.validate_options_for(existing.platform)?;
        let incoming = patch.secrets.as_ref().filter(|secrets| !secrets.is_empty());
        let identity_options_changed = match existing.platform {
            ImPlatform::Onebot | ImPlatform::Mattermost | ImPlatform::Matrix => {
                options.server_url != existing.platform_options.server_url
            }
            ImPlatform::Imessage => {
                options.imessage_db_path != existing.platform_options.imessage_db_path
            }
            _ => false,
        };

        let mut credential_update = None;
        let mut fingerprint = None;
        if incoming.is_some() || identity_options_changed {
            let previous =
                credentials::load_secrets(self.store.root_dir(), &existing.credential_ref)?;
            let next = match incoming {
                Some(incoming) => {
                    let merged = credentials::merge_secrets(previous.clone(), incoming.clone());
                    merged.validate_for(existing.platform)?;
                    merged
                }
                None => previous.clone().unwrap_or_default(),
            };
            let credentials_changed = incoming.is_some() && previous.as_ref() != Some(&next);
            if credentials_changed || identity_options_changed {
                let fp =
                    credentials::compute_identity_fingerprint(existing.platform, &next, options);
                self.store.check_fingerprint_conflict(
                    existing.platform,
                    fp.as_deref(),
                    Some(id),
                )?;
                fingerprint = Some(fp);
            }
            if credentials_changed {
                credentials::save_secrets(self.store.root_dir(), &existing.credential_ref, &next)?;
                credential_update = Some(previous);
            }
        }
        let updated = match self.store.update_channel(id, &patch, fingerprint) {
            Ok(config) => config,
            Err(err) => {
                if let Some(prev) = credential_update {
                    if let Some(prev) = prev {
                        credentials::save_secrets(
                            self.store.root_dir(),
                            &existing.credential_ref,
                            &prev,
                        )
                        .map_err(|restore| format!("{err}；恢复原凭据失败：{restore}"))?;
                    } else {
                        credentials::delete_secrets(
                            self.store.root_dir(),
                            &existing.credential_ref,
                        );
                    }
                }
                return Err(err);
            }
        };
        if credential_update.is_some() {
            runtime.has_credentials.insert(id.to_owned(), true);
        }
        if credential_update.is_some()
            || existing.enabled != updated.enabled
            || existing.bot_id != updated.bot_id
            || !existing
                .platform_options
                .transport_options_equal(&updated.platform_options)
        {
            self.reconcile_locked(host, id, &mut runtime);
        }
        drop(runtime);
        self.publish_snapshot(host.as_ref())?
            .channels
            .into_iter()
            .find(|c| c.config.id == id)
            .ok_or_else(|| "更新渠道后读取快照失败".to_string())
    }

    pub fn delete_channel(&self, host: &dyn ImBotHost, id: &str) -> Result<(), String> {
        let mut runtime = self.inner.runtime.lock();
        if let Some(removed) = self.store.delete_channel(id)? {
            credentials::delete_secrets(self.store.root_dir(), &removed.credential_ref);
        }
        runtime.stop_channel(id, false, self);
        runtime.health.remove(id);
        runtime.has_credentials.remove(id);
        drop(runtime);
        self.emit_changed(host);
        Ok(())
    }

    pub async fn test_channel(
        &self,
        host: &dyn ImBotHost,
        channel_id: Option<&str>,
        platform: ImPlatform,
        secrets_patch: Option<ImChannelSecrets>,
        options: Option<ImPlatformOptions>,
    ) -> ImTestResult {
        let stored = channel_id
            .and_then(|id| self.store.get_channel(id).ok().flatten())
            .filter(|config| config.platform == platform);
        let secrets_patch = secrets_patch.filter(|secrets| !secrets.is_empty());
        let resolved_options = options
            .clone()
            .or_else(|| {
                stored
                    .as_ref()
                    .map(|config| config.platform_options.clone())
            })
            .unwrap_or_default();
        let wechat_base_changed = platform == ImPlatform::Wechat
            && stored.as_ref().is_some_and(|config| {
                config
                    .platform_options
                    .wechat_base_url
                    .as_deref()
                    .map(str::trim)
                    != resolved_options.wechat_base_url.as_deref().map(str::trim)
            });
        let live_single_connection = stored.as_ref().filter(|config| {
            matches!(platform, ImPlatform::Wecom | ImPlatform::Wechat)
                && !wechat_base_changed
                && self.is_channel_connected(&config.id)
        });
        if let Some(config) = live_single_connection.filter(|_| secrets_patch.is_none()) {
            return self.live_test_result(&config.id);
        }
        let stored_secrets = stored.as_ref().and_then(|config| {
            credentials::load_secrets(self.store.root_dir(), &config.credential_ref)
                .ok()
                .flatten()
        });
        let resolved_secrets = match secrets_patch {
            Some(patch) => credentials::merge_secrets(stored_secrets.clone(), patch),
            None => stored_secrets.clone().unwrap_or_default(),
        };
        if let Some(config) =
            live_single_connection.filter(|_| stored_secrets.as_ref() == Some(&resolved_secrets))
        {
            return self.live_test_result(&config.id);
        }
        adapters::test_connection(host, platform, &resolved_secrets, &resolved_options).await
    }

    /// 全局网络代理变更时重启运行中的网络类 IM 渠道，刷新其 HTTP Client 与长连接路由。
    pub fn reconcile_network_channels(&self, host: &Arc<dyn ImBotHost>) {
        let channels = match self.store.list_channels() {
            Ok(channels) => channels,
            Err(_) => return,
        };
        let mut runtime = self.inner.runtime.lock();
        let mut touched = false;
        for channel in channels {
            if !channel.enabled || channel.platform == ImPlatform::Imessage {
                continue;
            }
            self.reconcile_locked(host, &channel.id, &mut runtime);
            touched = true;
        }
        drop(runtime);
        if touched {
            self.emit_changed(host.as_ref());
        }
    }

    fn live_test_result(&self, channel_id: &str) -> ImTestResult {
        let health = self.channel_health(channel_id);
        ImTestResult {
            ok: health.status == ImChannelStatus::Connected,
            message: if health.status == ImChannelStatus::Connected {
                "当前渠道已连接".into()
            } else {
                "渠道连接状态已变化，请重试".into()
            },
            bot_username: health.bot_username,
        }
    }

    pub async fn approve_pairing(
        &self,
        host: &dyn ImBotHost,
        code: &str,
    ) -> Result<ImSnapshot, String> {
        let (req, running) = {
            let runtime = self.inner.runtime.lock();
            let Some(req) = self.store.approve_pairing(code)? else {
                return Err("配对码不存在或已过期".into());
            };
            let running = runtime.running.get(&req.channel_id).cloned();
            (req, running)
        };
        if let Some(running) = running {
            let chat_id = if req.platform == ImPlatform::Dingtalk
                && !req.is_group
                && !req.sender_id.is_empty()
            {
                req.sender_id
            } else {
                req.chat_id
            };
            let target = ImOutboundTarget {
                chat_id,
                thread_id: None,
                is_group: req.is_group,
                reply_to_message_id: None,
                reply_token: req.reply_token,
            };
            let _ = running
                .cancel
                .run_until_cancelled(running.outbound.send_text(
                    &target,
                    "✅ 桌面端已批准你的配对请求，现在可以直接发送消息对话啦！",
                ))
                .await;
        }
        self.publish_snapshot(host)
    }

    pub fn reject_pairing(&self, host: &dyn ImBotHost, code: &str) -> Result<ImSnapshot, String> {
        self.store.delete_pairing(code)?;
        self.publish_snapshot(host)
    }

    pub fn remove_allowed_sender(
        &self,
        host: &dyn ImBotHost,
        channel_id: &str,
        sender_id: &str,
    ) -> Result<ImSnapshot, String> {
        self.store.remove_allowed_sender(channel_id, sender_id)?;
        self.publish_snapshot(host)
    }

    fn put_qr_session(&self, session_id: String, pending: QrPendingSession) {
        let mut map = self.inner.qr_sessions.lock();
        let now = now_secs();
        map.retain(|_, session| session.expires_at() > now);
        map.insert(session_id, pending);
    }

    fn get_qr_session(&self, session_id: &str) -> Option<QrPendingSession> {
        let mut sessions = self.inner.qr_sessions.lock();
        let now = now_secs();
        sessions.retain(|_, session| session.expires_at() > now);
        sessions.get(session_id).cloned()
    }

    fn remove_qr_session(&self, session_id: &str) {
        self.inner.qr_sessions.lock().remove(session_id);
    }

    pub async fn start_wechat_qr(
        &self,
        host: &dyn ImBotHost,
        platform_options: Option<ImPlatformOptions>,
    ) -> Result<ImQrStartResult, String> {
        let http = host.http_client();
        let opts = platform_options.unwrap_or_default();
        let (result, token) = wechat::start_qr_login(&http, &opts).await?;
        self.put_qr_session(
            result.session_id.clone(),
            QrPendingSession::Wechat {
                qrcode_token: token,
                options: opts,
                expires_at: now_secs() + result.expires_in_secs as i64,
            },
        );
        Ok(result)
    }

    pub async fn poll_wechat_qr(
        &self,
        host: &dyn ImBotHost,
        session_id: &str,
    ) -> Result<ImQrPollResult, String> {
        let Some(QrPendingSession::Wechat {
            qrcode_token,
            options,
            ..
        }) = self.get_qr_session(session_id)
        else {
            return Ok(ImQrPollResult {
                status: "expired".into(),
                message: Some("二维码会话已失效，请重新生成".into()),
                secrets: None,
                platform_options: None,
                suggested_name: None,
            });
        };
        let http = host.http_client();
        let res = wechat::poll_qr_login(&http, &options, &qrcode_token).await;
        if matches!(res.status.as_str(), "confirmed" | "expired") {
            self.remove_qr_session(session_id);
        }
        Ok(res)
    }

    pub async fn start_feishu_qr(
        &self,
        host: &dyn ImBotHost,
        platform_options: Option<ImPlatformOptions>,
    ) -> Result<ImQrStartResult, String> {
        let http = host.http_client();
        let opts = platform_options.unwrap_or_default();
        let (result, device_code) = feishu::start_qr_registration(&http, &opts).await?;
        self.put_qr_session(
            result.session_id.clone(),
            QrPendingSession::Feishu {
                device_code,
                options: opts,
                expires_at: now_secs() + result.expires_in_secs as i64,
            },
        );
        Ok(result)
    }

    pub async fn poll_feishu_qr(
        &self,
        host: &dyn ImBotHost,
        session_id: &str,
    ) -> Result<ImQrPollResult, String> {
        let Some(QrPendingSession::Feishu {
            device_code,
            options,
            ..
        }) = self.get_qr_session(session_id)
        else {
            return Ok(ImQrPollResult {
                status: "expired".into(),
                message: Some("飞书扫码注册会话已失效，请重新生成".into()),
                secrets: None,
                platform_options: None,
                suggested_name: None,
            });
        };
        let http = host.http_client();
        let res = feishu::poll_qr_registration(&http, &options, &device_code).await;
        if matches!(res.status.as_str(), "confirmed" | "expired") {
            self.remove_qr_session(session_id);
        }
        Ok(res)
    }

    pub async fn start_qq_qr(&self, host: &dyn ImBotHost) -> Result<ImQrStartResult, String> {
        let http = host.http_client();
        let (result, task_id, key_b64) = qq::start_qr_bind(&http).await?;
        self.put_qr_session(
            result.session_id.clone(),
            QrPendingSession::Qq {
                task_id,
                key_b64,
                expires_at: now_secs() + result.expires_in_secs as i64,
            },
        );
        Ok(result)
    }

    pub async fn poll_qq_qr(
        &self,
        host: &dyn ImBotHost,
        session_id: &str,
    ) -> Result<ImQrPollResult, String> {
        let Some(QrPendingSession::Qq {
            task_id, key_b64, ..
        }) = self.get_qr_session(session_id)
        else {
            return Ok(ImQrPollResult {
                status: "expired".into(),
                message: Some("QQ 扫码绑定会话已失效，请重新生成".into()),
                secrets: None,
                platform_options: None,
                suggested_name: None,
            });
        };
        let http = host.http_client();
        let res = qq::poll_qr_bind(&http, &task_id, &key_b64).await;
        if matches!(res.status.as_str(), "confirmed" | "expired") {
            self.remove_qr_session(session_id);
        }
        Ok(res)
    }

    pub fn start_all(&self, host: &Arc<dyn ImBotHost>) {
        if let Ok(channels) = self.store.list_channels() {
            for ch in channels {
                if ch.enabled {
                    self.reconcile_channel(host, &ch.id);
                }
            }
        }
    }

    pub fn observe_protocol(&self, event: &ChatProtocolEvent) {
        self.active_turns.observe_protocol(event);
    }

    pub fn on_bot_pause_changed(&self, host: &Arc<dyn ImBotHost>, bot_id: &str) {
        if let Ok(channels) = self.store.channels_for_bot(bot_id) {
            for ch in channels {
                self.reconcile_channel(host, &ch.id);
            }
        }
    }

    pub fn on_bot_deleted(&self, host: &dyn ImBotHost, bot_id: &str) {
        let mut runtime = self.inner.runtime.lock();
        if let Ok(channels) = self.store.delete_channels_for_bot(bot_id) {
            for ch in channels {
                runtime.stop_channel(&ch.id, false, self);
                credentials::delete_secrets(self.store.root_dir(), &ch.credential_ref);
                runtime.health.remove(&ch.id);
                runtime.has_credentials.remove(&ch.id);
            }
            drop(runtime);
            self.emit_changed(host);
        }
    }

    pub fn notify_proactive_for_bot(
        &self,
        host: &Arc<dyn ImBotHost>,
        bot_id: &str,
        title: &str,
        body: &str,
    ) {
        router::push_bot_text(
            self,
            host,
            bot_id,
            format!("📌 **{title}**\n\n{}", body.trim()),
            false,
        );
    }

    pub fn push_qq_bot_text(&self, host: &Arc<dyn ImBotHost>, bot_id: &str, message: String) {
        router::push_bot_text(self, host, bot_id, message, true);
    }

    pub fn shutdown_all(&self) {
        let mut runtime = self.inner.runtime.lock();
        runtime.shutdown = true;
        for (_, channel) in runtime.running.drain() {
            channel.cancel.cancel();
        }
        self.inner.debouncer.clear();
        *self.inner.inbound_ux.lock() = ImInboundUx::default();
        runtime.stopping.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::test_support::MockImBotHost;
    use crate::types::{ImInboundMessage, ImSessionRouting};

    #[tokio::test]
    async fn gateway_crud_pairing_and_bot_cleanup_work_with_mock_host() {
        let dir = tempfile::tempdir().unwrap();
        let gateway = ImGateway::load(dir.path().to_path_buf()).unwrap();
        let mock = Arc::new(MockImBotHost::default());
        mock.bots.lock().insert(
            "bot_1".into(),
            ImBotInfo {
                id: "bot_1".into(),
                name: "Test Bot".into(),
                paused: false,
                inbox_dir: Some(dir.path().join("inbox")),
            },
        );
        let host: Arc<dyn ImBotHost> = mock.clone();

        let summary = gateway
            .create_channel(
                &host,
                ImChannelCreateInput {
                    platform: ImPlatform::Telegram,
                    bot_id: "bot_1".into(),
                    display_name: "My TG".into(),
                    enabled: false,
                    secrets: ImChannelSecrets {
                        bot_token: Some("123456:ABCDEF".into()),
                        ..Default::default()
                    },
                    session_routing: ImSessionRouting::Smart,
                    group_policy: Default::default(),
                    allowed_senders: vec!["u_init".into()],
                    require_pairing: true,
                    stream_reply: true,
                    proactive_push: false,
                    proactive_chat_id: None,
                    platform_options: Default::default(),
                },
            )
            .unwrap();
        assert_eq!(summary.bot_name.as_deref(), Some("Test Bot"));
        assert!(summary.has_credentials);
        assert!(credentials::has_secrets(
            gateway.store.root_dir(),
            &summary.config.credential_ref
        ));

        let updated = gateway
            .update_channel(
                &host,
                &summary.config.id,
                ImChannelUpdateInput {
                    display_name: Some("Renamed TG".into()),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(updated.config.display_name, "Renamed TG");

        let inbound = ImInboundMessage {
            channel_id: summary.config.id.clone(),
            platform: ImPlatform::Telegram,
            platform_message_id: "1".into(),
            chat_id: "chat_1".into(),
            thread_key: "tg:chat_1".into(),
            thread_id: None,
            is_group: false,
            mentioned_bot: false,
            is_at_all: false,
            sender_id: "guest_1".into(),
            sender_name: Some("Guest".into()),
            text: "hi".into(),
            quoted_text: None,
            quoted_sender: None,
            attachments: vec![],
            pending_attachments: vec![],
            reply_token: None,
            action_payload: None,
        };
        let pairing = gateway
            .store
            .create_or_reuse_pairing(&inbound)
            .unwrap()
            .unwrap();
        let snap = gateway
            .approve_pairing(host.as_ref(), &pairing.code)
            .await
            .unwrap();
        assert!(snap.channels[0]
            .config
            .allowed_senders
            .contains(&"guest_1".into()));

        let snap = gateway
            .remove_allowed_sender(host.as_ref(), &summary.config.id, "guest_1")
            .unwrap();
        assert!(!snap.channels[0]
            .config
            .allowed_senders
            .contains(&"guest_1".into()));

        gateway.on_bot_deleted(host.as_ref(), "bot_1");
        assert!(gateway.store.list_channels().unwrap().is_empty());
        assert!(!credentials::has_secrets(
            gateway.store.root_dir(),
            &summary.config.credential_ref
        ));
        assert!(!mock.emitted_snapshots.lock().is_empty());
        gateway.shutdown_all();
    }
}
