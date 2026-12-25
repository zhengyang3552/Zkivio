//! Lightweight per-account SSE signaling hub for `GET /api/v1/environments/events`.
//!
//! Capacity is isolated from `/t/{envId}` tunnel data-plane streams (`Capacity::account().stream()`)
//! so presence listeners never starve active RPC or WebSocket forwarding.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use axum::http::StatusCode;
use parking_lot::Mutex;
use serde::Serialize;
use tokio::sync::broadcast;

use crate::crypto::now_iso;
use crate::error::ApiError;

pub const MAX_SSE_PER_ACCOUNT: usize = 16;
pub const MAX_SSE_GLOBAL: usize = 4096;
pub const SSE_KEEP_ALIVE_SECS: u64 = 25;
const BROADCAST_CAPACITY: usize = 64;

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DirectoryConnectedEvent {
    pub r#type: &'static str,
    pub seq: u64,
    pub keep_alive_seconds: u64,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DirectoryChangeEvent {
    pub r#type: &'static str,
    pub seq: u64,
    pub reason: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub environment_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub generation: Option<i64>,
    pub timestamp: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SubscribeError {
    AccountLimit,
    GlobalLimit,
}

impl From<SubscribeError> for ApiError {
    fn from(err: SubscribeError) -> Self {
        match err {
            SubscribeError::AccountLimit => ApiError::rate_limited(
                "sse_account_capacity",
                "This account has too many concurrent directory event streams.",
                5,
            ),
            SubscribeError::GlobalLimit => {
                let mut api_err = ApiError::new(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "sse_server_capacity",
                    "sse_server_capacity",
                    "Directory event stream capacity reached. Try again later.",
                );
                api_err.retry_after_secs = Some(10);
                api_err
            }
        }
    }
}

struct AccountChannel {
    tx: broadcast::Sender<DirectoryChangeEvent>,
    active_listeners: usize,
}

#[derive(Default)]
struct HubInner {
    global_active: usize,
    accounts: HashMap<String, AccountChannel>,
}

pub struct DirectoryEventHub {
    seq: AtomicU64,
    max_per_account: usize,
    max_global: usize,
    inner: Mutex<HubInner>,
}

impl Default for DirectoryEventHub {
    fn default() -> Self {
        Self::new()
    }
}

impl DirectoryEventHub {
    pub fn new() -> Self {
        Self::with_limits(MAX_SSE_PER_ACCOUNT, MAX_SSE_GLOBAL)
    }

    pub fn with_limits(max_per_account: usize, max_global: usize) -> Self {
        Self {
            seq: AtomicU64::new(0),
            max_per_account: max_per_account.max(1),
            max_global: max_global.max(1),
            inner: Mutex::new(HubInner::default()),
        }
    }

    pub fn next_seq(&self) -> u64 {
        self.seq.fetch_add(1, Ordering::Relaxed) + 1
    }

    pub fn current_seq(&self) -> u64 {
        self.seq.load(Ordering::Relaxed)
    }

    pub fn active_listener_count(&self) -> usize {
        self.inner.lock().global_active
    }

    pub fn subscribe(
        self: &Arc<Self>,
        user_id: &str,
    ) -> Result<DirectorySubscription, SubscribeError> {
        let mut inner = self.inner.lock();
        if let Some(ch) = inner.accounts.get(user_id) {
            if ch.active_listeners >= self.max_per_account {
                return Err(SubscribeError::AccountLimit);
            }
        }
        if inner.global_active >= self.max_global {
            return Err(SubscribeError::GlobalLimit);
        }

        let channel = inner
            .accounts
            .entry(user_id.to_owned())
            .or_insert_with(|| AccountChannel {
                tx: broadcast::channel(BROADCAST_CAPACITY).0,
                active_listeners: 0,
            });
        channel.active_listeners += 1;
        let rx = channel.tx.subscribe();
        inner.global_active += 1;
        drop(inner);

        Ok(DirectorySubscription {
            hub: Arc::clone(self),
            user_id: user_id.to_owned(),
            rx,
            connected_seq: self.current_seq(),
        })
    }

    pub fn notify(
        &self,
        user_id: &str,
        reason: &'static str,
        environment_id: Option<&str>,
        status: Option<&'static str>,
        generation: Option<i64>,
    ) {
        let seq = self.next_seq();
        let tx = {
            let inner = self.inner.lock();
            inner.accounts.get(user_id).map(|ch| ch.tx.clone())
        };
        let Some(tx) = tx else {
            return;
        };
        let event = DirectoryChangeEvent {
            r#type: "directory_changed",
            seq,
            reason,
            environment_id: environment_id.map(str::to_owned),
            status,
            generation,
            timestamp: now_iso(),
        };
        let _ = tx.send(event);
    }

    pub fn resync_event(&self) -> DirectoryChangeEvent {
        DirectoryChangeEvent {
            r#type: "directory_changed",
            seq: self.next_seq(),
            reason: "resync",
            environment_id: None,
            status: None,
            generation: None,
            timestamp: now_iso(),
        }
    }
}

pub struct DirectorySubscription {
    hub: Arc<DirectoryEventHub>,
    user_id: String,
    pub rx: broadcast::Receiver<DirectoryChangeEvent>,
    pub connected_seq: u64,
}

impl Drop for DirectorySubscription {
    fn drop(&mut self) {
        let mut inner = self.hub.inner.lock();
        inner.global_active = inner.global_active.saturating_sub(1);
        let should_remove = if let Some(ch) = inner.accounts.get_mut(&self.user_id) {
            ch.active_listeners = ch.active_listeners.saturating_sub(1);
            ch.active_listeners == 0
        } else {
            false
        };
        if should_remove {
            inner.accounts.remove(&self.user_id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::response::IntoResponse;

    #[test]
    fn enforces_account_and_global_limits_and_prunes_on_drop() {
        let hub = Arc::new(DirectoryEventHub::with_limits(2, 3));

        let s1 = hub.subscribe("user-a").unwrap();
        let s2 = hub.subscribe("user-a").unwrap();
        assert_eq!(
            hub.subscribe("user-a").err(),
            Some(SubscribeError::AccountLimit)
        );
        let err_429 = ApiError::from(SubscribeError::AccountLimit).into_response();
        assert_eq!(err_429.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(err_429.headers()["retry-after"], "5");

        let s3 = hub.subscribe("user-b").unwrap();
        assert_eq!(
            hub.subscribe("user-c").err(),
            Some(SubscribeError::GlobalLimit)
        );
        let err_503 = ApiError::from(SubscribeError::GlobalLimit).into_response();
        assert_eq!(err_503.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(err_503.headers()["retry-after"], "10");

        assert_eq!(hub.active_listener_count(), 3);
        drop(s1);
        drop(s2);
        assert_eq!(hub.active_listener_count(), 1);
        assert!(!hub.inner.lock().accounts.contains_key("user-a"));

        drop(s3);
        assert_eq!(hub.active_listener_count(), 0);
        assert!(hub.inner.lock().accounts.is_empty());
    }

    #[tokio::test]
    async fn delivers_monotonic_events_strictly_isolated_per_account() {
        let hub = Arc::new(DirectoryEventHub::new());
        let mut sub_a = hub.subscribe("user-a").unwrap();
        let mut sub_b = hub.subscribe("user-b").unwrap();

        hub.notify(
            "user-a",
            "tunnel_online",
            Some("env-1"),
            Some("online"),
            Some(3),
        );
        hub.notify("user-b", "environment_linked", Some("env-2"), None, None);

        let ev_a = sub_a.rx.recv().await.unwrap();
        assert_eq!(ev_a.reason, "tunnel_online");
        assert_eq!(ev_a.environment_id.as_deref(), Some("env-1"));
        assert_eq!(ev_a.status, Some("online"));
        assert_eq!(ev_a.generation, Some(3));
        assert!(sub_a.rx.try_recv().is_err());

        let ev_b = sub_b.rx.recv().await.unwrap();
        assert_eq!(ev_b.reason, "environment_linked");
        assert_eq!(ev_b.environment_id.as_deref(), Some("env-2"));
        assert!(ev_b.seq > ev_a.seq);
    }
}
