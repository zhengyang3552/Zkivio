//! Installation routing for signed, sealed mobile notifications. The existing
//! host outbox remains responsible for durable, bounded retries and read checks.
mod apns;
#[cfg(test)]
mod isolation_tests;
use super::{authenticate_environment_bearer, authenticate_user, AppState};
use crate::{crypto::now_epoch_secs, db::StoredEnvironmentLink, error::ApiError, signer};
use axum::{
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    Json,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD as B64, Engine as _};
use kivio_link_proto::{env_issuer, host_key_thumbprint, verify_ed25519_jwt, JwtVerifyOptions};
use ring::{
    rand::SystemRandom,
    signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_FIXED_SIGNING},
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{collections::HashMap, path::PathBuf, sync::Arc};
use url::Url;
use uuid::Uuid;

const MAX_DEVICES: usize = 4096;
const MAX_LEASE: i64 = 24 * 60 * 60;
const SEND_TIMEOUT: u64 = 9;

fn unavailable() -> ApiError {
    ApiError::internal("Mobile delivery unavailable.")
}
fn invalid() -> ApiError {
    ApiError::bad_request("invalid_mobile_push", "Invalid mobile push request.")
}
fn disabled() -> ApiError {
    ApiError::not_found("mobile_push_unavailable", "No active mobile push route.")
}

fn prefix(raw: &str) -> Option<Url> {
    let url = Url::parse(raw).ok()?;
    let domain = url.domain()?;
    (url.as_str() == raw
        && url.scheme() == "https"
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
        && url.path().ends_with('/')
        && !url.path().contains('%')
        && domain.contains('.')
        && !domain.ends_with(".localhost"))
    .then_some(url)
}

fn configured() -> Option<Url> {
    prefix(&std::env::var("KIVIO_LINK_UNIFIEDPUSH_PREFIX").ok()?)
}

fn endpoint(base: &Url, raw: &str) -> Result<Url, ApiError> {
    let url = Url::parse(raw).map_err(|_| invalid())?;
    if raw.len() > 1000
        || url.as_str() != raw
        || url.origin() != base.origin()
        || !raw.starts_with(base.as_str())
        || url.fragment().is_some()
        || url.path() == base.path()
        || url.path().contains('%')
        || url.path().contains("//")
    {
        return Err(invalid());
    }
    Ok(url)
}

#[derive(Serialize, Deserialize, Clone)]
struct Route {
    id: String,
    account: String,
    environment: String,
    device: String,
    host: String,
    linked_at: String,
    channel: String,
    endpoint: String,
    #[serde(default)]
    zh: bool,
    #[serde(default)]
    bundle_id: String,
    #[serde(default)]
    environment_kind: String,
    expires: i64,
    delivered: Vec<(String, i64)>,
}

impl Route {
    fn matches(&self, link: &StoredEnvironmentLink, device: &str) -> bool {
        self.account == link.user_id
            && self.environment == link.environment_id
            && self.device == device
            && self.linked_at == link.linked_at
            && self.host == link.environment_public_key
    }
}

#[derive(Serialize, Deserialize)]
struct Vault {
    schema: u8,
    vapid: String,
    routes: Vec<Route>,
}

impl Vault {
    fn key(&self) -> Result<EcdsaKeyPair, ApiError> {
        let key = B64.decode(&self.vapid).map_err(|_| unavailable())?;
        EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &key, &SystemRandom::new())
            .map_err(|_| unavailable())
    }

    fn generate() -> Result<Self, ApiError> {
        let key =
            EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &SystemRandom::new())
                .map_err(|_| unavailable())?;
        Ok(Self {
            schema: 1,
            vapid: B64.encode(key.as_ref()),
            routes: Vec::new(),
        })
    }

    fn register(
        &mut self,
        link: &StoredEnvironmentLink,
        device: &str,
        endpoint: String,
        request: &Registration,
        lease: i64,
        now: i64,
    ) -> Result<String, ApiError> {
        if request.channel == "unifiedPush"
            && self
                .routes
                .iter()
                .any(|r| r.endpoint == endpoint && !r.matches(link, device))
        {
            return Err(invalid());
        }
        // Retrying registration must not rotate the Host's opaque route or
        // discard already delivered notice IDs. Endpoint/key changes still rotate.
        if let Some(existing) = self.routes.iter_mut().find(|r| {
            r.matches(link, device)
                && r.expires > now
                && r.endpoint == endpoint
                && r.channel == request.channel
                && r.bundle_id == request.bundle_id.as_deref().unwrap_or_default()
                && r.environment_kind == request.environment.as_deref().unwrap_or_default()
        }) {
            existing.expires = now + lease.clamp(1, MAX_LEASE);
            existing.zh = request.zh.unwrap_or(false);
            return Ok(existing.id.clone());
        }
        self.routes.retain(|r| {
            !r.matches(link, device)
                && !(request.channel == "apns"
                    && r.channel == request.channel
                    && r.endpoint == endpoint
                    && (r.account != link.user_id || r.environment == link.environment_id))
        });
        if self.routes.len() >= MAX_DEVICES
            || self
                .routes
                .iter()
                .filter(|r| r.account == link.user_id)
                .count()
                >= 64
        {
            return Err(ApiError::too_many_requests(
                "mobile_push_limit",
                "Too many active registrations.",
            ));
        }
        let id = format!("urn:kivio:push:{}", Uuid::new_v4());
        self.routes.push(Route {
            id: id.clone(),
            account: link.user_id.clone(),
            environment: link.environment_id.clone(),
            device: device.to_owned(),
            host: link.environment_public_key.clone(),
            linked_at: link.linked_at.clone(),
            channel: request.channel.clone(),
            zh: request.zh.unwrap_or(false),
            bundle_id: request.bundle_id.clone().unwrap_or_default(),
            environment_kind: request.environment.clone().unwrap_or_default(),
            endpoint,
            expires: now + lease.clamp(1, MAX_LEASE),
            delivered: Vec::new(),
        });
        Ok(id)
    }
}

#[derive(Default)]
pub(super) struct Registry {
    cache: Option<Vault>,
    apple: Option<apns::Token>,
    busy: HashMap<(String, String), i64>,
}

fn path(state: &AppState) -> PathBuf {
    state
        .config
        .signing_key_path
        .with_file_name("mobile-push.json")
}

impl Registry {
    fn read<T>(
        &mut self,
        state: &AppState,
        action: impl FnOnce(&Vault) -> Result<T, ApiError>,
    ) -> Result<T, ApiError> {
        // A stale route is a normal read miss. Keep the loaded vault even on
        // rejection since a read cannot have changed any user's registration.
        self.edit(state, |file| Ok((action(file), false)))?
    }

    fn edit<T>(
        &mut self,
        state: &AppState,
        action: impl FnOnce(&mut Vault) -> Result<(T, bool), ApiError>,
    ) -> Result<T, ApiError> {
        let path = path(state);
        let mut changed = false;
        // Move the cached vault into this transaction. On an edit or write
        // failure, discard partial changes and reload the last atomic commit.
        let mut file = if let Some(existing) = self.cache.take() {
            existing
        } else if path.try_exists().map_err(|_| unavailable())? {
            signer::set_file_0600(&path).map_err(|_| unavailable())?;
            let bytes = std::fs::read(&path).map_err(|_| unavailable())?;
            let stored: Vault = serde_json::from_slice(&bytes).map_err(|_| unavailable())?;
            if stored.schema != 1 {
                return Err(unavailable());
            }
            stored.key()?;
            stored
        } else {
            changed = true;
            Vault::generate()?
        };
        let now = now_epoch_secs();
        let size = file.routes.len();
        file.routes.retain(|r| r.expires > now);
        changed |= size != file.routes.len();
        let (output, dirty) = action(&mut file)?;
        if changed || dirty {
            signer::write_private_atomic(
                &path,
                &serde_json::to_vec(&file).map_err(|_| unavailable())?,
            )
            .map_err(|_| unavailable())?;
        }
        self.cache = Some(file);
        Ok(output)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Registration {
    action: String,
    channel: String,
    route: Option<String>,
    endpoint: Option<String>,
    zh: Option<bool>,
    bundle_id: Option<String>,
    environment: Option<String>,
    lease: Option<i64>,
}

pub(super) async fn configure(
    State(state): State<Arc<AppState>>,
    Path(environment): Path<String>,
    headers: HeaderMap,
    Json(request): Json<Registration>,
) -> Result<Json<Value>, ApiError> {
    let canonical = format!("/api/v1/environments/{environment}/mobile-push");
    let (session, _, proof) = authenticate_user(&state, &headers, "POST", &canonical)?;
    let device = proof.ok_or_else(invalid)?.thumbprint;
    let response = state
        .with_mobile(move |state, registry| {
            let link = state
                .db
                .get_environment_link_for_user(&session.user.user_id, &environment)
                .map_err(|_| unavailable())?
                .ok_or_else(disabled)?;
            // New providers require their own token custody and verified sender, never
            // reinterpret an APNs or FCM token as a UnifiedPush URL.
            let base = configured();
            let supported = match request.channel.as_str() {
                "unifiedPush" => base.is_some(),
                "apns" => apns::Config::load(state).is_some_and(|c| c.accepts(&request)),
                _ => false,
            };
            if (!link.notifications_enabled || !supported) && request.action != "remove" {
                return Ok(json!({"available":false}));
            }
            registry.edit(state, |file| match request.action.as_str() {
                "status" => {
                    let registration = file.routes.iter().find(|r| {
                        r.matches(&link, &device)
                            && r.channel == request.channel
                            && Some(&r.id) == request.route.as_ref()
                            && match r.channel.as_str() {
                                "unifiedPush" => base
                                    .as_ref()
                                    .is_some_and(|u| endpoint(u, &r.endpoint).is_ok()),
                                "apns" => {
                                    Some(&r.bundle_id) == request.bundle_id.as_ref()
                                        && Some(&r.environment_kind) == request.environment.as_ref()
                                }
                                _ => false,
                            }
                    });
                    let mut response = json!({
                        "available": true, "registered": registration.is_some(),
                        "maxLeaseSeconds": MAX_LEASE,
                        "leaseUntil": registration.map(|r| r.expires * 1000),
                    });
                    if request.channel == "unifiedPush" {
                        response["publicKey"] = json!(B64.encode(file.key()?.public_key()));
                    }
                    Ok((response, false))
                }
                "register" => {
                    let raw = request.endpoint.as_deref().ok_or_else(invalid)?;
                    let url = match request.channel.as_str() {
                        "unifiedPush" => endpoint(&base.ok_or_else(disabled)?, raw)?.to_string(),
                        "apns" if apns::valid_device(raw) => raw.to_owned(),
                        _ => return Err(invalid()),
                    };
                    let ttl = request.lease.filter(|x| *x > 0).ok_or_else(invalid)?;
                    let now = now_epoch_secs();
                    let route = file.register(&link, &device, url, &request, ttl, now)?;
                    Ok((
                        json!({
                            "available": true, "route": route, "maxLeaseSeconds": MAX_LEASE,
                            "leaseUntil": (now + ttl.min(MAX_LEASE)) * 1000,
                        }),
                        true,
                    ))
                }
                "remove" => {
                    let id = request.route.ok_or_else(invalid)?;
                    let previous = file.routes.len();
                    file.routes
                        .retain(|r| r.id != id || !r.matches(&link, &device));
                    Ok((json!({"removed":true}), file.routes.len() != previous))
                }
                _ => Err(invalid()),
            })
        })
        .await?;
    Ok(Json(response))
}

#[derive(Deserialize)]
pub(super) struct Publish {
    proof: String,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Event {
    jti: String,
    iat: i64,
    exp: i64,
    environment_id: String,
    route: String,
    device: String,
    notice: String,
    kind: String,
    ttl: i64,
    ciphertext: String,
}

fn vapid(key: &EcdsaKeyPair, audience: &str, now: i64) -> Result<String, ApiError> {
    let header = B64.encode(br#"{"typ":"JWT","alg":"ES256"}"#);
    let claims =
        json!({"aud":audience,"exp":now+3600,"sub":"https://github.com/kivio-app/kivio/issues"});
    let input = format!("{header}.{}", B64.encode(claims.to_string()));
    let sig = key
        .sign(&SystemRandom::new(), input.as_bytes())
        .map_err(|_| unavailable())?;
    Ok(format!(
        "vapid t={input}.{}, k={}",
        B64.encode(sig),
        B64.encode(key.public_key())
    ))
}

struct Delivery {
    request: reqwest::RequestBuilder,
    key: (String, String),
    expires: i64,
}

pub(super) async fn publish(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(request): Json<Publish>,
) -> Result<StatusCode, ApiError> {
    let credential = authenticate_environment_bearer(&state, &headers)?;
    let now = now_epoch_secs();
    let issuer = env_issuer(&credential.environment_id);
    let opts = JwtVerifyOptions::new(
        &credential.environment_public_key,
        "kivio-mobile-push+jwt",
        &issuer,
        &state.config.public_url.relay_issuer,
        now,
    );
    let event: Event = verify_ed25519_jwt(&request.proof, &opts).map_err(|_| invalid())?;
    let notice = Uuid::parse_str(&event.notice).map_err(|_| invalid())?;
    if credential.environment_id != event.environment_id
        || !(1..=300).contains(&event.ttl)
        || event.exp <= now
        || !matches!(
            event.kind.as_str(),
            "completed" | "interrupted" | "failed" | "approval" | "question" | "dismiss"
        )
        || event.ciphertext.len() > 5500
    {
        return Err(invalid());
    }
    let delivery = state
        .with_mobile(move |state, registry| {
            // Check expiry and the current binding after waiting for the vault.
            let now = now_epoch_secs();
            let ttl = (event.iat + event.ttl - now).min(300);
            if event.exp <= now || ttl <= 0 {
                return Ok(None);
            }
            let link = state
                .db
                .get_environment_link_for_user(&credential.user_id, &event.environment_id)
                .map_err(|_| unavailable())?
                .ok_or_else(disabled)?;
            if !link.notifications_enabled
                || link.environment_public_key != credential.environment_public_key
            {
                return Err(disabled());
            }
            let tp = host_key_thumbprint(&link.environment_public_key).ok_or_else(invalid)?;
            if !state
                .db
                .consume_proof_jti(&format!("push:{tp}"), &event.jti, event.iat, event.exp + 61)
                .map_err(|_| unavailable())?
            {
                return Err(invalid());
            }
            let body = B64.decode(&event.ciphertext).map_err(|_| invalid())?;
            if !(103..=4096).contains(&body.len()) {
                return Err(invalid());
            }
            let base = configured();
            let delivery_id = if event.kind == "dismiss" {
                format!("dismiss:{}", event.notice)
            } else {
                event.notice.clone()
            };
            let key = (event.route.clone(), delivery_id);
            let dedupe_id = key.1.clone();
            let option = registry.read(state, |file| {
                let device = file
                    .routes
                    .iter()
                    .find(|r| r.id == event.route && r.matches(&link, &event.device))
                    .ok_or_else(disabled)?;
                if device.delivered.iter().any(|(id, _)| id == &dedupe_id) {
                    return Ok(None);
                }
                let sender = match device.channel.as_str() {
                    "unifiedPush" => {
                        let target = endpoint(&base.ok_or_else(disabled)?, &device.endpoint)?;
                        let auth =
                            vapid(&file.key()?, &target.origin().ascii_serialization(), now)?;
                        Some(
                            state
                                .http_client
                                .post(target)
                                .header("Authorization", auth)
                                .header("Content-Type", "application/octet-stream")
                                .header("Content-Encoding", "aes128gcm")
                                .header("TTL", ttl.to_string())
                                .header("Topic", notice.simple().to_string())
                                .body(body),
                        )
                    }
                    "apns" => None,
                    _ => return Err(disabled()),
                };
                Ok(Some((device.clone(), sender)))
            })?;
            let Some((device, req)) = option else {
                return Ok(None);
            };
            let request = if let Some(request) = req {
                request
            } else {
                apns::Config::load(state).ok_or_else(disabled)?.request(
                    &state.http_client,
                    &mut registry.apple,
                    &device,
                    &event,
                    now,
                    ttl,
                )?
            };
            registry.busy.retain(|_, deadline| *deadline > now);
            if registry.busy.contains_key(&key) {
                return Err(ApiError::new(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "mobile_push_in_progress",
                    "mobile_push_in_progress",
                    "Notification already in progress.",
                ));
            }
            registry
                .busy
                .insert(key.clone(), now + SEND_TIMEOUT as i64 + 2);
            Ok(Some(Delivery {
                request,
                key,
                expires: now + ttl,
            }))
        })
        .await?;
    let Some(Delivery {
        request,
        key,
        expires,
    }) = delivery
    else {
        return Ok(StatusCode::NO_CONTENT);
    };
    let delivered = request
        .timeout(std::time::Duration::from_secs(SEND_TIMEOUT))
        .send()
        .await;
    let status = match delivered {
        Ok(reply)
            if reply.status() == StatusCode::BAD_REQUEST
                && reply.version() == reqwest::Version::HTTP_2 =>
        {
            match reply
                .json::<Value>()
                .await
                .ok()
                .and_then(|v| v["reason"].as_str().map(str::to_owned))
                .as_deref()
            {
                Some("BadDeviceToken" | "DeviceTokenNotForTopic") => Some(StatusCode::GONE),
                _ => Some(StatusCode::BAD_REQUEST),
            }
        }
        Ok(reply) => Some(reply.status()),
        Err(_) => None,
    };
    state
        .with_mobile(move |state, registry| {
            registry.busy.remove(&key);
            let status = status.ok_or_else(unavailable)?;
            if status.is_success() || matches!(status, StatusCode::GONE | StatusCode::NOT_FOUND) {
                registry.edit(state, |file| {
                    let (id, notice) = key;
                    let Some(index) = file.routes.iter().position(|r| r.id == id) else {
                        return Ok(((), false));
                    };
                    if status.is_success() {
                        let delivered = &mut file.routes[index].delivered;
                        let now = now_epoch_secs();
                        delivered.retain(|(_, until)| *until > now);
                        if delivered.len() >= 512 {
                            delivered.remove(0);
                        }
                        delivered.push((notice, expires));
                    } else {
                        file.routes.remove(index);
                    }
                    Ok(((), true))
                })?;
                if status.is_success() {
                    return Ok(StatusCode::NO_CONTENT);
                }
                return Ok(StatusCode::GONE);
            }
            Ok(
                if status.is_server_error()
                    || matches!(
                        status,
                        StatusCode::TOO_MANY_REQUESTS | StatusCode::REQUEST_TIMEOUT
                    )
                {
                    StatusCode::SERVICE_UNAVAILABLE
                } else {
                    StatusCode::BAD_REQUEST
                },
            )
        })
        .await
}

impl AppState {
    // Wait asynchronously before scheduling disk work. A busy vault can use
    // one blocking worker, and the HTTP send must happen outside this guard.
    async fn with_mobile<T: Send + 'static>(
        self: &Arc<Self>,
        work: impl FnOnce(&AppState, &mut Registry) -> Result<T, ApiError> + Send + 'static,
    ) -> Result<T, ApiError> {
        let state = self.clone();
        let mut registry = self.mobile.clone().lock_owned().await;
        tokio::task::spawn_blocking(move || work(&state, &mut registry))
            .await
            .map_err(|_| unavailable())?
    }

    pub(super) async fn prune_mobile_environment(
        self: &Arc<Self>,
        account: String,
        environment: String,
    ) {
        let _ = self
            .with_mobile(move |state, registry| {
                if !path(state).exists() {
                    return Ok(());
                }
                // A different registration can win the race with unlink/disable.
                let link = state
                    .db
                    .get_environment_link_for_user(&account, &environment)
                    .map_err(|_| unavailable())?
                    .filter(|link| link.notifications_enabled);
                registry.edit(state, |file| {
                    let previous = file.routes.len();
                    file.routes.retain(|route| {
                        route.account != account
                            || route.environment != environment
                            || link
                                .as_ref()
                                .is_some_and(|active| route.matches(active, &route.device))
                    });
                    Ok(((), previous != file.routes.len()))
                })
            })
            .await;
    }

    pub(crate) async fn prune_mobile_routes(self: &Arc<Self>) {
        let _ = self
            .with_mobile(|state, registry| {
                if !path(state).exists() {
                    return Ok(());
                }
                registry.edit(state, |file| {
                    let previous = file.routes.len();
                    if previous == 0 {
                        return Ok(((), false));
                    }
                    let links = state.db.notification_links().map_err(|_| unavailable())?;
                    file.routes.retain(|route| {
                        links
                            .get(&(route.account.clone(), route.environment.clone()))
                            .is_some_and(|link| {
                                link.environment_public_key == route.host
                                    && link.linked_at == route.linked_at
                            })
                    });
                    Ok(((), previous != file.routes.len()))
                })
            })
            .await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn renewing_keeps_route_and_receipts_but_rotation_invalidates_old_route() {
        let mut vault = Vault::generate().unwrap();
        let mut link = StoredEnvironmentLink {
            user_id: "account".into(),
            environment_id: "host".into(),
            label: "".into(),
            environment_public_key: "host-key".into(),
            endpoint: kivio_link_proto::ManagedEndpointDto {
                http_base_url: "https://host.example".into(),
                ws_base_url: "wss://host.example".into(),
                provider_kind: "managed".into(),
            },
            notifications_enabled: true,
            managed_tunnels_enabled: true,
            hold_webhooks_while_offline: false,
            cached_descriptor: None,
            linked_at: "first".into(),
            generation: 1,
            ready_at: None,
            tunnel_released_at: None,
        };
        let request: Registration =
            serde_json::from_value(json!({"action":"register","channel":"unifiedPush"})).unwrap();
        let endpoint = "https://push.example/lab/one";
        let route = vault
            .register(&link, "phone", endpoint.into(), &request, 60, 100)
            .unwrap();
        vault.routes[0].delivered.push(("event".into(), 101));
        let renewed = vault
            .register(&link, "phone", endpoint.into(), &request, 999999, 110)
            .unwrap();
        assert_eq!(route, renewed);
        assert_eq!(vault.routes[0].expires, 110 + 86400);
        assert_eq!(vault.routes[0].delivered.len(), 1);
        assert!(vault
            .register(&link, "other", endpoint.into(), &request, 60, 111)
            .is_err());
        let rotated = vault
            .register(
                &link,
                "phone",
                "https://push.example/lab/two".into(),
                &request,
                60,
                112,
            )
            .unwrap();
        assert_ne!(rotated, route);
        assert_eq!(vault.routes.len(), 1);
        assert!(vault.routes[0].delivered.is_empty());
        link.linked_at = "second".into();
        assert!(!vault.routes[0].matches(&link, "phone"));
    }

    #[test]
    fn native_registration_is_confined_to_the_operators_exact_https_prefix() {
        let base = prefix("https://push.example/lab/").unwrap();
        assert!(endpoint(&base, "https://push.example/lab/target").is_ok());
        for raw in [
            "http://push.example/lab/a",
            "https://push.example/lab/../admin",
            "https://push.example/lab/%2e%2e/other",
            "https://push.example/lab/a#b",
            "https://push.example@evil.example/lab/x",
            "https://push.example:445/lab/x",
            "https://push.example/lab/",
            "https://push.example/lab//other",
        ] {
            assert!(endpoint(&base, raw).is_err());
        }
        for raw in [
            "http://push.example/",
            "https://127.0.0.1/",
            "https://x.localhost/",
            "https://user@push.example/",
            "https://push.example/no-slash",
        ] {
            assert!(prefix(raw).is_none());
        }
    }
}
