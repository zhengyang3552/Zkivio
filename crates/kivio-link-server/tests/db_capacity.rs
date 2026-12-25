use kivio_link_server::{LinkDatabase, PublicUrlConfig};
use std::time::Instant;

// Local SQLite only. No running server, passwords or real accounts needed.
#[test]
#[ignore = "local Link database contention benchmark"]
fn parallel_discovery_during_reconnect() {
    const N: usize = 1_024;
    const READERS: usize = 8;
    const WRITERS: usize = 2;
    let tmp = tempfile::tempdir().unwrap();
    let db = LinkDatabase::open(&tmp.path().join("link.sqlite")).unwrap();
    let url = PublicUrlConfig::parse("http://127.0.0.1:8080").unwrap();
    let descriptor = serde_json::json!({"label": "test", "meta": "X".repeat(1024)});
    let mut entries = Vec::new();
    for i in 0..N {
        let id = format!("test-{i}");
        let user = db
            .upsert_oauth_identity_user("github", &id, &format!("{id}@example.invalid"), None, None)
            .unwrap();
        let (cred, _) = db
            .upsert_environment_link_and_credential(
                &user.user_id,
                &id,
                &id,
                "key",
                &url.environment_endpoint(&id),
                true,
                true,
                false,
                &descriptor,
                None,
                false,
            )
            .unwrap()
            .unwrap();
        let auth = db.issue_session(&user.user_id, None, "test", 3600).unwrap();
        entries.push((id, user.user_id, auth.access_token, cred));
    }
    let barrier = std::sync::Barrier::new(READERS + WRITERS + 1);
    let summarize = |mut durations: Vec<u128>, name: &str| {
        durations.sort_unstable();
        eprintln!(
            "{name}: count={} p50={} p95={} p99={} us",
            durations.len(),
            durations[durations.len() / 2],
            durations[durations.len() * 95 / 100],
            durations[durations.len() * 99 / 100]
        );
    };
    let db = &db;
    let barrier = &barrier;
    let entries = &entries;
    std::thread::scope(|scope| {
        let reads: Vec<_> = (0..READERS)
            .map(|lane| {
                scope.spawn(move || {
                    barrier.wait();
                    let mut durations = vec![];
                    for (id, uid, auth, _) in entries
                        .iter()
                        .cycle()
                        .take(N * 6)
                        .skip(lane)
                        .step_by(READERS)
                    {
                        let t = Instant::now();
                        assert_eq!(
                            &db.verify_access_token(auth, 1)
                                .unwrap()
                                .unwrap()
                                .user
                                .user_id,
                            uid
                        );
                        for _ in 0..2 {
                            let links = db.list_environments_for_user(uid).unwrap();
                            assert_eq!(links.len(), 1);
                            assert_eq!(&links[0].environment_id, id);
                            assert!(links[0].cached_descriptor.is_some());
                        }
                        durations.push(t.elapsed().as_micros());
                    }
                    durations
                })
            })
            .collect();
        let writes: Vec<_> = (0..WRITERS)
            .map(|lane| {
                scope.spawn(move || {
                    barrier.wait();
                    let mut durations = vec![];
                    for (id, uid, _, cred) in entries.iter().skip(lane).step_by(WRITERS) {
                        let t = Instant::now();
                        let env = db.verify_environment_credential(cred).unwrap().unwrap();
                        let gen = db
                            .claim_tunnel_connect_generation(&env, false)
                            .unwrap()
                            .unwrap();
                        assert!(db
                            .mark_tunnel_disconnected_if_generation(uid, id, gen)
                            .unwrap());
                        durations.push(t.elapsed().as_micros());
                    }
                    durations
                })
            })
            .collect();
        let t = Instant::now();
        barrier.wait();
        let rs = reads.into_iter().flat_map(|h| h.join().unwrap()).collect();
        let ws = writes.into_iter().flat_map(|h| h.join().unwrap()).collect();
        eprintln!("total={} ms", t.elapsed().as_millis());
        summarize(rs, "discovery");
        summarize(ws, "connect + disconnect");
    });
    let t = Instant::now();
    assert_eq!(db.reap_idle_tunnels(i64::MAX, 60, 60).unwrap(), 250);
    eprintln!("reap={} us", t.elapsed().as_micros());
}
