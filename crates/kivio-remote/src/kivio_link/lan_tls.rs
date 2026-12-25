//! Zero-config LAN self-signed ECDSA P-256 TLS identity (`lan_tls.json`),
//! leaf-certificate SHA-256 fingerprint pinning (`sha256:<64-lowercase-hex>`),
//! and Desktop local pinned-TLS loopback proxy (`PinnedTlsProxyManager`).
//!
//! Private key material is persisted strictly in `<appDataDir>/kivio_link/lan_tls.json`
//! using `0700` directory + `0600` atomic `temp + fsync + rename` JSON (never OS keychains).

use std::collections::{HashMap, HashSet};
use std::net::{Ipv4Addr, SocketAddr};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use axum::body::Body;
use axum::extract::ws::{
    CloseFrame as AxumCloseFrame, Message as AxumWsMessage, WebSocket, WebSocketUpgrade,
};
use axum::extract::{ConnectInfo, FromRequestParts, Request, State};
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Router;
use base64::{engine::general_purpose::STANDARD as BASE64_STD, Engine as _};
use chrono::Utc;
use futures::{SinkExt, StreamExt};
use parking_lot::Mutex;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{verify_tls12_signature, verify_tls13_signature, WebPkiSupportedAlgorithms};
use rustls::{DigitallySignedStruct, Error as RustlsError, SignatureScheme};
use rustls_pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::{
    client::IntoClientRequest,
    protocol::{frame::coding::CloseCode, CloseFrame as TungCloseFrame},
    Message as TungWsMessage,
};
use tokio_util::sync::CancellationToken;
use ts_rs::TS;
use url::Url;
use uuid::Uuid;

use super::ssh_and_preview::verify_local_os_user_socket_owner;
use super::storage::{kivio_link_dir, read_private_json, write_private_json};

pub const LAN_TLS_FILE: &str = "lan_tls.json";
const LAN_TLS_SCHEMA_VERSION: u32 = 1;
const TLS_FINGERPRINT_PREFIX: &str = "sha256:";

/// Ensures the workspace-wide `rustls` crypto provider (`aws-lc-rs`) is installed.
pub fn ensure_rustls_crypto_provider() {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
}

/// Computes the canonical SHA-256 certificate fingerprint `"sha256:<64-lowercase-hex>"`
/// over the raw X.509 leaf certificate DER bytes.
pub fn format_tls_fingerprint(cert_der: &[u8]) -> String {
    let digest: [u8; 32] = Sha256::digest(cert_der).into();
    format_tls_fingerprint_bytes(&digest)
}

fn format_tls_fingerprint_bytes(bytes: &[u8; 32]) -> String {
    let mut out = String::with_capacity(TLS_FINGERPRINT_PREFIX.len() + 64);
    out.push_str(TLS_FINGERPRINT_PREFIX);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// Parses `"sha256:<64-hex>"` (case-insensitive prefix and hex digits) into raw 32-byte digest.
pub fn normalize_tls_fingerprint(raw: &str) -> Option<[u8; 32]> {
    let trimmed = raw.trim();
    let hex_part = trimmed
        .strip_prefix("sha256:")
        .or_else(|| trimmed.strip_prefix("SHA256:"))
        .or_else(|| {
            trimmed
                .get(..7)
                .filter(|p| p.eq_ignore_ascii_case("sha256:"))
                .map(|_| &trimmed[7..])
        })?;
    if hex_part.len() != 64 || !hex_part.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut out = [0u8; 32];
    for (idx, chunk) in hex_part.as_bytes().as_chunks::<2>().0.iter().enumerate() {
        let pair = std::str::from_utf8(chunk).ok()?;
        out[idx] = u8::from_str_radix(pair, 16).ok()?;
    }
    Some(out)
}

/// Validates and canonicalizes a TLS fingerprint to `"sha256:<64-lowercase-hex>"`.
pub fn canonicalize_tls_fingerprint(raw: &str) -> Option<String> {
    normalize_tls_fingerprint(raw).map(|bytes| format_tls_fingerprint_bytes(&bytes))
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct StoredLanTlsIdentity {
    version: u32,
    cert_der_base64: String,
    key_pkcs8_der_base64: String,
    fingerprint: String,
    created_at_ms: i64,
}

/// Persistent self-signed LAN TLS identity (`ECDSA P-256`, 10-year validity).
#[derive(Clone)]
pub struct LanTlsIdentity {
    cert_der: Vec<u8>,
    fingerprint: String,
    server_config: Arc<rustls::ServerConfig>,
}

impl std::fmt::Debug for LanTlsIdentity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LanTlsIdentity")
            .field("fingerprint", &self.fingerprint)
            .finish_non_exhaustive()
    }
}

fn build_server_config(
    cert_der: &[u8],
    key_pkcs8_der: &[u8],
) -> Result<Arc<rustls::ServerConfig>, String> {
    ensure_rustls_crypto_provider();
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let mut cfg = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| format!("configure TLS protocol versions: {e}"))?
        .with_no_client_auth()
        .with_single_cert(
            vec![CertificateDer::from(cert_der.to_vec())],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key_pkcs8_der.to_vec())),
        )
        .map_err(|e| format!("build LAN TLS ServerConfig: {e}"))?;
    // HTTP/1.1 ALPN ensures seamless RFC 6455 WebSocket upgrades over TLS.
    cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(Arc::new(cfg))
}

fn generate_self_signed_lan_cert() -> Result<(Vec<u8>, Vec<u8>), String> {
    let mut params = rcgen::CertificateParams::new(vec![
        "localhost".to_owned(),
        "127.0.0.1".to_owned(),
        "::1".to_owned(),
    ])
    .map_err(|e| format!("create LAN TLS certificate params: {e}"))?;
    params
        .distinguished_name
        .push(rcgen::DnType::CommonName, "Kivio Local Environment");
    let now = SystemTime::now();
    let not_before = now
        .checked_sub(Duration::from_secs(86_400))
        .unwrap_or(SystemTime::UNIX_EPOCH);
    let not_after = now + Duration::from_secs(86_400 * 3650);
    params.not_before = not_before.into();
    params.not_after = not_after.into();

    let key_pair = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256)
        .map_err(|e| format!("generate LAN TLS ECDSA P-256 key: {e}"))?;
    let cert = params
        .self_signed(&key_pair)
        .map_err(|e| format!("self-sign LAN TLS certificate: {e}"))?;
    Ok((cert.der().to_vec(), key_pair.serialize_der()))
}

impl LanTlsIdentity {
    /// Loads `<appDataDir>/kivio_link/lan_tls.json`, validating that its DER cert & PKCS#8 key
    /// build a valid `rustls::ServerConfig`. If missing or corrupt, regenerates atomically.
    pub fn load_or_init(app_data_dir: &Path) -> Result<Self, String> {
        let path = kivio_link_dir(app_data_dir).join(LAN_TLS_FILE);
        if let Ok(Some(stored)) = read_private_json::<StoredLanTlsIdentity>(&path, "lan_tls") {
            if let (Ok(cert_der), Ok(key_der)) = (
                BASE64_STD.decode(stored.cert_der_base64.trim()),
                BASE64_STD.decode(stored.key_pkcs8_der_base64.trim()),
            ) {
                let computed_fp = format_tls_fingerprint(&cert_der);
                if stored.fingerprint == computed_fp {
                    if let Ok(server_config) = build_server_config(&cert_der, &key_der) {
                        return Ok(Self {
                            cert_der,
                            fingerprint: computed_fp,
                            server_config,
                        });
                    }
                }
            }
        }

        let (cert_der, key_der) = generate_self_signed_lan_cert()?;
        let fingerprint = format_tls_fingerprint(&cert_der);
        let server_config = build_server_config(&cert_der, &key_der)?;
        let stored = StoredLanTlsIdentity {
            version: LAN_TLS_SCHEMA_VERSION,
            cert_der_base64: BASE64_STD.encode(&cert_der),
            key_pkcs8_der_base64: BASE64_STD.encode(&key_der),
            fingerprint: fingerprint.clone(),
            created_at_ms: Utc::now().timestamp_millis(),
        };
        write_private_json(&path, &stored, "lan_tls")?;
        Ok(Self {
            cert_der,
            fingerprint,
            server_config,
        })
    }

    pub fn cert_der(&self) -> &[u8] {
        &self.cert_der
    }

    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    pub fn server_config(&self) -> Arc<rustls::ServerConfig> {
        Arc::clone(&self.server_config)
    }
}

#[derive(Debug)]
struct PinnedFingerprintServerCertVerifier {
    expected_sha256: [u8; 32],
    supported_algs: WebPkiSupportedAlgorithms,
}

impl ServerCertVerifier for PinnedFingerprintServerCertVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, RustlsError> {
        let actual: [u8; 32] = Sha256::digest(end_entity.as_ref()).into();
        if bool::from(actual.ct_eq(&self.expected_sha256)) {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(RustlsError::InvalidCertificate(
                rustls::CertificateError::Other(rustls::OtherError(Arc::new(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "TLS leaf certificate SHA-256 fingerprint mismatch",
                )))),
            ))
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, RustlsError> {
        verify_tls12_signature(message, cert, dss, &self.supported_algs)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, RustlsError> {
        verify_tls13_signature(message, cert, dss, &self.supported_algs)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.supported_algs.supported_schemes()
    }
}

/// Builds a fail-closed `rustls::ClientConfig` that pins exclusively to `expected_sha256`
/// (constant-time leaf DER SHA-256 verification + mandatory TLS 1.2/1.3 private-key proof).
pub fn build_pinned_rustls_client_config(expected_sha256: [u8; 32]) -> Arc<rustls::ClientConfig> {
    ensure_rustls_crypto_provider();
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let supported_algs = provider.signature_verification_algorithms;
    let verifier = Arc::new(PinnedFingerprintServerCertVerifier {
        expected_sha256,
        supported_algs,
    });
    let mut cfg = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("rustls safe default protocol versions")
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();
    cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
    Arc::new(cfg)
}

// ============================================================================
// Desktop Local Pinned-TLS Loopback Proxy (`PinnedTlsProxyManager`)
// ============================================================================

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(rename_all = "camelCase")]
pub struct DesktopPinnedTlsProxyInfo {
    pub proxy_id: String,
    pub remote_http_base_url: String,
    pub tls_fingerprint: String,
    pub local_http_base_url: String,
    pub local_ws_base_url: String,
}

type ProxyTargetKey = (String, String);

struct SharedPinnedTlsProxy {
    remote_http_base_url: String,
    tls_fingerprint: String,
    local_http_base_url: String,
    local_ws_base_url: String,
    leases: HashSet<String>,
    cancel: CancellationToken,
    task: tokio::task::JoinHandle<()>,
}

#[derive(Default)]
struct ProxyRegistry {
    by_target: HashMap<ProxyTargetKey, SharedPinnedTlsProxy>,
    lease_to_target: HashMap<String, ProxyTargetKey>,
}

#[derive(Default)]
pub struct PinnedTlsProxyManager {
    registry: Mutex<ProxyRegistry>,
}

struct ProxyState {
    local_addr: SocketAddr,
    remote_http_base_url: String,
    remote_authority: String,
    remote_https_origin: String,
    http_client: reqwest::Client,
    pinned_client_cfg: Arc<rustls::ClientConfig>,
}

fn normalize_remote_https_base_url(raw: &str) -> Result<(String, String, String), String> {
    let parsed = Url::parse(raw.trim()).map_err(|_| "Invalid remote HTTPS base URL".to_owned())?;
    if parsed.scheme() != "https"
        || parsed.host().is_none()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return Err("Pinned TLS proxy requires a clean https:// base URL".to_owned());
    }
    let host_str = parsed
        .host_str()
        .ok_or_else(|| "Missing remote host".to_owned())?;
    let authority = match parsed.port() {
        Some(port) => format!("{host_str}:{port}"),
        None => host_str.to_owned(),
    };
    let origin = format!("https://{authority}");
    let base_path = parsed.path().trim_end_matches('/');
    let normalized = if base_path.is_empty() {
        origin.clone()
    } else {
        format!("{origin}{base_path}")
    };
    Ok((normalized, authority, origin))
}

fn is_hop_by_hop_header(name: &str) -> bool {
    name.eq_ignore_ascii_case("connection")
        || name.eq_ignore_ascii_case("keep-alive")
        || name.eq_ignore_ascii_case("proxy-authenticate")
        || name.eq_ignore_ascii_case("proxy-authorization")
        || name.eq_ignore_ascii_case("te")
        || name.eq_ignore_ascii_case("trailer")
        || name.eq_ignore_ascii_case("transfer-encoding")
        || name.eq_ignore_ascii_case("upgrade")
        || name.eq_ignore_ascii_case("proxy-connection")
}

fn apply_local_cors_headers(headers: &mut HeaderMap, incoming_origin: Option<&HeaderValue>) {
    if let Some(origin) = incoming_origin {
        headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin.clone());
        headers.insert(header::VARY, HeaderValue::from_static("Origin"));
    }
}

async fn handle_pinned_proxy_request(
    State(state): State<Arc<ProxyState>>,
    ConnectInfo(peer_addr): ConnectInfo<SocketAddr>,
    request: Request,
) -> Response {
    if !verify_local_os_user_socket_owner(peer_addr, state.local_addr).await {
        return StatusCode::FORBIDDEN.into_response();
    }

    let is_ws_upgrade = request
        .headers()
        .get(header::UPGRADE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.eq_ignore_ascii_case("websocket"));

    if is_ws_upgrade {
        return forward_pinned_websocket(state, request).await;
    }

    forward_pinned_http(state, request).await
}

async fn forward_pinned_http(state: Arc<ProxyState>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let incoming_origin = parts.headers.get(header::ORIGIN).cloned();
    let path_and_query = parts.uri.path_and_query().map_or("/", |pq| pq.as_str());
    let target_url = format!("{}{}", state.remote_http_base_url, path_and_query);

    let mut req_builder = state.http_client.request(parts.method.clone(), &target_url);
    for (name, value) in &parts.headers {
        let key = name.as_str();
        if is_hop_by_hop_header(key)
            || key.eq_ignore_ascii_case("host")
            || key.eq_ignore_ascii_case("origin")
            || key.eq_ignore_ascii_case("content-length")
        {
            continue;
        }
        req_builder = req_builder.header(name, value);
    }
    req_builder = req_builder.header(header::HOST, &state.remote_authority);
    if incoming_origin.is_some() {
        req_builder = req_builder.header(header::ORIGIN, &state.remote_https_origin);
    }

    let stream_body = reqwest::Body::wrap_stream(body.into_data_stream());
    let upstream = match req_builder.body(stream_body).send().await {
        Ok(resp) => resp,
        Err(err) => {
            let mut resp = (
                StatusCode::BAD_GATEWAY,
                format!("Pinned TLS upstream error: {err}"),
            )
                .into_response();
            apply_local_cors_headers(resp.headers_mut(), incoming_origin.as_ref());
            return resp;
        }
    };

    let status = upstream.status();
    let upstream_headers = upstream.headers().clone();
    let resp_body = Body::from_stream(upstream.bytes_stream());
    let mut response = Response::new(resp_body);
    *response.status_mut() = status;
    for (name, value) in &upstream_headers {
        if is_hop_by_hop_header(name.as_str()) {
            continue;
        }
        response.headers_mut().append(name, value.clone());
    }
    apply_local_cors_headers(response.headers_mut(), incoming_origin.as_ref());
    response
}

async fn forward_pinned_websocket(state: Arc<ProxyState>, request: Request) -> Response {
    let (mut parts, _) = request.into_parts();
    let ws_upgrade = match WebSocketUpgrade::from_request_parts(&mut parts, &state).await {
        Ok(up) => up,
        Err(err) => return err.into_response(),
    };

    let path_and_query = parts.uri.path_and_query().map_or("/", |pq| pq.as_str());
    let ws_base = state.remote_http_base_url.replacen("https://", "wss://", 1);
    let upstream_url = format!("{ws_base}{path_and_query}");

    let mut upstream_req = match upstream_url.as_str().into_client_request() {
        Ok(r) => r,
        Err(err) => {
            return (
                StatusCode::BAD_REQUEST,
                format!("Invalid upstream WS URL: {err}"),
            )
                .into_response();
        }
    };

    if let Ok(hv) = HeaderValue::from_str(&state.remote_authority) {
        upstream_req.headers_mut().insert(header::HOST, hv);
    }
    if parts.headers.contains_key(header::ORIGIN) {
        if let Ok(hv) = HeaderValue::from_str(&state.remote_https_origin) {
            upstream_req.headers_mut().insert(header::ORIGIN, hv);
        }
    }
    for forward_name in [
        header::SEC_WEBSOCKET_PROTOCOL,
        header::AUTHORIZATION,
        HeaderName::from_static("dpop"),
        HeaderName::from_static("x-remote-client"),
    ] {
        for value in parts.headers.get_all(&forward_name) {
            upstream_req
                .headers_mut()
                .append(&forward_name, value.clone());
        }
    }

    let connector = tokio_tungstenite::Connector::Rustls(Arc::clone(&state.pinned_client_cfg));
    let (upstream_ws, upstream_resp) = match tokio::time::timeout(
        Duration::from_secs(15),
        tokio_tungstenite::connect_async_tls_with_config(
            upstream_req,
            None,
            false,
            Some(connector),
        ),
    )
    .await
    {
        Ok(Ok(pair)) => pair,
        Ok(Err(tokio_tungstenite::tungstenite::Error::Http(resp))) => {
            let status = resp.status();
            let mut out = Response::new(Body::from(resp.into_body().unwrap_or_default()));
            *out.status_mut() = status;
            return out;
        }
        Ok(Err(err)) => {
            return (
                StatusCode::BAD_GATEWAY,
                format!("Pinned TLS WebSocket upstream failed: {err}"),
            )
                .into_response();
        }
        Err(_) => {
            return (
                StatusCode::GATEWAY_TIMEOUT,
                "Pinned TLS WebSocket upstream timed out",
            )
                .into_response();
        }
    };

    let selected_protocol = upstream_resp
        .headers()
        .get(header::SEC_WEBSOCKET_PROTOCOL)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);

    let ws_upgrade = if let Some(proto) = selected_protocol {
        ws_upgrade.protocols([proto])
    } else {
        ws_upgrade
    };

    ws_upgrade.on_upgrade(move |client_ws| bridge_axum_and_tungstenite_ws(client_ws, upstream_ws))
}

async fn bridge_axum_and_tungstenite_ws(
    client_ws: WebSocket,
    upstream_ws: tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
) {
    let (mut client_sink, mut client_stream) = client_ws.split();
    let (mut up_sink, mut up_stream) = upstream_ws.split();

    loop {
        tokio::select! {
            client_msg = client_stream.next() => match client_msg {
                Some(Ok(AxumWsMessage::Text(text))) => {
                    if up_sink.send(TungWsMessage::Text(text.as_str().into())).await.is_err() {
                        break;
                    }
                }
                Some(Ok(AxumWsMessage::Binary(bytes))) => {
                    if up_sink.send(TungWsMessage::Binary(bytes)).await.is_err() {
                        break;
                    }
                }
                Some(Ok(AxumWsMessage::Ping(bytes))) => {
                    if up_sink.send(TungWsMessage::Ping(bytes)).await.is_err() {
                        break;
                    }
                }
                Some(Ok(AxumWsMessage::Pong(bytes))) => {
                    if up_sink.send(TungWsMessage::Pong(bytes)).await.is_err() {
                        break;
                    }
                }
                Some(Ok(AxumWsMessage::Close(frame))) => {
                    let close = frame.map(|cf| TungCloseFrame {
                        code: CloseCode::from(cf.code),
                        reason: cf.reason.as_str().into(),
                    });
                    let _ = up_sink.send(TungWsMessage::Close(close)).await;
                    break;
                }
                _ => break,
            },
            up_msg = up_stream.next() => match up_msg {
                Some(Ok(TungWsMessage::Text(text))) => {
                    if client_sink.send(AxumWsMessage::Text(text.as_str().into())).await.is_err() {
                        break;
                    }
                }
                Some(Ok(TungWsMessage::Binary(bytes))) => {
                    if client_sink.send(AxumWsMessage::Binary(bytes)).await.is_err() {
                        break;
                    }
                }
                Some(Ok(TungWsMessage::Ping(bytes))) => {
                    if client_sink.send(AxumWsMessage::Ping(bytes)).await.is_err() {
                        break;
                    }
                }
                Some(Ok(TungWsMessage::Pong(bytes))) => {
                    if client_sink.send(AxumWsMessage::Pong(bytes)).await.is_err() {
                        break;
                    }
                }
                Some(Ok(TungWsMessage::Close(frame))) => {
                    let close = frame.map(|cf| AxumCloseFrame {
                        code: u16::from(cf.code),
                        reason: cf.reason.as_str().into(),
                    });
                    let _ = client_sink.send(AxumWsMessage::Close(close)).await;
                    break;
                }
                Some(Ok(TungWsMessage::Frame(_))) => {}
                _ => break,
            }
        }
    }
}

impl PinnedTlsProxyManager {
    pub async fn connect(
        &self,
        remote_http_base_url: &str,
        tls_fingerprint: &str,
    ) -> Result<DesktopPinnedTlsProxyInfo, String> {
        let (normalized_url, remote_authority, remote_https_origin) =
            normalize_remote_https_base_url(remote_http_base_url)?;
        let expected_sha256 = normalize_tls_fingerprint(tls_fingerprint).ok_or_else(|| {
            "Invalid TLS certificate fingerprint (expected sha256:<64-hex>)".to_owned()
        })?;
        let canonical_fp = format_tls_fingerprint_bytes(&expected_sha256);
        let target_key = (normalized_url.clone(), canonical_fp.clone());
        let lease_id = format!("ptls-{}", Uuid::new_v4().simple());

        // Reuse an existing live proxy for the exact same (remote_url, fingerprint) pair,
        // issuing a dedicated per-caller lease ID so multi-window disconnects stay ref-counted.
        {
            let mut reg = self.registry.lock();
            Self::prune_finished_locked(&mut reg);
            if let Some(existing) = reg.by_target.get_mut(&target_key) {
                existing.leases.insert(lease_id.clone());
                let info = DesktopPinnedTlsProxyInfo {
                    proxy_id: lease_id.clone(),
                    remote_http_base_url: existing.remote_http_base_url.clone(),
                    tls_fingerprint: existing.tls_fingerprint.clone(),
                    local_http_base_url: existing.local_http_base_url.clone(),
                    local_ws_base_url: existing.local_ws_base_url.clone(),
                };
                reg.lease_to_target.insert(lease_id, target_key);
                return Ok(info);
            }
        }

        let pinned_client_cfg = build_pinned_rustls_client_config(expected_sha256);
        let http_client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .tls_backend_preconfigured((*pinned_client_cfg).clone())
            .connect_timeout(Duration::from_secs(10))
            .build()
            .map_err(|e| format!("build pinned TLS HTTP client: {e}"))?;

        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .map_err(|e| format!("bind local pinned TLS proxy: {e}"))?;
        let local_addr = listener
            .local_addr()
            .map_err(|e| format!("read local pinned TLS proxy addr: {e}"))?;

        // Re-check under the lock in case a concurrent caller already opened this target.
        let mut reg = self.registry.lock();
        Self::prune_finished_locked(&mut reg);
        if let Some(existing) = reg.by_target.get_mut(&target_key) {
            drop(listener);
            existing.leases.insert(lease_id.clone());
            let info = DesktopPinnedTlsProxyInfo {
                proxy_id: lease_id.clone(),
                remote_http_base_url: existing.remote_http_base_url.clone(),
                tls_fingerprint: existing.tls_fingerprint.clone(),
                local_http_base_url: existing.local_http_base_url.clone(),
                local_ws_base_url: existing.local_ws_base_url.clone(),
            };
            reg.lease_to_target.insert(lease_id, target_key);
            return Ok(info);
        }

        let local_http_base_url = format!("http://127.0.0.1:{}", local_addr.port());
        let local_ws_base_url = format!("ws://127.0.0.1:{}", local_addr.port());
        let info = DesktopPinnedTlsProxyInfo {
            proxy_id: lease_id.clone(),
            remote_http_base_url: normalized_url.clone(),
            tls_fingerprint: canonical_fp.clone(),
            local_http_base_url: local_http_base_url.clone(),
            local_ws_base_url: local_ws_base_url.clone(),
        };

        let state = Arc::new(ProxyState {
            local_addr,
            remote_http_base_url: normalized_url.clone(),
            remote_authority,
            remote_https_origin,
            http_client,
            pinned_client_cfg,
        });

        let app = Router::new()
            .fallback(handle_pinned_proxy_request)
            .with_state(state);

        let cancel = CancellationToken::new();
        let shutdown = cancel.clone();
        let task = tokio::spawn(async move {
            let _ = axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .with_graceful_shutdown(shutdown.cancelled_owned())
            .await;
        });

        let mut leases = HashSet::new();
        leases.insert(lease_id.clone());
        reg.by_target.insert(
            target_key.clone(),
            SharedPinnedTlsProxy {
                remote_http_base_url: normalized_url,
                tls_fingerprint: canonical_fp,
                local_http_base_url,
                local_ws_base_url,
                leases,
                cancel,
                task,
            },
        );
        reg.lease_to_target.insert(lease_id, target_key);
        Ok(info)
    }

    pub async fn disconnect(&self, proxy_id: &str) -> bool {
        let (released, torn_down) = {
            let mut reg = self.registry.lock();
            Self::prune_finished_locked(&mut reg);
            let Some(target_key) = reg.lease_to_target.remove(proxy_id) else {
                return false;
            };
            let should_remove = if let Some(shared) = reg.by_target.get_mut(&target_key) {
                shared.leases.remove(proxy_id);
                shared.leases.is_empty()
            } else {
                false
            };
            let removed = if should_remove {
                reg.by_target.remove(&target_key)
            } else {
                None
            };
            (true, removed)
        };
        if let Some(running) = torn_down {
            running.cancel.cancel();
            running.task.abort();
            let _ = running.task.await;
        }
        released
    }

    pub async fn shutdown_all(&self) {
        let entries: Vec<_> = {
            let mut reg = self.registry.lock();
            reg.lease_to_target.clear();
            reg.by_target.drain().collect()
        };
        for (_, running) in entries {
            running.cancel.cancel();
            running.task.abort();
            let _ = running.task.await;
        }
    }

    fn prune_finished_locked(reg: &mut ProxyRegistry) {
        let dead_keys: Vec<ProxyTargetKey> = reg
            .by_target
            .iter()
            .filter(|(_, shared)| shared.task.is_finished())
            .map(|(k, _)| k.clone())
            .collect();
        for key in dead_keys {
            if let Some(removed) = reg.by_target.remove(&key) {
                for lease_id in removed.leases {
                    reg.lease_to_target.remove(&lease_id);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprint_formatting_and_normalization_round_trip() {
        let sample = b"kivio-test-certificate-der-bytes";
        let fp = format_tls_fingerprint(sample);
        assert!(fp.starts_with("sha256:"));
        assert_eq!(fp.len(), 7 + 64);
        assert!(fp[7..]
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));

        let upper = fp.to_ascii_uppercase();
        let parsed = normalize_tls_fingerprint(&upper).expect("parse uppercase sha256");
        assert_eq!(format_tls_fingerprint_bytes(&parsed), fp);
        assert_eq!(
            canonicalize_tls_fingerprint(&upper).as_deref(),
            Some(fp.as_str())
        );

        assert!(normalize_tls_fingerprint("md5:0000").is_none());
        assert!(normalize_tls_fingerprint("sha256:short").is_none());
        assert!(normalize_tls_fingerprint(
            "sha256:zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz"
        )
        .is_none());
    }

    #[test]
    fn lan_tls_identity_persists_and_recovers_from_corrupt_json() {
        let dir = tempfile::tempdir().unwrap();
        let first = LanTlsIdentity::load_or_init(dir.path()).unwrap();
        assert!(first.fingerprint().starts_with("sha256:"));
        assert_eq!(first.fingerprint().len(), 71);

        let path = kivio_link_dir(dir.path()).join(LAN_TLS_FILE);
        assert!(path.is_file());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let dir_mode = std::fs::metadata(kivio_link_dir(dir.path()))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            let file_mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(dir_mode, 0o700);
            assert_eq!(file_mode, 0o600);
        }

        // Reload returns exact same certificate & fingerprint.
        let reloaded = LanTlsIdentity::load_or_init(dir.path()).unwrap();
        assert_eq!(reloaded.fingerprint(), first.fingerprint());
        assert_eq!(reloaded.cert_der(), first.cert_der());

        // Corrupt the JSON on disk -> automatically regenerates valid identity atomically.
        std::fs::write(&path, b"{not-valid-json").unwrap();
        let recovered = LanTlsIdentity::load_or_init(dir.path()).unwrap();
        assert!(recovered.fingerprint().starts_with("sha256:"));
        assert_ne!(recovered.fingerprint(), first.fingerprint());
    }

    #[tokio::test]
    async fn pinned_rustls_client_accepts_matching_leaf_and_rejects_mismatched_cert() {
        let dir_a = tempfile::tempdir().unwrap();
        let dir_b = tempfile::tempdir().unwrap();
        let id_a = LanTlsIdentity::load_or_init(dir_a.path()).unwrap();
        let id_b = LanTlsIdentity::load_or_init(dir_b.path()).unwrap();
        assert_ne!(id_a.fingerprint(), id_b.fingerprint());

        let std_listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        std_listener.set_nonblocking(true).unwrap();
        let addr = std_listener.local_addr().unwrap();

        let rustls_cfg = axum_server::tls_rustls::RustlsConfig::from_config(id_a.server_config());
        let handle = axum_server::Handle::new();
        let srv_handle = handle.clone();
        let app = Router::new().route("/ping", axum::routing::get(|| async { "pong" }));
        let server_task = tokio::spawn(async move {
            let _ = axum_server::from_tcp_rustls(std_listener, rustls_cfg)
                .handle(srv_handle)
                .serve(app.into_make_service())
                .await;
        });

        // 1. Matching pin succeeds!
        let good_pin = normalize_tls_fingerprint(id_a.fingerprint()).unwrap();
        let good_client = reqwest::Client::builder()
            .no_proxy()
            .tls_backend_preconfigured((*build_pinned_rustls_client_config(good_pin)).clone())
            .build()
            .unwrap();
        let resp = good_client
            .get(format!("https://127.0.0.1:{}/ping", addr.port()))
            .send()
            .await
            .expect("pinned TLS request must succeed");
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(resp.text().await.unwrap(), "pong");

        // 2. Mismatched pin (MITM / wrong host cert) MUST fail closed!
        let bad_pin = normalize_tls_fingerprint(id_b.fingerprint()).unwrap();
        let bad_client = reqwest::Client::builder()
            .no_proxy()
            .tls_backend_preconfigured((*build_pinned_rustls_client_config(bad_pin)).clone())
            .build()
            .unwrap();
        let err = bad_client
            .get(format!("https://127.0.0.1:{}/ping", addr.port()))
            .send()
            .await
            .expect_err("mismatched fingerprint must be rejected fail-closed");
        assert!(err.is_connect() || err.is_request());

        handle.shutdown();
        let _ = server_task.await;
    }

    #[tokio::test]
    async fn pinned_tls_proxy_manager_refcounts_multi_window_leases_before_teardown() {
        let dir = tempfile::tempdir().unwrap();
        let id = LanTlsIdentity::load_or_init(dir.path()).unwrap();

        let std_listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        std_listener.set_nonblocking(true).unwrap();
        let addr = std_listener.local_addr().unwrap();

        let rustls_cfg = axum_server::tls_rustls::RustlsConfig::from_config(id.server_config());
        let handle = axum_server::Handle::new();
        let srv_handle = handle.clone();
        let app = Router::new().route("/ping", axum::routing::get(|| async { "pong" }));
        let server_task = tokio::spawn(async move {
            let _ = axum_server::from_tcp_rustls(std_listener, rustls_cfg)
                .handle(srv_handle)
                .serve(app.into_make_service())
                .await;
        });

        let remote_url = format!("https://127.0.0.1:{}", addr.port());
        let mgr = PinnedTlsProxyManager::default();
        let lease_1 = mgr.connect(&remote_url, id.fingerprint()).await.unwrap();
        let lease_2 = mgr.connect(&remote_url, id.fingerprint()).await.unwrap();

        assert_ne!(lease_1.proxy_id, lease_2.proxy_id);
        assert_eq!(lease_1.local_http_base_url, lease_2.local_http_base_url);
        assert_eq!(lease_1.local_ws_base_url, lease_2.local_ws_base_url);

        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let r1 = client
            .get(format!("{}/ping", lease_1.local_http_base_url))
            .send()
            .await
            .unwrap();
        assert_eq!(r1.status(), StatusCode::OK);
        assert_eq!(r1.text().await.unwrap(), "pong");

        // Releasing lease_1 must keep the shared listener alive for lease_2!
        assert!(mgr.disconnect(&lease_1.proxy_id).await);
        assert!(!mgr.disconnect(&lease_1.proxy_id).await);

        let r2 = client
            .get(format!("{}/ping", lease_2.local_http_base_url))
            .send()
            .await
            .unwrap();
        assert_eq!(r2.status(), StatusCode::OK);
        assert_eq!(r2.text().await.unwrap(), "pong");

        // Releasing the final lease tears down the shared loopback listener.
        assert!(mgr.disconnect(&lease_2.proxy_id).await);
        assert!(client
            .get(format!("{}/ping", lease_2.local_http_base_url))
            .send()
            .await
            .is_err());

        handle.shutdown();
        let _ = server_task.await;
    }
}
