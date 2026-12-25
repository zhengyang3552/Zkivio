use super::*;
use crate::{CloudMintSigner, LinkDatabase, PublicUrlConfig, ServerConfig};
use kivio_link_proto::Ed25519KeyPair;
use std::time::Instant;

fn instance(dir: &tempfile::TempDir) -> Arc<AppState> {
    let config = ServerConfig::new(
        "127.0.0.1:0".parse().unwrap(),
        dir.path().join("private/relay.sqlite"),
        dir.path().join("private/signing.json"),
        PublicUrlConfig::parse("http://127.0.0.1:8795").unwrap(),
    );
    let signer = CloudMintSigner::load_or_generate(&config.signing_key_path).unwrap();
    let db = LinkDatabase::open(&config.db_path).unwrap();
    AppState::new(config, signer, db)
}

fn bind(
    state: &AppState,
    account: &str,
    env: &str,
    key: &Ed25519KeyPair,
) -> (String, StoredEnvironmentLink) {
    let (token, _) = state
        .db
        .upsert_environment_link_and_credential(
            account,
            env,
            env,
            key.public_key_pem(),
            &state.config.public_url.environment_endpoint(env),
            true,
            true,
            false,
            &json!({}),
            None,
            false,
        )
        .unwrap()
        .unwrap();
    let link = state
        .db
        .get_environment_link_for_user(account, env)
        .unwrap()
        .unwrap();
    (token, link)
}

fn register(file: &mut Vault, link: &StoredEnvironmentLink) -> String {
    let request =
        serde_json::from_value(json!({"action":"register","channel":"unifiedPush"})).unwrap();
    file.register(
        link,
        "phone",
        format!("https://push.example/{}", link.environment_id),
        &request,
        300,
        now_epoch_secs(),
    )
    .unwrap()
}

#[tokio::test(flavor = "current_thread")]
async fn reading_a_cold_notification_vault_yields_to_other_users() {
    let dir = tempfile::TempDir::new().unwrap();
    let state = instance(&dir);
    let key = Ed25519KeyPair::generate().unwrap();
    let (token, owner) = bind(&state, "owner", "host", &key);
    let mut file = Vault::generate().unwrap();
    let mut other = owner.clone();
    for index in 0..999 {
        other.user_id = format!("user-{index}");
        other.environment_id = format!("host-{index}");
        register(&mut file, &other);
    }
    let route = register(&mut file, &owner);
    let notice = Uuid::new_v4().to_string();
    let now = now_epoch_secs();
    // A duplicate never contacts a push provider.
    file.routes
        .last_mut()
        .unwrap()
        .delivered
        .push((notice.clone(), now + 120));
    signer::write_private_atomic(&path(&state), &serde_json::to_vec(&file).unwrap()).unwrap();
    let proof = key
        .sign_jwt(
            "kivio-mobile-push+jwt",
            &json!({
                "iss": env_issuer("host"), "aud": state.config.public_url.relay_issuer,
                "jti": Uuid::new_v4().to_string(), "iat": now, "exp": now+120,
                "environmentId": "host", "route": route, "device": "phone", "notice": notice,
                "kind":"completed", "ttl":120, "ciphertext":B64.encode([0; 128]),
            }),
        )
        .unwrap();
    let mut headers = HeaderMap::new();
    headers.insert("authorization", format!("Bearer {token}").parse().unwrap());
    let started = Instant::now();
    let (duplicate, health) = tokio::join!(
        biased;
        async {
            let status = publish(State(state.clone()), headers, Json(Publish { proof })).await.unwrap();
            assert_eq!(status, StatusCode::NO_CONTENT);
            started.elapsed()
        },
        async {
            assert!(super::super::handle_health(State(state.clone())).await.ok);
            started.elapsed()
        },
    );
    eprintln!("1,000-route cold duplicate {duplicate:?}, concurrent health {health:?}");
    assert!(health < duplicate);
}

#[tokio::test]
async fn disabling_one_tenant_and_sweeping_do_not_drop_another_tenants_routes() {
    let dir = tempfile::TempDir::new().unwrap();
    let state = instance(&dir);
    let key = Ed25519KeyPair::generate().unwrap();
    let (_, first) = bind(&state, "first", "one", &key);
    let (_, second) = bind(&state, "second", "two", &key);
    let (_, third) = bind(&state, "third", "three", &key);
    let (_, previous) = bind(&state, "fourth", "four", &key);
    let mut file = Vault::generate().unwrap();
    register(&mut file, &first);
    register(&mut file, &second);
    register(&mut file, &previous);
    let kept = register(&mut file, &third);
    signer::write_private_atomic(&path(&state), &serde_json::to_vec(&file).unwrap()).unwrap();
    let on_disk = || {
        serde_json::from_slice::<Vault>(&std::fs::read(path(&state)).unwrap())
            .unwrap()
            .routes
    };

    state
        .db
        .update_environment_preferences("one", Some("first"), None, Some(false), None)
        .unwrap();
    assert!(state.db.unlink_environment("second", "two").unwrap());
    assert!(state.db.unlink_environment("fourth", "four").unwrap());
    let (_, rebound) = bind(&state, "fourth", "four", &key);
    assert_ne!(previous.linked_at, rebound.linked_at);
    state
        .prune_mobile_environment("first".into(), "one".into())
        .await;
    let remaining = on_disk();
    assert_eq!(remaining.len(), 3);
    assert_eq!(remaining[0].account, "second");
    state.prune_mobile_routes().await;
    let remaining = on_disk();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].id, kept);
}

#[test]
fn rejected_vault_edit_recovers_the_last_commit() {
    let dir = tempfile::TempDir::new().unwrap();
    let state = instance(&dir);
    let key = Ed25519KeyPair::generate().unwrap();
    let (_, link) = bind(&state, "owner", "one", &key);
    let mut registry = Registry::default();
    let id = registry
        .edit(&state, |file| Ok((register(file, &link), true)))
        .unwrap();
    let result: Result<(), ApiError> = registry.edit(&state, |file| {
        file.routes.clear();
        Err(invalid())
    });
    assert!(result.is_err());
    registry
        .read(&state, |file| {
            assert_eq!(file.routes.len(), 1);
            assert_eq!(file.routes[0].id, id);
            Ok(())
        })
        .unwrap();
}
