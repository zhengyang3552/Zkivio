//! Web Push is optional. Only the private file maps a delivery generation to
//! a browser endpoint, encryption material or an authenticated client.
mod crypto;
mod delivery;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::Utc;
use parking_lot::Mutex;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::Notify;
use url::Url;
use uuid::Uuid;

use crate::kivio_link::{
    auth::MAX_NOTIFICATION_LEASE_SECONDS,
    ownership::HostWritePermit,
    storage::{kivio_link_dir, read_private_json, write_private_json},
};

use super::RemoteWebGateway;

pub use delivery::{enqueue, enqueue_at, init_queue};

const UNAVAILABLE: &str = "Web Push is unavailable on this host";
const INVALID: &str = "Invalid or unsupported browser subscription";
const MAX_ENDPOINTS: usize = 64;

/// Narrow host callback trait for Web Push eligibility and visibility checks.
pub trait PushHost: Send + Sync + 'static {
    fn notifications_enabled(&self) -> bool;
    fn conversation_is_visible(&self, conversation_id: &str) -> Result<bool, ()>;
}

#[derive(Clone, Deserialize, Serialize, PartialEq)]
struct Keys {
    p256dh: String,
    auth: String,
}

#[derive(Clone, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
struct Subscription {
    endpoint: String,
    expiration_time: Option<i64>,
    keys: Keys,
    // None is an ordinary browser subscription. Some stores the completion preference.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    unified_push: Option<bool>,
    // Set only by the host from its authenticated cloud session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    route_owner: Option<String>,
    // Assigned by the host only. Legacy subscriptions end with their session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    lease_until: Option<i64>,
}

#[derive(Clone, Deserialize, Serialize, PartialEq)]
struct Device {
    generation: String,
    registered_at: i64,
    client: String,
    subscription: Subscription,
    zh: bool,
}

#[derive(Clone, Default, Deserialize, Serialize, PartialEq)]
struct PrivateFile {
    signing_key: String,
    devices: Vec<Device>,
}

pub struct PushService {
    path: PathBuf,
    permit: HostWritePermit,
    data: Mutex<PrivateFile>,
    wake: Notify,
    environment: String,
    gateway: Arc<RemoteWebGateway>,
    host: Arc<dyn PushHost>,
}

fn endpoint(raw: &str) -> Result<Url, &'static str> {
    if raw.len() > 4096
        || !raw.starts_with("https://")
        || raw.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(INVALID);
    }
    let url = Url::parse(raw).map_err(|_| INVALID)?;
    let host = url.host_str().ok_or(INVALID)?;
    if url.as_str() != raw
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return Err(INVALID);
    }
    let has_token = |prefix: &str| {
        url.path()
            .strip_prefix(prefix)
            .is_some_and(|rest| !rest.is_empty())
    };
    let valid = match host {
        "fcm.googleapis.com" => has_token("/fcm/send/") || has_token("/wp/"),
        "updates.push.services.mozilla.com" => has_token("/wpush/"),
        "web.push.apple.com" => url.path().len() > 1,
        _ => {
            host.ends_with(".notify.windows.com")
                && (has_token("/w/")
                    || (url.path() == "/w/" && url.query().is_some_and(|q| !q.is_empty())))
        }
    };
    valid.then_some(url).ok_or(INVALID)
}

// A trusted operator chooses exactly one HTTPS prefix. Never derive an origin
// from a phone, a relay event, or from the desktop's browser-subscription list.
fn unified_prefix(value: &str) -> Option<Url> {
    let prefix = Url::parse(value).ok()?;
    let host = prefix.domain()?;
    (prefix.as_str() == value
        && prefix.scheme() == "https"
        && prefix.username().is_empty()
        && prefix.password().is_none()
        && prefix.fragment().is_none()
        && prefix.query().is_none()
        && prefix.path().ends_with('/')
        && !prefix.path().contains('%')
        && !prefix.path().contains("//")
        && host.contains('.')
        && !host.ends_with(".localhost"))
    .then_some(prefix)
}

fn configured_prefix() -> Option<Url> {
    unified_prefix(&std::env::var("KIVIO_UNIFIEDPUSH_PREFIX").ok()?)
}

pub fn unified_available() -> bool {
    configured_prefix().is_some()
}

fn unified_endpoint(raw: &str, prefix: &Url) -> Result<Url, &'static str> {
    if raw.len() > 1000 || !raw.starts_with(prefix.as_str()) {
        return Err(INVALID);
    }
    let target = Url::parse(raw).map_err(|_| INVALID)?;
    if target.as_str() != raw
        || target.origin() != prefix.origin()
        || target.path() == prefix.path()
        || target.fragment().is_some()
        || target.path().contains('%')
        || target.path().contains("//")
    {
        return Err(INVALID);
    }
    Ok(target)
}

impl Subscription {
    fn target(&self) -> Result<Url, &'static str> {
        if self.route_owner.is_some() {
            let route = self
                .endpoint
                .strip_prefix("urn:kivio:push:")
                .ok_or(INVALID)?;
            Uuid::parse_str(route).map_err(|_| INVALID)?;
            Url::parse(&self.endpoint).map_err(|_| INVALID)
        } else if self.unified_push.is_some() {
            unified_endpoint(&self.endpoint, &configured_prefix().ok_or(UNAVAILABLE)?)
        } else {
            endpoint(&self.endpoint)
        }
    }
}

impl Device {
    fn active(&self, gateway: &RemoteWebGateway) -> bool {
        let Ok(id) = Uuid::parse_str(&self.client) else {
            return false;
        };
        if self.subscription.lease_until.is_some() {
            return gateway
                .kivio_link()
                .auth()
                .notification_active(id, Utc::now().timestamp_millis());
        }
        gateway.full_session_active(id)
    }
}

impl PrivateFile {
    fn prune(&mut self, now: i64, active: impl Fn(&Device) -> bool) {
        self.devices.retain(|d| {
            d.subscription
                .expiration_time
                .is_none_or(|expiration| expiration > now)
                && active(d)
        });
    }

    fn register(
        &mut self,
        client: &str,
        subscription: Subscription,
        zh: bool,
        now: i64,
    ) -> Result<(), &'static str> {
        subscription.target()?;
        if subscription
            .expiration_time
            .is_some_and(|expiry| expiry <= now)
            || !crypto::valid(&subscription.keys)
        {
            return Err(INVALID);
        }
        if let Some(existing) = self
            .devices
            .iter_mut()
            .find(|d| d.subscription.endpoint == subscription.endpoint)
        {
            let same_device = subscription.route_owner.is_some()
                && existing.subscription.route_owner == subscription.route_owner;
            if existing.client != client && !same_device {
                return Err("This subscription belongs to another active client");
            }
            if existing.subscription.keys == subscription.keys {
                existing.client = client.to_owned();
                existing.zh = zh;
                existing.subscription = subscription;
                return Ok(());
            }
        }
        // One service-worker scope per host and browser session. A rotation
        // cannot inherit pending messages for the old encryption material.
        self.devices.retain(|d| {
            d.client != client
                && !(subscription.route_owner.is_some()
                    && d.subscription.route_owner == subscription.route_owner)
        });
        if self.devices.len() >= MAX_ENDPOINTS {
            return Err("Too many active Web Push devices");
        }
        self.devices.push(Device {
            generation: Uuid::new_v4().to_string(),
            registered_at: now,
            client: client.into(),
            subscription,
            zh,
        });
        Ok(())
    }
}

impl PushService {
    /// Opens the private `web-push.json` store and prepares the HTTP client for the
    /// background delivery worker. Callers spawn `service.clone().run_worker(db, client)`
    /// on their async runtime.
    pub fn open(
        gateway: Arc<RemoteWebGateway>,
        host: Arc<dyn PushHost>,
        root: &Path,
        permit: HostWritePermit,
    ) -> Result<(Arc<Self>, reqwest::Client), String> {
        let environment = gateway
            .kivio_link()
            .descriptor_service()
            .environment_id()
            .to_owned();
        permit.check()?;
        let path = kivio_link_dir(root).join("web-push.json");
        let data: PrivateFile = read_private_json(&path, "Web Push")
            .map_err(|_| UNAVAILABLE)?
            .unwrap_or_default();
        if !data.signing_key.is_empty() {
            crypto::public(&data.signing_key).map_err(|_| UNAVAILABLE)?;
        }
        let client = delivery::client().map_err(|_| UNAVAILABLE)?;
        Ok((
            Arc::new(Self {
                path,
                permit,
                data: Mutex::new(data),
                wake: Notify::new(),
                environment,
                gateway,
                host,
            }),
            client,
        ))
    }

    pub async fn run_worker(self: Arc<Self>, db: Arc<Mutex<Connection>>, client: reqwest::Client) {
        delivery::worker(self, db, client).await;
    }

    // Publish changes in memory only after the private atomic replacement.
    fn edit<T>(
        &self,
        edit: impl FnOnce(&mut PrivateFile) -> Result<T, &'static str>,
    ) -> Result<T, String> {
        let mut state = self.data.lock();
        self.permit.check()?;
        let mut next = state.clone();
        let result = edit(&mut next)?;
        if *state != next {
            self.permit.check()?;
            write_private_json(&self.path, &next, "Web Push").map_err(|_| UNAVAILABLE)?;
            *state = next;
            self.wake.notify_one();
        }
        Ok(result)
    }

    pub fn rpc(
        &self,
        client_id: &str,
        owner: Option<String>,
        cmd: &str,
        args: Value,
    ) -> Result<Value, String> {
        let session_id = Uuid::parse_str(client_id).map_err(|_| INVALID)?;
        if !self.gateway.full_session_active(session_id) {
            return Err("A current browser session is required".into());
        }
        let native = args["nativeUnifiedPush"].as_bool() == Some(true);
        let relay = native && args["linkManaged"].as_bool() == Some(true);
        if native
            && cmd != "device_push_unsubscribe"
            && ((!relay && !unified_available()) || !self.host.notifications_enabled())
        {
            return Err(UNAVAILABLE.into());
        }
        let now = Utc::now().timestamp_millis();
        let owns = |d: &Device| {
            d.client == client_id
                || (relay && owner.is_some() && d.subscription.route_owner == owner)
        };
        self.edit(|file| {
            file.prune(now, |device| device.active(&self.gateway));
            match cmd {
                "device_push_key" => {
                    if file.signing_key.is_empty() {
                        file.signing_key = crypto::generate().map_err(|_| UNAVAILABLE)?;
                    }
                    let key = crypto::public(&file.signing_key).map_err(|_| UNAVAILABLE)?;
                    if native {
                        let registration = file.devices.iter().find(|d| {
                            owns(d)
                                && (d.client == client_id || d.subscription.lease_until.is_some())
                                && d.subscription.unified_push.is_some()
                                && Some(d.subscription.endpoint.as_str())
                                    == args["endpoint"].as_str()
                                && d.subscription.target().is_ok()
                        });
                        return Ok(json!({
                            "publicKey": key,
                            "unifiedPush": true,
                            "registered": registration.is_some(),
                            "leaseUntil": registration.and_then(|d| d.subscription.lease_until),
                        }));
                    }
                    Ok(json!({ "publicKey": key }))
                }
                "device_push_subscribe" => {
                    if file.signing_key.is_empty() {
                        return Err(UNAVAILABLE);
                    }
                    let zh = args["zh"].as_bool().ok_or(INVALID)?;
                    let mut sub: Subscription =
                        serde_json::from_value(args["subscription"].clone())
                            .map_err(|_| INVALID)?;
                    sub.unified_push = native.then(|| args["completed"].as_bool().unwrap_or(false));
                    sub.route_owner = if relay {
                        Some(owner.clone().ok_or(INVALID)?)
                    } else {
                        None
                    };
                    sub.lease_until = None;
                    let lease = if let Some(raw) = args.get("leaseSeconds") {
                        let seconds = raw
                            .as_i64()
                            .filter(|v| (1..=MAX_NOTIFICATION_LEASE_SECONDS).contains(v))
                            .ok_or(INVALID)?;
                        let owner = sub.route_owner.clone().ok_or(INVALID)?;
                        let until = now + seconds * 1000;
                        sub.expiration_time = Some(sub.expiration_time.unwrap_or(until).min(until));
                        sub.lease_until = sub.expiration_time;
                        Some((owner, sub.expiration_time.ok_or(INVALID)?))
                    } else {
                        None
                    };
                    file.register(client_id, sub, zh, now)?;
                    if let Some((owner, until)) = lease {
                        self.gateway
                            .kivio_link()
                            .auth()
                            .grant_notifications(session_id, &owner, until, now)
                            .map_err(|_| INVALID)?;
                    }
                    Ok(Value::Null)
                }
                "device_push_unsubscribe" => {
                    let target = args["endpoint"]
                        .as_str()
                        .filter(|e| !e.is_empty())
                        .ok_or(INVALID)?;
                    file.devices
                        .retain(|d| !owns(d) || d.subscription.endpoint != target);
                    Ok(Value::Null)
                }
                _ => Err(INVALID),
            }
        })
    }

    pub fn targets(&self) -> Vec<(String, i64)> {
        if !self.host.notifications_enabled() {
            return vec![];
        }
        let now = Utc::now().timestamp_millis();
        let data = self.data.lock();
        data.devices
            .iter()
            .filter(|d| {
                d.subscription
                    .expiration_time
                    .is_none_or(|expiry| expiry > now)
            })
            .map(|d| (d.generation.clone(), d.registered_at))
            .collect()
    }

    pub fn wake(&self) {
        self.wake.notify_one();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestPushHost;
    impl PushHost for TestPushHost {
        fn notifications_enabled(&self) -> bool {
            true
        }
        fn conversation_is_visible(&self, _conversation_id: &str) -> Result<bool, ()> {
            Ok(true)
        }
    }

    fn subscription() -> Subscription {
        Subscription {
            endpoint: "https://web.push.apple.com/test".into(),
            unified_push: None,
            route_owner: None,
            lease_until: None,
            expiration_time: None,
            keys: Keys {
                p256dh: crypto::public(&crypto::generate().unwrap()).unwrap(),
                auth: "BwcHBwcHBwcHBwcHBwcHBw".into(),
            },
        }
    }

    #[test]
    fn unified_push_requires_operator_prefix_and_keeps_browser_allowlist_separate() {
        let prefix = unified_prefix("https://push.example/notify/").unwrap();
        let allowed = "https://push.example/notify/registration";
        assert!(unified_endpoint(allowed, &prefix).is_ok());
        assert!(endpoint(allowed).is_err());
        for url in [
            "https://push.example/notify/",
            "https://push.example/notify/../admin",
            "https://push.example/notify/%2e%2e/admin",
            "https://push.example/notify/a#fragment",
            "https://push.example.invalid/notify/id",
            "https://push.example@elsewhere.example/notify/id",
            "http://push.example/notify/id",
        ] {
            assert!(unified_endpoint(url, &prefix).is_err());
        }
        for value in [
            "http://push.example/",
            "https://127.0.0.1/",
            "https://user@push.example/",
            "https://push.example/foo",
        ] {
            assert!(unified_prefix(value).is_none());
        }
    }

    #[test]
    fn allowlists_exact_https_push_origins_and_known_routes() {
        for url in [
            "https://web.push.apple.com/abcd",
            "https://fcm.googleapis.com/fcm/send/abcd:xyz",
            "https://updates.push.services.mozilla.com/wpush/v2/test",
            "https://wns2-bl2p.notify.windows.com/w/?token=abcd",
        ] {
            assert!(endpoint(url).is_ok(), "{url}");
        }
        for url in [
            "http://web.push.apple.com/abcd",
            "https://web.push.apple.com.evil.example/abcd",
            "https://evil.example@web.push.apple.com/abcd",
            "https://web.push.apple.com@127.0.0.1/abcd",
            "https://127.0.0.1/abcd",
            "https://web.push.apple.com:8443/abcd",
            "https://fcm.googleapis.com/fcm/send/",
            "https://fcm.googleapis.com/other",
            "https://fcm.googleapis.com/fcm/send/id#fragment",
        ] {
            assert!(endpoint(url).is_err(), "{url}");
        }
    }

    #[test]
    fn rotation_and_replacement_after_revocation_never_inherit_old_work() {
        let mut file = PrivateFile::default();
        let sub = subscription();
        file.register("session", sub.clone(), false, 100).unwrap();
        let old = file.devices[0].generation.clone();
        file.register("session", sub.clone(), true, 101).unwrap();
        assert_eq!(file.devices.len(), 1);
        assert!(file.devices[0].zh);
        assert_eq!(file.devices[0].registered_at, 100);
        assert_eq!(file.devices[0].generation, old);
        assert!(file.register("other", sub.clone(), false, 102).is_err());
        file.register("session", subscription(), true, 103).unwrap();
        let current = file.devices[0].generation.clone();
        assert_ne!(current, old);
        file.prune(104, |d| d.client != "session");
        let mut replacement = sub;
        replacement.expiration_time = Some(110);
        file.register("other", replacement.clone(), false, 105)
            .unwrap();
        assert_ne!(file.devices[0].generation, current);
        file.prune(110, |_| true);
        assert!(file.devices.is_empty());
        assert!(file.register("other", replacement, false, 110).is_err());
        let mut bad = subscription();
        bad.keys.p256dh = "A".repeat(87);
        assert!(file.register("other", bad, false, 111).is_err());
        assert!(file.devices.is_empty());
    }

    #[test]
    fn relay_rotation_preserves_queued_work_only_for_the_same_installation_and_keys() {
        let mut file = PrivateFile::default();
        let sub = Subscription {
            endpoint: format!("urn:kivio:push:{}", Uuid::new_v4()),
            route_owner: Some("phone".into()),
            unified_push: Some(true),
            ..subscription()
        };
        file.register("a", sub.clone(), true, 100).unwrap();
        let old = file.devices[0].generation.clone();
        file.register("b", sub.clone(), true, 101).unwrap();
        assert_eq!(file.devices[0].generation, old);
        assert_eq!(file.devices[0].client, "b");
        let mut other = sub.clone();
        other.route_owner = Some("other".into());
        assert!(file.register("c", other, true, 102).is_err());
        let changed = Subscription {
            keys: subscription().keys,
            ..sub
        };
        file.register("c", changed, true, 103).unwrap();
        assert_eq!(file.devices.len(), 1);
        assert_ne!(file.devices[0].generation, old);
    }

    #[test]
    fn only_persists_in_owner_private_file() {
        use crate::kivio_link::ownership::ServerOwnershipGuard;
        let dir = tempfile::tempdir().unwrap();
        let owner = ServerOwnershipGuard::acquire(dir.path()).unwrap();
        let permit = owner.write_permit();
        let path = kivio_link_dir(dir.path()).join("web-push.json");
        let gateway =
            Arc::new(RemoteWebGateway::load_isolated(dir.path().join("remote_web")).unwrap());
        let service = PushService {
            path: path.clone(),
            permit,
            data: Mutex::default(),
            wake: Notify::new(),
            environment: "test".into(),
            gateway,
            host: Arc::new(TestPushHost),
        };
        service
            .edit(|file| {
                file.signing_key = crypto::generate().unwrap();
                file.register("client", subscription(), true, 100)
            })
            .unwrap();
        let restored: PrivateFile = read_private_json(&path, "Web Push").unwrap().unwrap();
        assert!(restored == *service.data.lock());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o600);
            assert_eq!(
                path.parent()
                    .unwrap()
                    .metadata()
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o700
            );
        }
        drop(owner);
        assert!(service
            .edit(|file| {
                file.devices.clear();
                Ok(())
            })
            .is_err());
        assert!(restored == *service.data.lock());
    }
}
