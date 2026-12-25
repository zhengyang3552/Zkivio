use std::collections::{HashMap, HashSet, VecDeque};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::{
    ConnectInfo, DefaultBodyLimit, Extension, FromRequestParts, Path as AxumPath, Query, Request,
    State,
};
use axum::http::{
    header, request::Parts, HeaderMap, HeaderName, HeaderValue, Method, StatusCode, Uri,
};
use axum::middleware::{self, Next};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{any, get, post};
use axum::{Json, Router};
use chrono::Utc;
use kivio_host_core::chat_protocol::ChatProtocolEvent;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use tokio::net::TcpListener;
use tokio::sync::{broadcast, mpsc};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use tower_service::Service;
use uuid::Uuid;

use crate::kivio_link::auth::{
    AuthSessionMethod, AuthenticatedEnvironmentSession, OAuthExchangeError, OAuthTokenRequest,
    SUBJECT_BROWSER_COOKIE,
};
use crate::kivio_link::environment::{
    sample_host_resources, ServerDirectEndpoint, DEFAULT_WS_ACK_WINDOW,
};
use crate::kivio_link::shell::{
    wakeup_ancestor_backfill, CommandReceiptStatus, PlannedShellResume, ShellAggregateKind,
    ShellStoredEvent,
};
use crate::kivio_link::ssh_and_preview::{
    dial_host_preview_loopback, pump_axum_preview_ws, LEGACY_PORT_REFUSED_HEADER,
    PORT_REFUSED_HEADER,
};
use crate::kivio_link::tunnel::{
    CloudLinkProofRequest, CloudSignedProofBody, TrustedTunnelExtension,
};

use super::auth::{AuthError, SESSION_TTL, WS_TICKET_TTL};
use super::backend::{ApiError, DevViteConfig, RemoteBackend, RpcBody, Unlisten};
use super::policy::{allowed_asset, development_owner, SessionTier};
use super::RemoteWebGateway;

const PROTOCOL_VERSION: u32 = 1;
const COOKIE: &str = "kivio_remote_session";
const MAX_REQUEST_BYTES: usize = 256 * 1024;
const MAX_WS_BYTES: usize = 128 * 1024;
const MAX_RPC_BYTES: usize = 16 * 1024 * 1024;
const REMOTE_META: &str = r#"<meta name="kivio-remote-web" content="1">"#;
const SERVER_TIME_HEADER: &str = "x-kivio-server-time-ms";
const COMMAND_SEQ_HEADER: &str = "x-kivio-command-sequence";
const COMMAND_DEDUP_HEADER: &str = "x-kivio-command-deduplicated";
const CSP: &str = concat!(
    "default-src 'self'; style-src 'self' 'unsafe-inline'; ",
    "img-src 'self' http://*:*/api/v1/asset https://*:*/api/v1/asset http://*:*/api/v1/assets/ https://*:*/api/v1/assets/ http://*:*/api/v1/preview https://*:*/api/v1/preview http://*:*/api/v1/preview/ https://*:*/api/v1/preview/ http://*:*/t/ https://*:*/t/ http://*:*/kivio-link/ https://*:*/kivio-link/ https: data: blob:; ",
    "media-src 'self' http://*:*/api/v1/asset https://*:*/api/v1/asset http://*:*/api/v1/assets/ https://*:*/api/v1/assets/ http://*:*/api/v1/preview https://*:*/api/v1/preview http://*:*/api/v1/preview/ https://*:*/api/v1/preview/ http://*:*/t/ https://*:*/t/ http://*:*/kivio-link/ https://*:*/kivio-link/ https: data: blob:; ",
    "font-src 'self' data:; worker-src 'self' blob:; ",
    "frame-src 'self' blob: http://*:*/api/v1/assets/ https://*:*/api/v1/assets/ http://*:*/api/v1/preview https://*:*/api/v1/preview http://*:*/api/v1/preview/ https://*:*/api/v1/preview/ http://*:*/t/ https://*:*/t/ http://*:*/kivio-link/ https://*:*/kivio-link/; ",
    // Hostnames and ports are user-selected. Restrict network access to the protocol paths.
    // CSP matches http sources against https too. Keep the HTML preview sandbox separate.
    "connect-src 'self' http://*:*/api/v1/ http://*:*/oauth/token http://*:*/oauth/device http://*:*/t/ http://*:*/kivio-link/ ",
    "ws://*:*/ws/v1 ws://*:*/t/ ws://*:*/kivio-link/ wss://*:*/ws/v1 wss://*:*/t/ wss://*:*/kivio-link/ ",
    "https://clawhub.ai https://registry.modelcontextprotocol.io ",
    "https://api.smithery.ai https://glama.ai; frame-ancestors 'none'; ",
    "object-src 'none'; base-uri 'none'; form-action 'self'; script-src 'self'"
);
const SANDBOX_ASSET_CSP: &str = concat!(
    "sandbox allow-scripts; default-src 'none'; ",
    "style-src 'self' 'unsafe-inline'; img-src 'self' https: data: blob:; ",
    "media-src 'self' https: data: blob:; font-src 'self' data:; ",
    "script-src 'self' 'unsafe-inline'; connect-src 'none'; frame-ancestors *"
);
const FALLBACK_PAGE: &str = "<!doctype html><html><head><title>Kivio Remote Access</title></head>\
    <body><p>The Kivio frontend is unavailable on the host. Build the frontend before compiling the server.</p></body></html>";

/// Marker extension injected on requests entering through the companion
/// zero-config LAN Pinned-TLS listener (`0.0.0.0:<tls_port>`).
#[derive(Clone, Copy, Debug)]
pub struct DirectTlsConnection;

struct ServerState {
    gateway: Arc<RemoteWebGateway>,
    backend: Arc<dyn RemoteBackend>,
    static_root: Option<PathBuf>,
    local_addr: Option<SocketAddr>,
    is_direct_tls: bool,
    host_name: String,
    shutdown: CancellationToken,
    sockets: TaskTracker,
    vite: Option<(DevViteConfig, reqwest::Client)>,
}

impl ServerState {
    /// Returns the HTTP listener's bound address (never the companion TLS listener's address)
    /// for descriptor endpoint resolution and Tailscale Serve port probing.
    fn http_bound_addr(&self) -> Option<SocketAddr> {
        if self.is_direct_tls {
            self.gateway.bound_addr()
        } else {
            self.gateway.bound_addr().or(self.local_addr)
        }
    }
}

fn router(state: Arc<ServerState>) -> Router {
    let version = state.backend.package_version();
    let api = Router::new()
        .route(
            "/health",
            get(move || async move {
                Json(json!({ "ok": true, "protocolVersion": PROTOCOL_VERSION, "version": version }))
            }),
        )
        .route("/descriptor", get(descriptor))
        .route(
            "/bots/transfer",
            post(paired_transfer).layer(DefaultBodyLimit::max(8192)),
        )
        .route("/oauth/token", post(oauth_token))
        .route("/auth/login", post(login))
        .route("/auth/logout", post(logout))
        .route("/auth/ws-ticket", post(issue_ticket))
        .route(
            "/auth/me",
            get(|_: UnifiedAuth| async { StatusCode::NO_CONTENT }),
        )
        .route("/host-resources", get(host_resources))
        .route("/shell", get(http_shell_stream))
        .route("/asset", get(private_file))
        .route("/assets/{token}", get(signed_asset_exact))
        .route("/assets/{token}/{*filename}", get(signed_asset_with_tail))
        .route("/preview", get(html_preview))
        .route("/preview/signed/{token}", get(signed_html_preview))
        .route("/preview/tunnel", get(preview_loopback_tunnel))
        .route("/cloud/link-proof", post(cloud_link_proof))
        .route("/cloud/health", post(cloud_health))
        .route("/cloud/mint", post(cloud_mint))
        .layer(DefaultBodyLimit::max(MAX_REQUEST_BYTES))
        .route(
            "/rpc",
            post(rpc).layer(DefaultBodyLimit::max(MAX_RPC_BYTES)),
        )
        .fallback(|| async { StatusCode::NOT_FOUND })
        .layer(middleware::from_fn(protect_mutations));

    Router::new()
        .route(
            "/oauth/token",
            post(oauth_token).layer(DefaultBodyLimit::max(MAX_REQUEST_BYTES)),
        )
        .nest("/api/v1", api)
        .route("/ws/v1", get(upgrade))
        .route("/peer/v1", any(forward_peer_root))
        .route("/peer/v1/{*rest}", any(forward_peer_subpath))
        .route("/hooks/{*rest}", any(forward_hooks))
        .fallback(get(static_asset))
        .layer(middleware::from_fn_with_state(
            Arc::clone(&state),
            validate_host_and_cors,
        ))
        .layer(middleware::from_fn(security_headers))
        .with_state(state)
}

pub(crate) struct PreparedServer {
    router: Router,
    sockets: TaskTracker,
}

pub(crate) fn prepare_server(
    gateway: Arc<RemoteWebGateway>,
    backend: Arc<dyn RemoteBackend>,
    static_root: Option<PathBuf>,
    local_addr: Option<SocketAddr>,
    shutdown: CancellationToken,
) -> PreparedServer {
    let sockets = TaskTracker::new();
    let vite = backend.dev_vite_config().and_then(|cfg| {
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_millis(250))
            .timeout(Duration::from_secs(15))
            .build()
            .ok()?;
        Some((cfg, client))
    });
    let host_name = super::auth::hostname().trim().to_ascii_lowercase();
    let gateway_for_tunnel = Arc::clone(&gateway);
    let built_router = router(Arc::new(ServerState {
        gateway,
        backend,
        static_root,
        local_addr,
        is_direct_tls: false,
        host_name,
        shutdown,
        sockets: sockets.clone(),
        vite,
    }));

    // Attach this Axum router + exact bound address to KivioLinkHostConnector synchronously
    // so reverse-tunnelled HTTP & WS traffic routes directly into this host immediately and
    // loopback bindings never fabricate LAN IPs.
    gateway_for_tunnel.install_connector_session_revoker();
    gateway_for_tunnel
        .kivio_link()
        .connector()
        .attach_local_server(built_router.clone(), local_addr);

    PreparedServer {
        router: built_router,
        sockets,
    }
}

pub(crate) fn prepare_tls_server(
    gateway: Arc<RemoteWebGateway>,
    backend: Arc<dyn RemoteBackend>,
    static_root: Option<PathBuf>,
    local_addr: Option<SocketAddr>,
    shutdown: CancellationToken,
) -> PreparedServer {
    let sockets = TaskTracker::new();
    let vite = backend.dev_vite_config().and_then(|cfg| {
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_millis(250))
            .timeout(Duration::from_secs(15))
            .build()
            .ok()?;
        Some((cfg, client))
    });
    let host_name = super::auth::hostname().trim().to_ascii_lowercase();
    let built_router = router(Arc::new(ServerState {
        gateway,
        backend,
        static_root,
        local_addr,
        is_direct_tls: true,
        host_name,
        shutdown,
        sockets: sockets.clone(),
        vite,
    }))
    .layer(Extension(DirectTlsConnection));

    PreparedServer {
        router: built_router,
        sockets,
    }
}

pub(crate) async fn serve_prepared_tls(
    listener: std::net::TcpListener,
    rustls_config: axum_server::tls_rustls::RustlsConfig,
    handle: axum_server::Handle,
    prepared: PreparedServer,
    shutdown: CancellationToken,
) {
    let PreparedServer { router, sockets } = prepared;
    let shutdown_handle = handle.clone();
    let shutdown_watch = shutdown.clone();
    tokio::spawn(async move {
        shutdown_watch.cancelled().await;
        shutdown_handle.graceful_shutdown(Some(Duration::from_secs(2)));
    });
    if let Err(error) = axum_server::from_tcp_rustls(listener, rustls_config)
        .handle(handle)
        .serve(router.into_make_service_with_connect_info::<SocketAddr>())
        .await
    {
        eprintln!("Remote Web LAN TLS listener stopped: {error}");
    }
    shutdown.cancel();
    sockets.close();
    sockets.wait().await;
}

pub(crate) async fn serve_prepared(
    listener: TcpListener,
    prepared: PreparedServer,
    shutdown: CancellationToken,
) {
    let PreparedServer { router, sockets } = prepared;
    if let Err(error) = axum::serve(
        listener,
        router.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown.clone().cancelled_owned())
    .await
    {
        eprintln!("Remote Web listener stopped: {error}");
    }
    // HTTP graceful shutdown does not wait for upgraded connections.
    shutdown.cancel();
    sockets.close();
    sockets.wait().await;
}

pub async fn serve(
    listener: TcpListener,
    gateway: Arc<RemoteWebGateway>,
    backend: Arc<dyn RemoteBackend>,
    static_root: Option<PathBuf>,
    shutdown: CancellationToken,
) {
    let local_addr = listener.local_addr().ok();
    let prepared = prepare_server(gateway, backend, static_root, local_addr, shutdown.clone());
    serve_prepared(listener, prepared, shutdown).await;
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.status, Json(self.to_response_json())).into_response()
    }
}

fn unauthorized() -> ApiError {
    ApiError::new(
        StatusCode::UNAUTHORIZED,
        "Remote Web authentication required",
    )
}

fn forbidden() -> ApiError {
    ApiError::policy_denied("Remote Web request origin or client header rejected")
}

fn oauth_error_response(err: OAuthExchangeError) -> Response {
    match err {
        OAuthExchangeError::ApprovalPending {
            verification_code,
            server_time_ms,
            trace_id,
        } => {
            let mut resp = (
                StatusCode::FORBIDDEN,
                Json(json!({
                    "ok": false,
                    "error": "approval_pending",
                    "verificationCode": verification_code,
                    "serverTimeMs": server_time_ms,
                    "traceId": trace_id,
                })),
            )
                .into_response();
            if let Ok(v) = HeaderValue::from_str(&server_time_ms.to_string()) {
                resp.headers_mut()
                    .insert(HeaderName::from_static(SERVER_TIME_HEADER), v);
            }
            resp
        }
        OAuthExchangeError::InvalidDpop {
            reason,
            message,
            server_time_ms,
            trace_id,
        } => {
            let mut resp = (
                StatusCode::UNAUTHORIZED,
                Json(json!({
                    "ok": false,
                    "error": "invalid_dpop_proof",
                    "message": message,
                    "dpopFailureReason": reason.as_str(),
                    "dpop_failure_reason": reason.as_str(),
                    "serverTimeMs": server_time_ms,
                    "traceId": trace_id,
                })),
            )
                .into_response();
            if let Ok(v) = HeaderValue::from_str(&server_time_ms.to_string()) {
                resp.headers_mut()
                    .insert(HeaderName::from_static(SERVER_TIME_HEADER), v);
            }
            resp
        }
        OAuthExchangeError::InvalidGrant {
            reason,
            message,
            server_time_ms,
            trace_id,
        } => {
            let mut resp = (
                StatusCode::UNAUTHORIZED,
                Json(json!({
                    "ok": false,
                    "error": reason,
                    "message": message,
                    "serverTimeMs": server_time_ms,
                    "traceId": trace_id,
                })),
            )
                .into_response();
            if let Ok(v) = HeaderValue::from_str(&server_time_ms.to_string()) {
                resp.headers_mut()
                    .insert(HeaderName::from_static(SERVER_TIME_HEADER), v);
            }
            resp
        }
        OAuthExchangeError::Internal(msg) => {
            ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, Value::String(msg)).into_response()
        }
    }
}

fn is_direct_tls_parts(parts: &Parts) -> bool {
    parts.extensions.get::<DirectTlsConnection>().is_some()
}

fn is_direct_tls_req(req: &Request) -> bool {
    req.extensions().get::<DirectTlsConnection>().is_some()
}

fn direct_tls_cookie_web_blocked(is_direct_tls: bool, state: &ServerState) -> bool {
    is_direct_tls && !state.gateway.lan_cookie_web_allowed()
}

fn is_trusted_tunnel_parts(parts: &Parts, state: &ServerState) -> bool {
    if parts.extensions.get::<TrustedTunnelExtension>().is_some() {
        return true;
    }
    parts
        .headers
        .get("x-kivio-trusted-tunnel")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|given| given == state.gateway.kivio_link().connector().internal_ws_secret())
}

fn is_trusted_tunnel_req(req: &Request, state: &ServerState) -> bool {
    if req.extensions().get::<TrustedTunnelExtension>().is_some() {
        return true;
    }
    req.headers()
        .get("x-kivio-trusted-tunnel")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|given| given == state.gateway.kivio_link().connector().internal_ws_secret())
}

/// Reconstructs the external request URL (without query/fragment) for RFC 9449 DPoP `htu`.
fn reconstruct_external_url(parts: &Parts, state: &ServerState) -> String {
    let request_path = parts
        .extensions
        .get::<axum::extract::OriginalUri>()
        .map_or_else(|| parts.uri.path(), |orig| orig.0.path());

    if is_trusted_tunnel_parts(parts, state) {
        if let Some(orig) = parts
            .headers
            .get("x-kivio-original-url")
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if let Ok(mut parsed) = url::Url::parse(orig) {
                parsed.set_query(None);
                parsed.set_fragment(None);
                return parsed.to_string();
            }
        }
        let proto = parts
            .headers
            .get("x-forwarded-proto")
            .and_then(|v| v.to_str().ok())
            .filter(|s| matches!(*s, "http" | "https"))
            .unwrap_or("https");
        let host = parts
            .headers
            .get("x-forwarded-host")
            .or_else(|| parts.headers.get(header::HOST))
            .and_then(|v| v.to_str().ok())
            .unwrap_or("localhost");
        let prefix = parts
            .headers
            .get("x-forwarded-prefix")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .trim_end_matches('/');
        return format!("{proto}://{host}{prefix}{request_path}");
    }

    let remote_addr = parts
        .extensions
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ci| ci.0);
    let trusted_loopback_proxy = remote_addr.is_none_or(|a| a.ip().is_loopback());

    let proto = if is_direct_tls_parts(parts)
        || parts.uri.scheme_str() == Some("https")
        || (trusted_loopback_proxy
            && parts
                .headers
                .get("x-forwarded-proto")
                .and_then(|v| v.to_str().ok())
                .and_then(|raw| raw.split(',').next())
                .map(str::trim)
                .is_some_and(|p| p.eq_ignore_ascii_case("https")))
    {
        "https"
    } else {
        "http"
    };
    let default_host = state
        .local_addr
        .map_or_else(|| "127.0.0.1:3773".to_owned(), |a| a.to_string());
    let forwarded_host = trusted_loopback_proxy
        .then(|| {
            parts
                .headers
                .get("x-forwarded-host")
                .and_then(|v| v.to_str().ok())
                .and_then(|raw| raw.split(',').next())
                .map(str::trim)
                .filter(|h| is_valid_syntactic_host_value(h))
        })
        .flatten();
    let host = forwarded_host
        .or_else(|| {
            parts
                .headers
                .get(header::HOST)
                .and_then(|v| v.to_str().ok())
        })
        .unwrap_or(&default_host);
    let prefix = trusted_loopback_proxy
        .then(|| {
            parts
                .headers
                .get("x-forwarded-prefix")
                .and_then(|v| v.to_str().ok())
                .and_then(|raw| raw.split(',').next())
                .and_then(sanitize_forwarded_prefix)
        })
        .flatten()
        .filter(|p| !p.is_empty())
        .filter(|p| {
            request_path != *p
                && !request_path
                    .strip_prefix(p)
                    .is_some_and(|rest| rest.starts_with('/'))
        })
        .unwrap_or("");
    format!("{proto}://{host}{prefix}{request_path}")
}

fn has_explicit_token_auth(headers: &HeaderMap) -> bool {
    headers.contains_key(header::AUTHORIZATION) || headers.contains_key("dpop")
}

fn is_cross_origin_capable_route(path: &str, headers: &HeaderMap, uri: &Uri) -> bool {
    has_explicit_token_auth(headers)
        || path == "/oauth/token"
        || path == "/api/v1/oauth/token"
        || path == "/api/v1/descriptor"
        || path.starts_with("/api/v1/assets/")
        || path.starts_with("/api/v1/preview/signed/")
        || path.starts_with("/api/v1/cloud/")
        || path == "/peer/v1"
        || path.starts_with("/peer/v1/")
        || path.starts_with("/hooks/")
        || (path == "/ws/v1"
            && uri
                .query()
                .is_some_and(|q| q.split('&').any(|kv| kv.starts_with("dpop="))))
        || (path == "/api/v1/preview/tunnel"
            && uri
                .query()
                .is_some_and(|q| q.split('&').any(|kv| kv.starts_with("ticket="))))
}

fn is_valid_syntactic_host_value(raw: &str) -> bool {
    !raw.is_empty()
        && !raw.contains('@')
        && !raw.bytes().any(|b| b.is_ascii_whitespace())
        && raw.parse::<axum::http::uri::Authority>().is_ok()
}

fn sanitize_forwarded_prefix(raw: &str) -> Option<&str> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return Some("");
    }
    if !trimmed.starts_with('/')
        || trimmed.contains("..")
        || trimmed.contains("//")
        || trimmed.contains('\\')
        || trimmed.contains('?')
        || trimmed.contains('#')
        || trimmed
            .bytes()
            .any(|b| b.is_ascii_whitespace() || b.is_ascii_control())
    {
        return None;
    }
    Some(trimmed)
}

fn valid_syntactic_host(headers: &HeaderMap) -> bool {
    let mut hosts = headers.get_all(header::HOST).iter();
    let Some(host_header) = hosts.next() else {
        return false;
    };
    if hosts.next().is_some() {
        return false;
    }
    let Ok(raw) = host_header.to_str() else {
        return false;
    };
    is_valid_syntactic_host_value(raw)
}

fn secure_cookie(headers: &HeaderMap, uri: &Uri, is_direct_tls: bool) -> bool {
    is_direct_tls
        || uri.scheme_str() == Some("https")
        || headers
            .get("x-forwarded-proto")
            .is_some_and(|value| value.as_bytes().eq_ignore_ascii_case(b"https"))
}

fn session_cookie(token: &str, max_age: i64, secure: bool) -> HeaderValue {
    let secure = if secure { "; Secure" } else { "" };
    HeaderValue::from_str(&format!(
        "{COOKIE}={token}; HttpOnly; SameSite=Strict; Path=/; Max-Age={max_age}{secure}"
    ))
    .expect("session token and cookie attributes are ASCII")
}

fn origin_matches_host(headers: &HeaderMap) -> bool {
    let mut origins = headers.get_all(header::ORIGIN).iter();
    let Some(origin) = origins.next() else {
        return true;
    };
    if origins.next().is_some() {
        return false;
    }
    let Some(origin) = origin
        .to_str()
        .ok()
        .and_then(|value| value.parse::<Uri>().ok())
    else {
        return false;
    };
    if !matches!(origin.scheme_str(), Some("http" | "https"))
        || !matches!(origin.path(), "" | "/")
        || origin.query().is_some()
    {
        return false;
    }
    let mut hosts = headers.get_all(header::HOST).iter();
    let Some(host) = hosts.next() else {
        return false;
    };
    hosts.next().is_none()
        && origin.authority().is_some_and(|authority| {
            !authority.as_str().contains('@')
                && authority
                    .as_str()
                    .as_bytes()
                    .eq_ignore_ascii_case(host.as_bytes())
        })
}

fn is_allowed_ipv4(ip: Ipv4Addr, local_addr: Option<SocketAddr>) -> bool {
    ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || matches!(ip.octets(), [100, 64..=127, _, _])
        || local_addr.is_some_and(|addr| addr.ip() == IpAddr::V4(ip))
}

fn host_allowed(headers: &HeaderMap, local_addr: Option<SocketAddr>, host_name: &str) -> bool {
    let mut hosts = headers.get_all(header::HOST).iter();
    let Some(host_header) = hosts.next() else {
        return false;
    };
    if hosts.next().is_some() {
        return false;
    }
    let Ok(raw) = host_header.to_str() else {
        return false;
    };
    if raw.is_empty() || raw.contains('@') || raw.bytes().any(|byte| byte.is_ascii_whitespace()) {
        return false;
    }
    let Ok(authority) = raw.parse::<axum::http::uri::Authority>() else {
        return false;
    };
    let host = authority.host().trim_end_matches('.').to_ascii_lowercase();
    if host.is_empty() {
        return false;
    }
    let bare = host
        .strip_prefix('[')
        .and_then(|value| value.strip_suffix(']'))
        .unwrap_or(&host);
    if let Ok(ip) = bare.parse::<IpAddr>() {
        return match ip {
            IpAddr::V4(v4) => is_allowed_ipv4(v4, local_addr),
            IpAddr::V6(v6) => {
                if let Some(mapped) = v6.to_ipv4_mapped() {
                    is_allowed_ipv4(mapped, local_addr)
                } else {
                    let first = v6.segments()[0];
                    v6.is_loopback()
                        || (first & 0xfe00) == 0xfc00
                        || (first & 0xffc0) == 0xfe80
                        || local_addr.is_some_and(|addr| addr.ip() == IpAddr::V6(v6))
                }
            }
        };
    }
    if bare == "localhost"
        || bare.ends_with(".localhost")
        || bare.ends_with(".local")
        || bare.ends_with(".ts.net")
        || bare.ends_with(".lan")
        || bare.ends_with(".home.arpa")
    {
        return true;
    }
    if !host_name.is_empty() {
        let short_name = host_name.strip_suffix(".local").unwrap_or(host_name);
        if bare == host_name || bare == short_name {
            return true;
        }
    }
    false
}

fn attach_cors_headers(headers: &mut HeaderMap, request_origin: Option<&HeaderValue>) {
    if let Some(origin) = request_origin {
        headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin.clone());
        headers.insert(header::VARY, HeaderValue::from_static("Origin"));
    } else {
        headers.insert(
            header::ACCESS_CONTROL_ALLOW_ORIGIN,
            HeaderValue::from_static("*"),
        );
    }
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_static("GET, POST, PUT, PATCH, DELETE, OPTIONS"),
    );
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_HEADERS,
        HeaderValue::from_static(
            "Authorization, DPoP, Content-Type, X-Remote-Client, X-Kivio-Command-Id, X-Kivio-Host-Proof",
        ),
    );
    headers.insert(
        header::ACCESS_CONTROL_EXPOSE_HEADERS,
        HeaderValue::from_static(
            "X-Kivio-Server-Time-Ms, X-Kivio-Command-Sequence, X-Kivio-Command-Deduplicated, X-Kivio-Tunnel-Port-Refused, X-T3-Tunnel-Port-Refused",
        ),
    );
    headers.insert(
        header::ACCESS_CONTROL_MAX_AGE,
        HeaderValue::from_static("600"),
    );
}

async fn validate_host_and_cors(
    State(state): State<Arc<ServerState>>,
    request: Request,
    next: Next,
) -> Response {
    let path = request.uri().path();
    let is_options = *request.method() == Method::OPTIONS
        && (path == "/oauth/token"
            || path.starts_with("/api/v1/")
            || path == "/peer/v1"
            || path.starts_with("/peer/v1/")
            || path.starts_with("/hooks/"));
    let is_direct_tls = is_direct_tls_req(&request);
    if direct_tls_cookie_web_blocked(is_direct_tls, &state) && !is_options {
        let allowed_on_kivio_link_tls = path == "/api/v1/health"
            || path == "/api/v1/descriptor"
            || path == "/oauth/token"
            || path == "/api/v1/oauth/token"
            || path == "/peer/v1"
            || path.starts_with("/peer/v1/")
            || path == "/ws/v1"
            || (path.starts_with("/api/v1/") && path != "/api/v1/auth/login");
        if !allowed_on_kivio_link_tls {
            return ApiError::policy_denied(
                "Browser web console is disabled on the LAN TLS endpoint unless Remote Web LAN mode is enabled",
            )
            .into_response();
        }
    }
    let trusted_tunnel = is_trusted_tunnel_req(&request, &state);
    let cross_origin_ok = trusted_tunnel
        || is_options
        || is_cross_origin_capable_route(path, request.headers(), request.uri());

    if cross_origin_ok {
        if !trusted_tunnel && !valid_syntactic_host(request.headers()) {
            return forbidden().into_response();
        }
    } else if !host_allowed(request.headers(), state.local_addr, &state.host_name) {
        return forbidden().into_response();
    }

    let req_origin = request.headers().get(header::ORIGIN).cloned();
    if is_options {
        let mut resp = StatusCode::NO_CONTENT.into_response();
        attach_cors_headers(resp.headers_mut(), req_origin.as_ref());
        return resp;
    }

    let mut response = next.run(request).await;
    if cross_origin_ok && req_origin.is_some() {
        attach_cors_headers(response.headers_mut(), req_origin.as_ref());
    }
    response
}

async fn protect_mutations(request: Request, next: Next) -> Response {
    let path = request.uri().path();
    let exempt_from_cookie_csrf = request
        .extensions()
        .get::<TrustedTunnelExtension>()
        .is_some()
        || has_explicit_token_auth(request.headers())
        || path == "/api/v1/oauth/token"
        || path == "/oauth/token"
        || path.starts_with("/api/v1/cloud/");

    if !exempt_from_cookie_csrf
        && !matches!(
            *request.method(),
            Method::GET | Method::HEAD | Method::OPTIONS
        )
        && (request.headers().get("x-remote-client") != Some(&HeaderValue::from_static("1"))
            || !origin_matches_host(request.headers()))
    {
        return forbidden().into_response();
    }
    let mut response = next.run(request).await;
    if !response.headers().contains_key(header::CACHE_CONTROL) {
        response
            .headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    response
}

async fn security_headers(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    if !headers.contains_key(header::CONTENT_SECURITY_POLICY)
        && headers
            .get(header::CONTENT_TYPE)
            .is_some_and(|value| value.as_bytes().starts_with(b"text/html"))
    {
        headers.insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static(CSP),
        );
    }
    response
}

struct CookieSession(Uuid);

impl FromRequestParts<Arc<ServerState>> for CookieSession {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<ServerState>,
    ) -> Result<Self, ApiError> {
        let addr = parts
            .extensions
            .get::<ConnectInfo<SocketAddr>>()
            .map_or(SocketAddr::from(([127, 0, 0, 1], 0)), |ci| ci.0);
        let token = parts
            .headers
            .get_all(header::COOKIE)
            .iter()
            .filter_map(|value| value.to_str().ok())
            .flat_map(|value| value.split(';'))
            .filter_map(|cookie| cookie.trim().split_once('='))
            .find_map(|(name, value)| (name == COOKIE).then_some(value))
            .filter(|value| value.len() == 43)
            .ok_or_else(unauthorized)?;
        let gateway = Arc::clone(&state.gateway);
        let token = token.to_owned();
        let session =
            tokio::task::spawn_blocking(move || gateway.verify_session_cookie(&token, addr.ip()))
                .await
                .map_err(|_| ApiError::internal())?;
        session.map(Self).ok_or_else(unauthorized)
    }
}

struct UnifiedAuth(AuthenticatedEnvironmentSession);

impl FromRequestParts<Arc<ServerState>> for UnifiedAuth {
    type Rejection = Response;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<ServerState>,
    ) -> Result<Self, Response> {
        let addr = parts
            .extensions
            .get::<ConnectInfo<SocketAddr>>()
            .map(|ci| ci.0.ip());

        if let Some(auth_hdr) = parts
            .headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
        {
            let dpop_hdr = parts.headers.get("dpop").and_then(|v| v.to_str().ok());
            let external_url = reconstruct_external_url(parts, state);
            let now_ms = Utc::now().timestamp_millis();
            return state
                .gateway
                .kivio_link()
                .auth()
                .authenticate_header_request(
                    auth_hdr,
                    dpop_hdr,
                    parts.method.as_str(),
                    &external_url,
                    addr,
                    now_ms,
                )
                .map(Self)
                .map_err(oauth_error_response);
        }

        if direct_tls_cookie_web_blocked(is_direct_tls_parts(parts), state) {
            return Err(ApiError::policy_denied(
                "Cookie authentication is disabled on the LAN TLS endpoint unless Remote Web LAN mode is enabled",
            )
            .into_response());
        }

        match CookieSession::from_request_parts(parts, state).await {
            Ok(CookieSession(session_id)) => Ok(Self(AuthenticatedEnvironmentSession {
                session_id,
                subject: SUBJECT_BROWSER_COOKIE.into(),
                scopes: vec!["environment:full".into(), "access:write".into()],
                method: AuthSessionMethod::Cookie,
                proof_key_thumbprint: None,
                expires_at_ms: None,
            })),
            Err(err) => Err(err.into_response()),
        }
    }
}

// This endpoint accepts a task-bound proof, never cookies, arbitrary RPC
// commands, or a user-selected return URL.
async fn paired_transfer(
    State(state): State<Arc<ServerState>>,
    headers: HeaderMap,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    if !headers.contains_key(header::ORIGIN)
        || !origin_matches_host(&headers)
        || headers.get("x-remote-client") != Some(&HeaderValue::from_static("1"))
    {
        return Err(forbidden());
    }
    state.gateway.check_ownership().map_err(|_| forbidden())?;
    state
        .backend
        .paired_bot_transfer(payload)
        .await
        .map(Json)
        .map_err(|_| forbidden())
}

async fn descriptor(State(state): State<Arc<ServerState>>) -> impl IntoResponse {
    let desc = state
        .gateway
        .kivio_link()
        .descriptor_service()
        .descriptor(state.http_bound_addr())
        .await;
    ([(header::CACHE_CONTROL, "no-store")], Json(desc))
}

async fn host_resources(_: UnifiedAuth) -> Result<impl IntoResponse, ApiError> {
    let snap = tokio::task::spawn_blocking(sample_host_resources)
        .await
        .map_err(|_| ApiError::internal())?;
    Ok(Json(snap))
}

fn parse_oauth_token_body(
    headers: &HeaderMap,
    body: &Bytes,
) -> Result<OAuthTokenRequest, Response> {
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();

    if content_type.contains("application/x-www-form-urlencoded") {
        let mut map = Map::new();
        for (k, v) in form_urlencoded::parse(body) {
            map.insert(k.into_owned(), Value::String(v.into_owned()));
        }
        serde_json::from_value::<OAuthTokenRequest>(Value::Object(map)).map_err(|err| {
            (
                StatusCode::BAD_REQUEST,
                Json(
                    json!({ "ok": false, "error": "invalid_request", "message": err.to_string() }),
                ),
            )
                .into_response()
        })
    } else {
        serde_json::from_slice::<OAuthTokenRequest>(body).map_err(|err| {
            (
                StatusCode::BAD_REQUEST,
                Json(
                    json!({ "ok": false, "error": "invalid_request", "message": err.to_string() }),
                ),
            )
                .into_response()
        })
    }
}

async fn oauth_token(State(state): State<Arc<ServerState>>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let Ok(bytes) = axum::body::to_bytes(body, MAX_REQUEST_BYTES).await else {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    };
    let req = match parse_oauth_token_body(&parts.headers, &bytes) {
        Ok(r) => r,
        Err(resp) => return resp,
    };
    let addr = parts
        .extensions
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ci| ci.0.ip());
    let external_url = reconstruct_external_url(&parts, &state);
    let dpop_hdr = parts
        .headers
        .get("dpop")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let auth_hdr = parts
        .headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);

    let gateway = Arc::clone(&state.gateway);
    let result = tokio::task::spawn_blocking(move || {
        let now = Utc::now();
        gateway.kivio_link().auth().exchange_or_renew_oauth_token(
            &req,
            dpop_hdr.as_deref(),
            auth_hdr.as_deref(),
            &external_url,
            addr,
            |cred, ts| gateway.consume_legacy_pairing_or_master(cred, ts),
            now,
        )
    })
    .await;

    match result {
        Ok(Ok(token_resp)) => {
            state.gateway.notify_changed();
            let mut resp = (StatusCode::OK, Json(&token_resp)).into_response();
            if let Ok(v) = HeaderValue::from_str(&token_resp.server_time_ms.to_string()) {
                resp.headers_mut()
                    .insert(HeaderName::from_static(SERVER_TIME_HEADER), v);
            }
            resp
        }
        Ok(Err(err)) => {
            if matches!(err, OAuthExchangeError::ApprovalPending { .. }) {
                state.gateway.kivio_link().connector().emit_snapshot();
            }
            oauth_error_response(err)
        }
        Err(_) => ApiError::internal().into_response(),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Login {
    credential: String,
    device_label: Option<String>,
}

async fn login(
    State(state): State<Arc<ServerState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    direct_tls: Option<Extension<DirectTlsConnection>>,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<Login>,
) -> Result<impl IntoResponse, ApiError> {
    let is_direct_tls = direct_tls.is_some();
    if direct_tls_cookie_web_blocked(is_direct_tls, &state) {
        return Err(ApiError::policy_denied(
            "Browser cookie login is disabled on the LAN TLS endpoint unless Remote Web LAN mode is enabled",
        ));
    }
    let label: String = body
        .device_label
        .as_deref()
        .map(str::trim)
        .filter(|label| !label.is_empty())
        .unwrap_or("Browser")
        .chars()
        .take(120)
        .collect();
    let gateway = Arc::clone(&state.gateway);
    let token =
        tokio::task::spawn_blocking(move || gateway.login(&body.credential, &label, addr.ip()))
            .await
            .map_err(|_| ApiError::internal())?
            .map_err(|error| match error {
                AuthError::RateLimited => {
                    ApiError::new(StatusCode::TOO_MANY_REQUESTS, error.to_string())
                }
                AuthError::InvalidCredential => unauthorized(),
                _ => ApiError::internal(),
            })?;
    state.gateway.notify_changed();
    Ok((
        [(
            header::SET_COOKIE,
            session_cookie(
                &token,
                SESSION_TTL.num_seconds(),
                secure_cookie(&headers, &uri, is_direct_tls),
            ),
        )],
        Json(json!({ "ok": true })),
    ))
}

async fn logout(
    State(state): State<Arc<ServerState>>,
    UnifiedAuth(session): UnifiedAuth,
    direct_tls: Option<Extension<DirectTlsConnection>>,
    uri: Uri,
    headers: HeaderMap,
    _body: Bytes,
) -> Result<impl IntoResponse, ApiError> {
    let gateway = Arc::clone(&state.gateway);
    let sid = session.session_id;
    tokio::task::spawn_blocking(move || gateway.revoke_session(sid))
        .await
        .map_err(|_| ApiError::internal())?
        .map_err(|_| ApiError::internal())?;
    state.gateway.notify_changed();
    Ok((
        [(
            header::SET_COOKIE,
            session_cookie("", 0, secure_cookie(&headers, &uri, direct_tls.is_some())),
        )],
        Json(json!({ "ok": true })),
    ))
}

async fn issue_ticket(
    State(state): State<Arc<ServerState>>,
    UnifiedAuth(session): UnifiedAuth,
    _body: Bytes,
) -> Result<impl IntoResponse, ApiError> {
    let now = Utc::now();
    let now_ms = now.timestamp_millis();
    if session.method == AuthSessionMethod::Cookie {
        let gateway = Arc::clone(&state.gateway);
        let sid = session.session_id;
        let ticket = tokio::task::spawn_blocking(move || gateway.issue_cookie_ws_ticket(sid, now))
            .await
            .map_err(|_| ApiError::internal())?
            .ok_or_else(unauthorized)?;
        return Ok(Json(json!({
            "ticket": ticket,
            "expiresAt": (now + WS_TICKET_TTL).timestamp_millis(),
            "serverTimeMs": now_ms,
        })));
    }

    let (ticket, expires_at) = state
        .gateway
        .kivio_link()
        .auth()
        .issue_ws_ticket(&session, now_ms);
    Ok(Json(json!({
        "ticket": ticket,
        "expiresAt": expires_at,
        "serverTimeMs": now_ms,
    })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Rpc {
    cmd: String,
    #[serde(default)]
    args: Map<String, Value>,
    #[serde(default, alias = "command_id")]
    command_id: Option<String>,
}

fn classify_rpc_command_for_shell(
    cmd: &str,
    args: &Map<String, Value>,
    resp_json: Option<&str>,
) -> (ShellAggregateKind, String, bool) {
    let str_arg = |camel: &str, snake: &str| -> Option<String> {
        args.get(camel)
            .or_else(|| args.get(snake))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    let resp_id = |nested_key: Option<&str>| -> Option<String> {
        let parsed: Value = serde_json::from_str(resp_json?).ok()?;
        if let Some(nk) = nested_key {
            parsed
                .get(nk)
                .and_then(|v| v.get("id"))
                .and_then(Value::as_str)
                .map(str::to_owned)
        } else {
            parsed.get("id").and_then(Value::as_str).map(str::to_owned)
        }
    };

    match cmd {
        "chat_create_conversation" => (
            ShellAggregateKind::Conversation,
            resp_id(Some("conversation"))
                .or_else(|| resp_id(None))
                .unwrap_or_else(|| "conversation".into()),
            true,
        ),
        "chat_update_conversation"
        | "chat_create_conversation_worktree"
        | "chat_delete_conversation"
        | "chat_send_message"
        | "chat_cancel_stream"
        | "chat_stop_run"
        | "chat_consent_run"
        | "chat_regenerate_title"
        | "chat_fork_conversation"
        | "chat_set_agent_plan_mode"
        | "chat_execute_agent_plan"
        | "chat_start_goal"
        | "chat_edit_goal"
        | "chat_pause_goal"
        | "chat_resume_goal"
        | "chat_cancel_goal"
        | "chat_continue_goal"
        | "chat_confirm_tool_call"
        | "chat_respond_session_consent"
        | "chat_submit_user_choice"
        | "chat_steer_message"
        | "chat_follow_up_message" => (
            ShellAggregateKind::Conversation,
            str_arg("conversationId", "conversation_id")
                .or_else(|| str_arg("interactionId", "interaction_id"))
                .unwrap_or_else(|| "conversation".into()),
            true,
        ),
        "chat_bulk_update_conversations" | "chat_bulk_delete_conversations" => {
            let first = args
                .get("ids")
                .and_then(Value::as_array)
                .and_then(|a| a.first())
                .and_then(Value::as_str)
                .unwrap_or("bulk")
                .to_owned();
            (ShellAggregateKind::Conversation, first, true)
        }
        "chat_create_project"
        | "chat_update_project"
        | "chat_delete_project"
        | "chat_reorder_projects" => (
            ShellAggregateKind::Project,
            str_arg("projectId", "project_id")
                .or_else(|| resp_id(Some("project")))
                .unwrap_or_else(|| "projects".into()),
            true,
        ),
        "chat_create_set" | "chat_update_set" | "chat_delete_set" | "chat_reorder_sets" => (
            ShellAggregateKind::Set,
            str_arg("setId", "set_id")
                .or_else(|| resp_id(Some("set")))
                .unwrap_or_else(|| "sets".into()),
            true,
        ),
        "bot_group_post" => (
            ShellAggregateKind::Bot,
            args.get("input")
                .and_then(|i| i.get("botId"))
                .and_then(Value::as_str)
                .unwrap_or("bots")
                .to_owned(),
            true,
        ),
        "bots_create" | "bots_update" | "bots_delete" | "bots_reorder" => (
            ShellAggregateKind::Bot,
            str_arg("botId", "bot_id")
                .or_else(|| resp_id(Some("bot")))
                .or_else(|| resp_id(None))
                .unwrap_or_else(|| "bots".into()),
            true,
        ),
        _ => (
            ShellAggregateKind::Conversation,
            str_arg("conversationId", "conversation_id").unwrap_or_else(|| cmd.to_owned()),
            false,
        ),
    }
}

mod receipts;
mod workspace;

pub use receipts::receipt_unavailable;

async fn execute_rpc_with_receipts(
    state: &Arc<ServerState>,
    session: &AuthenticatedEnvironmentSession,
    cmd: String,
    args: Map<String, Value>,
    command_id: Option<String>,
    headers: Option<&HeaderMap>,
) -> Result<(RpcBody, Option<u64>, bool), ApiError> {
    state
        .gateway
        .check_ownership()
        .map_err(|_| ApiError::forbidden())?;
    // A one-task grant must name this HTTP origin. Relay and WS requests
    // without a directly verifiable authority cannot mint it.
    if cmd == "bots_transfer_host" {
        if let Some(input) = args.get("input").filter(|i| i["action"] == "prepare") {
            let mut target = HeaderMap::new();
            let origin = input["baseUrl"]
                .as_str()
                .and_then(|s| HeaderValue::from_str(s).ok())
                .ok_or_else(forbidden)?;
            target.insert(header::ORIGIN, origin);
            let host = headers
                .and_then(|headers| headers.get(header::HOST))
                .ok_or_else(forbidden)?;
            target.insert(header::HOST, host.clone());
            if !origin_matches_host(&target) {
                return Err(forbidden());
            }
        }
    }
    // 1-click LAN route upgrade: an authenticated DPoP session with write access can mint
    // a short-lived pairing credential strictly bound to its OWN DPoP key thumbprint!
    if cmd == "remote_web_create_pairing"
        && session.method == AuthSessionMethod::Dpop
        && args.get("bindToSessionKey").and_then(Value::as_bool) == Some(true)
    {
        // A route upgrade issues a full-scope grant. Never elevate a restricted key.
        if SessionTier::from_session(session) != SessionTier::OwnerFullDevice {
            return Err(ApiError::requires_full_device(
                "Direct LAN route upgrade requires a verified full-device DPoP session",
            ));
        }
        let Some(jkt) = session.proof_key_thumbprint.clone() else {
            return Err(ApiError::requires_full_device(
                "Direct LAN route upgrade requires a bound DPoP device key",
            ));
        };
        let preferred = args
            .get("preferredBaseUrl")
            .or_else(|| args.get("preferred_base_url"))
            .and_then(Value::as_str);
        let info = state
            .gateway
            .create_pairing_with_binding(preferred, Some(jkt))
            .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, Value::String(e)))?;
        let encoded = serde_json::to_string(&info).map_err(|_| ApiError::internal())?;
        return Ok((RpcBody::Json(encoded), None, false));
    }

    let lookup = cmd == "kivio_command_status";
    let request = if lookup {
        serde_json::from_value(Value::Object(args))
            .map_err(|_| ApiError::new(StatusCode::BAD_REQUEST, "Invalid command lookup"))?
    } else {
        Rpc {
            cmd,
            args,
            command_id,
        }
    };
    if !lookup
        && (request.command_id.is_some()
            || request.args.contains_key("commandId")
            || request.args.contains_key("command_id"))
    {
        // A disappearing HTTP request drops its JoinHandle, not the accepted
        // work. The host still owns shutdown and drains its tracked tasks.
        let host = Arc::clone(state);
        let caller = session.clone();
        return state
            .sockets
            .spawn(async move { receipts::dispatch(&host, &caller, request, false).await })
            .await
            .map_err(|_| ApiError::internal())?;
    }
    receipts::dispatch(state, session, request, lookup).await
}

async fn rpc(
    State(state): State<Arc<ServerState>>,
    UnifiedAuth(session): UnifiedAuth,
    headers: HeaderMap,
    Json(request): Json<Rpc>,
) -> Result<Response, ApiError> {
    if session.method == AuthSessionMethod::Cookie && !headers.contains_key(header::ORIGIN) {
        return Err(forbidden());
    }
    let header_cid = headers
        .get("x-kivio-command-id")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    if let (Some(body), Some(header)) = (&request.command_id, &header_cid) {
        if body != header {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "Conflicting command IDs",
            ));
        }
    }
    let command_id = request.command_id.or(header_cid);
    // Only compress large read responses. In particular, never mix settings
    // or credentials with caller-supplied data in a compressed response.
    let gzip = matches!(
        request.cmd.as_str(),
        "get_model_database"
            | "chat_get_conversation_window"
            | "chat_get_conversations"
            | "mobile_catalog"
    ) && headers
        .get_all(header::ACCEPT_ENCODING)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .any(|coding| coding.trim().eq_ignore_ascii_case("gzip"));

    let (body, seq, deduplicated) = execute_rpc_with_receipts(
        &state,
        &session,
        request.cmd,
        request.args,
        command_id,
        Some(&headers),
    )
    .await?;

    let mut resp = match body {
        RpcBody::Json(json) if gzip && json.len() >= 32 * 1024 => {
            let bytes = tokio::task::spawn_blocking(move || {
                use std::io::Write;
                let mut gzip =
                    flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
                gzip.write_all(json.as_bytes())?;
                gzip.finish()
            })
            .await
            .map_err(|_| ApiError::internal())?
            .map_err(|_| ApiError::internal())?;
            (
                [
                    (header::CONTENT_TYPE, "application/json"),
                    (header::CONTENT_ENCODING, "gzip"),
                    (header::VARY, "Accept-Encoding"),
                ],
                bytes,
            )
                .into_response()
        }
        RpcBody::Json(json) => ([(header::CONTENT_TYPE, "application/json")], json).into_response(),
        RpcBody::Raw(bytes) => {
            ([(header::CONTENT_TYPE, "application/octet-stream")], bytes).into_response()
        }
    };
    if let Some(seq) = seq {
        if let Ok(v) = HeaderValue::from_str(&seq.to_string()) {
            resp.headers_mut()
                .insert(HeaderName::from_static(COMMAND_SEQ_HEADER), v);
        }
    }
    if deduplicated {
        resp.headers_mut().insert(
            HeaderName::from_static(COMMAND_DEDUP_HEADER),
            HeaderValue::from_static("1"),
        );
    }
    Ok(resp)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ShellQuery {
    #[serde(
        default,
        alias = "resume_from",
        alias = "afterSequence",
        alias = "after_sequence"
    )]
    resume_from: Option<u64>,
    #[serde(default, alias = "omit_idle_subagents")]
    omit_idle_subagents: Option<bool>,
    #[serde(default, alias = "omit_older_settled")]
    omit_older_settled: Option<bool>,
}

async fn http_shell_stream(
    State(state): State<Arc<ServerState>>,
    _: UnifiedAuth,
    Query(query): Query<ShellQuery>,
) -> Result<Response, ApiError> {
    let omit_idle = query.omit_idle_subagents.unwrap_or(true);
    let omit_older = query.omit_older_settled.unwrap_or(true);
    let ready = shell_bootstrap(&state, query.resume_from, omit_idle, omit_older).await?;
    Ok(Json(ready.body).into_response())
}

struct ShellBootstrap {
    body: Value,
    sequence: u64,
    known_ids: HashSet<String>,
}

async fn shell_bootstrap(
    state: &ServerState,
    resume_from: Option<u64>,
    omit_idle: bool,
    omit_older: bool,
) -> Result<ShellBootstrap, ApiError> {
    let shell = state.gateway.kivio_link().shell();
    // Resume carries only a cursor. Inferring membership from current host
    // rows loses ancestors that were omitted from an earlier client snapshot.
    if let Some(after) = resume_from {
        match shell
            .plan_shell_resume(after)
            .map_err(|_| ApiError::internal())?
        {
            PlannedShellResume::Events {
                sequence,
                through_sequence,
                mut items,
            } => {
                enrich_partial_conversation_events(state, &mut items).await;
                return Ok(ShellBootstrap {
                    body: json!({"mode":"events", "sequence":sequence, "throughSequence":through_sequence, "events":items}),
                    sequence: through_sequence,
                    known_ids: HashSet::new(),
                });
            }
            PlannedShellResume::Changes {
                sequence,
                through_sequence,
                changes,
            } => {
                if let Some(rows) = state.backend.resolve_shell_change_rows(&changes).await? {
                    return Ok(ShellBootstrap {
                        body: json!({"mode":"changes", "sequence":sequence, "throughSequence":through_sequence,
                            "changes":changes, "rows":rows}),
                        sequence: through_sequence,
                        known_ids: HashSet::new(),
                    });
                }
            }
            PlannedShellResume::Snapshot { .. } => {}
        }
    }

    let snapshot = state
        .backend
        .build_shell_snapshot(shell.latest_sequence(), omit_idle, omit_older)
        .await?;
    let sequence = snapshot.snapshot_sequence;
    Ok(ShellBootstrap {
        known_ids: snapshot.threads.iter().map(|row| row.id.clone()).collect(),
        body: json!({"mode":"snapshot", "sequence":sequence, "snapshot":snapshot}),
        sequence,
    })
}

async fn serve_resolved_signed_asset(
    state: &ServerState,
    token: &str,
    tail: Option<&str>,
) -> Result<Response, ApiError> {
    let backend = Arc::clone(&state.backend);
    let gateway = Arc::clone(&state.gateway);
    let token_owned = token.to_owned();
    let tail_owned = tail.map(str::to_owned);

    let resolved = tokio::task::spawn_blocking(move || {
        let roots = backend.allowed_workspace_roots();
        gateway.kivio_link().resolve_asset(
            &roots,
            &token_owned,
            tail_owned.as_deref(),
            Utc::now().timestamp_millis(),
        )
    })
    .await
    .map_err(|_| ApiError::internal())?
    .ok_or_else(ApiError::forbidden)?;

    let file = tokio::fs::File::open(&resolved.canonical_path)
        .await
        .map_err(|_| ApiError::forbidden())?;
    let mut resp = Body::from_stream(tokio_util::io::ReaderStream::new(file)).into_response();
    let headers = resp.headers_mut();
    if let Ok(ct) = HeaderValue::from_str(&resolved.mime_type) {
        headers.insert(header::CONTENT_TYPE, ct);
    }
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=1800"),
    );
    headers.insert(
        HeaderName::from_static("cross-origin-resource-policy"),
        HeaderValue::from_static("cross-origin"),
    );
    if resolved.is_html_document || resolved.mime_type.contains("svg") {
        headers.insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static(SANDBOX_ASSET_CSP),
        );
    }
    if let Some(dl_name) = resolved.download_name {
        let safe_name: String = dl_name
            .chars()
            .filter(|c| !matches!(c, '"' | '\\' | '\r' | '\n'))
            .collect();
        if let Ok(cd) = HeaderValue::from_str(&format!("attachment; filename=\"{safe_name}\"")) {
            headers.insert(header::CONTENT_DISPOSITION, cd);
        }
    }
    Ok(resp)
}

async fn signed_asset_exact(
    State(state): State<Arc<ServerState>>,
    AxumPath(token): AxumPath<String>,
) -> Result<Response, ApiError> {
    serve_resolved_signed_asset(&state, &token, None).await
}

async fn signed_asset_with_tail(
    State(state): State<Arc<ServerState>>,
    AxumPath((token, filename)): AxumPath<(String, String)>,
) -> Result<Response, ApiError> {
    serve_resolved_signed_asset(&state, &token, Some(&filename)).await
}

async fn cloud_link_proof(
    State(state): State<Arc<ServerState>>,
    UnifiedAuth(session): UnifiedAuth,
    Json(req): Json<CloudLinkProofRequest>,
) -> Result<Response, ApiError> {
    if SessionTier::from_session(&session) != SessionTier::LocalAdmin {
        return Err(ApiError::local_admin_only(
            "Generating a Kivio Link host proof requires local administrator access",
        ));
    }
    let proof = state
        .gateway
        .kivio_link()
        .connector()
        .generate_link_proof(
            &req.relay_issuer,
            req.challenge.as_deref(),
            req.nonce.as_deref(),
        )
        .await
        .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, Value::String(e)))?;
    Ok(Json(json!({
        "environmentId": state.gateway.kivio_link().descriptor_service().environment_id(),
        "proof": proof,
    }))
    .into_response())
}

async fn cloud_health(
    State(state): State<Arc<ServerState>>,
    Json(body): Json<CloudSignedProofBody>,
) -> Response {
    match state
        .gateway
        .kivio_link()
        .connector()
        .handle_cloud_health(body)
        .await
    {
        Ok(val) => (StatusCode::OK, Json(val)).into_response(),
        Err((code, msg)) => (
            StatusCode::from_u16(code).unwrap_or(StatusCode::BAD_REQUEST),
            Json(json!({ "ok": false, "error": msg })),
        )
            .into_response(),
    }
}

async fn cloud_mint(
    State(state): State<Arc<ServerState>>,
    Json(body): Json<CloudSignedProofBody>,
) -> Response {
    match state
        .gateway
        .kivio_link()
        .connector()
        .handle_cloud_mint(body)
        .await
    {
        Ok(val) => (StatusCode::OK, Json(val)).into_response(),
        Err((code, msg)) => (
            StatusCode::from_u16(code).unwrap_or(StatusCode::BAD_REQUEST),
            Json(json!({ "ok": false, "error": msg })),
        )
            .into_response(),
    }
}

#[derive(Deserialize)]
struct PreviewTunnelQuery {
    port: u16,
    #[serde(default)]
    ticket: Option<String>,
    #[serde(default)]
    dpop: Option<String>,
}

async fn preview_loopback_tunnel(
    State(state): State<Arc<ServerState>>,
    Query(query): Query<PreviewTunnelQuery>,
    ws: WebSocketUpgrade,
    request: Request,
) -> Response {
    let (mut parts, _) = request.into_parts();
    // Authenticate either via standard `UnifiedAuth` headers/cookies OR via 30s WS `?ticket=...`!
    let authed = if let Some(ticket) = query.ticket.as_deref().filter(|s| !s.is_empty()) {
        let external_url = reconstruct_external_url(&parts, &state);
        let dpop_proof = query
            .dpop
            .as_deref()
            .or_else(|| parts.headers.get("dpop").and_then(|v| v.to_str().ok()));
        let now_ms = Utc::now().timestamp_millis();
        match state.gateway.kivio_link().auth().consume_ws_ticket(
            ticket,
            dpop_proof,
            &external_url,
            now_ms,
        ) {
            Ok(Some(sess)) => Ok(sess),
            Ok(None) => Err(unauthorized().into_response()),
            Err(err) => Err(oauth_error_response(err)),
        }
    } else {
        UnifiedAuth::from_request_parts(&mut parts, &state)
            .await
            .map(|u| u.0)
    };

    let session = match authed {
        Ok(session) => session,
        Err(resp) => return resp,
    };
    if session.method == AuthSessionMethod::Cookie && !origin_matches_host(&parts.headers) {
        return ApiError::policy_denied("Cross-origin preview tunnel requests are not permitted")
            .into_response();
    }
    if !SessionTier::from_session(&session).is_full_device_or_admin() {
        return ApiError::requires_full_device(
            "Opening a host localhost preview tunnel requires a verified full-device session",
        )
        .into_response();
    }
    if query.port == 0 {
        return ApiError::new(StatusCode::BAD_REQUEST, "Invalid preview port 0").into_response();
    }

    match dial_host_preview_loopback(query.port).await {
        Ok(tcp_stream) => {
            let tracked = state.sockets.token();
            ws.on_upgrade(move |socket| async move {
                let _tracked = tracked;
                pump_axum_preview_ws(socket, tcp_stream).await;
            })
        }
        Err(err) => {
            let mut resp = (
                StatusCode::BAD_GATEWAY,
                Json(json!({
                    "ok": false,
                    "error": format!("Loopback port {} refused connection: {err}", query.port),
                })),
            )
                .into_response();
            resp.headers_mut().insert(
                HeaderName::from_static(PORT_REFUSED_HEADER),
                HeaderValue::from_static("1"),
            );
            resp.headers_mut().insert(
                HeaderName::from_static(LEGACY_PORT_REFUSED_HEADER),
                HeaderValue::from_static("1"),
            );
            resp
        }
    }
}

async fn forward_peer_root(State(state): State<Arc<ServerState>>, request: Request) -> Response {
    let Some(mut peer_router) = state.gateway.peer_router() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    peer_router
        .call(request)
        .await
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

async fn forward_peer_subpath(State(state): State<Arc<ServerState>>, request: Request) -> Response {
    let Some(mut peer_router) = state.gateway.peer_router() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    peer_router
        .call(request)
        .await
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

async fn forward_hooks(State(state): State<Arc<ServerState>>, request: Request) -> Response {
    let Some(mut hooks_router) = state.gateway.hooks_router() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    hooks_router
        .call(request)
        .await
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

#[derive(Deserialize)]
struct AssetPath {
    path: String,
}

async fn private_file(
    State(state): State<Arc<ServerState>>,
    _: UnifiedAuth,
    Query(query): Query<AssetPath>,
) -> Result<Response, ApiError> {
    let path = Path::new(&query.path);
    if path
        .components()
        .any(|part| matches!(part, Component::ParentDir))
    {
        return Err(ApiError::forbidden());
    }
    let root = match state.backend.data_root() {
        Some(root) => root?,
        None => state
            .gateway
            .app_data_dir()
            .canonicalize()
            .map_err(|_| ApiError::internal())?,
    };
    let requested = root.join(path);
    if requested
        .strip_prefix(&root)
        .is_ok_and(|relative| !allowed_asset(relative))
    {
        return Err(ApiError::forbidden());
    }
    let path = tokio::fs::canonicalize(requested)
        .await
        .map_err(|_| ApiError::forbidden())?;
    if !path.strip_prefix(&root).is_ok_and(allowed_asset)
        || !tokio::fs::metadata(&path)
            .await
            .is_ok_and(|meta| meta.is_file())
    {
        return Err(ApiError::forbidden());
    }
    let file = tokio::fs::File::open(&path)
        .await
        .map_err(|_| ApiError::forbidden())?;
    let mime = mime_guess::from_path(&path).first_or_octet_stream();
    Ok((
        [
            (header::CONTENT_TYPE, mime.as_ref()),
            (
                HeaderName::from_static("cross-origin-resource-policy"),
                "same-origin",
            ),
            (
                header::CONTENT_SECURITY_POLICY,
                "sandbox; default-src 'none'; style-src 'unsafe-inline'; img-src data:; frame-ancestors 'self'",
            ),
        ],
        Body::from_stream(tokio_util::io::ReaderStream::new(file)),
    )
        .into_response())
}

async fn html_preview(
    State(state): State<Arc<ServerState>>,
    _: UnifiedAuth,
    Query(query): Query<AssetPath>,
) -> Result<Response, ApiError> {
    let path =
        percent_encoding::utf8_percent_encode(&query.path, percent_encoding::NON_ALPHANUMERIC);
    let request = axum::http::Request::builder()
        .uri(format!("/{path}"))
        .body(Vec::new())
        .map_err(|_| ApiError::internal())?;
    let response = state.backend.serve_html_preview(request).await?;
    let (mut parts, body) = response.into_parts();
    parts.headers.append(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("frame-ancestors 'self'"),
    );
    Ok(Response::from_parts(parts, Body::from(body)))
}

async fn signed_html_preview(
    State(state): State<Arc<ServerState>>,
    AxumPath(token): AxumPath<String>,
) -> Result<Response, ApiError> {
    let now_ms = Utc::now().timestamp_millis();
    let preview_path = state
        .gateway
        .kivio_link()
        .resolve_preview(&token, now_ms)
        .ok_or_else(ApiError::forbidden)?;
    let encoded_path =
        percent_encoding::utf8_percent_encode(&preview_path, percent_encoding::NON_ALPHANUMERIC);
    let request = axum::http::Request::builder()
        .uri(format!("/{encoded_path}"))
        .body(Vec::new())
        .map_err(|_| ApiError::internal())?;
    let response = state.backend.serve_html_preview(request).await?;
    let (mut parts, body) = response.into_parts();
    if parts.status == StatusCode::OK {
        parts.headers.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("private, max-age=1800"),
        );
    }
    parts.headers.insert(
        HeaderName::from_static("cross-origin-resource-policy"),
        HeaderValue::from_static("cross-origin"),
    );
    Ok(Response::from_parts(parts, Body::from(body)))
}

#[derive(Deserialize)]
struct Ticket {
    ticket: String,
    #[serde(default)]
    dpop: Option<String>,
}

async fn upgrade(
    State(state): State<Arc<ServerState>>,
    Query(query): Query<Ticket>,
    ws: WebSocketUpgrade,
    request: Request,
) -> Response {
    let (parts, _) = request.into_parts();
    let now = Utc::now();
    let now_ms = now.timestamp_millis();
    let external_url = reconstruct_external_url(&parts, &state);
    let dpop_proof = query
        .dpop
        .as_deref()
        .or_else(|| parts.headers.get("dpop").and_then(|v| v.to_str().ok()));

    // 1. Try consuming DPoP / LocalAdmin WS ticket first (re-verifies DPoP proof key on upgrade!).
    let dpop_ticket_res = state.gateway.kivio_link().auth().consume_ws_ticket(
        &query.ticket,
        dpop_proof,
        &external_url,
        now_ms,
    );
    let authed_session = match dpop_ticket_res {
        Ok(Some(sess)) => sess,
        Err(err) => return oauth_error_response(err),
        Ok(None) => {
            // 2. Fall back to legacy cookie-originated WS ticket (enforces same-origin check).
            if direct_tls_cookie_web_blocked(is_direct_tls_parts(&parts), &state) {
                return ApiError::policy_denied(
                    "Cookie WebSocket tickets are disabled on the LAN TLS endpoint unless Remote Web LAN mode is enabled",
                )
                .into_response();
            }
            if !is_trusted_tunnel_parts(&parts, &state) && !origin_matches_host(&parts.headers) {
                return forbidden().into_response();
            }
            let gateway = Arc::clone(&state.gateway);
            let ticket = query.ticket;
            let Ok(Some(cookie_sid)) =
                tokio::task::spawn_blocking(move || gateway.consume_cookie_ws_ticket(&ticket, now))
                    .await
            else {
                return unauthorized().into_response();
            };
            AuthenticatedEnvironmentSession {
                session_id: cookie_sid,
                subject: SUBJECT_BROWSER_COOKIE.into(),
                scopes: vec!["environment:full".into(), "access:write".into()],
                method: AuthSessionMethod::Cookie,
                proof_key_thumbprint: None,
                expires_at_ms: None,
            }
        }
    };

    let tracked = state.sockets.token();
    ws.max_message_size(MAX_WS_BYTES)
        .max_frame_size(MAX_WS_BYTES)
        .on_upgrade(move |socket| async move {
            let _tracked = tracked;
            run_socket(state, authed_session, socket).await;
        })
}

#[derive(Serialize)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
enum ServerFrame<'a> {
    Hello {
        protocol_version: u32,
        session_id: Uuid,
        session_tier: &'static str,
        server_time: i64,
        server_time_ms: i64,
        environment_id: &'a str,
        ack_window: u32,
        workspace_watch: bool,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        direct_endpoints: Vec<ServerDirectEndpoint>,
    },
    ChatProtocol {
        event: &'a ChatProtocolEvent,
    },
    #[serde(rename = "tauri_event")] // Preserve the original WebSocket wire name.
    HostEvent {
        event: &'a str,
        payload: Value,
    },
    SessionRevoked {
        reason: &'static str,
    },
    Pong {
        ts: Value,
    },
}

async fn send_json_value(socket: &mut WebSocket, val: &Value) -> Result<(), ()> {
    let data = serde_json::to_string(val).map_err(|_| ())?;
    send_raw_text(socket, data).await
}

async fn send_possibly_chunked_value(
    socket: &mut WebSocket,
    val: &Value,
    chunk_bytes: Option<usize>,
) -> Result<(), ()> {
    let data = serde_json::to_string(val).map_err(|_| ())?;
    if let Some(limit) = chunk_bytes.filter(|&n| n >= 1024 && data.len() > n) {
        let chunk_id = Uuid::new_v4().to_string();
        let bytes = data.as_bytes();
        let mut parts = Vec::new();
        let mut start = 0usize;
        while start < bytes.len() {
            let mut end = (start + limit).min(bytes.len());
            while end < bytes.len() && !data.is_char_boundary(end) {
                end -= 1;
            }
            if end == start {
                end = bytes.len();
            }
            parts.push(&data[start..end]);
            start = end;
        }
        let total = parts.len();
        for (index, piece) in parts.into_iter().enumerate() {
            send_json_value(
                socket,
                &json!({
                    "type": "shell_chunk",
                    "chunkId": chunk_id,
                    "index": index,
                    "total": total,
                    "data": piece,
                }),
            )
            .await?;
        }
        return Ok(());
    }
    send_raw_text(socket, data).await
}

async fn send_raw_text(socket: &mut WebSocket, data: String) -> Result<(), ()> {
    if data.len() > MAX_RPC_BYTES {
        return Err(());
    }
    tokio::time::timeout(
        Duration::from_secs(5),
        socket.send(Message::Text(data.into())),
    )
    .await
    .map_err(|_| ())?
    .map_err(|_| ())
}

async fn send_frame(socket: &mut WebSocket, frame: ServerFrame<'_>) -> Result<(), ()> {
    let data = serde_json::to_string(&frame).map_err(|_| ())?;
    send_raw_text(socket, data).await
}

async fn run_socket(
    state: Arc<ServerState>,
    session: AuthenticatedEnvironmentSession,
    mut socket: WebSocket,
) {
    if state.shutdown.is_cancelled() {
        return;
    }
    let events = state.gateway.subscribe_protocol_events();
    let Some(mut connection) = state.gateway.register_connection(session.session_id) else {
        close_socket(&mut socket, Some("session_revoked")).await;
        return;
    };
    let revoked = tokio::select! {
        biased;
        reason = connection.revoked.wait_for(Option::is_some) => reason.ok().and_then(|reason| *reason),
        _ = state.shutdown.cancelled() => None,
        _ = relay(&mut socket, &state, &session, events) => None,
    };
    close_socket(&mut socket, revoked).await;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum RemoteEventAudience {
    LocalWindowOnly,
    RemoteSubscribed,
    Denied,
}

fn classify_remote_event(event: &str) -> RemoteEventAudience {
    const REMOTE_PREFIXES: &[&str] = &[
        "chat-",
        "bots-",
        "im-",
        "dock-",
        "automation-",
        "scheduled-tasks-",
        "kivio-",
        "bot-dm-",
        "media-station-",
        "workspace-board-",
        "notes-",
        "thread-workflows-",
    ];
    if event.is_empty()
        || event.len() > 100
        || !event.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-' | b':')
        })
    {
        return RemoteEventAudience::Denied;
    }
    if matches!(
        event,
        "chat-open-request"
            | "chat-open-conversation"
            | "chat-external-send-ready"
            | "chat-popout-scope-changed"
            | "chat-popouts-changed"
    ) {
        return RemoteEventAudience::LocalWindowOnly;
    }
    if matches!(
        event,
        "remote-web-changed"
            | "device-notifications-changed"
            | "bot-peer-changed"
            | "bot-direct-message-changed"
            | "bot-group-room-changed"
            | "usage-changed"
            | "app-update-changed"
            | "model-database-changed"
            | "subagent-irc"
            | "extensions-changed"
            | "external-agents-updated"
            | "external-cli-account-updated"
            | "mcp-server-state"
    ) || REMOTE_PREFIXES
        .iter()
        .any(|prefix| event.starts_with(prefix))
    {
        RemoteEventAudience::RemoteSubscribed
    } else {
        RemoteEventAudience::Denied
    }
}

fn event_allowed(event: &str) -> bool {
    classify_remote_event(event) == RemoteEventAudience::RemoteSubscribed
}

struct ViewingLeaseGuard<'a> {
    backend: &'a dyn RemoteBackend,
    key: String,
}

impl Drop for ViewingLeaseGuard<'_> {
    fn drop(&mut self) {
        self.backend.report_viewing(&self.key, None);
    }
}

#[derive(Default)]
struct EventSubscriptions(HashMap<String, Unlisten>);

impl EventSubscriptions {
    fn remove(&mut self, event: &str) {
        if let Some(stop) = self.0.remove(event) {
            stop();
        }
    }
}

impl Drop for EventSubscriptions {
    fn drop(&mut self) {
        for (_, stop) in self.0.drain() {
            stop();
        }
    }
}

struct ShellSubscriptionState {
    rx: broadcast::Receiver<Arc<ShellStoredEvent>>,
    omit_idle_subagents: bool,
    known_client_ids: HashSet<String>,
    last_sent_seq: u64,
    last_acked_seq: u64,
    ack_window: u32,
    chunk_bytes: Option<usize>,
    pending_queue: VecDeque<Arc<ShellStoredEvent>>,
}

impl ShellSubscriptionState {
    fn can_send_more(&self) -> bool {
        self.last_sent_seq.saturating_sub(self.last_acked_seq) < u64::from(self.ack_window.max(1))
    }
}

fn is_partial_conversation_event(ev: &ShellStoredEvent) -> bool {
    if ev.aggregate_kind != ShellAggregateKind::Conversation || ev.aggregate_id.is_empty() {
        return false;
    }
    let lower = ev.event_type.to_ascii_lowercase();
    if lower.ends_with("deleted")
        || lower.ends_with("removed")
        || ev.payload.get("deleted").and_then(Value::as_bool) == Some(true)
    {
        return false;
    }
    let Some(obj) = ev.payload.as_object() else {
        return false;
    };
    let row = obj.get("row").and_then(Value::as_object).unwrap_or(obj);
    !(row.get("title").is_some_and(Value::is_string)
        && (row.contains_key("createdAt") || row.contains_key("created_at")))
}

fn merge_shell_conversation_event_payload(ev: &mut ShellStoredEvent, resolved_row: &Value) {
    let Some(base_map) = resolved_row.as_object() else {
        return;
    };
    let mut merged = base_map.clone();
    if let Some(patch_map) = ev.payload.as_object() {
        for (k, v) in patch_map {
            merged.insert(k.clone(), v.clone());
        }
    }
    if ev.event_type.to_ascii_lowercase().contains("patch") {
        ev.event_type = "conversation.updated".to_owned();
    }
    ev.payload = Value::Object(merged);
}

async fn enrich_partial_conversation_events(state: &ServerState, items: &mut [ShellStoredEvent]) {
    let mut wanted_ids = HashSet::new();
    for item in items.iter() {
        if is_partial_conversation_event(item) {
            wanted_ids.insert(item.aggregate_id.clone());
        }
    }
    if wanted_ids.is_empty() {
        return;
    }
    let lookup: Vec<kivio_host_core::shell::ShellAggregateChange> = wanted_ids
        .into_iter()
        .map(
            |aggregate_id| kivio_host_core::shell::ShellAggregateChange {
                aggregate_kind: ShellAggregateKind::Conversation,
                aggregate_id,
                event_type: "conversation.deleted".into(),
                sequence: 1,
                subagent_sequence: 0,
                acknowledged_sequence: 0,
                subagent_created_sequence: 0,
            },
        )
        .collect();
    let Ok(Some(resolved)) = state.backend.resolve_shell_change_rows(&lookup).await else {
        return;
    };
    let by_id: HashMap<String, Value> = resolved
        .into_iter()
        .filter_map(|entry| entry.row.map(|row| (entry.aggregate_id, row)))
        .collect();
    if by_id.is_empty() {
        return;
    }
    for item in items.iter_mut() {
        if is_partial_conversation_event(item) {
            if let Some(row) = by_id.get(&item.aggregate_id) {
                merge_shell_conversation_event_payload(item, row);
            }
        }
    }
}

async fn emit_live_shell_event(
    socket: &mut WebSocket,
    state: &ServerState,
    sub: &mut ShellSubscriptionState,
    ev: &ShellStoredEvent,
) -> Result<(), ()> {
    if ev.sequence <= sub.last_sent_seq {
        return Ok(());
    }
    let was_known = sub.known_client_ids.contains(&ev.aggregate_id);
    if !was_known
        && ev.aggregate_kind == ShellAggregateKind::Conversation
        && !ev.aggregate_id.is_empty()
        && !is_partial_conversation_event(ev)
    {
        sub.known_client_ids.insert(ev.aggregate_id.clone());
    }
    if sub.omit_idle_subagents
        && ev.aggregate_kind == ShellAggregateKind::Conversation
        && (ev.is_subagent_created
            || ev.event_type == "conversation.run_started"
            || ev.event_type == "conversation.subagent_updated")
    {
        if let Ok(lineage) = state.backend.shell_lineage_rows(&ev.aggregate_id).await {
            let ancestors =
                wakeup_ancestor_backfill(&ev.aggregate_id, &lineage, &sub.known_client_ids);
            if !ancestors.is_empty() {
                for row in &ancestors {
                    sub.known_client_ids.insert(row.id.clone());
                }
                send_possibly_chunked_value(
                    socket,
                    &json!({
                        "type": "shell_ancestor_backfill",
                        "wokenConversationId": ev.aggregate_id,
                        "sequence": ev.sequence,
                        "ancestors": ancestors,
                    }),
                    sub.chunk_bytes,
                )
                .await?;
            }
        }
    }

    let mut enriched: Option<ShellStoredEvent> = None;
    if is_partial_conversation_event(ev) && (!was_known || sub.omit_idle_subagents) {
        let lookup = [kivio_host_core::shell::ShellAggregateChange {
            aggregate_kind: ShellAggregateKind::Conversation,
            aggregate_id: ev.aggregate_id.clone(),
            event_type: "conversation.deleted".into(),
            sequence: ev.sequence,
            subagent_sequence: 0,
            acknowledged_sequence: 0,
            subagent_created_sequence: 0,
        }];
        if let Ok(Some(mut resolved)) = state.backend.resolve_shell_change_rows(&lookup).await {
            if let Some(row) = resolved.pop().and_then(|r| r.row) {
                let is_subagent = row
                    .get("isSubagent")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
                    || row
                        .get("parentConversationId")
                        .is_some_and(Value::is_string);
                if !was_known || (sub.omit_idle_subagents && is_subagent) {
                    let mut copy = ev.clone();
                    merge_shell_conversation_event_payload(&mut copy, &row);
                    enriched = Some(copy);
                }
                sub.known_client_ids.insert(ev.aggregate_id.clone());
            }
        }
    }

    let wire_ev = enriched.as_ref().unwrap_or(ev);
    sub.last_sent_seq = ev.sequence;
    send_possibly_chunked_value(
        socket,
        &json!({
            "type": "shell_event",
            "sequence": ev.sequence,
            "event": wire_ev,
        }),
        sub.chunk_bytes,
    )
    .await
}

#[allow(clippy::too_many_lines)]
async fn relay(
    socket: &mut WebSocket,
    state: &Arc<ServerState>,
    session: &AuthenticatedEnvironmentSession,
    mut events: broadcast::Receiver<Arc<ChatProtocolEvent>>,
) -> Result<(), ()> {
    let now_ms = Utc::now().timestamp_millis();
    let desc_svc = state.gateway.kivio_link().descriptor_service();
    let direct_endpoints = desc_svc
        .resolve_direct_endpoints(state.http_bound_addr())
        .await;
    send_frame(
        socket,
        ServerFrame::Hello {
            protocol_version: PROTOCOL_VERSION,
            session_id: session.session_id,
            session_tier: SessionTier::from_session(session).as_str(),
            server_time: now_ms,
            server_time_ms: now_ms,
            environment_id: desc_svc.environment_id(),
            ack_window: DEFAULT_WS_ACK_WINDOW,
            workspace_watch: state.backend.supports_workspace_watch()
                && session.has_full_environment_access(),
            direct_endpoints,
        },
    )
    .await?;

    let (tx, mut host_events) = mpsc::channel(128);
    let (rpc_tx, mut rpc_results) = mpsc::channel::<Value>(64);
    let rpc_permits = Arc::new(tokio::sync::Semaphore::new(32));
    let overflow = CancellationToken::new();
    let mut listeners = EventSubscriptions::default();
    let mut workspace_rx: Option<mpsc::Receiver<Value>> = None;
    let mut shell_sub: Option<ShellSubscriptionState> = None;
    let view_guard = ViewingLeaseGuard {
        backend: state.backend.as_ref(),
        key: format!("ws:{}", Uuid::new_v4()),
    };

    loop {
        tokio::select! {
            _ = overflow.cancelled() => return Err(()),
            incoming = socket.recv() => match incoming {
                Some(Ok(Message::Text(text))) => {
                    let parsed: Value = serde_json::from_str(&text).map_err(|_| ())?;

                    // 1. `_tag`-dispatched frames (`Ping` / `ServerProbe` / `SubscribeShell` / `ShellAck`)
                    if let Some(tag) = parsed.get("_tag").and_then(Value::as_str) {
                        match tag {
                            "Ping" => {
                                let ts_ms = Utc::now().timestamp_millis();
                                send_json_value(socket, &json!({
                                    "_tag": "Pong",
                                    "serverTimeMs": ts_ms,
                                })).await?;
                                continue;
                            }
                            "ServerProbe" => {
                                let ts_ms = Utc::now().timestamp_millis();
                                let probe_id = parsed
                                    .get("probeId")
                                    .or_else(|| parsed.get("id"))
                                    .cloned()
                                    .unwrap_or(Value::Null);
                                send_json_value(socket, &json!({
                                    "type": "probe_ack",
                                    "_tag": "ServerProbeAck",
                                    "probeId": probe_id,
                                    "id": probe_id,
                                    "serverTimeMs": ts_ms,
                                })).await?;
                                continue;
                            }
                            "ShellAck" => {
                                if let (Some(sub), Some(seq)) = (
                                    shell_sub.as_mut(),
                                    parsed.get("sequence").and_then(Value::as_u64),
                                ) {
                                    sub.last_acked_seq = sub.last_acked_seq.max(seq);
                                    while sub.can_send_more() {
                                        let Some(ev) = sub.pending_queue.pop_front() else {
                                            break;
                                        };
                                        emit_live_shell_event(socket, state, sub, &ev).await?;
                                    }
                                }
                                continue;
                            }
                            _ => {}
                        }
                    }

                    // 2. `type`-dispatched frames
                    let Some(frame_type) = parsed.get("type").and_then(Value::as_str) else {
                        return Err(());
                    };
                    match frame_type {
                        "ping" => {
                            let ts = parsed.get("ts").cloned().ok_or(())?;
                            send_frame(socket, ServerFrame::Pong { ts }).await?;
                        }
                        "probe" => {
                            let ts_ms = Utc::now().timestamp_millis();
                            let probe_id = parsed
                                .get("probeId")
                                .or_else(|| parsed.get("id"))
                                .cloned()
                                .unwrap_or(Value::Null);
                            send_json_value(socket, &json!({
                                "type": "probe_ack",
                                "_tag": "ServerProbeAck",
                                "probeId": probe_id,
                                "id": probe_id,
                                "serverTimeMs": ts_ms,
                            })).await?;
                        }
                        "workspace_watch" => {
                            // Replacing or dropping this receiver releases this socket's lease.
                            workspace_rx = None;
                            if state.backend.supports_workspace_watch() {
                                if let Ok(request) = serde_json::from_value::<workspace::Request>(parsed.clone()) {
                                    if session.has_full_environment_access() {
                                        workspace_rx = Some(workspace::subscribe(
                                            Arc::clone(&state.backend),
                                            development_owner(session).is_some(),
                                            request,
                                        ));
                                    }
                                }
                            }
                        }
                        "workspace_unwatch" => workspace_rx = None,
                        "report_view" => {
                            let viewing = parsed
                                .get("viewing")
                                .and_then(Value::as_bool)
                                .unwrap_or(false);
                            let cid = viewing
                                .then(|| {
                                    parsed
                                        .get("conversationId")
                                        .or_else(|| parsed.get("conversation_id"))
                                        .and_then(Value::as_str)
                                })
                                .flatten();
                            view_guard.backend.report_viewing(&view_guard.key, cid);
                        }
                        "listen" => {
                            let event = parsed.get("event").and_then(Value::as_str).ok_or(())?.to_owned();
                            if event == "device-notifications-changed" && !session.has_full_environment_access() {
                                continue;
                            }
                            if event_allowed(&event) && listeners.0.len() < 128 && !listeners.0.contains_key(&event) {
                                let name = event.clone();
                                let tx = tx.clone();
                                let overflow = overflow.clone();
                                let stop = state.backend.listen(&event, Box::new(move |payload| {
                                    if tx.try_send((name.clone(), payload)).is_err() {
                                        overflow.cancel();
                                    }
                                }));
                                listeners.0.insert(event, stop);
                            }
                        }
                        "unlisten" => {
                            let event = parsed.get("event").and_then(Value::as_str).ok_or(())?;
                            listeners.remove(event);
                        }
                        "subscribe_shell" => {
                            let resume_from = parsed
                                .get("resumeFrom")
                                .or_else(|| parsed.get("afterSequence"))
                                .and_then(Value::as_u64);
                            let omit_idle = parsed
                                .get("omitIdleSubagents")
                                .and_then(Value::as_bool)
                                .unwrap_or(true);
                            let omit_older = parsed
                                .get("omitOlderSettled")
                                .and_then(Value::as_bool)
                                .unwrap_or(true);
                            let ack_window = parsed
                                .get("ackWindow")
                                .and_then(Value::as_u64)
                                .map_or(DEFAULT_WS_ACK_WINDOW, |w| (w as u32).clamp(1, 256));
                            let chunk_bytes = parsed
                                .get("chunkBytes")
                                .and_then(Value::as_u64)
                                .map(|b| b as usize);

                            let shell = state.gateway.kivio_link().shell();
                            let live_rx = shell.subscribe_live();
                            let ShellBootstrap { mut body, sequence: synced_seq, known_ids } =
                                shell_bootstrap(state, resume_from, omit_idle, omit_older).await.map_err(|_| ())?;
                            body["type"] = Value::String(format!("shell_{}", body["mode"].as_str().ok_or(())?));
                            send_possibly_chunked_value(socket, &body, chunk_bytes).await?;

                            shell_sub = Some(ShellSubscriptionState {
                                rx: live_rx,
                                omit_idle_subagents: omit_idle,
                                known_client_ids: known_ids,
                                last_sent_seq: synced_seq,
                                last_acked_seq: synced_seq,
                                ack_window,
                                chunk_bytes,
                                pending_queue: VecDeque::new(),
                            });
                        }
                        "unsubscribe_shell" => {
                            shell_sub = None;
                        }
                        "shell_ack" => {
                            if let (Some(sub), Some(seq)) = (
                                shell_sub.as_mut(),
                                parsed.get("sequence").and_then(Value::as_u64),
                            ) {
                                sub.last_acked_seq = sub.last_acked_seq.max(seq);
                                while sub.can_send_more() {
                                    let Some(ev) = sub.pending_queue.pop_front() else {
                                        break;
                                    };
                                    emit_live_shell_event(socket, state, sub, &ev).await?;
                                }
                            }
                        }
                        "rpc" => {
                            let id = parsed.get("id").cloned().unwrap_or(Value::Null);
                            let cmd = parsed.get("cmd").and_then(Value::as_str).ok_or(())?.to_owned();
                            let args = parsed
                                .get("args")
                                .and_then(Value::as_object)
                                .cloned()
                                .unwrap_or_default();
                            let command_id = parsed
                                .get("commandId")
                                .or_else(|| parsed.get("command_id"))
                                .and_then(Value::as_str)
                                .map(str::to_owned);

                            let Ok(permit) = Arc::clone(&rpc_permits).try_acquire_owned() else {
                                let busy = ApiError::new(
                                    StatusCode::TOO_MANY_REQUESTS,
                                    "Too many concurrent WebSocket RPC requests",
                                );
                                send_json_value(socket, &busy.to_ws_rpc_error_frame(id)).await?;
                                continue;
                            };
                            let state_for_rpc = Arc::clone(state);
                            let session_for_rpc = session.clone();
                            let rpc_tx_clone = rpc_tx.clone();
                            tokio::spawn(async move {
                                let _permit = permit;
                                let frame = match execute_rpc_with_receipts(
                                    &state_for_rpc,
                                    &session_for_rpc,
                                    cmd,
                                    args,
                                    command_id,
                                    None,
                                )
                                .await
                                {
                                    Ok((body, seq, deduplicated)) => {
                                        let val = match body {
                                            RpcBody::Json(text) => serde_json::from_str::<Value>(&text)
                                                .unwrap_or(Value::String(text)),
                                            RpcBody::Raw(bytes) => {
                                                use base64::{
                                                    engine::general_purpose::STANDARD, Engine as _,
                                                };
                                                json!({ "__rawBase64": STANDARD.encode(bytes) })
                                            }
                                        };
                                        json!({
                                            "type": "rpc_result",
                                            "id": id,
                                            "ok": true,
                                            "result": val,
                                            "sequence": seq,
                                            "deduplicated": deduplicated,
                                        })
                                    }
                                    Err(api_err) => api_err.to_ws_rpc_error_frame(id),
                                };
                                let _ = rpc_tx_clone.send(frame).await;
                            });
                        }
                        _ => return Err(()),
                    }
                }
                Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
                _ => return Ok(()),
            },
            update = async {
                match workspace_rx.as_mut() {
                    Some(rx) => rx.recv().await,
                    None => std::future::pending().await,
                }
            } => {
                match update {
                    Some(message) => send_json_value(socket, &message).await?,
                    None => workspace_rx = None,
                }
            }
            Some(rpc_frame) = rpc_results.recv() => {
                send_json_value(socket, &rpc_frame).await?;
            }
            Some((event, payload)) = host_events.recv() => {
                if listeners.0.contains_key(&event) {
                    send_frame(socket, ServerFrame::HostEvent { event: &event, payload }).await?;
                }
            }
            shell_item = async {
                match shell_sub.as_mut() {
                    Some(sub) => sub.rx.recv().await,
                    None => std::future::pending().await,
                }
            } => {
                match shell_item {
                    Ok(ev) => {
                        if let Some(sub) = shell_sub.as_mut() {
                            if ev.sequence > sub.last_sent_seq {
                                if sub.can_send_more() {
                                    emit_live_shell_event(socket, state, sub, &ev).await?;
                                } else {
                                    if sub.pending_queue.len() >= 1024 {
                                        return Err(());
                                    }
                                    sub.pending_queue.push_back(ev);
                                }
                            }
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        if let Some(sub) = shell_sub.as_mut() {
                            sub.pending_queue.clear();
                            let ShellBootstrap {
                                mut body,
                                sequence: synced_seq,
                                known_ids,
                            } = shell_bootstrap(
                                state,
                                Some(sub.last_sent_seq),
                                sub.omit_idle_subagents,
                                true,
                            )
                            .await
                            .map_err(|_| ())?;
                            body["type"] = Value::String(format!(
                                "shell_{}",
                                body["mode"].as_str().ok_or(())?
                            ));
                            send_possibly_chunked_value(socket, &body, sub.chunk_bytes).await?;
                            if !known_ids.is_empty() {
                                sub.known_client_ids = known_ids;
                            }
                            sub.last_sent_seq = synced_seq;
                            sub.last_acked_seq = synced_seq;
                        }
                    }
                    Err(broadcast::error::RecvError::Closed) => return Err(()),
                }
            }
            event = events.recv() => {
                match event {
                    Ok(event) => {
                        send_frame(socket, ServerFrame::ChatProtocol { event: &event }).await?;
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        send_frame(
                            socket,
                            ServerFrame::HostEvent {
                                event: kivio_host_core::chat_protocol::CHAT_PROTOCOL_CHANNEL_RESET_EVENT,
                                payload: Value::Null,
                            },
                        )
                        .await?;
                        if listeners.0.contains_key("chat-conversations-changed") {
                            send_frame(
                                socket,
                                ServerFrame::HostEvent {
                                    event: "chat-conversations-changed",
                                    payload: Value::Null,
                                },
                            )
                            .await?;
                        }
                    }
                    Err(broadcast::error::RecvError::Closed) => return Err(()),
                }
            }
        }
    }
}

async fn close_socket(socket: &mut WebSocket, revoked: Option<&'static str>) {
    let _ = tokio::time::timeout(Duration::from_secs(1), async {
        if let Some(reason) = revoked {
            let _ = send_frame(socket, ServerFrame::SessionRevoked { reason }).await;
        }
        let frame = revoked.map(|reason| CloseFrame {
            code: 1008,
            reason: reason.into(),
        });
        let _ = socket.send(Message::Close(frame)).await;
    })
    .await;
}

async fn static_asset(
    State(state): State<Arc<ServerState>>,
    uri: Uri,
    headers: HeaderMap,
    upgrade: Result<WebSocketUpgrade, axum::extract::ws::rejection::WebSocketUpgradeRejection>,
) -> Result<Response, StatusCode> {
    let path = percent_encoding::percent_decode_str(uri.path())
        .decode_utf8()
        .map_err(|_| StatusCode::BAD_REQUEST)?;
    if path.contains(['\\', '%', '\0']) || path.split('/').any(|part| matches!(part, "." | "..")) {
        return Err(StatusCode::FORBIDDEN);
    }
    let relative = path.trim_start_matches('/');
    if matches!(
        relative.split('/').next(),
        Some("api" | "ws" | "oauth" | "peer" | "hooks")
    ) {
        return Err(StatusCode::NOT_FOUND);
    }
    if let Some((vite_cfg, vite_client)) = &state.vite {
        if let Ok(upgrade) = upgrade {
            if relative.is_empty()
                && origin_matches_host(&headers)
                && headers
                    .get(header::SEC_WEBSOCKET_PROTOCOL)
                    .is_some_and(|value| value == "vite-hmr")
            {
                return vite_hmr(upgrade, uri, &vite_cfg.vite_addr, &state).await;
            }
            return Err(StatusCode::FORBIDDEN);
        }
        if vite_path_allowed(&vite_cfg.project_root, relative).await {
            if let Some(response) = proxy_vite(vite_client, &vite_cfg.vite_addr, &uri).await? {
                return Ok(response);
            }
        }
    }

    if relative.contains(':') {
        return Err(StatusCode::FORBIDDEN);
    }
    let route = relative.is_empty() || Path::new(relative).extension().is_none();
    let relative = if route { "index.html" } else { relative };
    let has_dist_file = if state.backend.is_desktop_dev_host() {
        dist_file(&state, relative).await?.is_some()
    } else {
        false
    };
    if let Some(asset) = state
        .backend
        .resolve_frontend_asset(relative, has_dist_file)
        .await?
    {
        return frontend_response(
            asset.bytes,
            &asset.mime_type,
            false,
            relative == "index.html",
        );
    }
    if let Some(path) = dist_file(&state, relative).await? {
        let mime = mime_guess::from_path(&path).first_or_octet_stream();
        let bytes = tokio::fs::read(path)
            .await
            .map_err(|_| StatusCode::NOT_FOUND)?;
        return frontend_response(bytes, mime.as_ref(), false, relative == "index.html");
    }
    if route || relative == "index.html" {
        return Ok((StatusCode::SERVICE_UNAVAILABLE, Html(FALLBACK_PAGE)).into_response());
    }
    Err(StatusCode::NOT_FOUND)
}

async fn dist_file(state: &ServerState, relative: &str) -> Result<Option<PathBuf>, StatusCode> {
    let Some(root) = &state.static_root else {
        return Ok(None);
    };
    let Ok(root) = tokio::fs::canonicalize(root).await else {
        return Ok(None);
    };
    let Ok(path) = tokio::fs::canonicalize(root.join(relative)).await else {
        return Ok(None);
    };
    if !path.starts_with(&root) {
        return Err(StatusCode::FORBIDDEN);
    }
    Ok(tokio::fs::metadata(&path)
        .await
        .is_ok_and(|meta| meta.is_file())
        .then_some(path))
}

pub fn looks_like_html(bytes: &[u8]) -> bool {
    let prefix = bytes.get(..bytes.len().min(16)).unwrap_or_default();
    let prefix = String::from_utf8_lossy(prefix)
        .trim_start()
        .to_ascii_lowercase();
    prefix.starts_with("<!doctype html") || prefix.starts_with("<html")
}

fn frontend_response(
    bytes: impl Into<Bytes>,
    mime: &str,
    dev: bool,
    is_index: bool,
) -> Result<Response, StatusCode> {
    let bytes = bytes.into();
    if !is_index {
        return Ok(([(header::CONTENT_TYPE, mime)], bytes).into_response());
    }
    let mut html = String::from_utf8(bytes.into()).map_err(|_| StatusCode::BAD_GATEWAY)?;
    let head = html.find("<head>").ok_or(StatusCode::BAD_GATEWAY)? + "<head>".len();
    html.insert_str(head, REMOTE_META);
    let mut response = Html(html).into_response();
    let headers = response.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    if dev {
        headers.insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_str(&format!("{CSP} 'unsafe-inline'")).expect("valid frontend CSP"),
        );
    }
    Ok(response)
}

pub const DEFAULT_VITE_ADDR: &str = "127.0.0.1:5713";

async fn vite_path_allowed(project: &Path, relative: &str) -> bool {
    const ROOTS: &[&str] = &[
        "src",
        "node_modules",
        "public",
        "src-tauri/resources/experts",
    ];
    if relative.is_empty() || relative == "index.html" {
        return true;
    }
    if matches!(relative, "@vite/client" | "@react-refresh") {
        return true;
    }
    if relative.starts_with("@id/__x00__virtual:chat-protocol-validators") {
        return true;
    }
    let target = if let Some(raw_path) = relative.strip_prefix("@fs/") {
        #[cfg(windows)]
        let path = PathBuf::from(raw_path.trim_start_matches('/'));
        #[cfg(not(windows))]
        let path = Path::new("/").join(raw_path);
        path
    } else if ROOTS
        .iter()
        .any(|root| Path::new(relative).starts_with(root))
    {
        project.join(relative)
    } else {
        project.join("public").join(relative)
    };
    let Ok(target) = tokio::fs::canonicalize(target).await else {
        return false;
    };
    for root in ROOTS {
        let Ok(canon_root) = tokio::fs::canonicalize(project.join(root)).await else {
            continue;
        };
        if let Ok(rel_within_root) = target.strip_prefix(&canon_root) {
            return !rel_within_root.components().any(|part| {
                let name = part.as_os_str().to_string_lossy();
                name.starts_with('.') && name != ".vite"
            });
        }
    }
    false
}

async fn proxy_vite(
    client: &reqwest::Client,
    vite_addr: &str,
    uri: &Uri,
) -> Result<Option<Response>, StatusCode> {
    let url = format!(
        "http://{vite_addr}{}",
        uri.path_and_query().map_or("/", |path| path.as_str())
    );
    let response = match client.get(url).send().await {
        Ok(response) if response.status().is_success() => response,
        Ok(response) if response.status() == StatusCode::NOT_FOUND => return Ok(None),
        Ok(response) => return Err(response.status()),
        Err(error) if error.is_connect() => return Ok(None),
        Err(_) => return Err(StatusCode::BAD_GATEWAY),
    };
    let mime = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|mime| mime.to_str().ok())
        .unwrap_or("application/octet-stream")
        .to_owned();
    let index = matches!(uri.path(), "/" | "/index.html");
    if !index && mime.starts_with("text/html") {
        return Ok(None);
    }
    let bytes = response
        .bytes()
        .await
        .map_err(|_| StatusCode::BAD_GATEWAY)?;
    frontend_response(bytes, &mime, true, index).map(Some)
}

async fn vite_hmr(
    upgrade: WebSocketUpgrade,
    uri: Uri,
    vite_addr: &str,
    state: &ServerState,
) -> Result<Response, StatusCode> {
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    let path = uri.path_and_query().map_or("/", |path| path.as_str());
    let mut request = format!("ws://{vite_addr}{path}")
        .into_client_request()
        .map_err(|_| StatusCode::BAD_REQUEST)?;
    request.headers_mut().insert(
        header::SEC_WEBSOCKET_PROTOCOL,
        HeaderValue::from_static("vite-hmr"),
    );
    let (mut upstream, _) = tokio::time::timeout(
        Duration::from_secs(2),
        tokio_tungstenite::connect_async(request),
    )
    .await
    .map_err(|_| StatusCode::BAD_GATEWAY)?
    .map_err(|_| StatusCode::BAD_GATEWAY)?;
    let tracked = state.sockets.token();
    let shutdown = state.shutdown.clone();
    Ok(upgrade
        .protocols(["vite-hmr"])
        .max_message_size(MAX_WS_BYTES)
        .on_upgrade(move |mut socket| async move {
            use futures::{SinkExt, StreamExt};
            use tokio_tungstenite::tungstenite::Message as UpstreamMessage;
            let _tracked = tracked;
            loop {
                tokio::select! {
                    _ = shutdown.cancelled() => break,
                    incoming = socket.recv() => match incoming {
                        Some(Ok(Message::Text(text))) => {
                            if upstream.send(UpstreamMessage::Text(text.as_str().into())).await.is_err() { break }
                        }
                        Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
                        _ => break,
                    },
                    incoming = upstream.next() => match incoming {
                        Some(Ok(UpstreamMessage::Text(text))) => {
                            if socket.send(Message::Text(text.as_str().into())).await.is_err() { break }
                        }
                        Some(Ok(UpstreamMessage::Ping(_) | UpstreamMessage::Pong(_))) => {}
                        _ => break,
                    },
                }
            }
        }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote_web::backend::{ApiResult, BoxFuture, EventHandler};
    use futures::{SinkExt, StreamExt};
    use kivio_host_core::chat_protocol::{
        ChatConversationEvent, ChatConversationEventEnvelope, ChatProtocolScope,
        CHAT_PROTOCOL_VERSION,
    };
    use parking_lot::Mutex;
    use reqwest::{Client, RequestBuilder};
    use serde_json::Value;
    use tempfile::TempDir;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;
    use tokio_tungstenite::tungstenite::{
        client::IntoClientRequest, Error as WsError, Message as WsMessage,
    };
    use tokio_tungstenite::{connect_async, MaybeTlsStream, WebSocketStream};

    type MockEventListener = (String, Arc<dyn Fn(Value) + Send + Sync>);

    #[derive(Default)]
    struct MockEventBus {
        next_id: u64,
        listeners: HashMap<u64, MockEventListener>,
    }

    impl MockEventBus {
        fn emit(&self, name: &str, payload: Value) {
            let callbacks: Vec<_> = self
                .listeners
                .values()
                .filter(|(event, _)| event == name)
                .map(|(_, cb)| Arc::clone(cb))
                .collect();
            for cb in callbacks {
                cb(payload.clone());
            }
        }
    }

    struct MockRemoteBackend {
        calls: Arc<Mutex<Vec<(String, Value)>>>,
        events: Arc<Mutex<MockEventBus>>,
        workspace_watch: bool,
        allowed_roots: Arc<Mutex<Vec<PathBuf>>>,
    }

    impl RemoteBackend for MockRemoteBackend {
        fn rpc<'a>(
            &'a self,
            cmd: String,
            args: Value,
            _session: &'a AuthenticatedEnvironmentSession,
            _reserved_creation_id: Option<String>,
        ) -> BoxFuture<'a, ApiResult<RpcBody>> {
            Box::pin(async move {
                let fail = cmd == "chat_get_conversation";
                let raw = cmd == "get_model_database" && args.get("catalog").is_none();
                self.calls.lock().push((cmd, args.clone()));
                if fail {
                    return Err(ApiError::new(
                        StatusCode::BAD_REQUEST,
                        json!({"kind": "not_found"}),
                    ));
                }
                if raw {
                    return Ok(RpcBody::Raw(vec![0, 127, 255]));
                }
                Ok(RpcBody::Json(args.to_string()))
            })
        }

        fn listen(&self, event: &str, handler: EventHandler) -> Unlisten {
            let mut bus = self.events.lock();
            bus.next_id += 1;
            let id = bus.next_id;
            let cb: Arc<dyn Fn(Value) + Send + Sync> = Arc::from(handler);
            bus.listeners.insert(id, (event.to_owned(), cb));
            let events = Arc::clone(&self.events);
            Box::new(move || {
                events.lock().listeners.remove(&id);
            })
        }

        fn supports_workspace_watch(&self) -> bool {
            self.workspace_watch
        }

        fn resolve_workspace_workdir(&self, workdir: &str, _developer: bool) -> Option<PathBuf> {
            let canonical = Path::new(workdir.trim()).canonicalize().ok()?;
            let roots = self.allowed_roots.lock();
            roots
                .iter()
                .any(|root| canonical.starts_with(root))
                .then_some(canonical)
        }

        fn resolve_shell_change_rows<'a>(
            &'a self,
            changes: &'a [kivio_host_core::shell::ShellAggregateChange],
        ) -> BoxFuture<'a, ApiResult<Option<Vec<kivio_host_core::shell::ShellResolvedChangeRow>>>>
        {
            let resolved = changes
                .iter()
                .map(|change| kivio_host_core::shell::ShellResolvedChangeRow {
                    aggregate_kind: change.aggregate_kind,
                    aggregate_id: change.aggregate_id.clone(),
                    sequence: change.sequence,
                    acknowledges_command: false,
                    deleted: false,
                    row: (change.aggregate_id == "conv_fanout").then(|| {
                        json!({
                            "id": "conv_fanout",
                            "title": "Fan-Out Thread",
                            "createdAt": 1000,
                            "updatedAt": 2000,
                            "isSubagent": false,
                            "isRunning": false,
                            "unread": false,
                        })
                    }),
                })
                .collect();
            Box::pin(async move { Ok(Some(resolved)) })
        }
    }

    type ClientSocket = WebSocketStream<MaybeTlsStream<TcpStream>>;

    struct Fixture {
        gateway: Arc<RemoteWebGateway>,
        addr: SocketAddr,
        calls: Arc<Mutex<Vec<(String, Value)>>>,
        events: Arc<Mutex<MockEventBus>>,
        allowed_roots: Arc<Mutex<Vec<PathBuf>>>,
        client: Client,
        shutdown: CancellationToken,
        task: tokio::task::JoinHandle<()>,
        _dir: TempDir,
    }

    impl Fixture {
        async fn start(static_root: Option<PathBuf>) -> Self {
            Self::start_with_workspace(static_root, false).await
        }

        async fn start_with_workspace(static_root: Option<PathBuf>, workspace_watch: bool) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let gateway =
                Arc::new(RemoteWebGateway::load_isolated(dir.path().join("remote_web")).unwrap());
            let calls = Arc::new(Mutex::new(Vec::new()));
            let events = Arc::new(Mutex::new(MockEventBus::default()));
            let allowed_roots = Arc::new(Mutex::new(Vec::new()));
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let shutdown = CancellationToken::new();
            let backend: Arc<dyn RemoteBackend> = Arc::new(MockRemoteBackend {
                calls: Arc::clone(&calls),
                events: Arc::clone(&events),
                workspace_watch,
                allowed_roots: Arc::clone(&allowed_roots),
            });
            let task = tokio::spawn(serve(
                listener,
                gateway.clone(),
                backend,
                static_root,
                shutdown.clone(),
            ));
            Self {
                gateway,
                addr,
                calls,
                events,
                allowed_roots,
                shutdown,
                task,
                _dir: dir,
                client: Client::builder()
                    .no_proxy()
                    .timeout(Duration::from_secs(5))
                    .build()
                    .unwrap(),
            }
        }

        fn request(&self, method: Method, path: &str) -> RequestBuilder {
            self.client
                .request(method, format!("http://{}{path}", self.addr))
        }

        fn post(&self, path: &str, cookie: &str) -> RequestBuilder {
            self.request(Method::POST, path)
                .header("X-Remote-Client", "1")
                .header(header::ORIGIN, format!("http://{}", self.addr))
                .header(header::COOKIE, cookie)
        }

        async fn login(&self, credential: &str) -> reqwest::Response {
            self.request(Method::POST, "/api/v1/auth/login")
                .header("X-Remote-Client", "1")
                .json(&json!({ "credential": credential, "deviceLabel": "Test Browser" }))
                .send()
                .await
                .unwrap()
        }

        async fn device(&self) -> String {
            let response = self.login(&self.gateway.reveal_master_token()).await;
            assert_eq!(response.status(), StatusCode::OK);
            cookie(&response).split(';').next().unwrap().to_owned()
        }

        async fn ticket(&self, cookie: &str) -> String {
            let before = Utc::now().timestamp_millis();
            let response = self
                .post("/api/v1/auth/ws-ticket", cookie)
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let data = response.json::<Value>().await.unwrap();
            let expires = data["expiresAt"].as_i64().unwrap();
            assert!((before + 30_000..=Utc::now().timestamp_millis() + 30_000).contains(&expires));
            data["ticket"].as_str().unwrap().into()
        }

        async fn connect(
            &self,
            ticket: &str,
            origin: Option<&str>,
        ) -> Result<ClientSocket, WsError> {
            let mut request = format!("ws://{}/ws/v1?ticket={ticket}", self.addr)
                .into_client_request()
                .unwrap();
            if let Some(origin) = origin {
                request
                    .headers_mut()
                    .insert(header::ORIGIN, HeaderValue::from_str(origin).unwrap());
            }
            tokio::time::timeout(Duration::from_secs(5), connect_async(request))
                .await
                .unwrap()
                .map(|(socket, _)| socket)
        }

        async fn session(&self, cookie: &str) -> reqwest::Response {
            self.request(Method::GET, "/api/v1/auth/me")
                .header(header::COOKIE, cookie)
                .send()
                .await
                .unwrap()
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            self.shutdown.cancel();
        }
    }

    fn cookie(response: &reqwest::Response) -> &str {
        response.headers()[header::SET_COOKIE].to_str().unwrap()
    }

    async fn frame(socket: &mut ClientSocket) -> Value {
        let message = tokio::time::timeout(Duration::from_secs(5), socket.next())
            .await
            .unwrap()
            .expect("WebSocket message")
            .expect("WebSocket receiver");
        serde_json::from_str(message.to_text().unwrap()).unwrap()
    }

    async fn expect_close(socket: &mut ClientSocket) {
        let message = tokio::time::timeout(Duration::from_secs(5), socket.next())
            .await
            .unwrap();
        assert!(
            matches!(message, Some(Ok(WsMessage::Close(_)))),
            "{message:?}"
        );
    }

    async fn hello(socket: &mut ClientSocket) -> Uuid {
        let hello = frame(socket).await;
        assert_eq!(hello["type"], "hello");
        assert_eq!(hello["protocolVersion"], 1);
        assert_eq!(hello["sessionTier"], "session_basic");
        assert!(hello["serverTime"].as_i64().unwrap() > 0);
        hello["sessionId"].as_str().unwrap().parse().unwrap()
    }

    async fn expect_revoked(socket: &mut ClientSocket, reason: &str) {
        assert_eq!(
            frame(socket).await,
            json!({ "type": "session_revoked", "reason": reason })
        );
        expect_close(socket).await;
    }

    #[tokio::test]
    async fn health_is_public_and_session_probe_requires_a_cookie() {
        let fixture = Fixture::start(None).await;
        let response = fixture
            .request(Method::GET, "/api/v1/health")
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.json::<Value>().await.unwrap(),
            json!({ "ok": true, "protocolVersion": 1, "version": crate::KIVIO_APP_VERSION })
        );
        assert_eq!(fixture.session("").await.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn login_sets_strict_cookie_and_rate_limits_the_eleventh_failure() {
        let fixture = Fixture::start(None).await;
        let master = fixture.gateway.reveal_master_token();
        let master_login = fixture.login(&master).await;
        assert_eq!(master_login.status(), StatusCode::OK);
        let header = cookie(&master_login);
        assert!(header.starts_with("kivio_remote_session="));
        assert!(header.contains("; HttpOnly; SameSite=Strict; Path=/"));
        assert!(!header.contains("; Secure"));
        let device = header.split(';').next().unwrap();
        assert_eq!(
            fixture.session(device).await.status(),
            StatusCode::NO_CONTENT
        );

        let pairing = fixture.gateway.create_pairing(None).unwrap();
        let pair_login = fixture
            .request(Method::POST, "/api/v1/auth/login")
            .header("X-Remote-Client", "1")
            .header(header::ORIGIN, format!("https://{}", fixture.addr))
            .header("x-forwarded-proto", "https")
            .json(&json!({ "credential": pairing.code }))
            .send()
            .await
            .unwrap();
        assert_eq!(pair_login.status(), StatusCode::OK);
        let header = cookie(&pair_login);
        assert!(header.starts_with("kivio_remote_session="));
        assert!(header.contains("; HttpOnly; SameSite=Strict; Path=/"));
        assert!(header.ends_with("; Secure"));

        assert_eq!(
            fixture.login(&pairing.code).await.status(),
            StatusCode::UNAUTHORIZED
        );
        for _ in 0..9 {
            assert_eq!(
                fixture.login("incorrect").await.status(),
                StatusCode::UNAUTHORIZED
            );
        }
        assert_eq!(
            fixture.login("incorrect").await.status(),
            StatusCode::TOO_MANY_REQUESTS
        );
    }

    #[tokio::test]
    async fn mutations_require_client_header_matching_origin_and_bounded_body() {
        let fixture = Fixture::start(None).await;
        let master = fixture.gateway.reveal_master_token();
        let request = || {
            fixture
                .request(Method::POST, "/api/v1/auth/login")
                .json(&json!({ "credential": master }))
        };
        let response = request().send().await.unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        for origin in ["https://example.invalid", "null", "http://127.0.0.1:1"] {
            let response = request()
                .header("X-Remote-Client", "1")
                .header(header::ORIGIN, origin)
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::FORBIDDEN);
        }
        let device = fixture.device().await;
        let mutating = fixture
            .request(Method::POST, "/api/v1/rpc")
            .header("X-Remote-Client", "1")
            .header(header::COOKIE, &device)
            .header(header::ORIGIN, "https://example.invalid")
            .json(&json!({}))
            .send()
            .await
            .unwrap();
        assert_eq!(mutating.status(), StatusCode::FORBIDDEN);
        let too_large = "a".repeat(256 * 1024);
        let response = fixture
            .post("/api/v1/auth/login", &device)
            .json(&json!({ "credential": too_large }))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
        let response = fixture
            .post("/api/v1/auth/ws-ticket", &device)
            .body(vec![0; 256 * 1024 + 1])
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
        assert!(fixture.calls.lock().is_empty());
    }

    #[tokio::test]
    async fn rpc_compresses_only_large_reads_when_requested() {
        use std::io::Read;
        let fixture = Fixture::start(None).await;
        let device = fixture.device().await;
        for (cmd, encoding, count, compressed) in [
            ("get_model_database", "br, gzip, deflate", 10_000, true),
            ("get_model_database", "gzip;q=0, br", 10_000, false),
            ("chat_get_conversation_window", "gzip", 10_000, true),
            ("chat_get_conversations", "gzip", 10_000, true),
            ("chat_get_conversations", "gzip", 1, false),
            ("mobile_catalog", "gzip", 10_000, true),
            ("mobile_catalog", "gzip", 50, false),
            ("mobile_catalog", "gzip;q=0", 10_000, false),
            ("get_settings", "gzip", 10_000, false),
        ] {
            let args = json!({ "catalog": "model-name".repeat(count) });
            let response = fixture
                .post("/api/v1/rpc", &device)
                .header(header::ACCEPT_ENCODING, encoding)
                .json(&json!({ "cmd": cmd, "args": args }))
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(response.headers()[header::CONTENT_TYPE], "application/json");
            assert_eq!(
                response.headers().contains_key(header::CONTENT_ENCODING),
                compressed
            );
            let body = response.bytes().await.unwrap();
            let decoded = if compressed {
                assert!(body.len() < 10_000);
                let mut data = Vec::new();
                flate2::read::GzDecoder::new(body.as_ref())
                    .read_to_end(&mut data)
                    .unwrap();
                data
            } else {
                body.to_vec()
            };
            assert_eq!(serde_json::from_slice::<Value>(&decoded).unwrap(), args);
        }
    }

    #[tokio::test]
    async fn rpc_checks_auth_and_origin_and_preserves_json_and_raw_results() {
        let fixture = Fixture::start(None).await;
        let path = "/api/v1/rpc";
        let original = json!({ "models": ["a:test"], "extra": { "preserve": true } });
        let request = json!({ "cmd": "set_favorite_models", "args": original });
        let response = fixture.post(path, "").json(&request).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        let device = fixture.device().await;
        let response = fixture
            .request(Method::POST, path)
            .header("X-Remote-Client", "1")
            .header(header::COOKIE, &device)
            .json(&request)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);

        for cmd in [
            "remote_web_reveal_master_token",
            "remote_web_reset_master_token",
            "remote_web_update_config",
            "remote_web_create_pairing",
            "lens_read_image",
            "capture_window",
            "screenshot",
            "ocr_read",
            "computer_control_check",
            "shortcuts_register",
            "open_devtools",
            "quit_app",
            "exit_app",
            "show_chat_window",
            "hide_chat_window",
            "close_translator_window",
            "chat_open_conversation_popout",
            "chat_mcp_test_server",
            "dock_available_editors",
            "dock_terminal_create",
            "dock_terminal_read",
            "dock_fs_write",
            "dock_git_commit",
            "dock_pr_create",
            "chat_create_conversation_worktree",
            "plugin:shell|execute",
            "future_desktop_command",
        ] {
            let response = fixture
                .post(path, &device)
                .json(&json!({ "cmd": cmd }))
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::FORBIDDEN, "{cmd}");
        }
        assert!(fixture.calls.lock().is_empty());

        let response = fixture
            .post(path, &device)
            .json(&request)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.json::<Value>().await.unwrap(), original);
        assert_eq!(
            &*fixture.calls.lock(),
            &[("set_favorite_models".into(), original)]
        );
        let response = fixture
            .post(path, &device)
            .json(&json!({ "cmd": "remote_web_snapshot" }))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        let response = fixture
            .post(path, &device)
            .json(&json!({
                "cmd": "chat_get_conversation", "args": { "id": "missing" }
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(
            response.json::<Value>().await.unwrap()["error"],
            json!({ "kind": "not_found" })
        );

        let response = fixture
            .post(path, &device)
            .json(&json!({"cmd": "get_model_database"}))
            .send()
            .await
            .unwrap();
        assert_eq!(
            response.headers()[header::CONTENT_TYPE],
            "application/octet-stream"
        );
        assert_eq!(response.bytes().await.unwrap().as_ref(), &[0, 127, 255]);

        for (size, status) in [
            (300_000, StatusCode::OK),
            (MAX_RPC_BYTES, StatusCode::PAYLOAD_TOO_LARGE),
        ] {
            let response = fixture
                .post(path, &device)
                .json(&json!({
                    "cmd": "chat_send_message", "args": { "content": "a".repeat(size) }
                }))
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), status);
        }
    }

    #[tokio::test]
    async fn authenticated_assets_are_confined_to_noncredential_regular_files() {
        let fixture = Fixture::start(None).await;
        let root = fixture._dir.path();
        for name in [
            "assets",
            "conversations/conv_1",
            "im/credentials",
            "provider-oauth",
            "external-cli-providers",
            "unknown-dir",
            "bots/assistant",
        ] {
            std::fs::create_dir_all(root.join(name)).unwrap();
        }
        let allowed = root.join("assets/image.png");
        let allowed_conv = root.join("conversations/conv_1/pic.png");
        std::fs::write(&allowed, "image fixture").unwrap();
        std::fs::write(&allowed_conv, "conv image").unwrap();
        for name in [
            "im/credentials/fixture.json",
            "provider-oauth/key.json",
            "external-cli-providers/profile.json",
            "unknown-dir/secret.json",
            "bots/bots.sqlite",
            "bots/assistant/bot.json",
            "settings.json",
            "settings-recovery-fixture.json",
        ] {
            std::fs::write(root.join(name), "credential fixture").unwrap();
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink(
            root.join("remote_web/auth.json"),
            root.join("assets/alias.json"),
        )
        .unwrap();
        let outside = tempfile::tempdir().unwrap();
        let outside_file = outside.path().join("visible.txt");
        std::fs::write(&outside_file, "outside fixture").unwrap();
        let fetch = |path: &str, cookie: &str| {
            let path =
                percent_encoding::utf8_percent_encode(path, percent_encoding::NON_ALPHANUMERIC);
            fixture
                .request(Method::GET, &format!("/api/v1/asset?path={path}"))
                .header(header::COOKIE, cookie)
                .send()
        };
        assert_eq!(
            fetch(allowed.to_str().unwrap(), "").await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
        let device = fixture.device().await;
        let response = fetch(allowed.to_str().unwrap(), &device).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[header::CONTENT_TYPE], "image/png");
        assert_eq!(
            response.headers()[header::X_CONTENT_TYPE_OPTIONS],
            "nosniff"
        );
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        assert_eq!(response.text().await.unwrap(), "image fixture");
        assert_eq!(
            fetch(allowed_conv.to_str().unwrap(), &device)
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
        for path in [
            "../assets/image.png",
            "assets/../assets/image.png",
            "assets",
            "remote_web/auth.json",
            "kivio_link/auth_state.json",
            "im/credentials/fixture.json",
            "provider-oauth/key.json",
            "external-cli-providers/profile.json",
            "unknown-dir/secret.json",
            "bots/bots.sqlite",
            "bots/assistant/bot.json",
            "settings.json",
            "settings-recovery-fixture.json",
            outside_file.to_str().unwrap(),
            #[cfg(unix)]
            "assets/alias.json",
        ] {
            assert_eq!(
                fetch(path, &device).await.unwrap().status(),
                StatusCode::FORBIDDEN,
                "{path}"
            );
        }
    }

    #[tokio::test]
    async fn workspace_watch_is_scoped_to_the_socket_and_rechecks_access() {
        let fixture = Fixture::start_with_workspace(None, true).await;
        let repo = tempfile::tempdir().unwrap();
        let root = repo.path().canonicalize().unwrap();
        std::fs::create_dir(root.join("src")).unwrap();
        fixture.allowed_roots.lock().push(root.clone());
        let token = fixture.device().await;
        async fn send(socket: &mut ClientSocket, data: Value) {
            socket
                .send(WsMessage::Text(data.to_string().into()))
                .await
                .unwrap();
        }
        let mut one = fixture
            .connect(&fixture.ticket(&token).await, None)
            .await
            .unwrap();
        let mut two = fixture
            .connect(&fixture.ticket(&token).await, None)
            .await
            .unwrap();
        for (id, socket) in [(1, &mut one), (2, &mut two)] {
            assert_eq!(frame(socket).await["workspaceWatch"], true);
            send(
                socket,
                json!({"type":"workspace_watch","id":id,"workdir":root,"paths":["src"]}),
            )
            .await;
            assert_eq!(
                frame(socket).await,
                json!({"type":"workspace_activity","id":id,"state":"ready"})
            );
        }
        send(&mut one, json!({"type":"workspace_unwatch"})).await;
        send(&mut one, json!({"type":"ping","ts":12})).await;
        assert_eq!(frame(&mut one).await["ts"], 12);
        std::fs::write(root.join("src/test.txt"), "changed").unwrap();
        assert_eq!(
            frame(&mut two).await,
            json!({"type":"workspace_activity","id":2,"state":"changed"})
        );
        send(
            &mut one,
            json!({"type":"workspace_watch","id":3,"workdir":root,"paths":["../other"]}),
        )
        .await;
        assert_eq!(
            frame(&mut one).await,
            json!({"type":"workspace_activity","id":3,"state":"unavailable"})
        );
        fixture.allowed_roots.lock().clear();
        std::fs::write(root.join("src/next.txt"), "next").unwrap();
        assert_eq!(
            frame(&mut two).await,
            json!({"type":"workspace_activity","id":2,"state":"unavailable"})
        );
    }

    #[tokio::test]
    async fn websocket_ticket_is_single_use_and_relay_delivers_chat_and_subscribed_host_events() {
        let fixture = Fixture::start(None).await;
        let token = fixture.device().await;
        let ticket = fixture.ticket(&token).await;
        let denied = fixture
            .connect(&ticket, Some("https://elsewhere.invalid"))
            .await;
        assert!(
            matches!(denied, Err(WsError::Http(response)) if response.status() == StatusCode::FORBIDDEN)
        );
        let origin = format!("http://{}", fixture.addr);
        let mut socket = fixture.connect(&ticket, Some(&origin)).await.unwrap();
        hello(&mut socket).await;
        let replay = fixture.connect(&ticket, Some(&origin)).await;
        assert!(
            matches!(replay, Err(WsError::Http(response)) if response.status() == StatusCode::UNAUTHORIZED)
        );

        async fn send(socket: &mut ClientSocket, data: Value) {
            socket
                .send(WsMessage::Text(data.to_string().into()))
                .await
                .unwrap();
        }

        let name = "kivio-settings-changed";
        let denied = "hotkey-warning";
        for event in [name, name, denied] {
            send(&mut socket, json!({"type":"listen", "event":event})).await;
        }
        send(&mut socket, json!({"type":"ping","ts":42})).await;
        assert_eq!(frame(&mut socket).await, json!({"type":"pong","ts":42}));
        fixture.events.lock().emit(denied, json!(0));
        fixture.events.lock().emit(name, json!({"version": 7}));
        assert_eq!(
            frame(&mut socket).await,
            json!({"type": "tauri_event", "event": name, "payload": {"version":7}})
        );
        send(&mut socket, json!({"type":"unlisten", "event":name})).await;
        send(&mut socket, json!({"type":"ping","ts":43})).await;
        assert_eq!(frame(&mut socket).await, json!({"type":"pong","ts":43}));
        fixture.events.lock().emit(name, json!(0));
        let event = ChatProtocolEvent::Conversation(ChatConversationEventEnvelope {
            protocol_version: CHAT_PROTOCOL_VERSION,
            scope: ChatProtocolScope::Conversation,
            conversation_id: "conv_remote".into(),
            revision: 12,
            event: ChatConversationEvent::TitleUpdated {
                title: "New title".into(),
            },
        });
        fixture.gateway.observe_protocol(&event);
        assert_eq!(
            frame(&mut socket).await,
            json!({
                "type":"chat_protocol","event":{"protocolVersion":1,"scope":"conversation",
                "conversationId":"conv_remote","revision":12,"type":"title_updated","title":"New title"}
            })
        );

        let mut ping = json!({"type":"ping","ts":44}).to_string();
        ping.push_str(&" ".repeat(MAX_WS_BYTES - ping.len()));
        socket
            .send(WsMessage::Text(ping.clone().into()))
            .await
            .unwrap();
        assert_eq!(frame(&mut socket).await, json!({"type":"pong","ts":44}));

        ping.push(' ');
        socket.send(WsMessage::Text(ping.into())).await.unwrap();
        match tokio::time::timeout(Duration::from_secs(5), socket.next())
            .await
            .unwrap()
        {
            Some(Ok(WsMessage::Close(_))) => {}
            // Rejecting the frame header leaves unread payload bytes on Windows.
            #[cfg(windows)]
            Some(Err(WsError::Io(err))) if err.kind() == std::io::ErrorKind::ConnectionReset => {}
            other => panic!("expected oversized frame rejection, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn revoke_closes_all_tabs_for_one_device_and_reset_closes_the_remaining_devices() {
        let fixture = Fixture::start(None).await;
        let first = fixture.device().await;
        let second = fixture.device().await;
        let third = fixture.device().await;
        let mut one = fixture
            .connect(&fixture.ticket(&first).await, None)
            .await
            .unwrap();
        let mut tab = fixture
            .connect(&fixture.ticket(&first).await, None)
            .await
            .unwrap();
        let mut two = fixture
            .connect(&fixture.ticket(&second).await, None)
            .await
            .unwrap();
        let mut three = fixture
            .connect(&fixture.ticket(&third).await, None)
            .await
            .unwrap();
        let id = hello(&mut one).await;
        assert_eq!(hello(&mut tab).await, id);
        assert_ne!(hello(&mut two).await, id);
        assert_ne!(hello(&mut three).await, id);
        assert_eq!(fixture.gateway.snapshot(Utc::now()).active_ws_count, 4);

        fixture.gateway.revoke_session(id).unwrap();
        expect_revoked(&mut one, "session_revoked").await;
        expect_revoked(&mut tab, "session_revoked").await;
        assert_eq!(
            fixture.session(&first).await.status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            fixture.session(&second).await.status(),
            StatusCode::NO_CONTENT
        );

        let old_ticket = fixture.ticket(&second).await;
        fixture.gateway.reset_master_token().unwrap();
        expect_revoked(&mut two, "master_token_reset").await;
        expect_revoked(&mut three, "master_token_reset").await;
        for cookie in [&first, &second, &third] {
            assert_eq!(
                fixture.session(cookie).await.status(),
                StatusCode::UNAUTHORIZED
            );
        }
        let stale_ticket = fixture.connect(&old_ticket, None).await;
        assert!(
            matches!(stale_ticket, Err(WsError::Http(response)) if response.status() == StatusCode::UNAUTHORIZED)
        );
        assert_eq!(fixture.gateway.snapshot(Utc::now()).active_ws_count, 0);
    }

    #[tokio::test]
    async fn logout_clears_cookie_and_stop_closes_websocket_and_listener() {
        let mut fixture = Fixture::start(None).await;
        let device = fixture.device().await;
        let mut socket = fixture
            .connect(&fixture.ticket(&device).await, None)
            .await
            .unwrap();
        hello(&mut socket).await;
        let response = fixture
            .post("/api/v1/auth/logout", &device)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert!(cookie(&response).starts_with("kivio_remote_session=;"));
        assert!(cookie(&response).contains("Max-Age=0"));
        expect_revoked(&mut socket, "session_revoked").await;
        assert_eq!(
            fixture.session(&device).await.status(),
            StatusCode::UNAUTHORIZED
        );

        let device = fixture.device().await;
        let mut socket = fixture
            .connect(&fixture.ticket(&device).await, None)
            .await
            .unwrap();
        hello(&mut socket).await;
        fixture.shutdown.cancel();
        expect_close(&mut socket).await;
        tokio::time::timeout(Duration::from_secs(5), &mut fixture.task)
            .await
            .unwrap()
            .unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            while TcpStream::connect(fixture.addr).await.is_ok() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("listener still accepts connections after shutdown");
    }

    #[tokio::test]
    async fn vite_can_load_the_main_workbench_expert_modules() {
        let project = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(Path::parent)
            .expect("repository root");
        assert!(vite_path_allowed(project, "src-tauri/resources/experts/acceptance.json").await);
        assert!(!vite_path_allowed(project, "src-tauri/Cargo.toml").await);
    }

    #[tokio::test]
    async fn static_files_and_spa_are_served_with_security_headers_without_traversal() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("dist");
        std::fs::create_dir_all(root.join("assets")).unwrap();
        std::fs::write(
            root.join("index.html"),
            "<html><head></head><body>Built frontend</body></html>",
        )
        .unwrap();
        std::fs::write(root.join("assets/main.js"), "export const ready = true;").unwrap();
        std::fs::write(dir.path().join("auth.json"), "private fixture").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(
            dir.path().join("auth.json"),
            root.join("assets/escape.json"),
        )
        .unwrap();
        let fixture = Fixture::start(Some(root.canonicalize().unwrap())).await;

        for path in ["/", "/conversations/conv_remote"] {
            let response = fixture.request(Method::GET, path).send().await.unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(
                response.headers()[header::CONTENT_TYPE],
                "text/html; charset=utf-8"
            );
            assert_eq!(
                response.headers()[header::X_CONTENT_TYPE_OPTIONS],
                "nosniff"
            );
            assert_eq!(response.headers()[header::REFERRER_POLICY], "no-referrer");
            let csp = response.headers()[header::CONTENT_SECURITY_POLICY]
                .to_str()
                .unwrap();
            assert!(csp.contains("frame-ancestors 'none'") && csp.contains("script-src 'self'"));
            assert!(!csp.contains("script-src 'self' 'unsafe-inline'"));
            assert_eq!(
                response.text().await.unwrap(),
                format!("<html><head>{REMOTE_META}</head><body>Built frontend</body></html>")
            );
        }
        let asset = fixture
            .request(Method::GET, "/assets/main.js")
            .send()
            .await
            .unwrap();
        assert_eq!(asset.status(), StatusCode::OK);
        assert!(asset.headers()[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .contains("javascript"));
        assert_eq!(asset.text().await.unwrap(), "export const ready = true;");
        for path in ["/api/v1/unknown", "/ws/unknown", "/assets/missing.js"] {
            assert_eq!(
                fixture
                    .request(Method::GET, path)
                    .send()
                    .await
                    .unwrap()
                    .status(),
                StatusCode::NOT_FOUND
            );
        }

        for path in [
            "/../auth.json",
            "/%2e%2e/auth.json",
            "/assets/..%2f..%2fauth.json",
        ] {
            let mut stream = TcpStream::connect(fixture.addr).await.unwrap();
            stream
                .write_all(
                    format!(
                        "GET {path} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n",
                        fixture.addr
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
            let mut response = String::new();
            tokio::time::timeout(Duration::from_secs(5), stream.read_to_string(&mut response))
                .await
                .unwrap()
                .unwrap();
            assert!(response.starts_with("HTTP/1.1 403"), "{response}");
            assert!(!response.contains("private fixture"));
        }
        #[cfg(unix)]
        assert_eq!(
            fixture
                .request(Method::GET, "/assets/escape.json")
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::FORBIDDEN
        );

        let fallback = Fixture::start(None).await;
        let response = fallback.request(Method::GET, "/").send().await.unwrap();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            response.headers()[header::CONTENT_TYPE],
            "text/html; charset=utf-8"
        );
        assert!(response
            .headers()
            .contains_key(header::CONTENT_SECURITY_POLICY));
        assert!(response
            .text()
            .await
            .unwrap()
            .contains("The Kivio frontend is unavailable on the host"));
    }

    #[test]
    fn event_allowlist_accepts_mcp_server_state_and_rejects_typo() {
        assert!(event_allowed("mcp-server-state"));
        assert!(!event_allowed("workspace:activity"));
        assert!(event_allowed("external-agents-updated"));
        assert!(event_allowed("external-cli-account-updated"));
        assert!(!event_allowed("external-cli-install"));
        assert!(event_allowed("device-notifications-changed"));
        assert!(event_allowed("bot-peer-changed"));
        assert!(event_allowed("bot-direct-message-changed"));
        assert!(!event_allowed("chat-open-conversation"));
        assert!(!event_allowed("chat-external-send-ready"));
        assert!(!event_allowed("device-notification-open"));
        assert!(!event_allowed("mcp-server-state-changed"));
    }

    #[tokio::test]
    async fn host_header_rejects_dns_rebinding_domains_and_allows_local_lan_tailscale() {
        let local: SocketAddr = "127.0.0.1:3773".parse().unwrap();
        for ok in [
            "localhost:3773",
            "127.0.0.1:8080",
            "[::1]:3773",
            "192.168.1.42:3773",
            "10.0.0.5:3773",
            "100.64.0.2:3773",
            "my-mac.local:3773",
            "my-mac.tail1234.ts.net",
            "my-mac:3773",
        ] {
            let mut headers = HeaderMap::new();
            headers.insert(header::HOST, HeaderValue::from_str(ok).unwrap());
            assert!(host_allowed(&headers, Some(local), "my-mac"), "{ok}");
        }
        for bad in [
            "evil.com:3773",
            "attacker.example",
            "8.8.8.8:3773",
            "1.1.1.1",
            "user@localhost:3773",
        ] {
            let mut headers = HeaderMap::new();
            headers.insert(header::HOST, HeaderValue::from_str(bad).unwrap());
            assert!(!host_allowed(&headers, Some(local), "my-mac"), "{bad}");
        }

        let fixture = Fixture::start(None).await;
        let mut stream = TcpStream::connect(fixture.addr).await.unwrap();
        stream
            .write_all(
                b"GET /api/v1/health HTTP/1.1\r\nHost: evil.com:3773\r\nOrigin: http://evil.com:3773\r\nConnection: close\r\n\r\n",
            )
            .await
            .unwrap();
        let mut response = String::new();
        tokio::time::timeout(Duration::from_secs(5), stream.read_to_string(&mut response))
            .await
            .unwrap()
            .unwrap();
        assert!(response.starts_with("HTTP/1.1 403"), "{response}");
    }

    #[tokio::test]
    async fn rpc_and_websocket_enforce_session_tiers_and_structured_403_codes() {
        use crate::kivio_link::auth::{GRANT_TYPE_TOKEN_EXCHANGE, TOKEN_TYPE_BOOTSTRAP};
        use crate::kivio_link::crypto::DpopClientKeyPair;

        let fixture = Fixture::start(None).await;
        let base_url = format!("http://{}", fixture.addr);
        let token_url = format!("{base_url}/oauth/token");
        let rpc_url = format!("{base_url}/api/v1/rpc");
        let ticket_url = format!("{base_url}/api/v1/auth/ws-ticket");
        let ws_base_url = format!("ws://{}/ws/v1", fixture.addr);

        let mint_dpop = |scopes: Option<Vec<String>>| {
            let gateway = Arc::clone(&fixture.gateway);
            let client = fixture.client.clone();
            let base_url = base_url.clone();
            let token_url = token_url.clone();
            async move {
                let cred = gateway
                    .kivio_link()
                    .auth()
                    .issue_pairing_credential(&base_url, None, scopes, Utc::now())
                    .unwrap();
                let key = DpopClientKeyPair::generate().unwrap();
                let resp = client
                    .post(&token_url)
                    .header(
                        "DPoP",
                        key.sign_proof("POST", &token_url, Utc::now().timestamp(), None, None)
                            .unwrap(),
                    )
                    .form(&[
                        ("grant_type", GRANT_TYPE_TOKEN_EXCHANGE),
                        ("subject_token", cred.code.as_str()),
                        ("subject_token_type", TOKEN_TYPE_BOOTSTRAP),
                    ])
                    .send()
                    .await
                    .unwrap()
                    .error_for_status()
                    .unwrap()
                    .json::<Value>()
                    .await
                    .unwrap();
                let access = resp["access_token"].as_str().unwrap().to_owned();
                (key, access)
            }
        };

        let dpop_rpc = |key: &DpopClientKeyPair,
                        access: &str,
                        cmd: &str,
                        args: Value,
                        command_id: Option<&str>| {
            let client = fixture.client.clone();
            let rpc_url = rpc_url.clone();
            let proof = key
                .sign_proof("POST", &rpc_url, Utc::now().timestamp(), None, Some(access))
                .unwrap();
            let auth = format!("DPoP {access}");
            let body = json!({ "cmd": cmd, "args": args, "commandId": command_id });
            async move {
                client
                    .post(&rpc_url)
                    .header(header::AUTHORIZATION, auth)
                    .header("DPoP", proof)
                    .json(&body)
                    .send()
                    .await
                    .unwrap()
            }
        };

        // 1. Cookie session (`session_basic`): structured 403 codes on HTTP RPC
        let cookie = fixture.device().await;
        for (cmd, expected_code, expected_tier) in [
            ("lens_read_image", "local_only", Some("local_physical_only")),
            (
                "remote_web_update_config",
                "local_admin_only",
                Some("local_admin_only"),
            ),
            (
                "chat_mcp_test_server",
                "local_admin_only",
                Some("local_admin_only"),
            ),
            (
                "dock_fs_write",
                "requires_full_device",
                Some("owner_full_device"),
            ),
            (
                "dock_terminal_create",
                "requires_full_device",
                Some("owner_full_device"),
            ),
            ("future_desktop_command", "policy_denied", None),
        ] {
            let resp = fixture
                .post("/api/v1/rpc", &cookie)
                .json(&json!({ "cmd": cmd }))
                .send()
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::FORBIDDEN, "{cmd}");
            let body: Value = resp.json().await.unwrap();
            assert_eq!(body["ok"], false, "{cmd}: {body}");
            assert_eq!(body["code"], expected_code, "{cmd}: {body}");
            assert!(body["error"].as_str().is_some_and(|s| !s.is_empty()));
            assert_eq!(body["error"], body["message"]);
            assert_eq!(
                body.get("requiredTier").and_then(Value::as_str),
                expected_tier
            );
        }

        // 2. OwnerFullDevice DPoP session (`owner_full_device`): hello sessionTier + RPC + WS RPC
        let (owner_key, owner_access) = mint_dpop(None).await;
        // Allowed privileged dev commands with proper receipt rules
        assert_eq!(
            dpop_rpc(
                &owner_key,
                &owner_access,
                "dock_fs_write",
                json!({}),
                Some("cmd-fs-1"),
            )
            .await
            .status(),
            StatusCode::OK
        );
        // Receipt required -> 400 when omitted
        assert_eq!(
            dpop_rpc(&owner_key, &owner_access, "dock_fs_write", json!({}), None)
                .await
                .status(),
            StatusCode::BAD_REQUEST
        );
        // Receipt forbidden -> 400 when supplied, 200 when omitted
        assert_eq!(
            dpop_rpc(
                &owner_key,
                &owner_access,
                "dock_terminal_write",
                json!({}),
                Some("forbidden-id"),
            )
            .await
            .status(),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            dpop_rpc(
                &owner_key,
                &owner_access,
                "dock_terminal_read",
                json!({}),
                None,
            )
            .await
            .status(),
            StatusCode::OK
        );
        // LocalAdminOnly and LocalPhysicalOnly still denied with exact codes
        let admin_denied: Value = dpop_rpc(
            &owner_key,
            &owner_access,
            "remote_web_update_config",
            json!({}),
            None,
        )
        .await
        .json()
        .await
        .unwrap();
        assert_eq!(admin_denied["code"], "local_admin_only");
        assert_eq!(admin_denied["requiredTier"], "local_admin_only");

        let local_denied: Value = dpop_rpc(
            &owner_key,
            &owner_access,
            "lens_read_image",
            json!({}),
            None,
        )
        .await
        .json()
        .await
        .unwrap();
        assert_eq!(local_denied["code"], "local_only");
        assert_eq!(local_denied["requiredTier"], "local_physical_only");

        // OwnerFullDevice WebSocket hello emits `sessionTier = "owner_full_device"` and structured WS rpc_result errors
        let ticket_resp: Value = fixture
            .client
            .post(&ticket_url)
            .header(header::AUTHORIZATION, format!("DPoP {owner_access}"))
            .header(
                "DPoP",
                owner_key
                    .sign_proof(
                        "POST",
                        &ticket_url,
                        Utc::now().timestamp(),
                        None,
                        Some(&owner_access),
                    )
                    .unwrap(),
            )
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        let owner_ticket = ticket_resp["ticket"].as_str().unwrap();
        let ws_dpop = owner_key
            .sign_proof(
                "GET",
                &format!("{base_url}/ws/v1"),
                Utc::now().timestamp(),
                None,
                None,
            )
            .unwrap();
        let ws_url = format!("{ws_base_url}?ticket={owner_ticket}&dpop={ws_dpop}");
        let (mut owner_ws, _) = connect_async(ws_url.into_client_request().unwrap())
            .await
            .unwrap();
        let owner_hello = frame(&mut owner_ws).await;
        assert_eq!(owner_hello["type"], "hello");
        assert_eq!(owner_hello["sessionTier"], "owner_full_device");

        owner_ws
            .send(WsMessage::Text(
                json!({ "type": "rpc", "id": 7, "cmd": "lens_read_image", "args": {} })
                    .to_string()
                    .into(),
            ))
            .await
            .unwrap();
        let ws_err = frame(&mut owner_ws).await;
        assert_eq!(ws_err["type"], "rpc_result");
        assert_eq!(ws_err["id"], 7);
        assert_eq!(ws_err["ok"], false);
        assert_eq!(ws_err["status"], 403);
        assert_eq!(ws_err["code"], "local_only");
        assert_eq!(ws_err["requiredTier"], "local_physical_only");
        assert_eq!(ws_err["error"], ws_err["message"]);

        // 3. Scoped DPoP (`access:read`) & (`access:write`)
        let (read_key, read_access) = mint_dpop(Some(vec!["access:read".into()])).await;
        assert_eq!(
            dpop_rpc(
                &read_key,
                &read_access,
                "chat_get_conversations",
                json!({}),
                None,
            )
            .await
            .status(),
            StatusCode::OK
        );
        let read_write_denied: Value = dpop_rpc(
            &read_key,
            &read_access,
            "chat_send_message",
            json!({}),
            None,
        )
        .await
        .json()
        .await
        .unwrap();
        assert_eq!(read_write_denied["code"], "policy_denied");

        let (write_key, write_access) = mint_dpop(Some(vec!["access:write".into()])).await;
        let scoped_dev_denied: Value = dpop_rpc(
            &write_key,
            &write_access,
            "dock_fs_write",
            json!({}),
            Some("scoped-1"),
        )
        .await
        .json()
        .await
        .unwrap();
        assert_eq!(scoped_dev_denied["code"], "requires_full_device");
        assert_eq!(scoped_dev_denied["requiredTier"], "owner_full_device");

        let scoped_upgrade_denied: Value = dpop_rpc(
            &write_key,
            &write_access,
            "remote_web_create_pairing",
            json!({ "bindToSessionKey": true }),
            None,
        )
        .await
        .json()
        .await
        .unwrap();
        assert_eq!(scoped_upgrade_denied["code"], "requires_full_device");

        let scoped_ticket_resp: Value = fixture
            .client
            .post(&ticket_url)
            .header(header::AUTHORIZATION, format!("DPoP {write_access}"))
            .header(
                "DPoP",
                write_key
                    .sign_proof(
                        "POST",
                        &ticket_url,
                        Utc::now().timestamp(),
                        None,
                        Some(&write_access),
                    )
                    .unwrap(),
            )
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        let scoped_ticket = scoped_ticket_resp["ticket"].as_str().unwrap();
        let scoped_ws_dpop = write_key
            .sign_proof(
                "GET",
                &format!("{base_url}/ws/v1"),
                Utc::now().timestamp(),
                None,
                None,
            )
            .unwrap();
        let (mut scoped_ws, _) = connect_async(
            format!("{ws_base_url}?ticket={scoped_ticket}&dpop={scoped_ws_dpop}")
                .into_client_request()
                .unwrap(),
        )
        .await
        .unwrap();
        let scoped_hello = frame(&mut scoped_ws).await;
        assert_eq!(scoped_hello["type"], "hello");
        assert_eq!(scoped_hello["sessionTier"], "scoped");

        // 4. LocalAdmin (`local_admin`): allowed for LocalAdminOnly(rpc_dispatched) and OwnerFullDevice,
        // blocked for LocalPhysicalOnly / non-dispatched LocalAdminOnly / device_push_*
        let admin_token = fixture
            .gateway
            .kivio_link()
            .auth()
            .local_admin_token()
            .to_owned();
        let admin_rpc = |cmd: &str, command_id: Option<&str>| {
            let client = fixture.client.clone();
            let rpc_url = rpc_url.clone();
            let admin_token = admin_token.clone();
            let body = json!({ "cmd": cmd, "args": {}, "commandId": command_id });
            async move {
                client
                    .post(&rpc_url)
                    .bearer_auth(admin_token)
                    .json(&body)
                    .send()
                    .await
                    .unwrap()
            }
        };
        assert_eq!(
            admin_rpc("kivio_link_host_snapshot", None).await.status(),
            StatusCode::OK
        );
        assert_eq!(
            admin_rpc("dock_fs_write", Some("admin-fs-1"))
                .await
                .status(),
            StatusCode::OK
        );
        let admin_ipc_only: Value = admin_rpc("chat_mcp_test_server", None)
            .await
            .json()
            .await
            .unwrap();
        assert_eq!(admin_ipc_only["code"], "local_only");
        let admin_push_denied: Value = admin_rpc("device_push_key", None)
            .await
            .json()
            .await
            .unwrap();
        assert_eq!(admin_push_denied["code"], "policy_denied");

        let admin_ticket_resp: Value = fixture
            .client
            .post(&ticket_url)
            .bearer_auth(&admin_token)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        let admin_ticket = admin_ticket_resp["ticket"].as_str().unwrap();
        let (mut admin_ws, _) = connect_async(
            format!("{ws_base_url}?ticket={admin_ticket}")
                .into_client_request()
                .unwrap(),
        )
        .await
        .unwrap();
        let admin_hello = frame(&mut admin_ws).await;
        assert_eq!(admin_hello["type"], "hello");
        assert_eq!(admin_hello["sessionTier"], "local_admin");
    }

    #[tokio::test]
    async fn observe_protocol_with_summary_preserves_multi_arm_running_and_wait_kind_over_shell_ws()
    {
        use kivio_host_core::chat_protocol::{
            ChatConversationRunSummary, ChatRunEvent, ChatRunEventEnvelope,
        };

        let fixture = Fixture::start(None).await;
        let admin_token = fixture
            .gateway
            .kivio_link()
            .auth()
            .local_admin_token()
            .to_owned();
        let ticket_resp: Value = fixture
            .client
            .post(format!("http://{}/api/v1/auth/ws-ticket", fixture.addr))
            .bearer_auth(&admin_token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let ticket = ticket_resp["ticket"].as_str().unwrap();
        let (mut ws, _) = connect_async(
            format!("ws://{}/ws/v1?ticket={ticket}", fixture.addr)
                .into_client_request()
                .unwrap(),
        )
        .await
        .unwrap();
        let hello = frame(&mut ws).await;
        assert_eq!(hello["type"], "hello");

        ws.send(WsMessage::Text(
            json!({
                "type": "subscribe_shell",
                "omitIdleSubagents": true,
                "ackWindow": 16,
            })
            .to_string()
            .into(),
        ))
        .await
        .unwrap();
        let snap = frame(&mut ws).await;
        assert_eq!(snap["type"], "shell_snapshot");

        let make_run_event = |run_id: &str, seq: u64, event: ChatRunEvent| -> ChatProtocolEvent {
            ChatProtocolEvent::Run(ChatRunEventEnvelope {
                protocol_version: CHAT_PROTOCOL_VERSION,
                scope: ChatProtocolScope::Run,
                conversation_id: "conv_fanout".into(),
                run_id: run_id.into(),
                message_id: format!("msg_{run_id}"),
                seq,
                base_revision: 1,
                event,
            })
        };

        async fn next_shell_event(ws: &mut ClientSocket) -> Value {
            let first = frame(ws).await;
            let second = frame(ws).await;
            if first["type"] == "shell_event" {
                assert_eq!(second["type"], "chat_protocol");
                first
            } else {
                assert_eq!(first["type"], "chat_protocol");
                assert_eq!(second["type"], "shell_event");
                second
            }
        }

        fixture.gateway.observe_protocol_with_summary(
            &make_run_event("arm_1", 1, ChatRunEvent::RunStarted { recovery: None }),
            Some(ChatConversationRunSummary {
                is_running: true,
                wait_kind: None,
            }),
        );
        let started_shell = next_shell_event(&mut ws).await;
        assert_eq!(
            started_shell["event"]["eventType"],
            "conversation.run_started"
        );
        assert_eq!(started_shell["event"]["payload"]["title"], "Fan-Out Thread");
        assert_eq!(started_shell["event"]["payload"]["isRunning"], true);
        assert_eq!(started_shell["event"]["payload"]["status"], "running");

        // Waiting interaction keeps status="running" (mobile v1.0.11 compatible) and attaches waitKind="consent"
        fixture.gateway.observe_protocol_with_summary(
            &make_run_event("arm_1", 2, ChatRunEvent::SessionConsentRequested),
            Some(ChatConversationRunSummary {
                is_running: true,
                wait_kind: Some("consent"),
            }),
        );
        let waiting_shell = next_shell_event(&mut ws).await;
        assert_eq!(
            waiting_shell["event"]["eventType"],
            "conversation.consent_requested"
        );
        assert_eq!(waiting_shell["event"]["payload"]["status"], "running");
        assert_eq!(waiting_shell["event"]["payload"]["waitKind"], "consent");

        // SessionConsentResolved clears waitKind while keeping status="running"
        fixture.gateway.observe_protocol_with_summary(
            &make_run_event("arm_1", 3, ChatRunEvent::SessionConsentResolved),
            Some(ChatConversationRunSummary {
                is_running: true,
                wait_kind: None,
            }),
        );
        let resolved_shell = next_shell_event(&mut ws).await;
        assert_eq!(
            resolved_shell["event"]["eventType"],
            "conversation.interaction_resolved"
        );
        assert_eq!(resolved_shell["event"]["payload"]["status"], "running");
        assert!(resolved_shell["event"]["payload"]["waitKind"].is_null());

        // Multi-arm fan-out: Arm 1 finishes while Arm 2 is still running -> stays isRunning=true
        fixture.gateway.observe_protocol_with_summary(
            &make_run_event(
                "arm_1",
                4,
                ChatRunEvent::RunCompleted {
                    full: "arm 1".into(),
                    conversation_revision: 2,
                    withdrawn: Some(false),
                },
            ),
            Some(ChatConversationRunSummary {
                is_running: true,
                wait_kind: None,
            }),
        );
        let arm1_shell = next_shell_event(&mut ws).await;
        assert_eq!(arm1_shell["event"]["payload"]["isRunning"], true);
        assert_eq!(arm1_shell["event"]["payload"]["status"], "running");
        assert_eq!(
            fixture
                .gateway
                .kivio_link()
                .shell()
                .stale_running_conversation_ids()
                .unwrap(),
            vec!["conv_fanout".to_owned()]
        );

        // Final arm finishes -> transitions to idle and clears stale_running_conversation_ids
        fixture.gateway.observe_protocol_with_summary(
            &make_run_event(
                "arm_2",
                5,
                ChatRunEvent::RunCompleted {
                    full: "arm 2".into(),
                    conversation_revision: 3,
                    withdrawn: Some(false),
                },
            ),
            Some(ChatConversationRunSummary {
                is_running: false,
                wait_kind: None,
            }),
        );
        let arm2_shell = next_shell_event(&mut ws).await;
        assert_eq!(
            arm2_shell["event"]["eventType"],
            "conversation.run_completed"
        );
        assert_eq!(arm2_shell["event"]["payload"]["isRunning"], false);
        assert_eq!(arm2_shell["event"]["payload"]["status"], "idle");
        assert!(fixture
            .gateway
            .kivio_link()
            .shell()
            .stale_running_conversation_ids()
            .unwrap()
            .is_empty());

        // Hidden Bot Group Room seat conversations (`conv_bgs_*`) still stream live `chat_protocol`
        // frames to open room viewers, while recording zero `shell_event` directory mutations.
        let seq_before = fixture.gateway.kivio_link().shell().latest_sequence();
        fixture.gateway.observe_protocol_with_summary(
            &ChatProtocolEvent::Run(ChatRunEventEnvelope {
                protocol_version: CHAT_PROTOCOL_VERSION,
                scope: ChatProtocolScope::Run,
                conversation_id: "conv_bgs_seat_1".into(),
                run_id: "seat_run_1".into(),
                message_id: "msg_seat_1".into(),
                seq: 1,
                base_revision: 1,
                event: ChatRunEvent::RunStarted { recovery: None },
            }),
            Some(ChatConversationRunSummary {
                is_running: true,
                wait_kind: None,
            }),
        );
        let seat_frame = frame(&mut ws).await;
        assert_eq!(seat_frame["type"], "chat_protocol");
        assert_eq!(seat_frame["event"]["conversationId"], "conv_bgs_seat_1");
        assert_eq!(
            fixture.gateway.kivio_link().shell().latest_sequence(),
            seq_before
        );
        assert!(fixture
            .gateway
            .kivio_link()
            .shell()
            .stale_running_conversation_ids()
            .unwrap()
            .is_empty());
    }

    #[test]
    fn reconstruct_external_url_honors_sanitized_forwarded_headers_only_from_loopback_proxy() {
        let dir = tempfile::tempdir().unwrap();
        let gateway =
            Arc::new(RemoteWebGateway::load_isolated(dir.path().join("remote_web")).unwrap());
        let backend: Arc<dyn RemoteBackend> = Arc::new(MockRemoteBackend {
            calls: Arc::new(Mutex::new(Vec::new())),
            events: Arc::new(Mutex::new(MockEventBus::default())),
            workspace_watch: false,
            allowed_roots: Arc::new(Mutex::new(Vec::new())),
        });
        let state = ServerState {
            gateway,
            backend,
            static_root: None,
            local_addr: Some("127.0.0.1:3773".parse().unwrap()),
            is_direct_tls: false,
            host_name: "test-host".into(),
            shutdown: CancellationToken::new(),
            sockets: TaskTracker::new(),
            vite: None,
        };

        let make_parts = |uri: &str,
                          peer: SocketAddr,
                          host: &str,
                          xf_proto: Option<&str>,
                          xf_host: Option<&str>,
                          xf_prefix: Option<&str>| {
            let mut builder = Request::builder().uri(uri).header(header::HOST, host);
            if let Some(p) = xf_proto {
                builder = builder.header("x-forwarded-proto", p);
            }
            if let Some(h) = xf_host {
                builder = builder.header("x-forwarded-host", h);
            }
            if let Some(pr) = xf_prefix {
                builder = builder.header("x-forwarded-prefix", pr);
            }
            let mut req = builder.body(Body::empty()).unwrap();
            req.extensions_mut().insert(ConnectInfo(peer));
            req.into_parts().0
        };

        let loopback: SocketAddr = "127.0.0.1:51234".parse().unwrap();
        let lan_peer: SocketAddr = "192.168.1.42:51234".parse().unwrap();

        // 1. Trusted loopback subpath reverse proxy -> honors x-forwarded-host & x-forwarded-prefix.
        let parts = make_parts(
            "/api/v1/rpc",
            loopback,
            "127.0.0.1:3773",
            Some("https"),
            Some("host.example"),
            Some("/kivio/"),
        );
        assert_eq!(
            reconstruct_external_url(&parts, &state),
            "https://host.example/kivio/api/v1/rpc"
        );

        // 2. Avoid double-prefixing if request path already starts with the forwarded prefix.
        let already_prefixed = make_parts(
            "/kivio/api/v1/rpc",
            loopback,
            "127.0.0.1:3773",
            Some("https"),
            Some("host.example"),
            Some("/kivio"),
        );
        assert_eq!(
            reconstruct_external_url(&already_prefixed, &state),
            "https://host.example/kivio/api/v1/rpc"
        );

        // 3. Rejects unsafe x-forwarded-prefix (traversal/double-slash/query/whitespace) and invalid host.
        let bad_prefix = make_parts(
            "/api/v1/rpc",
            loopback,
            "127.0.0.1:3773",
            Some("https"),
            Some("evil@host.example"),
            Some("/kivio/../admin"),
        );
        assert_eq!(
            reconstruct_external_url(&bad_prefix, &state),
            "https://127.0.0.1:3773/api/v1/rpc"
        );

        // 4. Non-loopback peer cannot spoof x-forwarded-proto, x-forwarded-host, or x-forwarded-prefix.
        let spoofed_lan = make_parts(
            "/api/v1/rpc",
            lan_peer,
            "192.168.1.10:3773",
            Some("https"),
            Some("spoofed.example"),
            Some("/kivio"),
        );
        assert_eq!(
            reconstruct_external_url(&spoofed_lan, &state),
            "http://192.168.1.10:3773/api/v1/rpc"
        );

        // 5. Chained loopback proxies: take the first entry of x-forwarded-proto & x-forwarded-prefix.
        let chained = make_parts(
            "/api/v1/rpc",
            loopback,
            "127.0.0.1:3773",
            Some("HTTPS, http"),
            Some("edge.example, internal.local"),
            Some("/kivio/, /inner"),
        );
        assert_eq!(
            reconstruct_external_url(&chained, &state),
            "https://edge.example/kivio/api/v1/rpc"
        );

        // 6. DirectTlsConnection forces https:// scheme even from a non-loopback peer without X-Forwarded-Proto.
        let mut direct_tls_req = Request::builder()
            .uri("/api/v1/rpc")
            .header(header::HOST, "192.168.1.10:3774")
            .body(Body::empty())
            .unwrap();
        direct_tls_req
            .extensions_mut()
            .insert(ConnectInfo(lan_peer));
        direct_tls_req.extensions_mut().insert(DirectTlsConnection);
        let direct_tls_parts = direct_tls_req.into_parts().0;
        assert_eq!(
            reconstruct_external_url(&direct_tls_parts, &state),
            "https://192.168.1.10:3774/api/v1/rpc"
        );
    }

    #[tokio::test]
    async fn direct_tls_companion_listener_enforces_cookie_boundary_dpop_https_htu_and_pinned_proxy(
    ) {
        use crate::kivio_link::crypto::DpopClientKeyPair;
        use crate::kivio_link::lan_tls::PinnedTlsProxyManager;
        use crate::kivio_link::ownership::ServerOwnershipGuard;
        use crate::remote_web::types::{RemoteWebBindMode, RemoteWebConfig};

        let dir = tempfile::tempdir().unwrap();
        let owner = ServerOwnershipGuard::acquire(dir.path()).unwrap();
        let gateway = Arc::new(RemoteWebGateway::load_owned(owner, "desktop").unwrap());
        let backend: Arc<dyn RemoteBackend> = Arc::new(MockRemoteBackend {
            calls: Arc::new(Mutex::new(Vec::new())),
            events: Arc::new(Mutex::new(MockEventBus::default())),
            workspace_watch: false,
            allowed_roots: Arc::new(Mutex::new(Vec::new())),
        });
        gateway.set_backend(backend);

        // 1. Enable Kivio Link while Remote Web stays disabled -> companion LAN TLS listener starts!
        gateway.ensure_for_kivio_link().await;
        let tls_addr = gateway
            .tls_bound_addr()
            .expect("companion LAN TLS listener must bind when Kivio Link is enabled");
        let tls_fp = gateway.kivio_link().lan_tls().fingerprint().to_owned();
        let remote_https_base = format!("https://127.0.0.1:{}", tls_addr.port());

        // Descriptor advertises lanPinnedTls capability and active TLS endpoint.
        let desc = gateway
            .kivio_link()
            .descriptor_service()
            .descriptor(gateway.bound_addr())
            .await;
        assert_eq!(desc.capabilities.get("lanPinnedTls"), Some(&json!(true)));
        assert_eq!(
            gateway.kivio_link().descriptor_service().lan_tls_endpoint(),
            Some((tls_addr.port(), tls_fp.clone()))
        );

        // 2. Connect Desktop PinnedTlsProxyManager to the real TLS listener & verify multi-window lease reuse.
        let proxy_mgr = PinnedTlsProxyManager::default();
        let proxy = proxy_mgr
            .connect(&remote_https_base, &tls_fp)
            .await
            .expect("connect pinned TLS proxy");
        let proxy_reused = proxy_mgr
            .connect(&remote_https_base, &tls_fp)
            .await
            .expect("reuse pinned TLS proxy");
        assert_ne!(proxy.proxy_id, proxy_reused.proxy_id);
        assert_eq!(proxy.local_http_base_url, proxy_reused.local_http_base_url);
        // Releasing the second window's lease must NOT shut down the shared proxy while `proxy` holds a lease.
        assert!(proxy_mgr.disconnect(&proxy_reused.proxy_id).await);

        let local_http = Client::builder().no_proxy().build().unwrap();

        // 3. Health & descriptor succeed through the pinned TLS proxy.
        let health = local_http
            .get(format!("{}/api/v1/health", proxy.local_http_base_url))
            .send()
            .await
            .unwrap();
        assert_eq!(health.status(), StatusCode::OK);

        let desc_resp = local_http
            .get(format!("{}/api/v1/descriptor", proxy.local_http_base_url))
            .send()
            .await
            .unwrap();
        assert_eq!(desc_resp.status(), StatusCode::OK);
        let desc_json: Value = desc_resp.json().await.unwrap();
        assert_eq!(desc_json["capabilities"]["lanPinnedTls"], true);
        // CRITICAL: Descriptor served over the companion TLS port (when Remote Web is Loopback/disabled)
        // must advertise https://...:<tls_port> with tlsFingerprint and NEVER plain http://...:<tls_port>!
        let tls_port_suffix = format!(":{}/", tls_addr.port());
        let direct_eps = desc_json["directEndpoints"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        for ep in &direct_eps {
            let http_url = ep["httpBaseUrl"].as_str().unwrap_or("");
            assert!(
                !(http_url.starts_with("http://") && http_url.ends_with(&tls_port_suffix)),
                "companion TLS descriptor must never advertise plain http:// on TLS port: {ep:?}"
            );
            if http_url.starts_with("https://") && http_url.ends_with(&tls_port_suffix) {
                assert_eq!(ep["tlsFingerprint"].as_str(), Some(tls_fp.as_str()));
            }
        }
        if !direct_eps.is_empty() {
            assert!(
                direct_eps.iter().any(|ep| {
                    ep["httpBaseUrl"]
                        .as_str()
                        .is_some_and(|u| u.starts_with("https://") && u.ends_with(&tls_port_suffix))
                        && ep["tlsFingerprint"].as_str() == Some(tls_fp.as_str())
                }),
                "companion TLS descriptor should advertise pinned https:// on TLS port when LAN IPs exist: {direct_eps:?}"
            );
        }

        // 4. Minimal attack surface when LAN Web Access is off:
        //    Static UI, browser Cookie login, Cookie-authenticated RPC, and Cookie WS ticket MUST return 403!
        let ui_res = local_http
            .get(format!("{}/", proxy.local_http_base_url))
            .send()
            .await
            .unwrap();
        assert_eq!(ui_res.status(), StatusCode::FORBIDDEN);

        let master = gateway.reveal_master_token();
        let login_blocked = local_http
            .post(format!("{}/api/v1/auth/login", proxy.local_http_base_url))
            .header("x-remote-client", "1")
            .header(header::ORIGIN, "http://tauri.localhost")
            .json(&json!({ "credential": master, "deviceLabel": "Blocked Browser" }))
            .send()
            .await
            .unwrap();
        assert_eq!(login_blocked.status(), StatusCode::FORBIDDEN);

        // Even with a valid cookie minted directly on the host, TLS listener rejects Cookie RPC & Cookie WS ticket with 403!
        let cookie_tok = gateway
            .login(&master, "Existing Cookie", IpAddr::V4(Ipv4Addr::LOCALHOST))
            .unwrap();
        let cookie_sid = gateway
            .verify_session_cookie(&cookie_tok, IpAddr::V4(Ipv4Addr::LOCALHOST))
            .unwrap();
        let cookie_ws_ticket = gateway
            .issue_cookie_ws_ticket(cookie_sid, Utc::now())
            .unwrap();

        let cookie_rpc_blocked = local_http
            .post(format!("{}/api/v1/rpc", proxy.local_http_base_url))
            .header(header::COOKIE, format!("{COOKIE}={cookie_tok}"))
            .header("x-remote-client", "1")
            .header(header::ORIGIN, "http://tauri.localhost")
            .json(&json!({ "cmd": "get_settings", "args": {} }))
            .send()
            .await
            .unwrap();
        assert_eq!(cookie_rpc_blocked.status(), StatusCode::FORBIDDEN);

        let ws_cookie_url = format!(
            "{}/ws/v1?ticket={cookie_ws_ticket}",
            proxy.local_ws_base_url
        );
        let ws_cookie_err = connect_async(ws_cookie_url).await.unwrap_err();
        match ws_cookie_err {
            WsError::Http(resp) => assert_eq!(resp.status(), StatusCode::FORBIDDEN),
            other => {
                panic!("expected 403 on cookie WS ticket over Kivio-Link-only TLS, got {other:?}")
            }
        }

        // 5. Full ES256 DPoP auth (signed for `https://127.0.0.1:<tls_port>`) + RPC + WS works end-to-end through PinnedTlsProxyManager!
        let dpop_key = DpopClientKeyPair::generate().unwrap();
        let now_s = Utc::now().timestamp();
        let pairing = gateway.create_pairing(None).unwrap();
        let token_htu = format!("{remote_https_base}/oauth/token");
        let token_proof = dpop_key
            .sign_proof("POST", &token_htu, now_s, None, None)
            .unwrap();
        let tok_res = local_http
            .post(format!("{}/oauth/token", proxy.local_http_base_url))
            .header("dpop", token_proof)
            .header(header::ORIGIN, "http://tauri.localhost")
            .json(&json!({
                "grantType": "urn:ietf:params:oauth:grant-type:token-exchange",
                "subjectToken": pairing.code,
                "clientLabel": "Desktop Pinned TLS Client"
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(tok_res.status(), StatusCode::OK);
        assert_eq!(
            tok_res
                .headers()
                .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
                .and_then(|v| v.to_str().ok()),
            Some("http://tauri.localhost"),
            "proxy must reflect local WebView Origin in CORS header"
        );
        let tok_json: Value = tok_res.json().await.unwrap();
        let access_token = tok_json["access_token"].as_str().unwrap().to_owned();

        // DPoP RPC through proxy -> succeeds!
        let rpc_htu = format!("{remote_https_base}/api/v1/rpc");
        let rpc_proof = dpop_key
            .sign_proof("POST", &rpc_htu, now_s, None, Some(&access_token))
            .unwrap();
        let rpc_res = local_http
            .post(format!("{}/api/v1/rpc", proxy.local_http_base_url))
            .header(header::AUTHORIZATION, format!("DPoP {access_token}"))
            .header("dpop", rpc_proof)
            .json(&json!({ "cmd": "get_settings", "args": { "echo": "pinned-ok" } }))
            .send()
            .await
            .unwrap();
        assert_eq!(rpc_res.status(), StatusCode::OK);
        let rpc_body: Value = rpc_res.json().await.unwrap();
        assert_eq!(rpc_body["echo"], "pinned-ok");

        // DPoP WS ticket + WebSocket upgrade through proxy -> receives `hello` frame!
        let ticket_htu = format!("{remote_https_base}/api/v1/auth/ws-ticket");
        let ticket_proof = dpop_key
            .sign_proof("POST", &ticket_htu, now_s, None, Some(&access_token))
            .unwrap();
        let ticket_res = local_http
            .post(format!(
                "{}/api/v1/auth/ws-ticket",
                proxy.local_http_base_url
            ))
            .header(header::AUTHORIZATION, format!("DPoP {access_token}"))
            .header("dpop", ticket_proof)
            .send()
            .await
            .unwrap();
        assert_eq!(ticket_res.status(), StatusCode::OK);
        let ticket_json: Value = ticket_res.json().await.unwrap();
        let ws_ticket = ticket_json["ticket"].as_str().unwrap();

        let ws_htu = format!("{remote_https_base}/ws/v1");
        let ws_proof = dpop_key
            .sign_proof("GET", &ws_htu, now_s, None, None)
            .unwrap();
        let ws_url = format!(
            "{}/ws/v1?ticket={ws_ticket}&dpop={ws_proof}",
            proxy.local_ws_base_url
        );
        let (mut ws, _) = connect_async(ws_url)
            .await
            .expect("pinned TLS WebSocket upgrade must succeed");
        let first = ws.next().await.unwrap().unwrap();
        let hello_text = first.into_text().unwrap();
        let hello_json: Value = serde_json::from_str(&hello_text).unwrap();
        assert_eq!(hello_json["type"], "hello");
        assert_eq!(hello_json["sessionTier"], "owner_full_device");
        let _ = ws.close(None).await;

        // 6. Wrong fingerprint proxy fails closed (502 Bad Gateway).
        let wrong_fp = "sha256:0000000000000000000000000000000000000000000000000000000000000000";
        let bad_proxy = proxy_mgr
            .connect(&remote_https_base, wrong_fp)
            .await
            .unwrap();
        let bad_res = local_http
            .get(format!("{}/api/v1/health", bad_proxy.local_http_base_url))
            .send()
            .await
            .unwrap();
        assert_eq!(bad_res.status(), StatusCode::BAD_GATEWAY);

        // 7. Explicitly enabling Remote Web LAN mode allows HTTPS Cookie login with `Secure` attribute,
        //    and pairing URL appends `&fp=sha256:...` when targeting a LAN TLS URL!
        let probe_port = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        let lan_snap = gateway
            .apply_config(RemoteWebConfig {
                enabled: true,
                auto_start: false,
                bind_mode: RemoteWebBindMode::Lan,
                port: probe_port,
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(
            lan_snap.network.tls_fingerprint.as_deref(),
            Some(tls_fp.as_str())
        );
        if let Some(lan_tls_url) = lan_snap.network.lan_tls_urls.first() {
            let lan_pair = gateway.create_pairing(Some(lan_tls_url)).unwrap();
            assert!(
                lan_pair.pairing_url.ends_with(&format!("&fp={tls_fp}")),
                "pairing_url must append &fp=<tls_fingerprint>: {}",
                lan_pair.pairing_url
            );
        }

        // Changing RemoteWebConfig.port rebound the companion LAN TLS listener to the new port.
        let lan_tls_addr = gateway
            .tls_bound_addr()
            .expect("companion TLS listener active in LAN mode");
        let lan_proxy = proxy_mgr
            .connect(
                &format!("https://127.0.0.1:{}", lan_tls_addr.port()),
                &tls_fp,
            )
            .await
            .expect("connect pinned TLS proxy to rebound LAN TLS port");

        let login_ok = local_http
            .post(format!(
                "{}/api/v1/auth/login",
                lan_proxy.local_http_base_url
            ))
            .header("x-remote-client", "1")
            .header(header::ORIGIN, "http://tauri.localhost")
            .json(&json!({ "credential": master, "deviceLabel": "LAN HTTPS Browser" }))
            .send()
            .await
            .unwrap();
        assert_eq!(login_ok.status(), StatusCode::OK);
        let set_cookie = login_ok
            .headers()
            .get(header::SET_COOKIE)
            .and_then(|v| v.to_str().ok())
            .unwrap();
        assert!(
            set_cookie.contains("; Secure"),
            "DirectTlsConnection must emit Secure session cookie: {set_cookie}"
        );

        // 8. Disabling both Remote Web and Kivio Link tears down the companion TLS listener cleanly.
        gateway
            .apply_config(RemoteWebConfig {
                enabled: false,
                auto_start: false,
                bind_mode: RemoteWebBindMode::Loopback,
                port: probe_port,
                ..Default::default()
            })
            .await
            .unwrap();
        assert!(gateway.tls_bound_addr().is_none());
        assert!(gateway
            .kivio_link()
            .descriptor_service()
            .lan_tls_endpoint()
            .is_none());

        assert!(proxy_mgr.disconnect(&lan_proxy.proxy_id).await);
        assert!(proxy_mgr.disconnect(&proxy.proxy_id).await);
        assert!(proxy_mgr.disconnect(&bad_proxy.proxy_id).await);
        let _ = gateway.stop().await;
    }
}
