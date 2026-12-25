use super::*;
use crate::config::PublicUrlConfig;

fn instance(dir: &tempfile::TempDir) -> Arc<AppState> {
    let mut config = ServerConfig::new(
        "127.0.0.1:0".parse().unwrap(),
        dir.path().join("private/relay.sqlite"),
        dir.path().join("private/signing.json"),
        PublicUrlConfig::parse("http://127.0.0.1:8795").unwrap(),
    );
    config.allow_password_auth = true;
    let signer = CloudMintSigner::load_or_generate(&config.signing_key_path).unwrap();
    let db = LinkDatabase::open(&config.db_path).unwrap();
    AppState::new(config, signer, db)
}

fn credentials() -> Bytes {
    serde_json::to_vec(&serde_json::json!({
        "email": "lab@example.invalid", "password": Uuid::new_v4().to_string()
    }))
    .unwrap()
    .into()
}

#[tokio::test(flavor = "current_thread")]
async fn password_work_yields_to_health_checks() {
    let dir = tempfile::TempDir::new().unwrap();
    let state = State(instance(&dir));
    let body = credentials();
    // Poll the password route first. On a single executor thread, an inline
    // hash would have to finish before the health check gets its first poll.
    let started = Instant::now();
    let ((status, registration), health) = tokio::join!(
        biased;
        async {
            let result = handle_register(state.clone(), HeaderMap::new(), body.clone()).await.unwrap();
            (result.0, started.elapsed())
        },
        async {
            assert!(handle_health(state.clone()).await.ok);
            started.elapsed()
        },
    );
    assert_eq!(status, StatusCode::CREATED);
    eprintln!("registration {registration:?}, concurrent health {health:?}");
    assert!(health < registration);
    let started = Instant::now();
    let (login, health) = tokio::join!(
        biased;
        async {
            let _ = handle_login(state.clone(), HeaderMap::new(), body).await.unwrap();
            started.elapsed()
        },
        async {
            assert!(handle_health(state.clone()).await.ok);
            started.elapsed()
        },
    );
    eprintln!("login {login:?}, concurrent health {health:?}");
    assert!(health < login);
}

#[tokio::test]
async fn cancelled_request_keeps_its_password_slot_until_the_worker_returns() {
    let dir = tempfile::TempDir::new().unwrap();
    let state = instance(&dir);
    let spare = state.password_slots.available_permits() - 1;
    let _other_jobs = state.password_slots.try_acquire_many(spare as u32).unwrap();
    let (ready, started) = tokio::sync::oneshot::channel();
    let (release, finish) = std::sync::mpsc::channel();
    let worker = state.clone();
    let request = tokio::spawn(async move {
        worker
            .password_job(move |_| {
                ready.send(()).unwrap();
                finish
                    .recv_timeout(Duration::from_secs(5))
                    .map_err(|e| e.to_string())
            })
            .await
    });
    started.await.unwrap();
    request.abort();
    assert!(request.await.unwrap_err().is_cancelled());

    let register = handle_register(State(state.clone()), HeaderMap::new(), credentials()).await;
    let login = handle_login(State(state.clone()), HeaderMap::new(), credentials()).await;
    for error in [register.err().unwrap(), login.err().unwrap()] {
        assert_eq!(error.status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(error.body.code, "password_auth_busy");
    }
    assert!(handle_health(State(state.clone())).await.ok);
    release.send(()).unwrap();
    let permit = tokio::time::timeout(Duration::from_secs(5), state.password_slots.acquire())
        .await
        .unwrap()
        .unwrap();
    drop(permit);
    state.password_job(|_| Ok(())).await.unwrap();
}
