//! Local only. The ignored case opens 2,048 WebSockets (over 4,096 file descriptors
//! including both ends). All clients, simulated hosts and Link run in this process.
use futures::{stream, SinkExt, StreamExt};
use kivio_link_proto::*;
use kivio_link_server::{start_server, PublicUrlConfig, RunningLinkServer, ServerConfig};
use serde_json::json;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Notify;
use tokio::task::JoinSet;
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::{client::IntoClientRequest, Message};
use tokio_tungstenite::{connect_async_with_config, MaybeTlsStream, WebSocketStream};
use uuid::Uuid;

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;
const DIAL_CONCURRENCY: usize = 64;

struct Tenant {
    id: String,
    access: String,
    credential: String,
    key: Ed25519KeyPair,
}

// Seed independent, already-authorized accounts. Signup, OAuth providers and
// password hashing are deliberately outside the measured workload.
fn seed(server: &RunningLinkServer, n: usize) -> Tenant {
    let db = &server.state.db;
    let user = db
        .upsert_oauth_identity_user(
            "google",
            &n.to_string(),
            &format!("test-{n}@example.invalid"),
            None,
            None,
        )
        .unwrap();
    let access = db
        .issue_session(&user.user_id, None, "environment:full", 3600)
        .unwrap()
        .access_token;
    let id = Uuid::new_v4().to_string();
    let key = Ed25519KeyPair::generate().unwrap();
    let (credential, _) = db
        .upsert_environment_link_and_credential(
            &user.user_id,
            &id,
            "lab",
            key.public_key_pem(),
            &server.state.config.public_url.environment_endpoint(&id),
            false,
            true,
            false,
            &json!({"environmentId": id}),
            None,
            false,
        )
        .unwrap()
        .unwrap();
    Tenant {
        id,
        access,
        credential,
        key,
    }
}

async fn connect_host(url: &PublicUrlConfig, tenant: &Tenant) -> Socket {
    let now = chrono::Utc::now().timestamp();
    let proof = tenant
        .key
        .sign_jwt(
            TUNNEL_AUTH_TYP,
            &TunnelAuthClaims {
                iss: env_issuer(&tenant.id),
                aud: url.relay_issuer.clone(),
                sub: tenant.id.clone(),
                jti: Uuid::new_v4().to_string(),
                iat: now,
                exp: now + 120,
                environment_id: tenant.id.clone(),
                nonce: Some(Uuid::new_v4().to_string()),
                update_restart: false,
            },
        )
        .unwrap();
    let mut request = url.tunnel_connect_url().into_client_request().unwrap();
    request.headers_mut().insert(
        "authorization",
        format!("Bearer {}", tenant.credential).parse().unwrap(),
    );
    request
        .headers_mut()
        .insert("x-kivio-tunnel-proof", proof.parse().unwrap());
    let (mut socket, _) = connect_async_with_config(request, None, true)
        .await
        .unwrap();
    let hello = socket.next().await.unwrap().unwrap();
    assert!(
        matches!(TunnelFrame::decode_ws_message(true, &hello.into_data()).unwrap(),
        TunnelFrame::Hello {environment_id, ..} if environment_id == tenant.id)
    );
    socket
}

fn health_reply(host: &Tenant, issuer: &str, relay_key: &str, request: &[u8]) -> Vec<u8> {
    let now = chrono::Utc::now();
    let req: CloudHealthHttpRequest = serde_json::from_slice(request).unwrap();
    let claims: HealthRequestClaims = verify_ed25519_jwt(
        &req.proof,
        &JwtVerifyOptions::new(
            relay_key,
            HEALTH_REQUEST_TYP,
            issuer,
            &env_issuer(&host.id),
            now.timestamp(),
        ),
    )
    .unwrap();
    let descriptor = json!({"environmentId": host.id, "fresh": true});
    let checked_at = now.to_rfc3339();
    let proof = host
        .key
        .sign_jwt(
            HEALTH_RESPONSE_TYP,
            &HealthResponseClaims {
                iss: env_issuer(&host.id),
                aud: issuer.into(),
                sub: host.id.clone(),
                jti: Uuid::new_v4().to_string(),
                iat: now.timestamp(),
                exp: now.timestamp() + 120,
                environment_id: host.id.clone(),
                request_nonce: claims.nonce,
                status: "online".into(),
                descriptor: descriptor.clone(),
                checked_at: checked_at.clone(),
            },
        )
        .unwrap();
    serde_json::to_vec(&CloudHealthHttpResponse {
        environment_id: host.id.clone(),
        status: "online".into(),
        descriptor,
        checked_at,
        proof,
    })
    .unwrap()
}

#[derive(Default)]
struct Stall {
    checks: std::sync::atomic::AtomicUsize,
    blocked: Notify,
    resume: Notify,
}

// Only a single short signed health request and a client WS run on each tunnel.
async fn serve_host(
    mut ws: Socket,
    host: Arc<Tenant>,
    issuer: String,
    relay_key: String,
    stall: Arc<Stall>,
) {
    while let Some(Ok(Message::Binary(bytes))) = ws.next().await {
        let response = match TunnelFrame::decode_ws_message(true, &bytes).unwrap() {
            TunnelFrame::Ping { seq, sent_at_ms } => TunnelFrame::Pong {
                seq,
                sent_at_ms,
                echoed_at_ms: chrono::Utc::now().timestamp_millis(),
            },
            TunnelFrame::HttpRequestBody {
                stream_id,
                data,
                end_stream: true,
            } => {
                stall
                    .checks
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let data = health_reply(&host, &issuer, &relay_key, &data);
                let start = TunnelFrame::HttpResponseStart {
                    stream_id,
                    status: 200,
                    headers: vec![],
                    end_stream: false,
                };
                ws.feed(Message::Binary(start.encode_binary().into()))
                    .await
                    .unwrap();
                TunnelFrame::HttpResponseBody {
                    stream_id,
                    data,
                    end_stream: true,
                }
            }
            TunnelFrame::WsOpen { stream_id, .. } => TunnelFrame::WsOpenAck {
                stream_id,
                status: 101,
                headers: vec![],
                selected_subprotocol: None,
            },
            TunnelFrame::WsFrame {
                stream_id,
                frame_kind,
                data,
            } => {
                if data.len() >= 4096 {
                    let update = TunnelFrame::StreamWindowUpdate {
                        stream_id,
                        delta_bytes: data.len() as u32,
                    };
                    ws.feed(Message::Binary(update.encode_binary().into()))
                        .await
                        .unwrap();
                }
                if data == b"stall" {
                    stall.blocked.notify_one();
                    stall.resume.notified().await;
                }
                // The reply identifies the *receiving host*, not just what the client sent.
                let data = [host.id.as_bytes(), &data].concat();
                TunnelFrame::WsFrame {
                    stream_id,
                    frame_kind,
                    data,
                }
            }
            _ => continue,
        };
        ws.send(Message::Binary(response.encode_binary().into()))
            .await
            .unwrap();
    }
}

fn report(phase: &str, start: Instant, mut elapsed: Vec<Duration>) {
    elapsed.sort_unstable();
    let n = elapsed.len();
    let ms = |p: usize| elapsed[(n * p).div_ceil(100) - 1].as_secs_f64() * 1000.;
    println!(
        "{phase} ok={n} total_ms={} p50_ms={:.2} p95_ms={:.2} p99_ms={:.2}",
        start.elapsed().as_millis(),
        ms(50),
        ms(95),
        ms(99)
    );
}

async fn discover(tenants: &[Arc<Tenant>], url: &PublicUrlConfig) {
    let users = tenants.len();
    let http = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let start = Instant::now();
    let mut lists = stream::iter(tenants)
        .map(|tenant| async {
            let t = Instant::now();
            let list = http
                .get(format!("{}/api/v1/environments", url.relay_issuer))
                .bearer_auth(&tenant.access)
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .json::<ListEnvironmentsResponse>()
                .await
                .unwrap();
            assert_eq!(list.environments.len(), 1);
            let entry = &list.environments[0];
            assert!(entry.status == "online" && entry.environment_id == tenant.id);
            let descriptor = entry.descriptor.as_ref().unwrap();
            assert!(descriptor["environmentId"] == tenant.id);
            (t.elapsed(), descriptor["fresh"] == true)
        })
        .buffer_unordered(DIAL_CONCURRENCY);
    let mut elapsed = vec![];
    let mut fresh = 0;
    while let Some((d, live)) = lists.next().await {
        elapsed.push(d);
        fresh += usize::from(live);
    }
    report("list", start, elapsed);
    println!("signed descriptor fresh={fresh} cached={}", users - fresh);
    assert_eq!(fresh, users);
}

async fn fixture() -> (tempfile::TempDir, RunningLinkServer) {
    let dir = tempfile::tempdir().unwrap();
    let addr = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap()
        .local_addr()
        .unwrap();
    let url = PublicUrlConfig::parse(&format!("http://{addr}")).unwrap();
    let server = start_server(ServerConfig::new(
        addr,
        dir.path().join("private/link.sqlite"),
        dir.path().join("private/signing-key.json"),
        url,
    ))
    .await
    .unwrap();
    (dir, server)
}

async fn run(users: usize) {
    let (_dir, server) = fixture().await;
    measure(&server, users).await;
    server.shutdown().await;
}

async fn measure(server: &RunningLinkServer, users: usize) {
    let url = &server.state.config.public_url;
    let tenants: Vec<_> = (0..users).map(|i| Arc::new(seed(server, i))).collect();
    let mut hosts = JoinSet::new();
    let stall = Arc::new(Stall::default());
    let start = Instant::now();
    let mut dials = stream::iter(&tenants)
        .map(|tenant| async move {
            let t = Instant::now();
            let socket = connect_host(url, tenant).await;
            (t.elapsed(), socket, tenant)
        })
        .buffer_unordered(DIAL_CONCURRENCY);
    let mut elapsed = vec![];
    while let Some((d, socket, tenant)) = dials.next().await {
        elapsed.push(d);
        hosts.spawn(serve_host(
            socket,
            tenant.clone(),
            url.relay_issuer.clone(),
            server.state.signer.public_key_pem().into(),
            stall.clone(),
        ));
    }
    assert_eq!(server.state.tunnel_hub.active_count(), users);
    report("tunnel", start, elapsed);

    let start = Instant::now();
    let mut clients: Vec<_> = stream::iter(&tenants)
        .map(|tenant| async {
            let t = Instant::now();
            let endpoint = url.environment_endpoint(&tenant.id);
            let (socket, _) =
                connect_async_with_config(format!("{}ws/v1", endpoint.ws_base_url), None, true)
                    .await
                    .unwrap();
            (tenant.id.as_str(), socket, t.elapsed())
        })
        .buffer_unordered(DIAL_CONCURRENCY)
        .collect()
        .await;
    report("client", start, clients.iter().map(|v| v.2).collect());

    discover(&tenants, url).await;

    let (slow, others) = clients.split_first_mut().unwrap();
    slow.1
        .send(Message::Binary(b"stall".to_vec().into()))
        .await
        .unwrap();
    stall.blocked.notified().await;
    // Every other tenant must receive all replies before releasing the blocked one.
    for round in 0..3 {
        let start = Instant::now();
        let elapsed = stream::iter(others.iter_mut().enumerate())
            .map(|(i, (id, socket, _))| async move {
                let request = format!(":{i}:{round}");
                socket
                    .send(Message::Binary(request.clone().into()))
                    .await
                    .unwrap();
                let reply = socket.next().await.unwrap().unwrap();
                assert!(reply.into_data() == format!("{id}{request}"));
                start.elapsed()
            })
            .buffer_unordered(users)
            .collect()
            .await;
        report("echo_with_stalled_peer", start, elapsed);
    }
    stall.resume.notify_one();
    let reply = slow.1.next().await.unwrap().unwrap();
    assert!(reply.into_data() == format!("{}stall", slow.0));
    assert_eq!(server.state.tunnel_hub.active_count(), users);
    if users == 1024 && std::env::var("KIVIO_LINK_SOAK").as_deref() == Ok("1") {
        // Exceed the 75 s liveness deadline. Leave one in eight connections
        // idle until the final round so those tunnels must answer heartbeats.
        for round in 1..=18 {
            tokio::time::sleep(Duration::from_secs(5)).await;
            let start = Instant::now();
            let elapsed = stream::iter(clients.iter_mut().enumerate())
                .filter(|(i, _)| futures::future::ready(round == 18 || i % 8 != 0))
                .map(|(i, (id, socket, _))| async move {
                    let mut payload = format!(":{i}:{round}:").into_bytes();
                    payload.resize(if i % 64 == 1 { 65536 } else { 4096 }, 42);
                    socket
                        .send(Message::Binary(payload.clone().into()))
                        .await
                        .unwrap();
                    let reply = socket.next().await.unwrap().unwrap().into_data();
                    assert!(reply.starts_with(id.as_bytes()) && reply[id.len()..] == payload);
                    start.elapsed()
                })
                .buffer_unordered(users)
                .collect::<Vec<_>>()
                .await;
            assert_eq!(
                elapsed.len(),
                if round == 18 { users } else { 7 * users / 8 }
            );
            report("sustained", start, elapsed);
            assert_eq!(server.state.tunnel_hub.active_count(), users);
        }
    }
    drop(clients);
    hosts.shutdown().await;
    while server.state.tunnel_hub.active_count() != 0 {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    loop {
        let admin: serde_json::Value = http
            .get(format!("{}/api/v1/admin/overview", url.relay_issuer))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        let stats = &admin["capacity"];
        assert_eq!(stats["serverRejections"], 0);
        assert_eq!(stats["accountRejections"], 0);
        if [
            "reservedTunnels",
            "activeStreams",
            "internalStreams",
            "queuedBytes",
        ]
        .iter()
        .all(|field| stats[*field] == 0)
        {
            println!("all reservations released");
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tenants_progress_while_one_host_stalls() {
    timeout(Duration::from_secs(20), run(5)).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "local capacity check, requires over 4096 file descriptors"]
async fn thousand_active_tenants() {
    timeout(Duration::from_secs(200), run(1024)).await.unwrap();
}

#[tokio::test]
async fn one_saturated_account_does_not_block_another_or_its_own_signed_health_check() {
    timeout(Duration::from_secs(15), async {
        let (_dir, server) = fixture().await;
        let url = &server.state.config.public_url;
        let a = Arc::new(seed(&server,1));
        let b = Arc::new(seed(&server,2));
        let mut tasks = JoinSet::new();
        let stall = Arc::new(Stall::default());
        for tenant in [&a, &b] {
            let socket = connect_host(url, tenant).await;
            tasks.spawn(serve_host(socket, tenant.clone(), url.relay_issuer.clone(),
                server.state.signer.public_key_pem().into(), stall.clone()));
        }
        let host = server.state.tunnel_hub.get(&a.id).unwrap();
        let mut streams: Vec<_> = (0..64).map(|_|host.open_stream().unwrap()).collect();
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let a_url = url.environment_endpoint(&a.id);
        let res = http.get(format!("{}ping",a_url.http_base_url)).send().await.unwrap();
        assert_eq!(res.status(),429);
        assert_eq!(res.headers()["retry-after"],"1");
        let rejected = connect_async_with_config(format!("{}ws/v1",a_url.ws_base_url),None,true).await;
        assert!(matches!(rejected, Err(tokio_tungstenite::tungstenite::Error::Http(r)) if r.status()==429));
        // Concurrent refreshes for the same signed-in identity share one probe.
        tokio::join!(discover(std::slice::from_ref(&a),url),discover(std::slice::from_ref(&a),url));
        assert_eq!(stall.checks.load(std::sync::atomic::Ordering::Relaxed),1);
        for tenant in [&b,&a] {
            if tenant.id == a.id { streams.pop(); }
            let endpoint = url.environment_endpoint(&tenant.id);
            let (mut client, _) = connect_async_with_config(format!("{}ws/v1",endpoint.ws_base_url),None,true).await.unwrap();
            client.send(Message::Binary(b"ok".to_vec().into())).await.unwrap();
            assert!(client.next().await.unwrap().unwrap().into_data() == format!("{}ok",tenant.id));
        }
        let admin: serde_json::Value = http.get(format!("{}/api/v1/admin/overview",url.relay_issuer)).send().await.unwrap().json().await.unwrap();
        assert_eq!(admin["capacity"]["accountRejections"],2);
        assert_eq!(admin["capacity"]["serverRejections"],0);
        drop(streams);
        drop(host);
        tasks.shutdown().await;
        server.shutdown().await;
    }).await.unwrap();
}
