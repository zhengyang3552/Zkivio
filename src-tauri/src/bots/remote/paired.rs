//! A browser already authorized on both hosts may introduce one task. The
//! destination stages the body over its authenticated RPC, not over this channel.
//! Only signed polls by the original host can release it. A poll is also a
//! status lookup; it can never carry a new task, change its address or grant a
//! general host link. Every answer is encrypted for that individual poll.
use super::{
    digest,
    workbench::{self, Route},
    Request,
};
use crate::{
    bots::{
        service,
        store::{now_secs, BotStore},
    },
    host::{AppHandle, Manager},
    kivio_link::crypto::{
        decode_pem_or_b64_ed25519_public_key, verify_relay_ed25519_jwt, EnvironmentSigningKey,
    },
    peer_handoff::ensure_service,
    remote_web::{full_session_active, RemoteWebGateway},
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD as B64, Engine};
use ring::{aead, agreement, hkdf, rand::SystemRandom};
use rusqlite::{params, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{sync::Arc, time::Duration};
use url::{Host, Url};
use uuid::Uuid;

const INTRO: &str = "kivio-transfer-introduction-v1";
const POLL: &str = "kivio-transfer-poll-v1";
const RESULT: &str = "kivio-transfer-result-v1";
const DENIED: &str = "Invalid or expired task authorization";
const TTL: i64 = 24 * 3600;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Proof {
    base_url: String,
    target_key: String,
    proof: String,
}

pub(super) fn origin(raw: &str) -> Result<String, String> {
    let u = Url::parse(raw).map_err(|_| DENIED)?;
    if !u.username().is_empty()
        || u.password().is_some()
        || u.query().is_some()
        || u.fragment().is_some()
        || u.path() != "/"
        || raw.trim_end_matches('/') != u.origin().ascii_serialization()
    {
        return Err(DENIED.into());
    }
    let local = match u.host() {
        Some(Host::Ipv4(ip)) => {
            ip.is_loopback()
                || ip.is_private()
                || crate::peer_handoff::is_tailnet_host(&ip.to_string())
        }
        Some(Host::Ipv6(ip)) => {
            ip.is_loopback()
                || ip.is_unique_local()
                || crate::peer_handoff::is_tailnet_host(&ip.to_string())
        }
        Some(Host::Domain(host)) => host == "localhost",
        None => false,
    };
    if u.scheme() != "https" && !(u.scheme() == "http" && local) {
        return Err(DENIED.into());
    }
    Ok(u.origin().ascii_serialization())
}

fn identity(app: &AppHandle) -> Result<(Uuid, EnvironmentSigningKey), String> {
    let gateway = app.try_state::<Arc<RemoteWebGateway>>().ok_or(DENIED)?;
    Ok((
        ensure_service(app)?.store().environment_id(),
        gateway.kivio_link().connector().signing_key().clone(),
    ))
}

pub(super) fn identify(app: &AppHandle) -> Result<Value, String> {
    let (env, key) = identity(app)?;
    Ok(json!({"status":"paired","sourceEnvironmentId":env,"sourceKey":key.public_key_pem()}))
}

fn binding(
    route: &Route,
    source: Uuid,
    source_key: &str,
    target_key: &str,
    origin: &str,
    body: &str,
) -> String {
    digest(&[
        INTRO,
        &route.request_id.to_string(),
        &source.to_string(),
        source_key,
        &route.bot_id,
        &route.home_conversation_id,
        &route.environment_id.to_string(),
        target_key,
        &route.to_bot_id,
        &route.to_home_conversation_id,
        &route.purpose,
        origin,
        body,
    ])
}

fn signed(
    key: &EnvironmentSigningKey,
    typ: &str,
    from: Uuid,
    to: Uuid,
    jti: &str,
    payload: Value,
) -> Result<String, String> {
    let now = now_secs();
    key.sign_jwt(
        typ,
        &json!({"iss":from,"aud":to,"jti":jti,"payload":payload,"iat":now,"exp":now+90}),
    )
}

fn verify(
    token: &str,
    key: &str,
    typ: &str,
    from: Uuid,
    to: Uuid,
) -> Result<(Value, String), String> {
    let (claims, jti) = verify_relay_ed25519_jwt::<Value>(
        token,
        key,
        typ,
        Some(&from.to_string()),
        Some(&to.to_string()),
        now_secs(),
        30,
    )
    .map_err(|_| DENIED)?;
    Ok((claims["payload"].clone(), jti))
}

fn valid(app: &AppHandle, session: Option<Uuid>, expires: i64) -> bool {
    now_secs() < expires && session.is_none_or(|id| full_session_active(app, id))
}

pub(super) fn prepare(
    app: &AppHandle,
    route: &Route,
    session: Option<Uuid>,
    source: Uuid,
    source_key: &str,
    url: &str,
    body: &str,
) -> Result<Value, String> {
    let (env, key) = identity(app)?;
    let base = origin(url)?;
    let store = &service(app).store;
    if env != route.environment_id
        || source == env
        || !workbench::same_home(store, &route.to_bot_id, &route.to_home_conversation_id)
        || source_key.len() > 512
        || decode_pem_or_b64_ed25519_public_key(source_key).is_err()
    {
        return Err(DENIED.into());
    }
    let target_key = key.public_key_pem();
    let hash = binding(route, source, source_key, target_key, &base, body);
    let operation = route.operation();
    let expiry = now_secs() + TTL;
    let expires=store.with_conn(|db|{
        db.execute("INSERT INTO bot_transfer_grants(operation,binding,source_environment,source_key_hash,target_bot,target_home,purpose,session_id,expires_at,original_body)
            VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10) ON CONFLICT(operation) DO NOTHING",
            params![operation,hash,source.to_string(),digest(&[source_key]),route.to_bot_id,route.to_home_conversation_id,route.purpose,session.map(|s|s.to_string()),expiry,body])
            .map_err(|e|e.to_string())?;
        db.query_row("SELECT expires_at FROM bot_transfer_grants WHERE operation=?1 AND binding=?2 AND session_id IS ?3",
            params![operation,hash,session.map(|s|s.to_string())], |r|r.get(0)).map_err(|_|DENIED.into())
    })?;
    if !valid(app, session, expires) {
        return Err(DENIED.into());
    }
    let proof = signed(
        &key,
        INTRO,
        env,
        source,
        &operation,
        json!({"binding":hash,"expires":expires}),
    )?;
    Ok(json!({"targetKey":target_key,"proof":proof}))
}

pub(super) struct Outgoing {
    origin: String,
    key_hash: String,
    pub(super) binding: String,
    session: Option<Uuid>,
    expires: i64,
}

pub(super) fn authorize_route(
    app: &AppHandle,
    route: &Route,
    session: Option<Uuid>,
    body: &str,
    proof: Proof,
) -> Result<Outgoing, String> {
    let (source, key) = identity(app)?;
    let base = origin(&proof.base_url)?;
    let hash = binding(
        route,
        source,
        key.public_key_pem(),
        &proof.target_key,
        &base,
        body,
    );
    let (signed, id) = verify(
        &proof.proof,
        &proof.target_key,
        INTRO,
        route.environment_id,
        source,
    )?;
    let expires = signed["expires"].as_i64().ok_or(DENIED)?;
    if id != route.operation()
        || signed["binding"] != hash
        || expires > now_secs() + TTL + 30
        || !valid(app, session, expires)
    {
        return Err(DENIED.into());
    }
    Ok(Outgoing {
        origin: base,
        key_hash: digest(&[&proof.target_key]),
        binding: hash,
        session,
        expires,
    })
}

fn session(id: Option<String>) -> Result<Option<Uuid>, String> {
    id.map(|s| s.parse::<Uuid>().map_err(|_| DENIED.to_owned()))
        .transpose()
}

pub(super) fn outgoing(store: &BotStore, op: &str) -> Result<Option<Outgoing>, String> {
    store.with_conn(|db| {
        let row=db.query_row("SELECT origin,target_key_hash,binding,session_id,expires_at FROM bot_transfer_routes WHERE operation=?1",
            [op],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?))).optional().map_err(|e|e.to_string())?;
        row.map(|(origin,key_hash,binding,id,expires)|Ok(Outgoing{origin,key_hash,binding,session:session(id)?,expires})).transpose()
    })
}

pub(super) fn expire(store: &BotStore) {
    let _ = store.with_conn(|db| {
        db.execute(
            "DELETE FROM bot_transfer_grants WHERE expires_at<=?1",
            [now_secs()],
        )
        .map(|_| ())
        .map_err(|e| e.to_string())
    });
}

impl Outgoing {
    pub(super) fn active(&self, app: &AppHandle) -> bool {
        valid(app, self.session, self.expires)
    }
    pub(super) fn store(&self, db: &rusqlite::Connection, operation: &str) -> Result<(), String> {
        db.execute("INSERT INTO bot_transfer_routes(operation,origin,target_key_hash,binding,session_id,expires_at) VALUES(?1,?2,?3,?4,?5,?6)",
            params![operation,self.origin,self.key_hash,self.binding,self.session.map(|s|s.to_string()),self.expires])
            .map(|_|()).map_err(|e|e.to_string())
    }
    pub(super) async fn poll(
        &self,
        app: &AppHandle,
        target: Uuid,
        operation: &str,
    ) -> Result<Value, String> {
        let (source, key) = identity(app)?;
        let base = origin(&self.origin)?;
        let (private, public) = ephemeral()?;
        let nonce = Uuid::new_v4().to_string();
        let proof = signed(
            &key,
            POLL,
            source,
            target,
            &nonce,
            json!({"binding":self.binding,"ephemeral":public}),
        )?;
        let mut response = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(10))
            .build()
            .map_err(|_| DENIED)?
            .post(format!("{base}/api/v1/bots/transfer"))
            .header("x-remote-client", "1")
            .header("Origin", &base)
            .json(&json!({"operation":operation,"proof":proof,"sourceKey":key.public_key_pem()}))
            .send()
            .await
            .map_err(|_| "Task destination offline")?;
        if !response.status().is_success() {
            return Err(DENIED.into());
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| DENIED)? {
            if bytes.len() + chunk.len() > 512 * 1024 {
                return Err(DENIED.into());
            }
            bytes.extend_from_slice(&chunk);
        }
        let reply: Value = serde_json::from_slice(&bytes).map_err(|_| DENIED)?;
        let target_key = reply["targetKey"].as_str().ok_or(DENIED)?;
        if digest(&[target_key]) != self.key_hash {
            return Err(DENIED.into());
        }
        let (payload, id) = verify(
            reply["proof"].as_str().ok_or(DENIED)?,
            target_key,
            RESULT,
            target,
            source,
        )?;
        if id != nonce {
            return Err(DENIED.into());
        }
        open(private, &payload, &nonce)
    }
}

// Both ephemeral keys are signed. The per-request random challenge binds the
// HKDF output to this exchange. No session token or private key leaves a host.
fn ephemeral() -> Result<(agreement::EphemeralPrivateKey, String), String> {
    let private =
        agreement::EphemeralPrivateKey::generate(&agreement::X25519, &SystemRandom::new())
            .map_err(|_| DENIED)?;
    let public = private.compute_public_key().map_err(|_| DENIED)?;
    Ok((private, B64.encode(public.as_ref())))
}

fn shared(
    private: agreement::EphemeralPrivateKey,
    other: &str,
    challenge: &str,
) -> Result<aead::LessSafeKey, String> {
    let public = agreement::UnparsedPublicKey::new(
        &agreement::X25519,
        B64.decode(other).map_err(|_| DENIED)?,
    );
    agreement::agree_ephemeral(private, &public, |secret| {
        let prk = hkdf::Salt::new(hkdf::HKDF_SHA256, challenge.as_bytes()).extract(secret);
        let mut key = [0; 32];
        prk.expand(&[RESULT.as_bytes()], hkdf::HKDF_SHA256)?
            .fill(&mut key)?;
        aead::UnboundKey::new(&aead::AES_256_GCM, &key).map(aead::LessSafeKey::new)
    })
    .and_then(|r| r)
    .map_err(|_| DENIED.into())
}

fn seal(other: &str, value: &Value, challenge: &str) -> Result<Value, String> {
    let (private, public) = ephemeral()?;
    let key = shared(private, other, challenge)?;
    let mut ciphertext = serde_json::to_vec(value).map_err(|_| DENIED)?;
    let mut nonce = [0; 12];
    ring::rand::SecureRandom::fill(&SystemRandom::new(), &mut nonce).map_err(|_| DENIED)?;
    key.seal_in_place_append_tag(
        aead::Nonce::assume_unique_for_key(nonce),
        aead::Aad::from(challenge.as_bytes()),
        &mut ciphertext,
    )
    .map_err(|_| DENIED)?;
    Ok(json!({"ephemeral":public,"nonce":B64.encode(nonce),"ciphertext":B64.encode(ciphertext)}))
}

fn open(
    private: agreement::EphemeralPrivateKey,
    payload: &Value,
    challenge: &str,
) -> Result<Value, String> {
    let key = shared(
        private,
        payload["ephemeral"].as_str().ok_or(DENIED)?,
        challenge,
    )?;
    let nonce = B64
        .decode(payload["nonce"].as_str().ok_or(DENIED)?)
        .map_err(|_| DENIED)?;
    let mut data = B64
        .decode(payload["ciphertext"].as_str().ok_or(DENIED)?)
        .map_err(|_| DENIED)?;
    let clear = key
        .open_in_place(
            aead::Nonce::try_assume_unique_for_key(&nonce).map_err(|_| DENIED)?,
            aead::Aad::from(challenge.as_bytes()),
            &mut data,
        )
        .map_err(|_| DENIED)?;
    serde_json::from_slice(clear).map_err(|_| DENIED.into())
}

struct Grant {
    binding: String,
    source: String,
    key_hash: String,
    bot: String,
    home: String,
    purpose: String,
    session_id: Option<String>,
    expires: i64,
    body: Option<String>,
    closed_reason: Option<String>,
}

pub(crate) async fn exchange(app: &AppHandle, payload: Value) -> Result<Value, String> {
    let op = payload["operation"]
        .as_str()
        .filter(|s| s.len() == 64)
        .ok_or(DENIED)?;
    let key = payload["sourceKey"].as_str().ok_or(DENIED)?;
    let bots = service(app);
    let grant=bots.store.with_conn(|db|{
        db.query_row("SELECT binding,source_environment,source_key_hash,target_bot,target_home,purpose,session_id,expires_at,original_body,closed_reason
            FROM bot_transfer_grants WHERE operation=?1",[op],|r|Ok(Grant{
                binding:r.get(0)?,source:r.get(1)?,key_hash:r.get(2)?,bot:r.get(3)?,home:r.get(4)?,
                purpose:r.get(5)?,session_id:r.get(6)?,expires:r.get(7)?,body:r.get(8)?,closed_reason:r.get(9)?,
            })).map_err(|_|DENIED.to_owned())
    })?;
    if grant.key_hash != digest(&[key]) {
        return Err(DENIED.into());
    }
    let (target, signer) = identity(app)?;
    let source = grant.source.parse().map_err(|_| DENIED)?;
    let (request, nonce) = verify(
        payload["proof"].as_str().ok_or(DENIED)?,
        key,
        POLL,
        source,
        target,
    )?;
    if request["binding"] != grant.binding {
        return Err(DENIED.into());
    }
    let other = request["ephemeral"].as_str().ok_or(DENIED)?;
    let session = session(grant.session_id)?;
    let active = || {
        valid(app, session, grant.expires)
            .then_some(())
            .ok_or(DENIED)
    };
    let result = if active().is_err() {
        json!({"phase":"revoked"})
    } else if let Some(reason) = grant.closed_reason {
        json!({"phase":reason})
    } else {
        let origin = format!("remote_bot:{}", grant.binding);
        let intent = match grant.body {
            Some(body) => Request::Send {
                operation: op.to_owned(),
                to: grant.bot,
                expected_home: Some(grant.home),
                purpose: grant.purpose,
                subject: workbench::SUBJECT.into(),
                body,
            },
            None => Request::Status {
                operation: op.to_owned(),
            },
        };
        super::receive_request(app, origin, "用户转交", op.to_owned(), intent, active).await?
    };
    // Mail is committed first. A crash here is safe because the recipient
    // derives one immutable message ID before accepting a request.
    if let Some(phase @ ("queued" | "detached" | "revoked")) = result["phase"].as_str() {
        // A lost acknowledgement after detachment must replay the same refusal.
        // Recreating a topic cannot release its predecessor's staged request.
        let reason = (phase != "queued").then_some(phase);
        bots.store.with_conn(|db| {
            db.execute(
                "UPDATE bot_transfer_grants SET original_body=NULL,closed_reason=?2
                 WHERE operation=?1 AND original_body IS NOT NULL",
                params![op, reason],
            )
            .map(|_| ())
            .map_err(|e| e.to_string())
        })?;
    }
    let sealed = seal(other, &result, &nonce)?;
    let proof = signed(&signer, RESULT, target, source, &nonce, sealed)?;
    Ok(json!({"proof":proof,"targetKey":signer.public_key_pem()}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allows_only_direct_origins_without_secrets_or_paths() {
        for raw in [
            "http://127.0.0.1:4000",
            "http://localhost:4000",
            "http://[::1]",
            "http://192.168.1.2",
            "https://example.org",
        ] {
            assert_eq!(origin(raw).unwrap(), raw);
        }
        for raw in [
            "http://example.org",
            "http://8.8.8.8",
            "http://169.254.169.254",
            "file:///",
            "https://user:pass@example.org",
            "https://example.org/api",
            "https://example.org/?token=x",
            "https://example.org/#x",
            "http://localhost/../",
        ] {
            assert!(origin(raw).is_err(), "{raw}");
        }
    }

    #[test]
    fn signatures_bind_the_operation_host_and_message_type() {
        let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
        let key = EnvironmentSigningKey::generate().unwrap();
        let other = EnvironmentSigningKey::generate().unwrap();
        let payload = json!({"binding":"one-task"});
        let proof = signed(&key, INTRO, a, b, "operation", payload.clone()).unwrap();
        let pk = key.public_key_pem();
        assert_eq!(
            verify(&proof, pk, INTRO, a, b).unwrap(),
            (payload, "operation".into())
        );
        assert!(verify(&proof, pk, POLL, a, b).is_err());
        assert!(verify(&proof, pk, INTRO, b, a).is_err());
        assert!(verify(&proof, other.public_key_pem(), INTRO, a, b).is_err());
        let expired = key
            .sign_jwt(
                INTRO,
                &json!({"iss":a,"aud":b,"iat":now_secs()-300,"exp":now_secs()-100,"jti":"old"}),
            )
            .unwrap();
        assert!(verify(&expired, pk, INTRO, a, b).is_err());
    }

    #[test]
    fn replies_are_confidential_and_bound_to_the_individual_poll() {
        let answer = json!({"phase":"completed","detail":"private text"});
        let (private, public) = ephemeral().unwrap();
        let sealed = seal(&public, &answer, "request").unwrap();
        assert!(!sealed.to_string().contains("private text"));
        assert_eq!(open(private, &sealed, "request").unwrap(), answer);
        assert!(open(ephemeral().unwrap().0, &sealed, "request").is_err());
        let (private, public) = ephemeral().unwrap();
        let sealed = seal(&public, &answer, "request").unwrap();
        assert!(open(private, &sealed, "other-request").is_err());
        let (private, public) = ephemeral().unwrap();
        let mut sealed = seal(&public, &answer, "request").unwrap();
        sealed["ciphertext"] = json!(B64.encode([0; 33]));
        assert!(open(private, &sealed, "request").is_err());
    }

    #[test]
    fn an_introduction_cannot_change_the_body_origin_recipient_or_topic() {
        let a = Uuid::new_v4();
        let mut route = Route {
            request_id: Uuid::new_v4(),
            bot_id: "same".into(),
            home_conversation_id: "home".into(),
            environment_id: Uuid::new_v4(),
            to_bot_id: "same".into(),
            to_home_conversation_id: "target".into(),
            purpose: "question".into(),
        };
        let fingerprint =
            |r: &Route| binding(r, a, "source", "target", "https://example.org", "task");
        let original = fingerprint(&route);
        assert_ne!(
            original,
            binding(
                &route,
                a,
                "source",
                "target",
                "https://example.org",
                "other"
            )
        );
        assert_ne!(
            original,
            binding(&route, a, "source", "target", "https://other.org", "task")
        );
        assert_ne!(
            original,
            binding(&route, a, "source", "other", "https://example.org", "task")
        );
        route.to_home_conversation_id = "moved".into();
        assert_ne!(original, fingerprint(&route));
        route.to_home_conversation_id = "target".into();
        route.environment_id = Uuid::new_v4();
        assert_ne!(original, fingerprint(&route));
    }

    #[test]
    fn upgrades_grants_and_forgets_expired_or_finished_routes_without_rearming_them() {
        let temp = tempfile::tempdir().unwrap();
        let open = || BotStore::open(temp.path().to_path_buf()).unwrap();
        let db = open();
        let target = Uuid::new_v4();
        let session_id = Uuid::new_v4();
        let route = Outgoing {
            origin: "https://example.org".into(),
            key_hash: "pk".into(),
            binding: "task".into(),
            session: Some(session_id),
            expires: now_secs() + 600,
        };
        let reserve = |db: &rusqlite::Connection| {
            super::super::reserve(
                db,
                "op",
                "fingerprint",
                target,
                "task",
                "home",
                "bot",
                "pending",
            )
        };
        db.with_conn(|db| {
            db.execute(
                "ALTER TABLE bot_transfer_grants DROP COLUMN closed_reason",
                [],
            )
            .unwrap();
            assert!(reserve(db)?.0);
            route.store(db, "op")
        })
        .unwrap();
        drop(db);
        let db = open();
        let recovered = outgoing(&db, "op").unwrap().unwrap();
        assert_eq!(recovered.session, Some(session_id));
        assert_eq!(recovered.binding, route.binding);
        assert_eq!(recovered.origin, route.origin);
        db.with_conn(|db| {
            db.execute("INSERT INTO bot_transfer_grants(operation,binding,source_environment,source_key_hash,target_bot,target_home,purpose,expires_at,original_body,closed_reason)
                VALUES ('op','task','source','pk','bot','home','question',0,'expired',NULL)",[]).unwrap();
            db.execute("UPDATE bot_remote_receipts SET phase='delivered' WHERE operation='op'",[]).unwrap();
            Ok(())
        }).unwrap();
        expire(&db);
        assert!(outgoing(&db, "op").unwrap().is_none());
        db.with_conn(|db| {
            assert_eq!(reserve(db)?, (false, "delivered".into()));
            assert_eq!(
                db.query_row("SELECT count(*) FROM bot_transfer_grants", [], |r| r
                    .get::<_, i64>(0))
                    .unwrap(),
                0
            );
            Ok(())
        })
        .unwrap();
    }
}
