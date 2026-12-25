//! Process and account limits, shared across devices, routes and reconnects.
//! Reserve without waiting so one tenant cannot create a queue of waiting tasks.
use axum::http::StatusCode;
use parking_lot::Mutex;
use serde::Serialize;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::error::ApiError;

#[derive(Debug, Clone, Copy)]
struct Limits {
    tunnels: usize,
    streams: usize,
    internal: usize,
    queued_bytes: usize,
}

const ACCOUNT: Limits = Limits {
    tunnels: 64,
    streams: 64,
    internal: 8,
    queued_bytes: 32 * 1024 * 1024,
};
const SERVER: Limits = Limits {
    tunnels: 8192,
    streams: 8192,
    internal: 1024,
    queued_bytes: 256 * 1024 * 1024,
};

#[derive(Debug)]
struct Budget {
    tunnels: Arc<Semaphore>,
    streams: Arc<Semaphore>,
    internal: Arc<Semaphore>,
    queued_bytes: Arc<Semaphore>,
}

impl Budget {
    fn new(limits: Limits) -> Self {
        Self {
            tunnels: Arc::new(Semaphore::new(limits.tunnels)),
            streams: Arc::new(Semaphore::new(limits.streams)),
            internal: Arc::new(Semaphore::new(limits.internal)),
            queued_bytes: Arc::new(Semaphore::new(limits.queued_bytes)),
        }
    }
}

#[derive(Debug)]
pub(crate) struct Capacity {
    total: Budget,
    accounts: Mutex<HashMap<String, Weak<Budget>>>,
    account_rejections: AtomicU64,
    server_rejections: AtomicU64,
}

impl Default for Capacity {
    fn default() -> Self {
        Self {
            total: Budget::new(SERVER),
            accounts: Mutex::default(),
            account_rejections: AtomicU64::default(),
            server_rejections: AtomicU64::default(),
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CapacitySnapshot {
    pub(crate) reserved_tunnels: usize,
    max_tunnels: usize,
    pub(crate) active_streams: usize,
    max_streams: usize,
    internal_streams: usize,
    max_internal_streams: usize,
    pub(crate) queued_bytes: usize,
    max_queued_bytes: usize,
    account_rejections: u64,
    server_rejections: u64,
}

impl Capacity {
    pub fn snapshot(&self) -> CapacitySnapshot {
        CapacitySnapshot {
            reserved_tunnels: SERVER.tunnels - self.total.tunnels.available_permits(),
            max_tunnels: SERVER.tunnels,
            active_streams: SERVER.streams - self.total.streams.available_permits(),
            max_streams: SERVER.streams,
            internal_streams: SERVER.internal - self.total.internal.available_permits(),
            max_internal_streams: SERVER.internal,
            queued_bytes: SERVER.queued_bytes - self.total.queued_bytes.available_permits(),
            max_queued_bytes: SERVER.queued_bytes,
            account_rejections: self.account_rejections.load(Ordering::Relaxed),
            server_rejections: self.server_rejections.load(Ordering::Relaxed),
        }
    }

    pub fn prune(&self) {
        self.accounts
            .lock()
            .retain(|_, budget| budget.strong_count() > 0);
    }

    pub fn account(self: &Arc<Self>, id: &str) -> Account {
        let mut map = self.accounts.lock();
        let budget = map.get(id).and_then(Weak::upgrade).unwrap_or_else(|| {
            let budget = Arc::new(Budget::new(ACCOUNT));
            map.insert(id.to_owned(), Arc::downgrade(&budget));
            budget
        });
        Account {
            budget,
            server: self.clone(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Busy {
    Account,
    Server,
}

impl From<Busy> for ApiError {
    fn from(busy: Busy) -> Self {
        match busy {
            Busy::Account => ApiError::too_many_requests(
                "account_tunnel_capacity",
                "This account has too many concurrent tunnel requests.",
            ),
            Busy::Server => ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "relay_capacity",
                "relay_capacity",
                "Relay capacity reached. Try again later.",
            ),
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Account {
    budget: Arc<Budget>,
    server: Arc<Capacity>,
}

// Both halves are released on any error, cancellation, queue drop or EOF.
#[derive(Debug)]
pub(crate) struct Reservation {
    account: OwnedSemaphorePermit,
    server: OwnedSemaphorePermit,
    _budget: Arc<Budget>,
}

impl Reservation {
    // Merge pieces of the same buffered response without retaining an entry for each chunk.
    pub fn merge(&mut self, chunk: Self) {
        self.account.merge(chunk.account);
        self.server.merge(chunk.server);
    }
}

impl Account {
    #[cfg(test)]
    pub fn capacity(&self) -> Arc<Capacity> {
        self.server.clone()
    }

    fn reserve(
        &self,
        select: fn(&Budget) -> &Arc<Semaphore>,
        amount: u32,
    ) -> Result<Reservation, Busy> {
        let account = select(&self.budget)
            .clone()
            .try_acquire_many_owned(amount)
            .map_err(|_| {
                self.server
                    .account_rejections
                    .fetch_add(1, Ordering::Relaxed);
                Busy::Account
            })?;
        let server = select(&self.server.total)
            .clone()
            .try_acquire_many_owned(amount)
            .map_err(|_| {
                self.server
                    .server_rejections
                    .fetch_add(1, Ordering::Relaxed);
                Busy::Server
            })?;
        Ok(Reservation {
            account,
            server,
            _budget: self.budget.clone(),
        })
    }

    pub fn tunnel(&self) -> Result<Reservation, Busy> {
        self.reserve(|b| &b.tunnels, 1)
    }

    pub fn stream(&self) -> Result<Reservation, Busy> {
        self.reserve(|b| &b.streams, 1)
    }

    pub fn internal(&self) -> Result<Reservation, Busy> {
        self.reserve(|b| &b.internal, 1)
    }

    pub fn enqueue(&self, bytes: usize) -> Result<Reservation, Busy> {
        self.reserve(|b| &b.queued_bytes, bytes.try_into().unwrap_or(u32::MAX))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AuthLimitBucket {
    /// Public auth writes: `/oauth/device`, `/api/v1/auth/{google,github}/start`, `/api/v1/auth/{login,register}`.
    AuthWrite,
    /// OAuth token polling / code / refresh exchange: `/oauth/token`.
    Token,
}

#[derive(Debug, Clone, Copy)]
struct AuthBucketPolicy {
    per_ip: u32,
    global: u32,
    window: Duration,
}

#[derive(Debug, Clone, Copy)]
struct FixedWindow {
    started: Instant,
    count: u32,
}

impl FixedWindow {
    fn check(&mut self, now: Instant, limit: u32, window: Duration) -> Result<(), u64> {
        if now.saturating_duration_since(self.started) >= window {
            self.started = now;
            self.count = 0;
        }
        if self.count >= limit {
            let remaining = window.saturating_sub(now.saturating_duration_since(self.started));
            return Err(remaining.as_secs().max(1));
        }
        self.count += 1;
        Ok(())
    }
}

#[derive(Debug)]
struct AuthRateState {
    per_ip: HashMap<(String, AuthLimitBucket), FixedWindow>,
    global_write: FixedWindow,
    global_token: FixedWindow,
}

/// Bounded per-IP + global fixed-window rate limiter for unauthenticated public auth routes.
#[derive(Debug)]
pub struct AuthRateLimiter {
    write_policy: AuthBucketPolicy,
    token_policy: AuthBucketPolicy,
    max_tracked_keys: usize,
    state: Mutex<AuthRateState>,
}

impl Default for AuthRateLimiter {
    fn default() -> Self {
        Self::with_limits(
            AuthBucketPolicy {
                per_ip: 30,
                global: 600,
                window: Duration::from_secs(60),
            },
            AuthBucketPolicy {
                per_ip: 120,
                global: 2400,
                window: Duration::from_secs(60),
            },
            4096,
        )
    }
}

impl AuthRateLimiter {
    fn with_limits(
        write_policy: AuthBucketPolicy,
        token_policy: AuthBucketPolicy,
        max_tracked_keys: usize,
    ) -> Self {
        let now = Instant::now();
        Self {
            write_policy,
            token_policy,
            max_tracked_keys: max_tracked_keys.max(1),
            state: Mutex::new(AuthRateState {
                per_ip: HashMap::new(),
                global_write: FixedWindow {
                    started: now,
                    count: 0,
                },
                global_token: FixedWindow {
                    started: now,
                    count: 0,
                },
            }),
        }
    }

    fn policy(&self, bucket: AuthLimitBucket) -> AuthBucketPolicy {
        match bucket {
            AuthLimitBucket::AuthWrite => self.write_policy,
            AuthLimitBucket::Token => self.token_policy,
        }
    }

    pub fn check(&self, client_key: &str, bucket: AuthLimitBucket) -> Result<(), u64> {
        self.check_at(client_key, bucket, Instant::now())
    }

    fn check_at(&self, client_key: &str, bucket: AuthLimitBucket, now: Instant) -> Result<(), u64> {
        let policy = self.policy(bucket);
        let mut guard = self.state.lock();

        // Check global budget first so an attacker spoofing arbitrary IPs cannot bypass it.
        let global_window = match bucket {
            AuthLimitBucket::AuthWrite => &mut guard.global_write,
            AuthLimitBucket::Token => &mut guard.global_token,
        };
        if now.saturating_duration_since(global_window.started) >= policy.window {
            global_window.started = now;
            global_window.count = 0;
        }
        if global_window.count >= policy.global {
            let remaining = policy
                .window
                .saturating_sub(now.saturating_duration_since(global_window.started));
            return Err(remaining.as_secs().max(1));
        }

        let key = (client_key.to_string(), bucket);
        if !guard.per_ip.contains_key(&key) && guard.per_ip.len() >= self.max_tracked_keys {
            let write_win = self.write_policy.window;
            let token_win = self.token_policy.window;
            guard.per_ip.retain(|(_, b), entry| {
                let win = match b {
                    AuthLimitBucket::AuthWrite => write_win,
                    AuthLimitBucket::Token => token_win,
                };
                now.saturating_duration_since(entry.started) < win
            });
            if guard.per_ip.len() >= self.max_tracked_keys {
                if let Some(evict_key) = guard
                    .per_ip
                    .iter()
                    .min_by_key(|(_, entry)| entry.started)
                    .map(|(k, _)| k.clone())
                {
                    guard.per_ip.remove(&evict_key);
                }
            }
        }

        let entry = guard.per_ip.entry(key).or_insert(FixedWindow {
            started: now,
            count: 0,
        });
        entry.check(now, policy.per_ip, policy.window)?;

        let global_window = match bucket {
            AuthLimitBucket::AuthWrite => &mut guard.global_write,
            AuthLimitBucket::Token => &mut guard.global_token,
        };
        global_window.count += 1;
        Ok(())
    }

    pub fn prune(&self) {
        self.prune_at(Instant::now());
    }

    fn prune_at(&self, now: Instant) {
        let mut guard = self.state.lock();
        let write_win = self.write_policy.window;
        let token_win = self.token_policy.window;
        guard.per_ip.retain(|(_, b), entry| {
            let win = match b {
                AuthLimitBucket::AuthWrite => write_win,
                AuthLimitBucket::Token => token_win,
            };
            now.saturating_duration_since(entry.started) < win
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::response::IntoResponse;

    #[test]
    fn a_server_rejection_rolls_back_the_account_reservation() {
        let capacity = Arc::new(Capacity {
            total: Budget::new(Limits {
                streams: 1,
                ..SERVER
            }),
            ..Default::default()
        });
        let a = capacity.account("a");
        let b = capacity.account("b");
        let held = a.stream().unwrap();
        let err = b.stream().unwrap_err();
        assert_eq!(err, Busy::Server);
        let response = ApiError::from(err).into_response();
        assert_eq!(response.status(), 503);
        assert_eq!(response.headers()["retry-after"], "1");
        assert_eq!(b.budget.streams.available_permits(), ACCOUNT.streams);
        drop(held);
        assert!(b.stream().is_ok());
        assert_eq!(capacity.snapshot().server_rejections, 1);
    }

    #[test]
    fn a_second_device_and_a_replacement_share_the_same_limits() {
        let capacity = Arc::new(Capacity::default());
        let a = capacity.account("a");
        let permits: Vec<_> = (0..ACCOUNT.streams).map(|_| a.stream().unwrap()).collect();
        drop(a);
        capacity.prune();
        let a = capacity.account("a");
        assert!(a.internal().is_ok());
        let other = capacity.account("a");
        assert_eq!(other.stream().unwrap_err(), Busy::Account);
        assert!(capacity.account("b").stream().is_ok());
        let bytes = a.enqueue(ACCOUNT.queued_bytes).unwrap();
        assert_eq!(other.enqueue(1).unwrap_err(), Busy::Account);
        assert!(capacity.account("b").enqueue(1024).is_ok());
        drop((bytes, permits));
        assert!(other.stream().is_ok());
        assert_eq!(capacity.snapshot().queued_bytes, 0);
        assert_eq!(capacity.snapshot().active_streams, 0);
        assert_eq!(capacity.snapshot().account_rejections, 2);
        drop((a, other));
        capacity.prune();
        assert!(capacity.accounts.lock().is_empty());
    }

    #[test]
    fn auth_rate_limiter_enforces_per_ip_global_and_bounded_map() {
        let limiter = AuthRateLimiter::with_limits(
            AuthBucketPolicy {
                per_ip: 2,
                global: 3,
                window: Duration::from_secs(60),
            },
            AuthBucketPolicy {
                per_ip: 4,
                global: 5,
                window: Duration::from_secs(60),
            },
            2,
        );
        let t0 = Instant::now();
        assert!(limiter
            .check_at("198.51.100.1", AuthLimitBucket::AuthWrite, t0)
            .is_ok());
        assert!(limiter
            .check_at("198.51.100.1", AuthLimitBucket::AuthWrite, t0)
            .is_ok());
        let retry = limiter
            .check_at("198.51.100.1", AuthLimitBucket::AuthWrite, t0)
            .unwrap_err();
        assert!((1..=60).contains(&retry));

        // Second IP fits inside global budget (count 3/3), third IP hits global limit.
        assert!(limiter
            .check_at("198.51.100.2", AuthLimitBucket::AuthWrite, t0)
            .is_ok());
        assert!(limiter
            .check_at("198.51.100.3", AuthLimitBucket::AuthWrite, t0)
            .is_err());

        // Map cardinality stays bounded at max_tracked_keys (2).
        assert!(limiter.state.lock().per_ip.len() <= 2);

        // After the window elapses, prune clears stale entries and requests succeed again.
        let t1 = t0 + Duration::from_secs(61);
        limiter.prune_at(t1);
        assert!(limiter.state.lock().per_ip.is_empty());
        assert!(limiter
            .check_at("198.51.100.1", AuthLimitBucket::AuthWrite, t1)
            .is_ok());
    }
}
