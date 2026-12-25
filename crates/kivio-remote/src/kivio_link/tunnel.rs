//! Host `Kivio Link` Connector, Ed25519 Cloud Endpoints (`/api/v1/cloud/{link-proof,mint,health}`),
//! Multiplexed Outbound Reverse Tunnel Client (`TunnelFrame` Binary v1 + Text JSON),
//! Unattended `kivio link --for <email>` Claim Loop, 1-Minute `update-restart` Handoff Marker,
//! Redacted `AgentAwareness` Push Publisher, and `RelayClientLedger` Orphan Process Reaper.

use std::collections::HashMap;
use std::fs;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{HeaderName, HeaderValue, Method, Request};
use axum::Router;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use chrono::Utc;
use futures::{SinkExt, StreamExt};
use parking_lot::Mutex;
use rand::Rng;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::{mpsc, watch};
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::{client::IntoClientRequest, Message as WsMessage};
use tokio_util::sync::CancellationToken;
use tower_service::Service;
use ts_rs::TS;
use uuid::Uuid;

use super::auth::EnvironmentAuthStore;
use super::crypto::{
    env_issuer, host_request_email_digest, host_request_verification_code, normalize_relay_issuer,
    verify_relay_ed25519_jwt, EnvironmentSigningKey, ACTIVITY_PUBLISH_TYP, HEALTH_REQUEST_TYP,
    HEALTH_RESPONSE_TYP, HOST_REQUEST_TYP, LINK_PROOF_TYP, MINT_REQUEST_TYP, MINT_RESPONSE_TYP,
    TUNNEL_AUTH_TYP,
};
use super::environment::{EnvironmentDescriptorService, ExecutionEnvironmentDescriptor};
use super::storage::{ensure_private_dir, kivio_link_dir, read_private_json, write_private_json};

pub const DEFAULT_KIVIO_LINK_URL: &str = "https://link.kivio-desktop.xyz";
pub const CLOUD_LINK_CONFIG_FILE: &str = "cloud_link.json";
pub const UPDATE_RESTART_MARKER_FILE: &str = "update_restart.json";
pub const RELAY_CLIENTS_DIR: &str = "relay-clients";
pub const UPDATE_RESTART_TTL_MS: i64 = 60_000;
pub const INITIAL_TUNNEL_STREAM_WINDOW: u32 = kivio_link_proto::DEFAULT_INITIAL_STREAM_WINDOW;
const TUNNEL_HEARTBEAT: Duration = Duration::from_secs(25);
const TUNNEL_LIVENESS_TICK: Duration = Duration::from_secs(5);
const TUNNEL_HEARTBEAT_MS: i64 = 25_000;
const TUNNEL_PONG_TIMEOUT_MS: i64 = 12_000;
const TUNNEL_IDLE_LIMIT: Duration = TUNNEL_HEARTBEAT.saturating_mul(3);
const TUNNEL_HANDSHAKE_LIMIT: Duration = Duration::from_secs(15);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum TunnelLivenessAction {
    Wait,
    SendPing,
    TimedOut,
}

struct TunnelLiveness {
    last_inbound_wall_ms: std::sync::atomic::AtomicI64,
    awaiting_pong_since_ms: std::sync::atomic::AtomicI64,
}

impl TunnelLiveness {
    fn new(now_ms: i64) -> Self {
        Self {
            last_inbound_wall_ms: std::sync::atomic::AtomicI64::new(now_ms),
            awaiting_pong_since_ms: std::sync::atomic::AtomicI64::new(0),
        }
    }

    fn note_inbound(&self, now_ms: i64) {
        self.last_inbound_wall_ms
            .store(now_ms, std::sync::atomic::Ordering::Release);
        self.awaiting_pong_since_ms
            .store(0, std::sync::atomic::Ordering::Release);
    }

    fn poll_action(&self, now_ms: i64) -> TunnelLivenessAction {
        let awaiting = self
            .awaiting_pong_since_ms
            .load(std::sync::atomic::Ordering::Acquire);
        if awaiting > 0 {
            return if now_ms.saturating_sub(awaiting) >= TUNNEL_PONG_TIMEOUT_MS {
                TunnelLivenessAction::TimedOut
            } else {
                TunnelLivenessAction::Wait
            };
        }
        let last_in = self
            .last_inbound_wall_ms
            .load(std::sync::atomic::Ordering::Acquire);
        if now_ms.saturating_sub(last_in) >= TUNNEL_HEARTBEAT_MS {
            self.awaiting_pong_since_ms
                .store(now_ms, std::sync::atomic::Ordering::Release);
            TunnelLivenessAction::SendPing
        } else {
            TunnelLivenessAction::Wait
        }
    }
}

/// Marker extension injected on HTTP requests dispatched in-process from the authenticated
/// outbound `Kivio Link` reverse tunnel so `server.rs` trusts `X-Kivio-Original-Url` /
/// `X-Forwarded-*` headers for DPoP `htu` reconstruction and skips LAN-only `Host` rejection.
#[derive(Clone, Debug)]
pub struct TrustedTunnelExtension;

// ============================================================================
// 1. TunnelFrame Wire Protocol (Binary v1 & Text JSON, matching @link-server #12 & #15)
// ============================================================================

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum TunnelFrame {
    #[serde(rename_all = "camelCase")]
    Hello {
        protocol_version: u32,
        environment_id: String,
        generation: i64,
        initial_stream_window: u32,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        response_flow_control: bool,
    },
    #[serde(rename_all = "camelCase")]
    Ping { seq: u64, sent_at_ms: i64 },
    #[serde(rename_all = "camelCase")]
    Pong {
        seq: u64,
        sent_at_ms: i64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        echoed_at_ms: Option<i64>,
    },
    #[serde(rename_all = "camelCase")]
    HttpRequestStart {
        stream_id: u32,
        method: String,
        path_and_query: String,
        headers: Vec<[String; 2]>,
        end_stream: bool,
    },
    #[serde(rename_all = "camelCase")]
    HttpRequestBody {
        stream_id: u32,
        #[serde(default)]
        data_base64: String,
        end_stream: bool,
        #[serde(skip)]
        raw_bytes: Option<Vec<u8>>,
    },
    #[serde(rename_all = "camelCase")]
    HttpResponseStart {
        stream_id: u32,
        status: u16,
        headers: Vec<[String; 2]>,
        end_stream: bool,
    },
    #[serde(rename_all = "camelCase")]
    HttpResponseBody {
        stream_id: u32,
        #[serde(default)]
        data_base64: String,
        end_stream: bool,
        #[serde(skip)]
        raw_bytes: Option<Vec<u8>>,
    },
    #[serde(rename_all = "camelCase")]
    WsOpen {
        stream_id: u32,
        path_and_query: String,
        headers: Vec<[String; 2]>,
        #[serde(default)]
        subprotocols: Vec<String>,
    },
    #[serde(rename_all = "camelCase")]
    WsOpenAck {
        stream_id: u32,
        status: u16,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        selected_subprotocol: Option<String>,
        #[serde(default)]
        headers: Vec<[String; 2]>,
    },
    #[serde(rename_all = "camelCase")]
    WsFrame {
        stream_id: u32,
        frame_kind: String,
        #[serde(default)]
        data_base64: String,
        #[serde(skip)]
        raw_bytes: Option<Vec<u8>>,
    },
    #[serde(rename_all = "camelCase")]
    WsClose {
        stream_id: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        code: Option<u16>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    StreamWindowUpdate { stream_id: u32, delta_bytes: u32 },
    #[serde(rename_all = "camelCase")]
    StreamReset { stream_id: u32, reason: String },
}

impl TunnelFrame {
    pub fn payload_bytes(&self) -> Result<Vec<u8>, String> {
        match self {
            Self::HttpRequestBody {
                data_base64,
                raw_bytes,
                ..
            }
            | Self::HttpResponseBody {
                data_base64,
                raw_bytes,
                ..
            }
            | Self::WsFrame {
                data_base64,
                raw_bytes,
                ..
            } => {
                if let Some(raw) = raw_bytes {
                    return Ok(raw.clone());
                }
                if data_base64.is_empty() {
                    return Ok(Vec::new());
                }
                URL_SAFE_NO_PAD
                    .decode(data_base64)
                    .or_else(|_| base64::engine::general_purpose::STANDARD.decode(data_base64))
                    .map_err(|e| format!("decode tunnel payload base64: {e}"))
            }
            _ => Ok(Vec::new()),
        }
    }

    pub fn http_request_body(stream_id: u32, bytes: Vec<u8>, end_stream: bool) -> Self {
        let data_base64 = URL_SAFE_NO_PAD.encode(&bytes);
        Self::HttpRequestBody {
            stream_id,
            data_base64,
            end_stream,
            raw_bytes: Some(bytes),
        }
    }

    pub fn http_response_body(stream_id: u32, bytes: Vec<u8>, end_stream: bool) -> Self {
        let data_base64 = URL_SAFE_NO_PAD.encode(&bytes);
        Self::HttpResponseBody {
            stream_id,
            data_base64,
            end_stream,
            raw_bytes: Some(bytes),
        }
    }

    pub fn ws_frame(stream_id: u32, frame_kind: &str, bytes: Vec<u8>) -> Self {
        let data_base64 = URL_SAFE_NO_PAD.encode(&bytes);
        Self::WsFrame {
            stream_id,
            frame_kind: frame_kind.to_owned(),
            data_base64,
            raw_bytes: Some(bytes),
        }
    }

    /// Encodes Binary v1 layout: `[1u8][tag:u8][stream_id:u32 BE][meta_len:u32 BE][meta_json][raw_payload]`
    pub fn encode_binary(&self) -> Result<Vec<u8>, String> {
        let (tag, stream_id, meta, raw): (u8, u32, Value, Vec<u8>) = match self {
            Self::Hello {
                protocol_version,
                environment_id,
                generation,
                initial_stream_window,
                response_flow_control,
            } => (
                1,
                0,
                {
                    let mut hello = json!({
                        "protocolVersion": protocol_version,
                        "environmentId": environment_id,
                        "generation": generation,
                        "initialStreamWindow": initial_stream_window,
                    });
                    if *response_flow_control {
                        hello["responseFlowControl"] = json!(true);
                    }
                    hello
                },
                Vec::new(),
            ),
            Self::Ping { seq, sent_at_ms } => (
                2,
                0,
                json!({ "seq": seq, "sentAtMs": sent_at_ms }),
                Vec::new(),
            ),
            Self::Pong {
                seq,
                sent_at_ms,
                echoed_at_ms,
            } => (
                3,
                0,
                json!({
                    "seq": seq,
                    "sentAtMs": sent_at_ms,
                    "echoedAtMs": echoed_at_ms.unwrap_or_else(|| Utc::now().timestamp_millis()),
                }),
                Vec::new(),
            ),
            Self::HttpRequestStart {
                stream_id,
                method,
                path_and_query,
                headers,
                end_stream,
            } => (
                4,
                *stream_id,
                json!({
                    "method": method,
                    "pathAndQuery": path_and_query,
                    "headers": headers,
                    "endStream": end_stream,
                }),
                Vec::new(),
            ),
            Self::HttpRequestBody {
                stream_id,
                end_stream,
                ..
            } => (
                5,
                *stream_id,
                json!({ "endStream": end_stream }),
                self.payload_bytes()?,
            ),
            Self::HttpResponseStart {
                stream_id,
                status,
                headers,
                end_stream,
            } => (
                6,
                *stream_id,
                json!({
                    "status": status,
                    "headers": headers,
                    "endStream": end_stream,
                }),
                Vec::new(),
            ),
            Self::HttpResponseBody {
                stream_id,
                end_stream,
                ..
            } => (
                7,
                *stream_id,
                json!({ "endStream": end_stream }),
                self.payload_bytes()?,
            ),
            Self::WsOpen {
                stream_id,
                path_and_query,
                headers,
                subprotocols,
            } => (
                8,
                *stream_id,
                json!({
                    "pathAndQuery": path_and_query,
                    "headers": headers,
                    "subprotocols": subprotocols,
                }),
                Vec::new(),
            ),
            Self::WsOpenAck {
                stream_id,
                status,
                selected_subprotocol,
                headers,
            } => (
                9,
                *stream_id,
                json!({
                    "status": status,
                    "selectedSubprotocol": selected_subprotocol,
                    "headers": headers,
                }),
                Vec::new(),
            ),
            Self::WsFrame {
                stream_id,
                frame_kind,
                ..
            } => (
                10,
                *stream_id,
                json!({ "frameKind": frame_kind }),
                self.payload_bytes()?,
            ),
            Self::WsClose {
                stream_id,
                code,
                reason,
            } => (
                11,
                *stream_id,
                json!({ "code": code, "reason": reason }),
                Vec::new(),
            ),
            Self::StreamWindowUpdate {
                stream_id,
                delta_bytes,
            } => (
                12,
                *stream_id,
                json!({ "deltaBytes": delta_bytes }),
                Vec::new(),
            ),
            Self::StreamReset { stream_id, reason } => {
                (13, *stream_id, json!({ "reason": reason }), Vec::new())
            }
        };

        let meta_bytes = serde_json::to_vec(&meta).map_err(|e| e.to_string())?;
        let mut out = Vec::with_capacity(10 + meta_bytes.len() + raw.len());
        out.push(1u8);
        out.push(tag);
        out.extend_from_slice(&stream_id.to_be_bytes());
        out.extend_from_slice(&(meta_bytes.len() as u32).to_be_bytes());
        out.extend_from_slice(&meta_bytes);
        out.extend_from_slice(&raw);
        Ok(out)
    }

    pub fn decode_binary(buf: &[u8]) -> Result<Self, String> {
        if buf.len() < 10 {
            return Err("tunnel binary frame shorter than 10-byte header".into());
        }
        if buf[0] != 1 {
            return Err(format!(
                "unsupported tunnel binary frame version {}",
                buf[0]
            ));
        }
        let tag = buf[1];
        let stream_id = u32::from_be_bytes([buf[2], buf[3], buf[4], buf[5]]);
        let meta_len = u32::from_be_bytes([buf[6], buf[7], buf[8], buf[9]]) as usize;
        if buf.len() < 10 + meta_len {
            return Err("tunnel binary frame truncated inside metadata".into());
        }
        let meta: Value = serde_json::from_slice(&buf[10..10 + meta_len])
            .map_err(|e| format!("parse tunnel frame meta JSON: {e}"))?;
        let raw = buf[10 + meta_len..].to_vec();

        let str_field = |k: &str| {
            meta.get(k)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        let headers_field = || -> Vec<[String; 2]> {
            serde_json::from_value(meta.get("headers").cloned().unwrap_or_else(|| json!([])))
                .unwrap_or_default()
        };

        Ok(match tag {
            1 => Self::Hello {
                protocol_version: meta["protocolVersion"].as_u64().unwrap_or(1) as u32,
                environment_id: str_field("environmentId"),
                generation: meta["generation"].as_i64().unwrap_or(0),
                response_flow_control: meta["responseFlowControl"].as_bool().unwrap_or(false),
                initial_stream_window: meta["initialStreamWindow"]
                    .as_u64()
                    .unwrap_or(INITIAL_TUNNEL_STREAM_WINDOW as u64)
                    as u32,
            },
            2 => Self::Ping {
                seq: meta["seq"].as_u64().unwrap_or(0),
                sent_at_ms: meta["sentAtMs"].as_i64().unwrap_or(0),
            },
            3 => Self::Pong {
                seq: meta["seq"].as_u64().unwrap_or(0),
                sent_at_ms: meta["sentAtMs"].as_i64().unwrap_or(0),
                echoed_at_ms: meta.get("echoedAtMs").and_then(Value::as_i64),
            },
            4 => Self::HttpRequestStart {
                stream_id,
                method: str_field("method"),
                path_and_query: str_field("pathAndQuery"),
                headers: headers_field(),
                end_stream: meta["endStream"].as_bool().unwrap_or(false),
            },
            5 => Self::HttpRequestBody {
                stream_id,
                data_base64: String::new(),
                end_stream: meta["endStream"].as_bool().unwrap_or(false),
                raw_bytes: Some(raw),
            },
            6 => Self::HttpResponseStart {
                stream_id,
                status: meta["status"].as_u64().unwrap_or(500) as u16,
                headers: headers_field(),
                end_stream: meta["endStream"].as_bool().unwrap_or(false),
            },
            7 => Self::HttpResponseBody {
                stream_id,
                data_base64: String::new(),
                end_stream: meta["endStream"].as_bool().unwrap_or(false),
                raw_bytes: Some(raw),
            },
            8 => Self::WsOpen {
                stream_id,
                path_and_query: str_field("pathAndQuery"),
                headers: headers_field(),
                subprotocols: serde_json::from_value(
                    meta.get("subprotocols")
                        .cloned()
                        .unwrap_or_else(|| json!([])),
                )
                .unwrap_or_default(),
            },
            9 => Self::WsOpenAck {
                stream_id,
                status: meta["status"].as_u64().unwrap_or(101) as u16,
                selected_subprotocol: meta
                    .get("selectedSubprotocol")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                headers: headers_field(),
            },
            10 => Self::WsFrame {
                stream_id,
                frame_kind: str_field("frameKind"),
                data_base64: String::new(),
                raw_bytes: Some(raw),
            },
            11 => Self::WsClose {
                stream_id,
                code: meta.get("code").and_then(Value::as_u64).map(|v| v as u16),
                reason: meta
                    .get("reason")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
            },
            12 => Self::StreamWindowUpdate {
                stream_id,
                delta_bytes: meta["deltaBytes"].as_u64().unwrap_or(0) as u32,
            },
            13 => Self::StreamReset {
                stream_id,
                reason: str_field("reason"),
            },
            other => return Err(format!("unknown tunnel binary tag {other}")),
        })
    }

    pub fn decode_ws_message(msg: &WsMessage) -> Result<Option<Self>, String> {
        match msg {
            WsMessage::Binary(bytes) => Self::decode_binary(bytes).map(Some),
            WsMessage::Text(text) => serde_json::from_str::<Self>(text.as_str())
                .map(Some)
                .map_err(|e| format!("parse tunnel JSON frame: {e}")),
            WsMessage::Ping(_) | WsMessage::Pong(_) => Ok(None),
            WsMessage::Close(_) => Err("tunnel closed".into()),
            WsMessage::Frame(_) => Ok(None),
        }
    }
}

// ============================================================================
// 2. Stored Cloud Link State, Update-Restart Marker & Host Snapshot
// ============================================================================

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(rename_all = "camelCase")]
pub struct CloudEndpointUrls {
    pub http_base_url: String,
    pub ws_base_url: String,
    #[serde(default = "default_provider_kind")]
    pub provider_kind: String,
}

fn default_provider_kind() -> String {
    "kivio_tunnel".into()
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(rename_all = "camelCase")]
pub struct PendingHostRequestInfo {
    pub request_id: String,
    pub email: String,
    pub verification_code: String,
    pub expires_at: i64,
    pub relay_url: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct StoredCloudLinkConfig {
    pub enabled: bool,
    #[serde(default)]
    pub user_disabled: bool,
    pub relay_url: String,
    pub relay_issuer: Option<String>,
    pub cloud_user_id: Option<String>,
    #[serde(default)]
    pub linked_email: Option<String>,
    pub cloud_mint_public_key: Option<String>,
    pub environment_credential: Option<String>,
    pub tunnel_connect_url: Option<String>,
    pub endpoint: Option<CloudEndpointUrls>,
    pub label: Option<String>,
    pub hold_webhooks_while_offline: bool,
    pub notifications_enabled: bool,
    pub pending_host_request: Option<PendingHostRequestInfo>,
}

impl Default for StoredCloudLinkConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            user_disabled: false,
            relay_url: DEFAULT_KIVIO_LINK_URL.into(),
            relay_issuer: None,
            cloud_user_id: None,
            linked_email: None,
            cloud_mint_public_key: None,
            environment_credential: None,
            tunnel_connect_url: None,
            endpoint: None,
            label: None,
            hold_webhooks_while_offline: false,
            notifications_enabled: true,
            pending_host_request: None,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(rename_all = "camelCase")]
pub struct KivioLinkHostConfigView {
    pub enabled: bool,
    #[serde(default)]
    pub user_disabled: bool,
    pub relay_url: String,
    pub require_connect_device_approval: bool,
    pub hold_webhooks_while_offline: bool,
    pub notifications_enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub custom_label: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(rename_all = "camelCase")]
pub struct KivioLinkHostSnapshot {
    pub environment_id: String,
    pub host_key_thumbprint: String,
    pub enabled: bool,
    pub linked: bool,
    pub tunnel_connected: bool,
    pub tunnel_generation: Option<i64>,
    pub relay_url: String,
    pub cloud_user_id: Option<String>,
    pub linked_email: Option<String>,
    pub endpoint: Option<CloudEndpointUrls>,
    pub tunnel_endpoint: Option<CloudEndpointUrls>,
    pub label: String,
    pub config: KivioLinkHostConfigView,
    pub require_connect_device_approval: bool,
    pub hold_webhooks_while_offline: bool,
    pub notifications_enabled: bool,
    pub pending_host_request: Option<PendingHostRequestInfo>,
    pub approved_devices: Vec<super::auth::ApprovedConnectDevice>,
    pub pending_device_approvals: Vec<super::auth::PendingConnectDeviceApproval>,
    pub pending_devices: Vec<super::auth::PendingConnectDeviceApproval>,
    pub last_error: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct KivioLinkHostUpdateInput {
    pub enabled: Option<bool>,
    pub relay_url: Option<String>,
    #[serde(alias = "customLabel", alias = "custom_label")]
    pub label: Option<String>,
    pub require_connect_device_approval: Option<bool>,
    pub hold_webhooks_while_offline: Option<bool>,
    pub notifications_enabled: Option<bool>,
    pub cloud_token: Option<String>,
    #[serde(default)]
    pub cloud_email: Option<String>,
    #[serde(default)]
    pub expected_cloud_user_id: Option<String>,
    pub for_email: Option<String>,
    pub unlink: Option<bool>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct UpdateRestartMarker {
    expires_at_ms: i64,
}

/// Writes a 1-minute `update-restart` handoff marker so `kivio-link-server` keeps the tunnel
/// allocation alive across an application update restart.
pub fn write_update_restart_marker(app_data_dir: &Path) -> Result<(), String> {
    let path = kivio_link_dir(app_data_dir).join(UPDATE_RESTART_MARKER_FILE);
    let expires_at_ms = Utc::now().timestamp_millis() + UPDATE_RESTART_TTL_MS;
    write_private_json(
        &path,
        &UpdateRestartMarker { expires_at_ms },
        "update_restart",
    )
}

pub fn consume_update_restart_marker(app_data_dir: &Path) -> bool {
    let path = kivio_link_dir(app_data_dir).join(UPDATE_RESTART_MARKER_FILE);
    let marker: Option<UpdateRestartMarker> =
        read_private_json(&path, "update_restart").ok().flatten();
    let _ = fs::remove_file(&path);
    marker.is_some_and(|m| m.expires_at_ms > Utc::now().timestamp_millis())
}

// ============================================================================
// 3. RelayClientLedger (`kivio_link/relay-clients/<pid>.json` orphan reaper)
// ============================================================================

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordedProcessIdentity {
    pub pid: u32,
    pub start_time: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct RelayClientLedgerEntry {
    version: u8,
    client: RecordedProcessIdentity,
    owner: RecordedProcessIdentity,
}

#[derive(Clone, Debug)]
struct ObservedProcess {
    start_time: String,
    command: String,
    zombie: bool,
}

pub struct RelayClientLedger {
    dir: PathBuf,
    owner: Option<RecordedProcessIdentity>,
}

impl RelayClientLedger {
    pub fn initialize_and_reap(app_data_dir: &Path) -> Self {
        let dir = kivio_link_dir(app_data_dir).join(RELAY_CLIENTS_DIR);
        let _ = ensure_private_dir(&dir);
        let owner_pid = std::process::id();
        let owner = observe_process(owner_pid).and_then(|obs| {
            (!obs.zombie).then_some(RecordedProcessIdentity {
                pid: owner_pid,
                start_time: obs.start_time,
                command: None,
            })
        });
        let ledger = Self { dir, owner };
        ledger.reap_orphans();
        ledger
    }

    pub fn track_child(&self, child_pid: u32) -> Option<PathBuf> {
        let owner = self.owner.as_ref()?;
        let obs = observe_process(child_pid)?;
        if obs.zombie || obs.command.is_empty() {
            return None;
        }
        let path = self.dir.join(format!("{child_pid}.json"));
        let entry = RelayClientLedgerEntry {
            version: 1,
            client: RecordedProcessIdentity {
                pid: child_pid,
                start_time: obs.start_time,
                command: Some(obs.command),
            },
            owner: owner.clone(),
        };
        write_private_json(&path, &entry, "relay_client_entry").ok()?;
        Some(path)
    }

    pub fn forget_child(entry_path: &Path) {
        let _ = fs::remove_file(entry_path);
    }

    pub fn reap_orphans(&self) {
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if !name.ends_with(".json")
                || !name[..name.len() - 5].bytes().all(|b| b.is_ascii_digit())
            {
                continue;
            }
            if let Ok(Some(record)) =
                read_private_json::<RelayClientLedgerEntry>(&path, "relay_client_entry")
            {
                if compare_process(&record.owner) != ProcessMatch::Gone {
                    continue;
                }
                if stop_orphan_process(&record.client) {
                    let _ = fs::remove_file(&path);
                }
            } else {
                let _ = fs::remove_file(&path);
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ProcessMatch {
    Same,
    Gone,
    Unknown,
}

fn compare_process(expected: &RecordedProcessIdentity) -> ProcessMatch {
    match observe_process(expected.pid) {
        None => {
            if process_exists(expected.pid) {
                ProcessMatch::Unknown
            } else {
                ProcessMatch::Gone
            }
        }
        Some(obs) => {
            if !obs.zombie
                && obs.start_time == expected.start_time
                && expected
                    .command
                    .as_ref()
                    .is_none_or(|cmd| cmd == &obs.command)
            {
                ProcessMatch::Same
            } else {
                ProcessMatch::Gone
            }
        }
    }
}

#[cfg(unix)]
fn process_exists(pid: u32) -> bool {
    let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
    if rc == 0 {
        return true;
    }
    std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
}

#[cfg(not(unix))]
fn process_exists(_pid: u32) -> bool {
    false
}

fn stop_orphan_process(client: &RecordedProcessIdentity) -> bool {
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut state = compare_process(client);
    if state != ProcessMatch::Same {
        return state == ProcessMatch::Gone;
    }
    #[cfg(unix)]
    for sig in [libc::SIGTERM, libc::SIGKILL] {
        unsafe {
            let _ = libc::kill(client.pid as libc::pid_t, sig);
        }
        for _ in 0..40 {
            std::thread::sleep(Duration::from_millis(50));
            state = compare_process(client);
            if state != ProcessMatch::Same {
                break;
            }
        }
        if state != ProcessMatch::Same {
            break;
        }
    }
    state == ProcessMatch::Gone
}

#[cfg(target_os = "macos")]
fn observe_process(pid: u32) -> Option<ObservedProcess> {
    let out = std::process::Command::new("/bin/ps")
        .args([
            "-ww",
            "-o",
            "pid=,stat=,lstart=,args=",
            "-p",
            &pid.to_string(),
        ])
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let re = regex::Regex::new(
        r"^\s*(\d+)\s+(\S+)\s+(\w{3}\s+\w{3}\s+\d{1,2}\s+\d{2}:\d{2}:\d{2}\s+\d{4})\s+(.*)$",
    )
    .ok()?;
    for line in text.lines() {
        if let Some(caps) = re.captures(line) {
            if caps.get(1)?.as_str().parse::<u32>().ok()? == pid {
                return Some(ObservedProcess {
                    zombie: caps.get(2)?.as_str().starts_with('Z'),
                    start_time: caps.get(3)?.as_str().to_owned(),
                    command: caps.get(4)?.as_str().trim_end().to_owned(),
                });
            }
        }
    }
    None
}

#[cfg(target_os = "linux")]
fn observe_process(pid: u32) -> Option<ObservedProcess> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let close_paren = stat.rfind(')')?;
    let fields: Vec<&str> = stat[close_paren + 1..].split_whitespace().collect();
    let start_time = fields.get(19)?.to_string();
    let cmdline = fs::read_to_string(format!("/proc/{pid}/cmdline")).ok()?;
    let command = cmdline.trim_end_matches('\0').replace('\0', " ");
    Some(ObservedProcess {
        start_time,
        command,
        zombie: fields.first().copied() == Some("Z"),
    })
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn observe_process(_pid: u32) -> Option<ObservedProcess> {
    None
}

// ============================================================================
// 4. Host Kivio Link Cloud Service & Outbound Reverse Tunnel Connector
// ============================================================================

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CloudSignedProofBody {
    pub proof: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CloudLinkProofRequest {
    pub relay_issuer: String,
    #[serde(default)]
    pub challenge: Option<String>,
    #[serde(default)]
    pub nonce: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RelayHealthRequestClaims {
    #[serde(default)]
    sub: Option<String>,
    environment_id: String,
    nonce: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RelayMintRequestClaims {
    #[serde(default)]
    sub: Option<String>,
    environment_id: String,
    #[serde(default)]
    client_proof_key_thumbprint: Option<String>,
    #[serde(default)]
    cnf: Option<Value>,
    nonce: String,
}

enum TunnelSessionError {
    AuthRejected(u16, String),
    Transient(String),
}

impl From<String> for TunnelSessionError {
    fn from(msg: String) -> Self {
        Self::Transient(msg)
    }
}

impl From<&str> for TunnelSessionError {
    fn from(msg: &str) -> Self {
        Self::Transient(msg.to_owned())
    }
}

#[derive(Default)]
struct TunnelRetry {
    failures: u8,
}

impl TunnelRetry {
    fn next_delay(&mut self) -> Duration {
        let ceiling = Duration::from_secs((1u64 << self.failures.min(5)).min(30));
        self.failures = self.failures.saturating_add(1);
        rand::thread_rng().gen_range(ceiling / 2..=ceiling)
    }

    // An immediate upgrade/close loop must still back off. Only a peer that
    // keeps exchanging frames for a heartbeat earns a fresh retry budget.
    fn received(&mut self, connected_at: Instant) {
        if self.failures > 0 && connected_at.elapsed() >= TUNNEL_HEARTBEAT {
            self.failures = 0;
        }
    }
}

#[derive(Default)]
struct ConnectorRuntime {
    tunnel_connected: bool,
    tunnel_generation: Option<i64>,
    last_error: Option<String>,
    local_bound_addr: Option<SocketAddr>,
    local_router: Option<Router>,
    worker_cancel: Option<CancellationToken>,
    internal_ws_secret: String,
}

pub type SessionRevokedListener = Arc<dyn Fn(&[Uuid], &'static str) + Send + Sync>;
pub type IdleListenerStopper = Arc<dyn Fn() + Send + Sync>;

pub struct KivioLinkHostConnector {
    app_data_dir: PathBuf,
    signing_key: EnvironmentSigningKey,
    descriptor_service: Arc<EnvironmentDescriptorService>,
    auth_store: Arc<EnvironmentAuthStore>,
    #[allow(dead_code)]
    ledger: RelayClientLedger,
    config: Mutex<StoredCloudLinkConfig>,
    update_lock: tokio::sync::Mutex<()>,
    runtime: Mutex<ConnectorRuntime>,
    mobile_push_local_client: Mutex<Option<reqwest::Client>>,
    mobile_push_remote_client: Mutex<Option<reqwest::Client>>,
    reconcile_tx: watch::Sender<u64>,
    snapshot_listener: Mutex<Option<Arc<dyn Fn(KivioLinkHostSnapshot) + Send + Sync>>>,
    session_revoked_listener: Mutex<Option<SessionRevokedListener>>,
    idle_listener_stopper: Mutex<Option<IdleListenerStopper>>,
}

impl KivioLinkHostConnector {
    pub fn load(
        app_data_dir: PathBuf,
        descriptor_service: Arc<EnvironmentDescriptorService>,
        auth_store: Arc<EnvironmentAuthStore>,
    ) -> Result<Arc<Self>, String> {
        let dir = kivio_link_dir(&app_data_dir);
        ensure_private_dir(&dir)?;
        let signing_key = EnvironmentSigningKey::load_or_init(&app_data_dir)?;
        let ledger = RelayClientLedger::initialize_and_reap(&app_data_dir);
        let config: StoredCloudLinkConfig =
            read_private_json(&dir.join(CLOUD_LINK_CONFIG_FILE), "cloud_link")?.unwrap_or_default();
        let (reconcile_tx, _) = watch::channel(0u64);
        let internal_ws_secret = Uuid::new_v4().to_string();

        let svc = Arc::new(Self {
            app_data_dir,
            signing_key,
            descriptor_service,
            auth_store,
            ledger,
            config: Mutex::new(config),
            update_lock: tokio::sync::Mutex::new(()),
            runtime: Mutex::new(ConnectorRuntime {
                internal_ws_secret,
                ..Default::default()
            }),
            mobile_push_local_client: Mutex::new(None),
            mobile_push_remote_client: Mutex::new(None),
            reconcile_tx,
            snapshot_listener: Mutex::new(None),
            session_revoked_listener: Mutex::new(None),
            idle_listener_stopper: Mutex::new(None),
        });
        Ok(svc)
    }

    pub fn set_snapshot_listener(
        &self,
        listener: Arc<dyn Fn(KivioLinkHostSnapshot) + Send + Sync>,
    ) {
        *self.snapshot_listener.lock() = Some(listener);
    }

    pub fn set_session_revoked_listener(&self, listener: SessionRevokedListener) {
        *self.session_revoked_listener.lock() = Some(listener);
    }

    pub fn set_idle_listener_stopper(&self, stopper: IdleListenerStopper) {
        *self.idle_listener_stopper.lock() = Some(stopper);
    }

    fn stop_idle_listener_if_needed(&self) {
        if let Some(stopper) = self.idle_listener_stopper.lock().clone() {
            stopper();
        }
    }

    fn revoke_cloud_sessions(&self, reason: &'static str) {
        if let Ok(revoked_ids) = self.auth_store.revoke_cloud_connect_sessions() {
            if let Some(listener) = self.session_revoked_listener.lock().clone() {
                listener(&revoked_ids, reason);
            }
        }
    }

    pub fn configured_label(&self) -> Option<String> {
        self.config
            .lock()
            .label
            .clone()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
    }

    fn notify_snapshot_changed(&self) {
        let listener = self.snapshot_listener.lock().clone();
        if let Some(listener) = listener {
            listener(self.snapshot());
        }
    }

    pub fn emit_snapshot(&self) {
        self.notify_snapshot_changed();
    }

    pub fn signing_key(&self) -> &EnvironmentSigningKey {
        &self.signing_key
    }

    pub fn internal_ws_secret(&self) -> String {
        self.runtime.lock().internal_ws_secret.clone()
    }

    pub fn set_local_bound_addr(&self, local_bound_addr: Option<SocketAddr>) {
        self.runtime.lock().local_bound_addr = local_bound_addr;
    }

    pub fn attach_local_server(
        self: &Arc<Self>,
        router: Router,
        local_bound_addr: Option<SocketAddr>,
    ) {
        let should_spawn = {
            let mut rt = self.runtime.lock();
            rt.local_router = Some(router);
            rt.local_bound_addr = local_bound_addr;
            if rt.worker_cancel.is_none() {
                let cancel = CancellationToken::new();
                rt.worker_cancel = Some(cancel);
                true
            } else {
                false
            }
        };
        self.bump_reconcile();
        if should_spawn {
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                let this = Arc::clone(self);
                handle.spawn(async move {
                    this.run_background_loop().await;
                });
            }
        }
    }

    pub fn shutdown(&self) {
        let cancel = self.runtime.lock().worker_cancel.take();
        if let Some(cancel) = cancel {
            cancel.cancel();
        }
        let mut rt = self.runtime.lock();
        rt.tunnel_connected = false;
        rt.tunnel_generation = None;
    }

    pub fn snapshot(&self) -> KivioLinkHostSnapshot {
        let cfg = self.config.lock().clone();
        let (tunnel_connected, tunnel_generation, last_error) = {
            let rt = self.runtime.lock();
            (
                rt.tunnel_connected,
                rt.tunnel_generation,
                rt.last_error.clone(),
            )
        };
        let now_ms = Utc::now().timestamp_millis();
        let req_approval = self.auth_store.require_connect_device_approval();
        let pending_approvals = self.auth_store.pending_device_approvals(now_ms);
        let custom_label = cfg.label.clone();
        let effective_label = custom_label
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| self.descriptor_service.default_label().to_owned());
        KivioLinkHostSnapshot {
            environment_id: self.descriptor_service.environment_id().to_owned(),
            host_key_thumbprint: self.signing_key.host_key_thumbprint().to_owned(),
            enabled: cfg.enabled,
            linked: cfg.environment_credential.is_some() && cfg.cloud_mint_public_key.is_some(),
            tunnel_connected,
            tunnel_generation,
            relay_url: cfg.relay_url.clone(),
            cloud_user_id: cfg.cloud_user_id.clone(),
            linked_email: cfg.linked_email.clone(),
            endpoint: cfg.endpoint.clone(),
            tunnel_endpoint: cfg.endpoint,
            label: effective_label,
            config: KivioLinkHostConfigView {
                enabled: cfg.enabled,
                user_disabled: cfg.user_disabled,
                relay_url: cfg.relay_url,
                require_connect_device_approval: req_approval,
                hold_webhooks_while_offline: cfg.hold_webhooks_while_offline,
                notifications_enabled: cfg.notifications_enabled,
                custom_label,
            },
            require_connect_device_approval: req_approval,
            hold_webhooks_while_offline: cfg.hold_webhooks_while_offline,
            notifications_enabled: cfg.notifications_enabled,
            pending_host_request: cfg.pending_host_request,
            approved_devices: self.auth_store.approved_devices(),
            pending_devices: pending_approvals.clone(),
            pending_device_approvals: pending_approvals,
            last_error,
        }
    }

    pub async fn generate_link_proof(
        &self,
        relay_issuer: &str,
        challenge: Option<&str>,
        nonce: Option<&str>,
    ) -> Result<String, String> {
        let configured = self.configured_label();
        self.generate_link_proof_with_label(relay_issuer, challenge, nonce, configured.as_deref())
            .await
    }

    async fn generate_link_proof_with_label(
        &self,
        relay_issuer: &str,
        challenge: Option<&str>,
        nonce: Option<&str>,
        custom_label: Option<&str>,
    ) -> Result<String, String> {
        let bound = self.runtime.lock().local_bound_addr;
        let mut descriptor = self.descriptor_service.descriptor(bound).await;
        descriptor.label = custom_label
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| self.descriptor_service.default_label().to_owned());
        let now = Utc::now().timestamp();
        let env_id = descriptor.environment_id.clone();
        let nonce_val = nonce
            .map(str::to_owned)
            .unwrap_or_else(|| Uuid::new_v4().to_string());
        let mut claims = json!({
            "iss": env_issuer(&env_id),
            "aud": normalize_relay_issuer(relay_issuer),
            "sub": env_id,
            "jti": Uuid::new_v4().to_string(),
            "iat": now,
            "exp": now + 300,
            "environmentId": descriptor.environment_id,
            "environmentPublicKey": self.signing_key.public_key_pem(),
            "descriptor": descriptor,
            "nonce": nonce_val,
            "scopes": ["environment:link"],
        });
        if let Some(ch) = challenge {
            claims["challenge"] = Value::String(ch.to_owned());
        }
        self.signing_key.sign_jwt(LINK_PROOF_TYP, &claims)
    }

    pub async fn handle_cloud_health(
        &self,
        body: CloudSignedProofBody,
    ) -> Result<Value, (u16, String)> {
        let (pub_key, relay_issuer, bound_cloud_user_id) = {
            let cfg = self.config.lock();
            if !cfg.enabled {
                return Err((403, "Kivio Link is disabled on this host".into()));
            }
            let Some(pk) = cfg.cloud_mint_public_key.clone() else {
                return Err((401, "Environment is not linked to Kivio Link".into()));
            };
            let iss = cfg
                .relay_issuer
                .clone()
                .unwrap_or_else(|| normalize_relay_issuer(&cfg.relay_url));
            (pk, iss, cfg.cloud_user_id.clone())
        };

        let env_id = self.descriptor_service.environment_id().to_owned();
        let now_sec = Utc::now().timestamp();
        let now_ms = Utc::now().timestamp_millis();
        let (claims, jti): (RelayHealthRequestClaims, String) = verify_relay_ed25519_jwt(
            &body.proof,
            &pub_key,
            HEALTH_REQUEST_TYP,
            Some(&relay_issuer),
            Some(&env_issuer(&env_id)),
            now_sec,
            300,
        )
        .map_err(|e| (401, e.message))?;

        if claims.environment_id != env_id {
            return Err((
                401,
                "Environment ID mismatch in cloud health request".into(),
            ));
        }
        if let Some(expected_uid) = bound_cloud_user_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let token_sub = claims
                .sub
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if token_sub != Some(expected_uid) {
                return Err((403, "Cloud account mismatch in cloud health request".into()));
            }
        }
        if !self
            .auth_store
            .consume_cloud_replay_guard("health", &claims.nonce, &jti, now_ms)
        {
            return Err((
                409,
                "Cloud health request nonce/jti already consumed".into(),
            ));
        }

        let bound = self.runtime.lock().local_bound_addr;
        let descriptor = self.descriptor_service.descriptor(bound).await;
        let checked_at = Utc::now().to_rfc3339();
        let resp_claims = json!({
            "iss": env_issuer(&env_id),
            "aud": relay_issuer,
            "sub": env_id,
            "jti": Uuid::new_v4().to_string(),
            "iat": now_sec,
            "exp": now_sec + 120,
            "environmentId": env_id,
            "requestNonce": claims.nonce,
            "status": "online",
            "descriptor": descriptor,
            "checkedAt": checked_at,
        });
        let proof = self
            .signing_key
            .sign_jwt(HEALTH_RESPONSE_TYP, &resp_claims)
            .map_err(|e| (500, e))?;

        Ok(json!({
            "environmentId": env_id,
            "status": "online",
            "descriptor": descriptor,
            "checkedAt": checked_at,
            "proof": proof,
        }))
    }

    pub async fn handle_cloud_mint(
        &self,
        body: CloudSignedProofBody,
    ) -> Result<Value, (u16, String)> {
        let (pub_key, relay_issuer, bound_cloud_user_id) = {
            let cfg = self.config.lock();
            if !cfg.enabled {
                return Err((403, "Kivio Link is disabled on this host".into()));
            }
            let Some(pk) = cfg.cloud_mint_public_key.clone() else {
                return Err((401, "Environment is not linked to Kivio Link".into()));
            };
            let iss = cfg
                .relay_issuer
                .clone()
                .unwrap_or_else(|| normalize_relay_issuer(&cfg.relay_url));
            (pk, iss, cfg.cloud_user_id.clone())
        };

        let env_id = self.descriptor_service.environment_id().to_owned();
        let now = Utc::now();
        let now_sec = now.timestamp();
        let now_ms = now.timestamp_millis();

        let (claims, jti): (RelayMintRequestClaims, String) = verify_relay_ed25519_jwt(
            &body.proof,
            &pub_key,
            MINT_REQUEST_TYP,
            Some(&relay_issuer),
            Some(&env_issuer(&env_id)),
            now_sec,
            300,
        )
        .map_err(|e| (401, e.message))?;

        if claims.environment_id != env_id {
            return Err((401, "Environment ID mismatch in cloud mint request".into()));
        }
        if let Some(expected_uid) = bound_cloud_user_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let token_sub = claims
                .sub
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if token_sub != Some(expected_uid) {
                return Err((403, "Cloud account mismatch in cloud mint request".into()));
            }
        }
        let client_thumbprint = claims
            .client_proof_key_thumbprint
            .or_else(|| {
                claims
                    .cnf
                    .as_ref()
                    .and_then(|c| c.get("jkt"))
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| {
                (
                    400,
                    "Missing clientProofKeyThumbprint in mint request".into(),
                )
            })?;

        if !self
            .auth_store
            .consume_cloud_replay_guard("mint", &claims.nonce, &jti, now_ms)
        {
            return Err((409, "Cloud mint request nonce/jti already consumed".into()));
        }

        let (credential, expires_at_ms) = self
            .auth_store
            .issue_cloud_connect_credential(&client_thumbprint, now);
        let expires_at_iso = chrono::DateTime::from_timestamp_millis(expires_at_ms)
            .unwrap_or(now)
            .to_rfc3339();

        let resp_claims = json!({
            "iss": env_issuer(&env_id),
            "aud": relay_issuer,
            "sub": env_id,
            "jti": Uuid::new_v4().to_string(),
            "iat": now_sec,
            "exp": now_sec + 120,
            "environmentId": env_id,
            "clientProofKeyThumbprint": client_thumbprint,
            "requestNonce": claims.nonce,
            "credential": credential,
            "expiresAt": expires_at_iso,
        });
        let proof = self
            .signing_key
            .sign_jwt(MINT_RESPONSE_TYP, &resp_claims)
            .map_err(|e| (500, e))?;

        Ok(json!({
            "credential": credential,
            "expiresAt": expires_at_iso,
            "expiresAtMs": expires_at_ms,
            "proof": proof,
        }))
    }

    pub async fn update_host_config(
        self: &Arc<Self>,
        input: KivioLinkHostUpdateInput,
    ) -> Result<KivioLinkHostSnapshot, String> {
        let _update_guard = self.update_lock.lock().await;
        if let Some(req_approval) = input.require_connect_device_approval {
            self.auth_store
                .set_require_connect_device_approval(req_approval)?;
        }

        if input.unlink == Some(true) {
            let prev = self.config.lock().clone();
            if let Some(expected) = input
                .expected_cloud_user_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let actual = prev
                    .cloud_user_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let is_linked =
                    prev.environment_credential.is_some() && prev.cloud_mint_public_key.is_some();
                if actual.is_some_and(|uid| uid != expected)
                    || (!is_linked && actual != Some(expected))
                {
                    return Ok(self.snapshot());
                }
            }
            let env_id = self.descriptor_service.environment_id();
            if let Ok(client) = build_relay_http_client(&prev.relay_url, Duration::from_secs(10)) {
                let delete_url = format!(
                    "{}/api/v1/environments/{}",
                    prev.relay_url.trim_end_matches('/'),
                    env_id
                );
                let mut unlinked_remote = false;
                if let Some(token) = input
                    .cloud_token
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    if let Ok(resp) = client.delete(&delete_url).bearer_auth(token).send().await {
                        if resp.status().is_success() || resp.status().as_u16() == 404 {
                            unlinked_remote = true;
                        }
                    }
                }
                if !unlinked_remote {
                    if let Some(env_cred) = prev
                        .environment_credential
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        let _ = client
                            .delete(&delete_url)
                            .bearer_auth(env_cred)
                            .send()
                            .await;
                    }
                }
            }
            self.revoke_cloud_sessions("environment_unlinked");
            let next = StoredCloudLinkConfig {
                enabled: false,
                user_disabled: false,
                relay_url: prev.relay_url,
                label: prev.label,
                ..Default::default()
            };
            self.save_config(next)?;
            self.runtime.lock().last_error = None;
            self.bump_reconcile();
            self.notify_snapshot_changed();
            return Ok(self.snapshot());
        }

        let prev = self.config.lock().clone();
        let mut cfg = prev.clone();
        if let Some(relay_url) = input
            .relay_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            cfg.relay_url = normalize_relay_issuer(relay_url);
        }
        let label_cleared = input.label.as_ref().is_some_and(|s| s.trim().is_empty());
        if let Some(ref label) = input.label {
            let trimmed = label.trim();
            cfg.label = (!trimmed.is_empty()).then(|| trimmed.to_owned());
        }
        if let Some(hold) = input.hold_webhooks_while_offline {
            cfg.hold_webhooks_while_offline = hold;
        }
        if let Some(notif) = input.notifications_enabled {
            cfg.notifications_enabled = notif;
        }
        if let Some(enabled) = input.enabled {
            cfg.enabled = enabled;
            cfg.user_disabled = !enabled;
            if enabled {
                self.runtime.lock().last_error = None;
            }
        }

        let prefs_dirty = input.label.is_some()
            || input.hold_webhooks_while_offline.is_some()
            || input.notifications_enabled.is_some();

        let mut post_prefs_target: Option<(String, String, Option<String>, bool, bool)> = None;

        // Direct link with user's Kivio Link account token!
        if let Some(cloud_token) = input
            .cloud_token
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let linked = self
                .perform_direct_link(
                    &cfg.relay_url,
                    cloud_token,
                    input.cloud_email.as_deref(),
                    &cfg,
                )
                .await?;
            let account_changed = linked
                .cloud_user_id
                .as_deref()
                .is_some_and(|new_uid| prev.cloud_user_id.as_deref() != Some(new_uid));
            if account_changed {
                self.revoke_cloud_sessions("account_switched");
            }
            cfg = linked;
            let next_enabled = input.enabled.unwrap_or(true);
            cfg.enabled = next_enabled;
            cfg.user_disabled = !next_enabled;
            self.runtime.lock().last_error = None;
        } else if let Some(email) = input
            .for_email
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let pending = self
                .create_unattended_host_request(&cfg.relay_url, email, cfg.label.as_deref())
                .await?;
            if cfg.environment_credential.is_some() || cfg.cloud_mint_public_key.is_some() {
                self.revoke_cloud_sessions("environment_unlinked");
                cfg.environment_credential = None;
                cfg.endpoint = None;
                cfg.tunnel_connect_url = None;
                cfg.relay_issuer = None;
                cfg.cloud_user_id = None;
                cfg.linked_email = None;
                cfg.cloud_mint_public_key = None;
            }
            cfg.pending_host_request = Some(pending);
            let next_enabled = input.enabled.unwrap_or(true);
            cfg.enabled = next_enabled;
            cfg.user_disabled = !next_enabled;
            self.runtime.lock().last_error = None;
        } else if prefs_dirty {
            if let Some(cred) = cfg.environment_credential.clone() {
                let pref_label: Option<String> = if cfg.label.is_some() {
                    cfg.label.clone()
                } else if label_cleared {
                    Some(self.descriptor_service.default_label().to_owned())
                } else {
                    None
                };
                post_prefs_target = Some((
                    cfg.relay_url.clone(),
                    cred,
                    pref_label,
                    cfg.hold_webhooks_while_offline,
                    cfg.notifications_enabled,
                ));
            }
        }

        let tunnel_affecting_changed = cfg.enabled != prev.enabled
            || cfg.relay_url != prev.relay_url
            || cfg.environment_credential != prev.environment_credential
            || cfg.tunnel_connect_url != prev.tunnel_connect_url
            || cfg.pending_host_request != prev.pending_host_request;

        // Persist cloud_link.json BEFORE syncing `/preferences` so concurrent `/api/v1/descriptor`
        // or `/api/v1/cloud/health` probes during the HTTP RTT immediately observe the new label/prefs.
        self.save_config(cfg)?;
        if tunnel_affecting_changed {
            self.bump_reconcile();
        }
        self.notify_snapshot_changed();

        if let Some((relay_url, cred, pref_label, hold_webhooks, notifications)) = post_prefs_target
        {
            let env_id = self.descriptor_service.environment_id();
            if let Ok(client) = build_relay_http_client(&relay_url, Duration::from_secs(10)) {
                let base = normalize_relay_issuer(&relay_url);
                let _ = client
                    .post(format!("{base}/api/v1/environments/{env_id}/preferences"))
                    .bearer_auth(cred)
                    .json(&json!({
                        "label": pref_label,
                        "holdWebhooksWhileOffline": hold_webhooks,
                        "notificationsEnabled": notifications,
                    }))
                    .send()
                    .await;
            }
        }

        Ok(self.snapshot())
    }

    async fn perform_direct_link(
        &self,
        relay_url: &str,
        cloud_token: &str,
        cloud_email_fallback: Option<&str>,
        base_cfg: &StoredCloudLinkConfig,
    ) -> Result<StoredCloudLinkConfig, String> {
        let client = build_relay_http_client(relay_url, Duration::from_secs(15))?;
        let base = normalize_relay_issuer(relay_url);

        // Fetch `/api/v1/health` to discover `relayIssuer` and `cloudMintPublicKey`
        let health_resp = client
            .get(format!("{base}/api/v1/health"))
            .send()
            .await
            .map_err(|e| format!("reach Kivio Link relay {base}: {e}"))?;
        if !health_resp.status().is_success() {
            return Err(format!(
                "Kivio Link relay health returned HTTP {}",
                health_resp.status()
            ));
        }
        let health_json: Value = health_resp
            .json()
            .await
            .map_err(|e| format!("parse Kivio Link health: {e}"))?;
        let relay_issuer = health_json
            .get("relayIssuer")
            .and_then(Value::as_str)
            .unwrap_or(&base)
            .to_owned();
        let health_mint_pk = health_json
            .get("cloudMintPublicKey")
            .and_then(Value::as_str)
            .map(str::to_owned);

        // Best-effort fetch `/api/v1/auth/me` to populate `linked_email` (non-fatal if offline/404).
        let fetched_email = match client
            .get(format!("{base}/api/v1/auth/me"))
            .bearer_auth(cloud_token)
            .send()
            .await
        {
            Ok(resp) if resp.status().is_success() => {
                resp.json::<Value>().await.ok().and_then(|v| {
                    v.get("user")
                        .and_then(|u| u.get("email"))
                        .or_else(|| v.get("email"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                })
            }
            _ => None,
        };
        let resolved_email = fetched_email.or_else(|| {
            cloud_email_fallback
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        });

        let fetch_challenge = |client: &reqwest::Client, base: &str, token: &str| {
            let client = client.clone();
            let url = format!("{base}/api/v1/environments/link-challenge");
            let token = token.to_owned();
            async move {
                match client
                    .post(url)
                    .bearer_auth(token)
                    .json(&json!({}))
                    .send()
                    .await
                {
                    Ok(resp) if resp.status().is_success() => {
                        resp.json::<Value>().await.ok().and_then(|v| {
                            v.get("challenge")
                                .and_then(Value::as_str)
                                .map(str::to_owned)
                        })
                    }
                    _ => None,
                }
            }
        };

        let challenge = fetch_challenge(&client, &base, cloud_token).await;
        let proof = self
            .generate_link_proof_with_label(
                &relay_issuer,
                challenge.as_deref(),
                None,
                base_cfg.label.as_deref(),
            )
            .await?;

        let mut link_resp = client
            .post(format!("{base}/api/v1/environments/link"))
            .bearer_auth(cloud_token)
            .json(&json!({
                "proof": proof,
                "label": base_cfg.label,
                "managedTunnelsEnabled": true,
                "notificationsEnabled": base_cfg.notifications_enabled,
                "holdWebhooksWhileOffline": base_cfg.hold_webhooks_while_offline,
            }))
            .send()
            .await
            .map_err(|e| format!("link environment with Kivio Link: {e}"))?;

        // Backward-compatibility fallback for relays returning 409 account_mismatch:
        // self-unlink with the host's previous environment credential on the same relay and retry once!
        if link_resp.status().as_u16() == 409 {
            let same_relay = normalize_relay_issuer(&base_cfg.relay_url) == base;
            if let (true, Some(old_cred)) = (
                same_relay,
                base_cfg
                    .environment_credential
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty()),
            ) {
                let env_id = self.descriptor_service.environment_id();
                let unlinked = match client
                    .delete(format!("{base}/api/v1/environments/{env_id}"))
                    .bearer_auth(old_cred)
                    .send()
                    .await
                {
                    Ok(resp) => resp.status().is_success() || resp.status().as_u16() == 404,
                    Err(_) => false,
                };
                if unlinked {
                    let retry_challenge = fetch_challenge(&client, &base, cloud_token).await;
                    let retry_proof = self
                        .generate_link_proof_with_label(
                            &relay_issuer,
                            retry_challenge.as_deref(),
                            None,
                            base_cfg.label.as_deref(),
                        )
                        .await?;
                    link_resp = client
                        .post(format!("{base}/api/v1/environments/link"))
                        .bearer_auth(cloud_token)
                        .json(&json!({
                            "proof": retry_proof,
                            "label": base_cfg.label,
                            "managedTunnelsEnabled": true,
                            "notificationsEnabled": base_cfg.notifications_enabled,
                            "holdWebhooksWhileOffline": base_cfg.hold_webhooks_while_offline,
                        }))
                        .send()
                        .await
                        .map_err(|e| format!("retry link environment with Kivio Link: {e}"))?;
                }
            }
        }

        if !link_resp.status().is_success() {
            let status = link_resp.status();
            let text = link_resp.text().await.unwrap_or_default();
            return Err(format!(
                "Kivio Link /environments/link failed ({status}): {text}"
            ));
        }
        let body: Value = link_resp
            .json()
            .await
            .map_err(|e| format!("parse link response: {e}"))?;

        Ok(apply_link_response(
            base_cfg,
            &base,
            &relay_issuer,
            health_mint_pk,
            resolved_email,
            &body,
        ))
    }

    async fn create_unattended_host_request(
        &self,
        relay_url: &str,
        email: &str,
        custom_label: Option<&str>,
    ) -> Result<PendingHostRequestInfo, String> {
        let client = build_relay_http_client(relay_url, Duration::from_secs(15))?;
        let base = normalize_relay_issuer(relay_url);
        let bound = self.runtime.lock().local_bound_addr;
        let mut descriptor = self.descriptor_service.descriptor(bound).await;
        descriptor.label = custom_label
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| self.descriptor_service.default_label().to_owned());
        let env_id = descriptor.environment_id.clone();
        let now = Utc::now().timestamp();
        let address_digest = host_request_email_digest(email);

        let claims = json!({
            "iss": env_issuer(&env_id),
            "aud": base,
            "sub": env_id,
            "jti": Uuid::new_v4().to_string(),
            "iat": now,
            "exp": now + 300,
            "action": "create",
            "environmentId": env_id,
            "environmentPublicKey": self.signing_key.public_key_pem(),
            "address": email.trim(),
            "addressDigest": address_digest,
            "email": email.trim(),
            "managedTunnelsEnabled": true,
            "reported": {
                "hostName": descriptor.label,
                "platform": descriptor.platform.os,
                "arch": descriptor.platform.arch,
                "version": descriptor.server_version,
            }
        });
        let proof = self.signing_key.sign_jwt(HOST_REQUEST_TYP, &claims)?;
        let resp = client
            .post(format!("{base}/api/v1/host-requests"))
            .json(&json!({ "proof": proof }))
            .send()
            .await
            .map_err(|e| format!("submit host request: {e}"))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(format!(
                "Kivio Link host-requests failed ({status}): {text}"
            ));
        }
        let body: Value = resp
            .json()
            .await
            .map_err(|e| format!("parse host-request response: {e}"))?;
        let request_id = body
            .get("requestId")
            .or_else(|| body.get("id"))
            .and_then(Value::as_str)
            .ok_or_else(|| "missing requestId in host-requests response".to_owned())?
            .to_owned();
        let verification_code = body
            .get("verificationCode")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| {
                host_request_verification_code(&request_id, self.signing_key.host_key_thumbprint())
            });
        let expires_at = body
            .get("expiresAt")
            .and_then(|v| {
                v.as_i64().or_else(|| {
                    v.as_str()
                        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
                        .map(|dt| dt.timestamp_millis())
                })
            })
            .unwrap_or_else(|| Utc::now().timestamp_millis() + 7 * 86_400_000);

        Ok(PendingHostRequestInfo {
            request_id,
            email: email.trim().to_owned(),
            verification_code,
            expires_at,
            relay_url: base,
        })
    }

    fn mobile_push_http_client(&self, local: bool) -> Option<reqwest::Client> {
        let slot = if local {
            &self.mobile_push_local_client
        } else {
            &self.mobile_push_remote_client
        };
        let mut guard = slot.lock();
        if let Some(client) = guard.as_ref() {
            return Some(client.clone());
        }
        let builder = if local {
            reqwest::Client::builder().no_proxy()
        } else {
            crate::network::http_client_builder()
        }
        .timeout(Duration::from_secs(12))
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never());
        let client = builder.build().ok()?;
        *guard = Some(client.clone());
        Some(client)
    }

    /// Issue only a short-lived proof for an existing durable inbox delivery.
    /// The phone never chooses the network destination.
    pub(crate) fn mobile_notification(
        &self,
        route: &str,
        owner: &str,
        notice: &str,
        kind: &str,
        ttl: i64,
        ciphertext: &[u8],
    ) -> Option<reqwest::RequestBuilder> {
        use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
        let cfg = self.config.lock().clone();
        if !cfg.enabled || !cfg.notifications_enabled || !(1..=300).contains(&ttl) {
            return None;
        }
        let environment = self.descriptor_service.environment_id();
        let now = Utc::now().timestamp();
        let claims = json!({
            "iss": env_issuer(environment), "aud": cfg.relay_issuer?, "sub": environment,
            "iat": now, "exp": now + ttl.min(90), "jti": Uuid::new_v4().to_string(),
            "environmentId": environment, "route": route, "device": owner, "notice": notice,
            "kind": kind, "ttl": ttl, "ciphertext": URL_SAFE_NO_PAD.encode(ciphertext),
        });
        let proof = self
            .signing_key
            .sign_jwt("kivio-mobile-push+jwt", &claims)
            .ok()?;
        let target = reqwest::Url::parse(&format!(
            "{}/api/v1/mobile-push/publish",
            cfg.relay_url.trim_end_matches('/')
        ))
        .ok()?;
        let local =
            target.scheme() == "http" && matches!(target.host_str(), Some("127.0.0.1" | "[::1]"));
        if !local && target.scheme() != "https" {
            return None;
        }
        Some(
            self.mobile_push_http_client(local)?
                .post(target)
                .bearer_auth(cfg.environment_credential?)
                .json(&json!({"proof":proof})),
        )
    }

    /// Publishes a strictly redacted `AgentAwareness` status update (`running` / `waiting_for_approval` /
    /// `waiting_for_input` / `completed` / `failed` / `null`) signed with `ACTIVITY_PUBLISH_TYP`.
    /// Zero prompts, code, tool parameters, or raw error messages ever leave the host!
    pub fn observe_protocol_for_awareness(
        &self,
        event: &kivio_host_core::chat_protocol::ChatProtocolEvent,
    ) {
        self.observe_protocol_for_awareness_with_summary(event, None);
    }

    pub fn observe_protocol_for_awareness_with_summary(
        &self,
        event: &kivio_host_core::chat_protocol::ChatProtocolEvent,
        summary: Option<kivio_host_core::chat_protocol::ChatConversationRunSummary>,
    ) {
        let conv_id = match event {
            kivio_host_core::chat_protocol::ChatProtocolEvent::Run(env) => {
                env.conversation_id.as_str()
            }
            kivio_host_core::chat_protocol::ChatProtocolEvent::Conversation(env) => {
                env.conversation_id.as_str()
            }
        };
        if kivio_host_core::shell::is_bot_group_seat_conversation_id(conv_id) {
            return;
        }
        let cfg = self.config.lock().clone();
        if !cfg.enabled || !cfg.notifications_enabled {
            return;
        }
        let (Some(cred), Some(relay_issuer)) = (
            cfg.environment_credential.clone(),
            cfg.relay_issuer
                .clone()
                .or_else(|| Some(normalize_relay_issuer(&cfg.relay_url))),
        ) else {
            return;
        };

        let env_id = self.descriptor_service.environment_id().to_owned();
        let host_label = cfg
            .label
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| self.descriptor_service.default_label().to_owned());
        let (thread_id, state_val): (String, Option<Value>) = match event {
            kivio_host_core::chat_protocol::ChatProtocolEvent::Run(env) => {
                use kivio_host_core::chat_protocol::ChatRunEvent;
                let summary_phase = summary.and_then(|s| {
                    s.is_running.then(|| match s.wait_kind {
                        Some("approval" | "consent") => {
                            ("waiting_for_approval", "Waiting for approval", None)
                        }
                        Some("input") => ("waiting_for_input", "Waiting for input", None),
                        _ => ("running", "Agent running", None),
                    })
                });
                let phase_headline_detail: Option<(&str, &str, Option<&str>)> = match &env.event {
                    ChatRunEvent::RunStarted { .. } => {
                        Some(summary_phase.unwrap_or(("running", "Agent running", None)))
                    }
                    ChatRunEvent::ToolApprovalRequested { .. }
                    | ChatRunEvent::SessionConsentRequested => Some(summary_phase.unwrap_or((
                        "waiting_for_approval",
                        "Waiting for approval",
                        None,
                    ))),
                    ChatRunEvent::UserPromptRequested { .. } => Some(summary_phase.unwrap_or((
                        "waiting_for_input",
                        "Waiting for input",
                        None,
                    ))),
                    ChatRunEvent::ToolApprovalWithdrawn { .. }
                    | ChatRunEvent::SessionConsentResolved
                    | ChatRunEvent::UserPromptResolved { .. } => {
                        Some(summary_phase.unwrap_or(("running", "Agent running", None)))
                    }
                    ChatRunEvent::RunCompleted { .. } => {
                        Some(summary_phase.unwrap_or(("completed", "Turn completed", None)))
                    }
                    ChatRunEvent::RunFailed { .. } => Some(summary_phase.unwrap_or((
                        "failed",
                        "Turn failed",
                        Some("The agent run failed."),
                    ))),
                    ChatRunEvent::RunCancelled { .. } => summary_phase,
                    _ => return,
                };
                let tid = env.conversation_id.clone();
                let st = phase_headline_detail.map(|(phase, headline, detail)| {
                    let mut obj = json!({
                        "environmentId": env_id,
                        "threadId": tid,
                        "projectTitle": host_label,
                        "threadTitle": "Active Session",
                        "phase": phase,
                        "headline": headline,
                        "modelTitle": "Kivio Agent",
                        "updatedAt": Utc::now().to_rfc3339(),
                    });
                    if let (Some(detail_text), Some(map)) = (detail, obj.as_object_mut()) {
                        map.insert("detail".into(), Value::String(detail_text.to_owned()));
                    }
                    obj
                });
                (tid, st)
            }
            _ => return,
        };

        let now_sec = Utc::now().timestamp();
        let claims = json!({
            "iss": env_issuer(&env_id),
            "aud": relay_issuer,
            "sub": env_id,
            "jti": Uuid::new_v4().to_string(),
            "iat": now_sec,
            "exp": now_sec + 120,
            "environmentId": env_id,
            "threadId": thread_id,
            "state": state_val,
        });
        let Ok(proof) = self.signing_key.sign_jwt(ACTIVITY_PUBLISH_TYP, &claims) else {
            return;
        };
        let relay_url_for_task = cfg.relay_url.clone();
        let url = format!(
            "{}/api/v1/activity/publish",
            cfg.relay_url.trim_end_matches('/')
        );
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                if let Ok(client) =
                    build_relay_http_client(&relay_url_for_task, Duration::from_secs(8))
                {
                    let _ = client
                        .post(url)
                        .bearer_auth(cred)
                        .json(&json!({
                            "environmentId": env_id,
                            "threadId": thread_id,
                            "state": state_val,
                            "proof": proof,
                        }))
                        .send()
                        .await;
                }
            });
        }
    }

    fn save_config(&self, cfg: StoredCloudLinkConfig) -> Result<(), String> {
        let path = kivio_link_dir(&self.app_data_dir).join(CLOUD_LINK_CONFIG_FILE);
        write_private_json(&path, &cfg, "cloud_link")?;
        *self.config.lock() = cfg;
        Ok(())
    }

    fn bump_reconcile(&self) {
        let next = *self.reconcile_tx.borrow() + 1;
        let _ = self.reconcile_tx.send(next);
    }

    async fn run_background_loop(self: Arc<Self>) {
        let cancel = {
            let rt = self.runtime.lock();
            match rt.worker_cancel.clone() {
                Some(c) => c,
                None => return,
            }
        };
        let mut rx = self.reconcile_tx.subscribe();
        let mut retry = TunnelRetry::default();

        loop {
            if cancel.is_cancelled() {
                break;
            }
            let cfg = self.config.lock().clone();
            if !cfg.enabled {
                let was_connected = {
                    let mut rt = self.runtime.lock();
                    let prev = rt.tunnel_connected;
                    rt.tunnel_connected = false;
                    prev
                };
                if was_connected {
                    self.notify_snapshot_changed();
                }
                tokio::select! {
                    _ = cancel.cancelled() => break,
                    _ = rx.changed() => {
                        retry = TunnelRetry::default();
                        continue;
                    }
                }
            }

            // 1. If waiting on `--for <email>` host request approval, poll and claim!
            if cfg.environment_credential.is_none() {
                if let Some(pending) = &cfg.pending_host_request {
                    match self.poll_and_claim_host_request(pending).await {
                        Ok(Some((base, claim_body))) => {
                            let saved = {
                                let _guard = self.update_lock.lock().await;
                                let latest = self.config.lock().clone();
                                if latest.environment_credential.is_none()
                                    && latest
                                        .pending_host_request
                                        .as_ref()
                                        .map(|p| p.request_id.as_str())
                                        == Some(pending.request_id.as_str())
                                {
                                    let mut linked_cfg = apply_link_response(
                                        &latest,
                                        &base,
                                        &base,
                                        None,
                                        Some(pending.email.clone()),
                                        &claim_body,
                                    );
                                    linked_cfg.enabled = latest.enabled;
                                    linked_cfg.user_disabled = latest.user_disabled;
                                    linked_cfg.pending_host_request = None;
                                    let account_changed = linked_cfg
                                        .cloud_user_id
                                        .as_deref()
                                        .is_some_and(|new_uid| {
                                            latest.cloud_user_id.as_deref() != Some(new_uid)
                                        });
                                    if account_changed {
                                        self.revoke_cloud_sessions("account_switched");
                                    }
                                    let _ = self.save_config(linked_cfg);
                                    self.runtime.lock().last_error = None;
                                    true
                                } else {
                                    false
                                }
                            };
                            if saved {
                                self.notify_snapshot_changed();
                            }
                            retry = TunnelRetry::default();
                            continue;
                        }
                        Ok(None) => {}
                        Err(err) => {
                            self.runtime.lock().last_error = Some(err);
                            self.notify_snapshot_changed();
                        }
                    }
                    tokio::select! {
                        _ = cancel.cancelled() => break,
                        _ = rx.changed() => continue,
                        _ = tokio::time::sleep(Duration::from_secs(4)) => continue,
                    }
                } else {
                    tokio::select! {
                        _ = cancel.cancelled() => break,
                        _ = rx.changed() => continue,
                    }
                }
            }

            // A config change or shutdown interrupts the entire attempt, including
            // DNS, the handshake and blocked writes. Dropping the session also
            // releases per-stream response windows.
            let result = tokio::select! {
                biased;
                _ = cancel.cancelled() => break,
                _ = rx.changed() => Ok(()),
                result = self.run_single_tunnel_session(&cfg, &mut retry) => result,
            };
            match result {
                Ok(()) => {
                    {
                        let mut rt = self.runtime.lock();
                        rt.tunnel_connected = false;
                        rt.tunnel_generation = None;
                        rt.last_error = None;
                    }
                    self.notify_snapshot_changed();
                    retry = TunnelRetry::default();
                    continue;
                }
                Err(TunnelSessionError::AuthRejected(_status, _detail)) => {
                    // The relay explicitly rejected this environment_credential (401 invalid_bearer).
                    // Serialize under `update_lock`, clear the stale binding only if it hasn't been
                    // replaced concurrently, revoke cloud-connect sessions, and disable auto-relink.
                    let disabled_host = {
                        let _guard = self.update_lock.lock().await;
                        let mut current = self.config.lock().clone();
                        if current.environment_credential == cfg.environment_credential {
                            self.revoke_cloud_sessions("environment_unlinked");
                            current.enabled = false;
                            current.user_disabled = true;
                            current.environment_credential = None;
                            current.endpoint = None;
                            current.tunnel_connect_url = None;
                            current.relay_issuer = None;
                            current.pending_host_request = None;
                            current.cloud_user_id = None;
                            current.linked_email = None;
                            current.cloud_mint_public_key = None;
                            let _ = self.save_config(current);
                            let mut rt = self.runtime.lock();
                            rt.tunnel_connected = false;
                            rt.tunnel_generation = None;
                            rt.last_error = Some("environment_unlinked".into());
                            true
                        } else {
                            let mut rt = self.runtime.lock();
                            rt.tunnel_connected = false;
                            rt.tunnel_generation = None;
                            false
                        }
                    };
                    self.notify_snapshot_changed();
                    if disabled_host {
                        self.stop_idle_listener_if_needed();
                    }
                    retry = TunnelRetry::default();
                    continue;
                }
                Err(TunnelSessionError::Transient(err)) => {
                    {
                        let mut rt = self.runtime.lock();
                        rt.tunnel_connected = false;
                        rt.tunnel_generation = None;
                        rt.last_error = Some(err);
                    }
                    self.notify_snapshot_changed();
                    tokio::select! {
                        _ = cancel.cancelled() => break,
                        _ = rx.changed() => retry = TunnelRetry::default(),
                        _ = tokio::time::sleep(retry.next_delay()) => {}
                    }
                }
            }
        }
        self.runtime.lock().tunnel_connected = false;
        self.notify_snapshot_changed();
    }

    async fn poll_and_claim_host_request(
        &self,
        pending: &PendingHostRequestInfo,
    ) -> Result<Option<(String, Value)>, String> {
        let client = build_relay_http_client(&pending.relay_url, Duration::from_secs(10))?;
        let base = normalize_relay_issuer(&pending.relay_url);
        let env_id = self.descriptor_service.environment_id().to_owned();
        let now = Utc::now().timestamp();
        let poll_proof = self.signing_key.sign_jwt(
            HOST_REQUEST_TYP,
            &json!({
                "iss": env_issuer(&env_id),
                "aud": base,
                "sub": env_id,
                "jti": Uuid::new_v4().to_string(),
                "iat": now,
                "exp": now + 120,
                "action": "poll",
                "requestId": pending.request_id,
                "environmentId": env_id,
            }),
        )?;
        let resp = client
            .get(format!(
                "{base}/api/v1/host-requests/{}",
                pending.request_id
            ))
            .header("X-Kivio-Host-Proof", &poll_proof)
            .send()
            .await
            .map_err(|e| format!("poll host request: {e}"))?;
        if !resp.status().is_success() {
            return Ok(None);
        }
        let body: Value = resp.json().await.map_err(|e| e.to_string())?;
        let Some(challenge) = body
            .get("challenge")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            return Ok(None);
        };

        let link_proof = self
            .generate_link_proof(&base, Some(challenge), None)
            .await?;
        let claim_resp = client
            .post(format!(
                "{base}/api/v1/host-requests/{}/link",
                pending.request_id
            ))
            .json(&json!({ "proof": link_proof }))
            .send()
            .await
            .map_err(|e| format!("claim approved host request: {e}"))?;
        if !claim_resp.status().is_success() {
            return Err(format!(
                "claim host request returned HTTP {}",
                claim_resp.status()
            ));
        }
        let claim_body: Value = claim_resp.json().await.map_err(|e| e.to_string())?;
        Ok(Some((base, claim_body)))
    }

    async fn run_single_tunnel_session(
        &self,
        cfg: &StoredCloudLinkConfig,
        retry: &mut TunnelRetry,
    ) -> Result<(), TunnelSessionError> {
        let Some(cred) = cfg.environment_credential.as_deref() else {
            return Ok(());
        };
        let ws_url = cfg
            .tunnel_connect_url
            .clone()
            .unwrap_or_else(|| derive_ws_url(&cfg.relay_url, "/api/v1/tunnel/connect"));
        let env_id = self.descriptor_service.environment_id().to_owned();
        let relay_issuer = cfg
            .relay_issuer
            .clone()
            .unwrap_or_else(|| normalize_relay_issuer(&cfg.relay_url));
        let update_restart = consume_update_restart_marker(&self.app_data_dir);
        let now_sec = Utc::now().timestamp();
        let tunnel_proof = self.signing_key.sign_jwt(
            TUNNEL_AUTH_TYP,
            &json!({
                "iss": env_issuer(&env_id),
                "aud": relay_issuer,
                "sub": env_id,
                "jti": Uuid::new_v4().to_string(),
                "iat": now_sec,
                "exp": now_sec + 120,
                "environmentId": env_id,
                "updateRestart": update_restart,
            }),
        )?;

        let mut request = ws_url.as_str().into_client_request().map_err(|e| {
            TunnelSessionError::Transient(format!("invalid tunnel URL {ws_url}: {e}"))
        })?;
        request.headers_mut().insert(
            "authorization",
            HeaderValue::from_str(&format!("Bearer {cred}")).map_err(|_| {
                TunnelSessionError::Transient("invalid environment credential header".to_owned())
            })?,
        );
        request.headers_mut().insert(
            "x-kivio-tunnel-proof",
            HeaderValue::from_str(&tunnel_proof).map_err(|_| {
                TunnelSessionError::Transient("invalid tunnel proof header".to_owned())
            })?,
        );

        // The HTTP upgrade alone does not prove that this relay has accepted
        // the correct environment or negotiated the response window.
        let (ws_sink, mut ws_source, generation, initial) =
            tokio::time::timeout(TUNNEL_HANDSHAKE_LIMIT, async {
                let (socket, _) = match crate::network::connect_websocket(request).await {
                    Ok(pair) => pair,
                    Err(tokio_tungstenite::tungstenite::Error::Http(resp)) => {
                        let status = resp.status().as_u16();
                        let body_bytes = resp.body().as_deref();
                        if is_revoked_bearer_rejection(status, body_bytes) {
                            return Err(TunnelSessionError::AuthRejected(
                                status,
                                format!("tunnel connect rejected with HTTP {status}"),
                            ));
                        }
                        let detail = body_bytes
                            .and_then(|b| std::str::from_utf8(b).ok())
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(|s| format!("tunnel connect failed with HTTP {status}: {s}"))
                            .unwrap_or_else(|| format!("tunnel connect failed with HTTP {status}"));
                        return Err(TunnelSessionError::Transient(detail));
                    }
                    Err(err) => {
                        return Err(TunnelSessionError::Transient(format!(
                            "tunnel connect failed: {err}"
                        )));
                    }
                };
                let (mut sink, mut source) = socket.split();
                send_tunnel_frame(
                    &mut sink,
                    &TunnelFrame::Hello {
                        protocol_version: 1,
                        environment_id: env_id.clone(),
                        generation: 0,
                        initial_stream_window: INITIAL_TUNNEL_STREAM_WINDOW,
                        response_flow_control: true,
                    },
                )
                .await?;
                let TunnelFrame::Hello {
                    protocol_version: 1,
                    environment_id,
                    generation,
                    initial_stream_window,
                    response_flow_control,
                } = read_tunnel_frame(&mut source).await?
                else {
                    return Err(TunnelSessionError::Transient(
                        "expected tunnel hello".to_string(),
                    ));
                };
                if environment_id != env_id {
                    return Err(TunnelSessionError::Transient(
                        "unexpected tunnel environment".to_string(),
                    ));
                }
                let initial = response_flow_control.then_some(initial_stream_window.max(1));
                Ok((sink, source, generation, initial))
            })
            .await
            .map_err(|_| {
                TunnelSessionError::Transient("tunnel handshake timed out".to_string())
            })??;
        let connected_at = Instant::now();

        let (router, local_ws_port, internal_ws_secret) = {
            let mut rt = self.runtime.lock();
            rt.tunnel_connected = true;
            rt.tunnel_generation = Some(generation);
            rt.last_error = None;
            (
                rt.local_router.clone(),
                rt.local_bound_addr.map(|a| a.port()),
                rt.internal_ws_secret.clone(),
            )
        };
        let Some(router) = router else {
            return Err(TunnelSessionError::Transient(
                "local host router not attached yet".into(),
            ));
        };
        self.notify_snapshot_changed();

        if cfg.hold_webhooks_while_offline {
            let wake_relay = cfg.relay_url.clone();
            let wake_cred = cred.to_owned();
            let wake_env_id = env_id.clone();
            tokio::spawn(async move {
                if let Ok(client) = build_relay_http_client(&wake_relay, Duration::from_secs(8)) {
                    let base = normalize_relay_issuer(&wake_relay);
                    let _ = client
                        .post(format!(
                            "{base}/api/v1/environments/{wake_env_id}/hooks/wake"
                        ))
                        .bearer_auth(wake_cred)
                        .send()
                        .await;
                }
            });
        }

        let (out_tx, out_rx) = mpsc::channel::<TunnelFrame>(256);
        let (ctrl_tx, ctrl_rx) = mpsc::channel::<TunnelFrame>(256);
        let liveness = TunnelLiveness::new(Utc::now().timestamp_millis());
        let responses = Mutex::new(ResponseWindows {
            initial,
            ..Default::default()
        });
        // Read and write concurrently. Control frames (Pong, StreamWindowUpdate,
        // StreamReset) use a priority channel so reader backpressure can never
        // stall heartbeats or credit replenishment behind bulk response data.
        let reader = async {
            let mut http_streams: HashMap<u32, PendingInboundHttp> = HashMap::new();
            let mut ws_streams: HashMap<u32, mpsc::Sender<TunnelFrame>> = HashMap::new();
            loop {
                let frame = read_tunnel_frame(&mut ws_source).await?;
                liveness.note_inbound(Utc::now().timestamp_millis());
                retry.received(connected_at);
                match frame {
                    TunnelFrame::Ping { seq, sent_at_ms } => {
                        ctrl_tx
                            .send(TunnelFrame::Pong {
                                seq,
                                sent_at_ms,
                                echoed_at_ms: Some(Utc::now().timestamp_millis()),
                            })
                            .await
                            .map_err(|_| "tunnel writer stopped")?;
                    }
                    TunnelFrame::Pong { .. } => {}
                    TunnelFrame::StreamWindowUpdate {
                        stream_id,
                        delta_bytes,
                    } => {
                        responses.lock().replenish(stream_id, delta_bytes);
                    }
                    TunnelFrame::HttpRequestStart {
                        stream_id,
                        method,
                        path_and_query,
                        headers,
                        end_stream,
                    } => {
                        let request = PendingInboundHttp {
                            method,
                            path_and_query,
                            headers,
                            body: Vec::new(),
                        };
                        if end_stream {
                            spawn_local_http_forward(
                                router.clone(),
                                out_tx.clone(),
                                stream_id,
                                request,
                                responses.lock().open(stream_id),
                            );
                        } else {
                            http_streams.insert(stream_id, request);
                        }
                    }
                    TunnelFrame::HttpRequestBody {
                        stream_id,
                        end_stream,
                        ..
                    } => {
                        let chunk = frame.payload_bytes()?;
                        if !chunk.is_empty() {
                            ctrl_tx
                                .send(TunnelFrame::StreamWindowUpdate {
                                    stream_id,
                                    delta_bytes: chunk.len() as u32,
                                })
                                .await
                                .map_err(|_| "tunnel writer stopped")?;
                        }
                        if let Some(mut pending) = http_streams.remove(&stream_id) {
                            pending.body.extend_from_slice(&chunk);
                            if end_stream {
                                spawn_local_http_forward(
                                    router.clone(),
                                    out_tx.clone(),
                                    stream_id,
                                    pending,
                                    responses.lock().open(stream_id),
                                );
                            } else {
                                http_streams.insert(stream_id, pending);
                            }
                        }
                    }
                    TunnelFrame::WsOpen {
                        stream_id,
                        path_and_query,
                        headers,
                        subprotocols,
                    } => {
                        let (stream_tx, stream_rx) = mpsc::channel(128);
                        ws_streams.insert(stream_id, stream_tx);
                        let credit = responses.lock().open(stream_id);
                        spawn_local_ws_forward(
                            local_ws_port,
                            internal_ws_secret.clone(),
                            out_tx.clone(),
                            stream_rx,
                            stream_id,
                            path_and_query,
                            headers,
                            subprotocols,
                            credit,
                        );
                    }
                    TunnelFrame::WsFrame { stream_id, .. } => {
                        if let Some(tx) = ws_streams.get(&stream_id) {
                            let len = frame.payload_bytes()?.len();
                            // A stopped local consumer must not stall every other stream.
                            if tx.try_send(frame).is_err() {
                                ws_streams.remove(&stream_id);
                                responses.lock().active.remove(&stream_id);
                                ctrl_tx
                                    .send(TunnelFrame::StreamReset {
                                        stream_id,
                                        reason: "local_websocket_unavailable".into(),
                                    })
                                    .await
                                    .map_err(|_| "tunnel writer stopped")?;
                            } else if len > 0 {
                                ctrl_tx
                                    .send(TunnelFrame::StreamWindowUpdate {
                                        stream_id,
                                        delta_bytes: len as u32,
                                    })
                                    .await
                                    .map_err(|_| "tunnel writer stopped")?;
                            }
                        }
                    }
                    TunnelFrame::WsClose { stream_id, .. } => {
                        ws_streams.remove(&stream_id);
                        responses.lock().active.remove(&stream_id);
                    }
                    TunnelFrame::StreamReset { stream_id, .. } => {
                        http_streams.remove(&stream_id);
                        responses.lock().active.remove(&stream_id);
                        ws_streams.remove(&stream_id);
                    }
                    _ => {}
                }
            }
        };
        tokio::select! {
            result = write_tunnel_frames(ws_sink, out_rx, ctrl_rx, &responses, &liveness) => {
                result.map_err(TunnelSessionError::Transient)
            }
            result = reader => result,
        }
    }
}

async fn read_tunnel_frame<S>(source: &mut S) -> Result<TunnelFrame, String>
where
    S: futures::Stream<Item = Result<WsMessage, tokio_tungstenite::tungstenite::Error>> + Unpin,
{
    tokio::time::timeout(TUNNEL_IDLE_LIMIT, async {
        while let Some(msg) = source.next().await {
            let msg = msg.map_err(|err| format!("tunnel read error: {err}"))?;
            if let Some(frame) = TunnelFrame::decode_ws_message(&msg)? {
                return Ok(frame);
            }
        }
        Err("tunnel socket EOF".to_owned())
    })
    .await
    .map_err(|_| "tunnel heartbeat timed out".to_owned())?
}

async fn write_tunnel_frames<S>(
    mut sink: S,
    mut out_rx: mpsc::Receiver<TunnelFrame>,
    mut ctrl_rx: mpsc::Receiver<TunnelFrame>,
    responses: &Mutex<ResponseWindows>,
    liveness: &TunnelLiveness,
) -> Result<(), String>
where
    S: futures::Sink<WsMessage> + Unpin,
    S::Error: std::fmt::Display,
{
    let mut seq = 0;
    let mut tick =
        tokio::time::interval_at(Instant::now() + TUNNEL_LIVENESS_TICK, TUNNEL_LIVENESS_TICK);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        let frame = tokio::select! {
            biased;
            _ = tick.tick() => {
                let now_ms = Utc::now().timestamp_millis();
                match liveness.poll_action(now_ms) {
                    TunnelLivenessAction::Wait => continue,
                    TunnelLivenessAction::SendPing => {
                        seq += 1;
                        TunnelFrame::Ping { seq, sent_at_ms: now_ms }
                    }
                    TunnelLivenessAction::TimedOut => {
                        return Err("tunnel ping unanswered (half-open connection)".to_owned());
                    }
                }
            }
            ctrl = ctrl_rx.recv() => match ctrl {
                Some(frame) => frame,
                None => match out_rx.recv().await {
                    Some(frame) => frame,
                    None => return Ok(()),
                },
            },
            next = out_rx.recv() => match next {
                Some(frame) => frame,
                None => return Ok(()),
            },
        };
        match &frame {
            TunnelFrame::HttpResponseStart {
                stream_id,
                end_stream: true,
                ..
            }
            | TunnelFrame::HttpResponseBody {
                stream_id,
                end_stream: true,
                ..
            }
            | TunnelFrame::WsClose { stream_id, .. }
            | TunnelFrame::StreamReset { stream_id, .. } => {
                responses.lock().active.remove(stream_id);
            }
            _ => {}
        }
        send_tunnel_frame(&mut sink, &frame).await?;
    }
}

struct PendingInboundHttp {
    method: String,
    path_and_query: String,
    headers: Vec<[String; 2]>,
    body: Vec<u8>,
}

async fn send_tunnel_frame<S>(sink: &mut S, frame: &TunnelFrame) -> Result<(), String>
where
    S: futures::Sink<WsMessage> + Unpin,
    S::Error: std::fmt::Display,
{
    let bin = frame.encode_binary()?;
    tokio::time::timeout(TUNNEL_IDLE_LIMIT, sink.send(WsMessage::Binary(bin.into())))
        .await
        .map_err(|_| "tunnel write timed out".to_owned())?
        .map_err(|e| format!("tunnel write failed: {e}"))
}

fn spawn_local_http_forward(
    mut router: Router,
    out_tx: mpsc::Sender<TunnelFrame>,
    stream_id: u32,
    request: PendingInboundHttp,
    credit: watch::Receiver<u64>,
) {
    tokio::spawn(async move {
        let PendingInboundHttp {
            method,
            path_and_query,
            headers,
            body: body_bytes,
        } = request;
        let path = if path_and_query.starts_with('/') {
            path_and_query
        } else {
            format!("/{path_and_query}")
        };
        let parsed_method = Method::from_bytes(method.as_bytes()).unwrap_or(Method::GET);
        let mut builder = Request::builder().method(parsed_method).uri(&path);
        for [k, v] in &headers {
            if let (Ok(name), Ok(val)) = (
                HeaderName::from_bytes(k.as_bytes()),
                HeaderValue::from_str(v),
            ) {
                builder = builder.header(name, val);
            }
        }
        let Ok(mut req) = builder.body(Body::from(body_bytes)) else {
            let _ = out_tx
                .send(TunnelFrame::StreamReset {
                    stream_id,
                    reason: "invalid_http_request".into(),
                })
                .await;
            return;
        };
        req.extensions_mut()
            .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 0))));
        req.extensions_mut().insert(TrustedTunnelExtension);

        let resp = match router.call(req).await {
            Ok(resp) => resp,
            Err(infallible) => match infallible {},
        };

        // A reset cancels delivery, never the already-dispatched command.
        // In particular, the host must finish recording write receipts.
        let mut lifetime = credit.clone();
        tokio::select! {
            biased;
            _ = lifetime.wait_for(|_| false) => {}
            _ = forward_http_response(resp, out_tx, stream_id, credit) => {}
        }
    });
}

// Cumulative byte allowance. A dropped sender means a reset or tunnel loss.
// Older relays can lose updates, so require an explicit opt-in from Hello.
#[derive(Default)]
struct ResponseWindows {
    initial: Option<u32>,
    active: HashMap<u32, watch::Sender<u64>>,
}

impl ResponseWindows {
    fn open(&mut self, id: u32) -> watch::Receiver<u64> {
        let (tx, rx) = watch::channel(self.initial.map_or(u64::MAX, u64::from));
        self.active.insert(id, tx);
        rx
    }

    fn replenish(&self, id: u32, bytes: u32) {
        if let Some(tx) = self.active.get(&id) {
            tx.send_modify(|total| *total = total.saturating_add(u64::from(bytes)));
        }
    }
}

async fn forward_http_response(
    resp: axum::response::Response,
    out: mpsc::Sender<TunnelFrame>,
    stream_id: u32,
    mut credit: watch::Receiver<u64>,
) {
    use axum::body::HttpBody;
    use http_body_util::BodyExt;

    let (parts, mut body) = resp.into_parts();
    let headers = parts
        .headers
        .iter()
        .filter_map(|(k, v)| Some([k.as_str().to_owned(), v.to_str().ok()?.to_owned()]))
        .collect();
    let empty = body.is_end_stream();
    if out
        .send(TunnelFrame::HttpResponseStart {
            stream_id,
            status: parts.status.as_u16(),
            headers,
            end_stream: empty,
        })
        .await
        .is_err()
        || empty
    {
        return;
    }

    let mut sent = 0u64;
    while let Some(frame) = body.frame().await {
        let Ok(frame) = frame else {
            let _ = out
                .send(TunnelFrame::StreamReset {
                    stream_id,
                    reason: "response_read_failed".into(),
                })
                .await;
            return;
        };
        let Ok(mut data) = frame.into_data() else {
            continue;
        };
        while !data.is_empty() {
            let ready = tokio::time::timeout(
                Duration::from_secs(60),
                credit.wait_for(|total| *total > sent),
            )
            .await
            .map(|result| result.map(|total| *total));
            let allowance = match ready {
                Ok(Ok(total)) => total - sent,
                Ok(Err(_)) => return,
                Err(_) => {
                    let _ = out
                        .send(TunnelFrame::StreamReset {
                            stream_id,
                            reason: "response_window_timeout".into(),
                        })
                        .await;
                    return;
                }
            };
            let len = data.len().min(allowance.min(64 * 1024) as usize);
            let piece = data.split_to(len);
            let end_stream = data.is_empty() && body.is_end_stream();
            // The outbound socket always uses binary framing. Avoid making
            // a second, base64-encoded copy of every response chunk.
            if out
                .send(TunnelFrame::HttpResponseBody {
                    stream_id,
                    raw_bytes: Some(piece.to_vec()),
                    data_base64: String::new(),
                    end_stream,
                })
                .await
                .is_err()
                || end_stream
            {
                return;
            }
            sent += len as u64;
        }
    }
    let _ = out
        .send(TunnelFrame::http_response_body(stream_id, Vec::new(), true))
        .await;
}

#[allow(clippy::too_many_arguments)]
fn spawn_local_ws_forward(
    local_ws_port: Option<u16>,
    internal_ws_secret: String,
    out_tx: mpsc::Sender<TunnelFrame>,
    mut in_rx: mpsc::Receiver<TunnelFrame>,
    stream_id: u32,
    path_and_query: String,
    headers: Vec<[String; 2]>,
    subprotocols: Vec<String>,
    mut credit: watch::Receiver<u64>,
) {
    tokio::spawn(async move {
        let Some(port) = local_ws_port else {
            let _ = out_tx
                .send(TunnelFrame::WsOpenAck {
                    stream_id,
                    status: 503,
                    selected_subprotocol: None,
                    headers: vec![],
                })
                .await;
            return;
        };
        let path = if path_and_query.starts_with('/') {
            path_and_query
        } else {
            format!("/{path_and_query}")
        };
        let local_url = format!("ws://127.0.0.1:{port}{path}");
        let Ok(mut req) = local_url.as_str().into_client_request() else {
            let _ = out_tx
                .send(TunnelFrame::WsOpenAck {
                    stream_id,
                    status: 400,
                    selected_subprotocol: None,
                    headers: vec![],
                })
                .await;
            return;
        };
        for [k, v] in &headers {
            let lower = k.to_ascii_lowercase();
            // Keep WebSocket handshake headers owned by tungstenite while forwarding auth/origin/prefix headers!
            if matches!(
                lower.as_str(),
                "host"
                    | "connection"
                    | "upgrade"
                    | "sec-websocket-key"
                    | "sec-websocket-version"
                    | "sec-websocket-extensions"
            ) {
                continue;
            }
            if let (Ok(name), Ok(val)) = (
                HeaderName::from_bytes(k.as_bytes()),
                HeaderValue::from_str(v),
            ) {
                req.headers_mut().insert(name, val);
            }
        }
        if !subprotocols.is_empty() {
            if let Ok(val) = HeaderValue::from_str(&subprotocols.join(", ")) {
                req.headers_mut().insert("sec-websocket-protocol", val);
            }
        }
        if let Ok(secret_val) = HeaderValue::from_str(&internal_ws_secret) {
            req.headers_mut()
                .insert("x-kivio-trusted-tunnel", secret_val);
        }

        match tokio_tungstenite::connect_async(req).await {
            Ok((local_ws, handshake_resp)) => {
                let selected = handshake_resp
                    .headers()
                    .get("sec-websocket-protocol")
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_owned);
                if out_tx
                    .send(TunnelFrame::WsOpenAck {
                        stream_id,
                        status: 101,
                        selected_subprotocol: selected,
                        headers: vec![],
                    })
                    .await
                    .is_err()
                {
                    return;
                }
                let (mut local_sink, mut local_source) = local_ws.split();
                let mut sent_ws_bytes = 0u64;
                let mut lifetime = credit.clone();
                loop {
                    tokio::select! {
                        _ = out_tx.closed() => break,
                        _ = async { let _ = lifetime.wait_for(|_| false).await; } => break,
                        next = in_rx.recv() => match next {
                            Some(frame) => {
                                let TunnelFrame::WsFrame { ref frame_kind, .. } = frame else { continue };
                                let Ok(bytes) = frame.payload_bytes() else { break };
                                let msg = match frame_kind.as_str() {
                                    "text" => match String::from_utf8(bytes) {
                                        Ok(s) => WsMessage::Text(s.into()),
                                        Err(e) => WsMessage::Binary(e.into_bytes().into()),
                                    },
                                    "ping" => WsMessage::Ping(bytes.into()),
                                    "pong" => WsMessage::Pong(bytes.into()),
                                    _ => WsMessage::Binary(bytes.into()),
                                };
                                if local_sink.send(msg).await.is_err() {
                                    break;
                                }
                            }
                            None => {
                                let _ = local_sink.send(WsMessage::Close(None)).await;
                                break;
                            }
                        },
                        local_msg = local_source.next() => {
                            let (kind, bytes) = match local_msg {
                                Some(Ok(WsMessage::Text(text))) => ("text", text.as_bytes().to_vec()),
                                Some(Ok(WsMessage::Binary(bin))) => ("binary", bin.to_vec()),
                                Some(Ok(WsMessage::Ping(bin))) => ("ping", bin.to_vec()),
                                Some(Ok(WsMessage::Pong(bin))) => ("pong", bin.to_vec()),
                                Some(Ok(WsMessage::Close(close_opt))) => {
                                    let _ = out_tx.send(TunnelFrame::WsClose {
                                        stream_id,
                                        code: close_opt.as_ref().map(|c| c.code.into()),
                                        reason: close_opt.map(|c| c.reason.to_string()),
                                    }).await;
                                    break;
                                }
                                Some(Ok(WsMessage::Frame(_))) => continue,
                                Some(Err(_)) | None => {
                                    let _ = out_tx.send(TunnelFrame::WsClose {
                                        stream_id,
                                        code: Some(1000),
                                        reason: None,
                                    }).await;
                                    break;
                                }
                            };
                            if !bytes.is_empty() {
                                let needed = bytes.len() as u64;
                                let ready = tokio::time::timeout(
                                    Duration::from_secs(60),
                                    credit.wait_for(|total| total.saturating_sub(sent_ws_bytes) >= needed || *total > sent_ws_bytes),
                                )
                                .await
                                .map(|result| result.map(|_| ()));
                                match ready {
                                    Ok(Ok(_)) => {}
                                    Ok(Err(_)) => break,
                                    Err(_) => {
                                        let _ = out_tx
                                            .send(TunnelFrame::StreamReset {
                                                stream_id,
                                                reason: "response_window_timeout".into(),
                                            })
                                            .await;
                                        break;
                                    }
                                }
                            }
                            let len = bytes.len() as u64;
                            if out_tx
                                .send(TunnelFrame::ws_frame(stream_id, kind, bytes))
                                .await
                                .is_err()
                            {
                                break;
                            }
                            sent_ws_bytes = sent_ws_bytes.saturating_add(len);
                        }
                    }
                }
            }
            Err(tokio_tungstenite::tungstenite::Error::Http(resp)) => {
                let _ = out_tx
                    .send(TunnelFrame::WsOpenAck {
                        stream_id,
                        status: resp.status().as_u16(),
                        selected_subprotocol: None,
                        headers: vec![],
                    })
                    .await;
            }
            Err(_) => {
                let _ = out_tx
                    .send(TunnelFrame::WsOpenAck {
                        stream_id,
                        status: 502,
                        selected_subprotocol: None,
                        headers: vec![],
                    })
                    .await;
            }
        }
    });
}

fn build_relay_http_client(base_url: &str, timeout: Duration) -> Result<reqwest::Client, String> {
    let lower = base_url.trim().to_ascii_lowercase();
    let is_loopback = lower.starts_with("http://127.0.0.1")
        || lower.starts_with("https://127.0.0.1")
        || lower.starts_with("http://localhost")
        || lower.starts_with("https://localhost")
        || lower.starts_with("http://[::1]")
        || lower.starts_with("https://[::1]");
    let builder = if is_loopback {
        reqwest::Client::builder().no_proxy()
    } else {
        crate::network::http_client_builder()
    }
    .timeout(timeout);
    builder
        .build()
        .map_err(|e| format!("build HTTP client: {e}"))
}

/// Returns `true` ONLY when a `/api/v1/tunnel/connect` HTTP rejection explicitly proves
/// the host's environment Bearer credential is invalid or revoked (HTTP 401 with JSON error
/// payload indicating `invalid_bearer` or non-transient `auth_invalid`). Clock skew, expired
/// proofs, replayed nonces, non-JSON 401s, and proxy/WAF 403s must retry safely as transient.
fn is_revoked_bearer_rejection(status: u16, body: Option<&[u8]>) -> bool {
    if status != 401 {
        return false;
    }
    let Some(bytes) = body.filter(|b| !b.is_empty()) else {
        return false;
    };
    let Ok(json) = serde_json::from_slice::<Value>(bytes) else {
        return false;
    };
    let code = json.get("code").and_then(Value::as_str);
    let error = json.get("error").and_then(Value::as_str);
    let reason = json.get("reason").and_then(Value::as_str);

    if reason == Some("invalid_bearer") || error == Some("invalid_bearer") {
        return true;
    }
    if code == Some("tunnel_proof_invalid")
        || matches!(
            reason.or(error),
            Some("clock_skew" | "token_expired" | "replayed_nonce" | "tunnel_proof_invalid")
        )
    {
        return false;
    }
    code == Some("auth_invalid")
}

fn derive_ws_url(http_base: &str, suffix_path: &str) -> String {
    let trimmed = http_base.trim().trim_end_matches('/');
    let ws_base = if let Some(rest) = trimmed.strip_prefix("https://") {
        format!("wss://{rest}")
    } else if let Some(rest) = trimmed.strip_prefix("http://") {
        format!("ws://{rest}")
    } else {
        trimmed.to_owned()
    };
    format!("{ws_base}/{}", suffix_path.trim_start_matches('/'))
}

fn apply_link_response(
    base_cfg: &StoredCloudLinkConfig,
    relay_url: &str,
    default_issuer: &str,
    fallback_mint_pk: Option<String>,
    resolved_email: Option<String>,
    body: &Value,
) -> StoredCloudLinkConfig {
    let endpoint = body.get("endpoint").and_then(|ep| {
        let http = ep.get("httpBaseUrl")?.as_str()?.to_owned();
        let ws = ep
            .get("wsBaseUrl")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| derive_ws_url(&http, ""));
        let kind = ep
            .get("providerKind")
            .and_then(Value::as_str)
            .unwrap_or("kivio_tunnel")
            .to_owned();
        Some(CloudEndpointUrls {
            http_base_url: http,
            ws_base_url: ws,
            provider_kind: kind,
        })
    });
    let next_cloud_user_id = body
        .get("cloudUserId")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let same_user = next_cloud_user_id.is_some() && next_cloud_user_id == base_cfg.cloud_user_id;
    let linked_email = body
        .get("linkedEmail")
        .or_else(|| body.get("email"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or(resolved_email)
        .or_else(|| same_user.then(|| base_cfg.linked_email.clone()).flatten());

    StoredCloudLinkConfig {
        enabled: true,
        user_disabled: false,
        relay_url: relay_url.to_owned(),
        relay_issuer: body
            .get("relayIssuer")
            .and_then(Value::as_str)
            .map(normalize_relay_issuer)
            .or_else(|| Some(normalize_relay_issuer(default_issuer))),
        cloud_user_id: next_cloud_user_id,
        linked_email,
        cloud_mint_public_key: body
            .get("cloudMintPublicKey")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or(fallback_mint_pk),
        environment_credential: body
            .get("environmentCredential")
            .and_then(Value::as_str)
            .map(str::to_owned),
        tunnel_connect_url: body
            .get("tunnelConnectUrl")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or_else(|| Some(derive_ws_url(relay_url, "/api/v1/tunnel/connect"))),
        endpoint,
        label: base_cfg.label.clone(),
        hold_webhooks_while_offline: base_cfg.hold_webhooks_while_offline,
        notifications_enabled: base_cfg.notifications_enabled,
        pending_host_request: None,
    }
}

#[allow(dead_code)]
fn _keep_descriptor_import(_: &ExecutionEnvironmentDescriptor) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn only_a_healthy_connection_resets_the_capped_retry_delay() {
        let mut retry = TunnelRetry::default();
        for cap_secs in [1, 2, 4, 8, 16, 30, 30] {
            let cap = Duration::from_secs(cap_secs);
            assert!((cap / 2..=cap).contains(&retry.next_delay()));
            // Repeated brief connections must not defeat exponential backoff.
            let connected_at = Instant::now();
            tokio::time::advance(Duration::from_secs(2)).await;
            retry.received(connected_at);
        }
        let connected_at = Instant::now();
        tokio::time::advance(Duration::from_secs(25)).await;
        retry.received(connected_at);
        assert!((Duration::from_millis(500)..=Duration::from_secs(1)).contains(&retry.next_delay()));
    }

    #[tokio::test(start_paused = true)]
    async fn blocked_tunnel_writer_expires_even_when_the_reader_is_busy() {
        let mut sink = Box::pin(futures::sink::unfold((), |_, _: WsMessage| {
            std::future::pending::<Result<(), String>>()
        }));
        let start = Instant::now();
        let err = send_tunnel_frame(
            &mut sink,
            &TunnelFrame::Ping {
                seq: 1,
                sent_at_ms: 0,
            },
        )
        .await
        .unwrap_err();
        assert_eq!(err, "tunnel write timed out");
        assert_eq!(start.elapsed(), Duration::from_secs(75));
    }

    #[tokio::test]
    async fn silent_relay_expires_even_when_host_can_still_write_pings() {
        let dir = tempfile::tempdir().unwrap();
        let desc = Arc::new(
            EnvironmentDescriptorService::new(dir.path().to_path_buf(), "Test host".into())
                .unwrap(),
        );
        let auth = Arc::new(EnvironmentAuthStore::load_or_init(dir.path()).unwrap());
        let connector = KivioLinkHostConnector::load(dir.path().to_path_buf(), desc, auth).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        *connector.config.lock() = StoredCloudLinkConfig {
            enabled: true,
            relay_url: format!("http://{addr}"),
            environment_credential: Some("test-credential".into()),
            ..Default::default()
        };
        connector.attach_local_server(Router::new(), None);
        let _relay = tokio::time::timeout(Duration::from_secs(4), async {
            let (socket, _) = listener.accept().await.unwrap();
            let mut relay = tokio_tungstenite::accept_async(socket).await.unwrap();
            let hello = relay.next().await.unwrap().unwrap();
            let Some(TunnelFrame::Hello { environment_id, .. }) =
                TunnelFrame::decode_ws_message(&hello).unwrap()
            else {
                panic!("expected client hello");
            };
            assert!(
                !connector.runtime.lock().tunnel_connected,
                "a WebSocket upgrade alone is not an accepted tunnel"
            );
            send_tunnel_frame(
                &mut relay,
                &TunnelFrame::Hello {
                    protocol_version: 1,
                    environment_id,
                    initial_stream_window: INITIAL_TUNNEL_STREAM_WINDOW,
                    generation: 8,
                    response_flow_control: false,
                },
            )
            .await
            .unwrap();
            while connector.runtime.lock().tunnel_generation != Some(8) {
                tokio::task::yield_now().await;
            }
            relay
        })
        .await
        .expect("loopback relay handshake");

        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(74)).await;
        assert!(connector.runtime.lock().tunnel_connected);
        tokio::time::timeout(Duration::from_secs(2), async {
            while connector.runtime.lock().tunnel_connected {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .expect("silent peer must be disconnected after three heartbeat periods");
        connector.shutdown();
    }

    #[tokio::test]
    async fn slow_http_reader_does_not_block_another_stream_and_reset_releases_waiters() {
        use axum::response::IntoResponse;
        let mut windows = ResponseWindows {
            initial: Some(4),
            ..Default::default()
        };
        let (tx, mut rx) = mpsc::channel(12);
        let slow = tokio::spawn(forward_http_response(
            "abcdefghij".into_response(),
            tx.clone(),
            1,
            windows.open(1),
        ));
        assert!(matches!(
            rx.recv().await,
            Some(TunnelFrame::HttpResponseStart { stream_id: 1, .. })
        ));
        assert_eq!(rx.recv().await.unwrap().payload_bytes().unwrap(), b"abcd");
        forward_http_response("ok".into_response(), tx, 2, windows.open(2)).await;
        assert!(matches!(
            rx.recv().await,
            Some(TunnelFrame::HttpResponseStart { stream_id: 2, .. })
        ));
        assert_eq!(rx.recv().await.unwrap().payload_bytes().unwrap(), b"ok");
        windows.replenish(1, 3);
        assert_eq!(rx.recv().await.unwrap().payload_bytes().unwrap(), b"efg");
        windows.active.remove(&1);
        tokio::time::timeout(Duration::from_secs(1), slow)
            .await
            .unwrap()
            .unwrap();
        assert!(rx.recv().await.is_none());
    }

    #[tokio::test]
    async fn old_relay_can_finish_a_large_response_without_credit_updates() {
        use axum::response::IntoResponse;
        let mut windows = ResponseWindows::default();
        let (tx, mut rx) = mpsc::channel(12);
        let bytes = vec![8u8; INITIAL_TUNNEL_STREAM_WINDOW as usize + 1];
        tokio::time::timeout(
            Duration::from_secs(1),
            forward_http_response(bytes.clone().into_response(), tx, 5, windows.open(5)),
        )
        .await
        .unwrap();
        let mut delivered = Vec::new();
        let mut ended = false;
        while let Some(frame) = rx.recv().await {
            assert!(!ended);
            ended = matches!(
                frame,
                TunnelFrame::HttpResponseBody {
                    end_stream: true,
                    ..
                }
            );
            delivered.extend(frame.payload_bytes().unwrap());
        }
        assert!(ended);
        assert_eq!(delivered, bytes);
    }

    #[test]
    fn hello_negotiates_http_response_credit_only_when_advertised() {
        for enabled in [true, false] {
            let mut json = json!({"type":"hello", "protocolVersion":1, "environmentId":"a",
                "generation":1, "initialStreamWindow":262144});
            if enabled {
                json["responseFlowControl"] = json!(true);
            }
            let frame: TunnelFrame = serde_json::from_value(json).unwrap();
            let decoded = TunnelFrame::decode_binary(&frame.encode_binary().unwrap()).unwrap();
            let decoded = serde_json::to_value(decoded).unwrap();
            assert_eq!(decoded["responseFlowControl"] == true, enabled);
        }
    }

    #[test]
    fn tunnel_frame_binary_v1_and_json_roundtrip_all_13_variants() {
        let frames = vec![
            TunnelFrame::Hello {
                protocol_version: 1,
                environment_id: "env-1".into(),
                generation: 7,
                initial_stream_window: 262_144,
                response_flow_control: true,
            },
            TunnelFrame::Ping {
                seq: 9,
                sent_at_ms: 123_456,
            },
            TunnelFrame::Pong {
                seq: 9,
                sent_at_ms: 123_456,
                echoed_at_ms: Some(123_460),
            },
            TunnelFrame::HttpRequestStart {
                stream_id: 3,
                method: "POST".into(),
                path_and_query: "/oauth/token".into(),
                headers: vec![["content-type".into(), "application/json".into()]],
                end_stream: false,
            },
            TunnelFrame::http_response_body(3, b"{\"ok\":true}".to_vec(), true),
            TunnelFrame::WsOpen {
                stream_id: 5,
                path_and_query: "/ws/v1?ticket=abc".into(),
                headers: vec![],
                subprotocols: vec![],
            },
            TunnelFrame::WsOpenAck {
                stream_id: 5,
                status: 101,
                selected_subprotocol: None,
                headers: vec![],
            },
            TunnelFrame::ws_frame(5, "text", b"{\"_tag\":\"Ping\"}".to_vec()),
            TunnelFrame::WsClose {
                stream_id: 5,
                code: Some(1000),
                reason: Some("normal".into()),
            },
            TunnelFrame::StreamWindowUpdate {
                stream_id: 5,
                delta_bytes: 4096,
            },
            TunnelFrame::StreamReset {
                stream_id: 5,
                reason: "cancelled".into(),
            },
        ];

        for frame in frames {
            let bin = frame.encode_binary().unwrap();
            let decoded_bin = TunnelFrame::decode_binary(&bin).unwrap();
            assert_eq!(
                frame.payload_bytes().unwrap(),
                decoded_bin.payload_bytes().unwrap()
            );

            let json_str = serde_json::to_string(&frame).unwrap();
            let decoded_json = TunnelFrame::decode_ws_message(&WsMessage::Text(json_str.into()))
                .unwrap()
                .unwrap();
            assert_eq!(
                frame.payload_bytes().unwrap(),
                decoded_json.payload_bytes().unwrap()
            );
        }
    }

    #[test]
    fn update_restart_marker_is_consumed_once() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!consume_update_restart_marker(dir.path()));
        write_update_restart_marker(dir.path()).unwrap();
        assert!(consume_update_restart_marker(dir.path()));
        assert!(!consume_update_restart_marker(dir.path()));
    }

    #[tokio::test]
    async fn awareness_defaults_enabled_and_publishes_redacted_completed_failed_and_cancel_clear() {
        use axum::{extract::State, routing::post, Json, Router};
        use std::sync::Arc;
        use tokio::sync::Mutex as AsyncMutex;

        assert!(
            StoredCloudLinkConfig::default().notifications_enabled,
            "StoredCloudLinkConfig must default notifications_enabled to true"
        );

        let received = Arc::new(AsyncMutex::new(Vec::<Value>::new()));
        let app =
            Router::new()
                .route(
                    "/api/v1/activity/publish",
                    post(
                        |State(store): State<Arc<AsyncMutex<Vec<Value>>>>,
                         Json(body): Json<Value>| async move {
                            store.lock().await.push(body);
                            Json(json!({ "ok": true }))
                        },
                    ),
                )
                .with_state(Arc::clone(&received));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let dir = tempfile::tempdir().unwrap();
        let desc = Arc::new(
            EnvironmentDescriptorService::new(dir.path().to_path_buf(), "Studio Host".into())
                .unwrap(),
        );
        let auth = Arc::new(EnvironmentAuthStore::load_or_init(dir.path()).unwrap());
        let connector = KivioLinkHostConnector::load(dir.path().to_path_buf(), desc, auth).unwrap();

        let relay_url = format!("http://{addr}");
        connector
            .save_config(StoredCloudLinkConfig {
                enabled: true,
                relay_url: relay_url.clone(),
                relay_issuer: Some(relay_url),
                environment_credential: Some("env-cred-test".into()),
                label: Some("Studio Host".into()),
                ..Default::default()
            })
            .unwrap();

        use kivio_host_core::chat_protocol::{
            ChatProtocolEvent, ChatProtocolScope, ChatRunEvent, ChatRunEventEnvelope,
            CHAT_PROTOCOL_VERSION,
        };
        let mk_run_ev = |event: ChatRunEvent| {
            ChatProtocolEvent::Run(ChatRunEventEnvelope {
                protocol_version: CHAT_PROTOCOL_VERSION,
                scope: ChatProtocolScope::Run,
                conversation_id: "conv_awareness_1".into(),
                run_id: "run_1".into(),
                seq: 1,
                base_revision: 1,
                message_id: "msg_1".into(),
                event,
            })
        };

        connector.observe_protocol_for_awareness(&mk_run_ev(ChatRunEvent::RunCompleted {
            full: String::new(),
            conversation_revision: 2,
            withdrawn: None,
        }));
        connector.observe_protocol_for_awareness(&mk_run_ev(ChatRunEvent::RunFailed {
            error: "sensitive /Users/private/secret_key stacktrace".into(),
            full: String::new(),
            conversation_revision: 2,
        }));
        connector.observe_protocol_for_awareness(&mk_run_ev(ChatRunEvent::RunCancelled {
            full: String::new(),
            conversation_revision: 2,
        }));

        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if received.lock().await.len() >= 3 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("3 awareness updates published");

        let payloads = received.lock().await.clone();
        let phases: Vec<Option<String>> = payloads
            .iter()
            .map(|p| {
                p.get("state")
                    .and_then(|s| s.get("phase"))
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .collect();
        assert!(phases.contains(&Some("completed".into())));
        assert!(phases.contains(&Some("failed".into())));
        assert!(phases.contains(&None));

        let raw_serialized = serde_json::to_string(&payloads).unwrap();
        assert!(
            !raw_serialized.contains("secret_key"),
            "failed run awareness must redact raw error strings"
        );
    }

    #[test]
    fn tunnel_liveness_suppresses_idle_pings_on_active_traffic_and_tears_down_half_open_sleep_sockets(
    ) {
        let liveness = TunnelLiveness::new(1_000);
        // Inbound traffic within 25s suppresses redundant pings.
        assert_eq!(liveness.poll_action(20_000), TunnelLivenessAction::Wait);
        liveness.note_inbound(20_000);
        assert_eq!(liveness.poll_action(40_000), TunnelLivenessAction::Wait);

        // Idle >= 25s (or wall-clock jump after OS sleep) triggers an immediate probe Ping.
        assert_eq!(
            liveness.poll_action(3_620_000),
            TunnelLivenessAction::SendPing
        );
        // Still waiting inside the 12s pong deadline.
        assert_eq!(liveness.poll_action(3_631_999), TunnelLivenessAction::Wait);
        // Any inbound frame (not just Pong) proves path liveness and clears the probe.
        liveness.note_inbound(3_631_500);
        assert_eq!(liveness.poll_action(3_635_000), TunnelLivenessAction::Wait);

        // When silent past 25s and unanswered for 12s, tear down half-open socket immediately.
        assert_eq!(
            liveness.poll_action(3_660_000),
            TunnelLivenessAction::SendPing
        );
        assert_eq!(
            liveness.poll_action(3_672_000),
            TunnelLivenessAction::TimedOut
        );
    }

    #[tokio::test]
    async fn cloud_health_and_mint_enforce_enabled_sub_match_and_exact_loopback_bound_addr() {
        let dir = tempfile::tempdir().unwrap();
        let desc = Arc::new(
            EnvironmentDescriptorService::new(dir.path().to_path_buf(), "SubCheck Host".into())
                .unwrap(),
        );
        let auth = Arc::new(EnvironmentAuthStore::load_or_init(dir.path()).unwrap());
        let connector = KivioLinkHostConnector::load(dir.path().to_path_buf(), desc, auth).unwrap();
        let relay_key = EnvironmentSigningKey::generate().unwrap();
        let relay_url = "https://link.example.test";
        let env_id = connector.snapshot().environment_id;

        // Attach loopback bound addr (127.0.0.1:4567) — must NOT fabricate 0.0.0.0 LAN endpoints!
        connector.attach_local_server(Router::new(), Some("127.0.0.1:4567".parse().unwrap()));

        connector
            .save_config(StoredCloudLinkConfig {
                enabled: true,
                user_disabled: false,
                relay_url: relay_url.into(),
                relay_issuer: Some(relay_url.into()),
                cloud_user_id: Some("user_alice".into()),
                linked_email: Some("alice@example.com".into()),
                cloud_mint_public_key: Some(relay_key.public_key_pem().into()),
                environment_credential: Some("kvl_env_1".into()),
                ..Default::default()
            })
            .unwrap();

        let snap = connector.snapshot();
        assert_eq!(snap.cloud_user_id.as_deref(), Some("user_alice"));
        assert_eq!(snap.linked_email.as_deref(), Some("alice@example.com"));
        assert!(!snap.config.user_disabled);

        let now_sec = Utc::now().timestamp();
        let sign_health = |sub: &str, nonce: &str| {
            relay_key
                .sign_jwt(
                    HEALTH_REQUEST_TYP,
                    &json!({
                        "iss": relay_url,
                        "aud": env_issuer(&env_id),
                        "sub": sub,
                        "jti": Uuid::new_v4().to_string(),
                        "iat": now_sec,
                        "exp": now_sec + 120,
                        "environmentId": env_id,
                        "nonce": nonce,
                    }),
                )
                .unwrap()
        };
        let sign_mint = |sub: &str, nonce: &str| {
            relay_key
                .sign_jwt(
                    MINT_REQUEST_TYP,
                    &json!({
                        "iss": relay_url,
                        "aud": env_issuer(&env_id),
                        "sub": sub,
                        "jti": Uuid::new_v4().to_string(),
                        "iat": now_sec,
                        "exp": now_sec + 120,
                        "environmentId": env_id,
                        "clientProofKeyThumbprint": "thumbprint_abc",
                        "nonce": nonce,
                    }),
                )
                .unwrap()
        };

        // 1. Mismatched or missing/empty `sub` MUST be rejected fail-closed with 403!
        let bad_health = connector
            .handle_cloud_health(CloudSignedProofBody {
                proof: sign_health("user_bob", "n-bad-h"),
            })
            .await
            .unwrap_err();
        assert_eq!(bad_health.0, 403);
        let empty_sub_health = connector
            .handle_cloud_health(CloudSignedProofBody {
                proof: sign_health("   ", "n-empty-h"),
            })
            .await
            .unwrap_err();
        assert_eq!(empty_sub_health.0, 403);
        let missing_sub_health_proof = relay_key
            .sign_jwt(
                HEALTH_REQUEST_TYP,
                &json!({
                    "iss": relay_url,
                    "aud": env_issuer(&env_id),
                    "jti": Uuid::new_v4().to_string(),
                    "iat": now_sec,
                    "exp": now_sec + 120,
                    "environmentId": env_id,
                    "nonce": "n-missing-h",
                }),
            )
            .unwrap();
        let missing_sub_health = connector
            .handle_cloud_health(CloudSignedProofBody {
                proof: missing_sub_health_proof,
            })
            .await
            .unwrap_err();
        assert_eq!(missing_sub_health.0, 403);

        let bad_mint = connector
            .handle_cloud_mint(CloudSignedProofBody {
                proof: sign_mint("user_bob", "n-bad-m"),
            })
            .await
            .unwrap_err();
        assert_eq!(bad_mint.0, 403);
        let empty_sub_mint = connector
            .handle_cloud_mint(CloudSignedProofBody {
                proof: sign_mint("", "n-empty-m"),
            })
            .await
            .unwrap_err();
        assert_eq!(empty_sub_mint.0, 403);

        // 2. Matching `sub` ("user_alice") succeeds and does NOT advertise LAN directEndpoints on loopback!
        let ok_health = connector
            .handle_cloud_health(CloudSignedProofBody {
                proof: sign_health("user_alice", "n-ok-h"),
            })
            .await
            .unwrap();
        let direct_eps = ok_health["descriptor"]["directEndpoints"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        assert!(
            !direct_eps.iter().any(|ep| ep["kind"] == "lan"),
            "loopback bound_addr must never advertise fake LAN directEndpoints: {direct_eps:?}"
        );
        let ok_mint = connector
            .handle_cloud_mint(CloudSignedProofBody {
                proof: sign_mint("user_alice", "n-ok-m"),
            })
            .await
            .unwrap();
        assert!(ok_mint["credential"].as_str().unwrap().starts_with("kvc_"));

        // 3. Disabling Kivio Link sets `user_disabled = true` and rejects health & mint with 403!
        let disabled_snap = connector
            .update_host_config(KivioLinkHostUpdateInput {
                enabled: Some(false),
                ..Default::default()
            })
            .await
            .unwrap();
        assert!(!disabled_snap.enabled);
        assert!(disabled_snap.config.user_disabled);
        let dis_health = connector
            .handle_cloud_health(CloudSignedProofBody {
                proof: sign_health("user_alice", "n-dis-h"),
            })
            .await
            .unwrap_err();
        assert_eq!(dis_health.0, 403);
        let dis_mint = connector
            .handle_cloud_mint(CloudSignedProofBody {
                proof: sign_mint("user_alice", "n-dis-m"),
            })
            .await
            .unwrap_err();
        assert_eq!(dis_mint.0, 403);

        connector.shutdown();
    }

    #[tokio::test]
    async fn tunnel_401_clears_stale_credential_sets_unlinked_error_and_stops_reconnecting() {
        use axum::{http::StatusCode, routing::get, Json, Router};
        use std::sync::atomic::{AtomicUsize, Ordering};

        let hits = Arc::new(AtomicUsize::new(0));
        let hits_clone = Arc::clone(&hits);
        let app = Router::new().route(
            "/api/v1/tunnel/connect",
            get(move || {
                let hits = Arc::clone(&hits_clone);
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    (
                        StatusCode::UNAUTHORIZED,
                        Json(json!({
                            "code": "auth_invalid",
                            "error": "invalid_bearer",
                            "reason": "invalid_bearer",
                            "message": "Invalid or revoked environment credential.",
                        })),
                    )
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let dir = tempfile::tempdir().unwrap();
        let desc = Arc::new(
            EnvironmentDescriptorService::new(dir.path().to_path_buf(), "Revoked Host".into())
                .unwrap(),
        );
        let auth = Arc::new(EnvironmentAuthStore::load_or_init(dir.path()).unwrap());
        let connector =
            KivioLinkHostConnector::load(dir.path().to_path_buf(), desc, Arc::clone(&auth))
                .unwrap();
        let revoked_events = Arc::new(Mutex::new(Vec::<(Vec<Uuid>, &'static str)>::new()));
        let revoked_clone = Arc::clone(&revoked_events);
        connector.set_session_revoked_listener(Arc::new(move |ids, reason| {
            revoked_clone.lock().push((ids.to_vec(), reason));
        }));
        let idle_stops = Arc::new(AtomicUsize::new(0));
        let idle_stops_clone = Arc::clone(&idle_stops);
        connector.set_idle_listener_stopper(Arc::new(move || {
            idle_stops_clone.fetch_add(1, Ordering::SeqCst);
        }));

        // Seed an active cloud-connect DPoP session that must be revoked on 401.
        let now = Utc::now();
        let dpop = super::super::crypto::DpopClientKeyPair::generate().unwrap();
        let (boot, _) = auth.issue_cloud_connect_credential(dpop.thumbprint(), now);
        let tok_url = "https://link.example.test/t/env/oauth/token";
        let proof = dpop
            .sign_proof("POST", tok_url, now.timestamp(), None, None)
            .unwrap();
        let cloud_sess = auth
            .exchange_or_renew_oauth_token(
                &super::super::auth::OAuthTokenRequest {
                    grant_type: super::super::auth::GRANT_TYPE_TOKEN_EXCHANGE.into(),
                    subject_token: Some(boot),
                    subject_token_type: Some(super::super::auth::TOKEN_TYPE_BOOTSTRAP.into()),
                    requested_token_type: None,
                    client_label: Some("Revoked Phone".into()),
                    client_device_type: None,
                    client_os: None,
                    scope: None,
                },
                Some(&proof),
                None,
                tok_url,
                None,
                |_, _| false,
                now,
            )
            .unwrap();
        assert!(auth.session_is_valid(cloud_sess.session_id, now.timestamp_millis()));

        connector
            .save_config(StoredCloudLinkConfig {
                enabled: true,
                user_disabled: false,
                relay_url: format!("http://{addr}"),
                relay_issuer: Some(format!("http://{addr}")),
                tunnel_connect_url: Some(format!("ws://{addr}/api/v1/tunnel/connect")),
                cloud_user_id: Some("user_alice".into()),
                linked_email: Some("alice@example.com".into()),
                cloud_mint_public_key: Some("pk".into()),
                environment_credential: Some("kvl_env_revoked".into()),
                endpoint: Some(CloudEndpointUrls {
                    http_base_url: format!("http://{addr}/t/env/"),
                    ws_base_url: format!("ws://{addr}/t/env/"),
                    provider_kind: "kivio_tunnel".into(),
                }),
                ..Default::default()
            })
            .unwrap();

        connector.attach_local_server(Router::new(), Some("127.0.0.1:3773".parse().unwrap()));

        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                let snap = connector.snapshot();
                if !snap.linked && snap.last_error.as_deref() == Some("environment_unlinked") {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("401 invalid_bearer must clear stale credential and emit environment_unlinked");

        let snap = connector.snapshot();
        assert!(
            !snap.enabled,
            "enabled must be cleared on 401 invalid_bearer"
        );
        assert!(
            snap.config.user_disabled,
            "user_disabled must be set on 401 invalid_bearer to block auto-relink"
        );
        assert!(!snap.linked);
        assert!(snap.endpoint.is_none());
        assert!(snap.cloud_user_id.is_none());
        assert!(snap.linked_email.is_none());
        assert!(snap.pending_host_request.is_none());
        {
            let persisted = connector.config.lock().clone();
            assert!(persisted.tunnel_connect_url.is_none());
            assert!(persisted.relay_issuer.is_none());
            assert!(persisted.pending_host_request.is_none());
        }
        assert!(!auth.session_is_valid(cloud_sess.session_id, now.timestamp_millis()));
        assert!(revoked_events
            .lock()
            .iter()
            .any(|(ids, reason)| *reason == "environment_unlinked"
                && ids.contains(&cloud_sess.session_id)));
        assert_eq!(idle_stops.load(Ordering::SeqCst), 1);
        // Wait briefly to confirm it stopped hammering `/api/v1/tunnel/connect`!
        let count_after = hits.load(Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(250)).await;
        assert_eq!(
            hits.load(Ordering::SeqCst),
            count_after,
            "connector must stop reconnecting after 401 invalid_bearer clears credential"
        );
        connector.shutdown();
    }

    #[tokio::test]
    async fn tunnel_401_clock_skew_retries_as_transient_and_preserves_credential() {
        use axum::{http::StatusCode, routing::get, Json, Router};
        use std::sync::atomic::{AtomicUsize, Ordering};

        // Unit assertions for HTTP status/body classification.
        assert!(is_revoked_bearer_rejection(
            401,
            Some(br#"{"code":"auth_invalid","error":"invalid_bearer","reason":"invalid_bearer"}"#)
        ));
        assert!(!is_revoked_bearer_rejection(
            401,
            Some(br#"{"code":"tunnel_proof_invalid","error":"clock_skew","reason":"clock_skew"}"#)
        ));
        assert!(!is_revoked_bearer_rejection(
            401,
            Some(br#"{"code":"tunnel_proof_invalid","error":"token_expired","reason":"token_expired"}"#)
        ));
        assert!(!is_revoked_bearer_rejection(
            401,
            Some(br#"{"code":"auth_invalid","error":"replayed_nonce","reason":"replayed_nonce"}"#)
        ));
        assert!(!is_revoked_bearer_rejection(401, Some(b"Unauthorized")));
        assert!(!is_revoked_bearer_rejection(401, None));
        assert!(!is_revoked_bearer_rejection(
            403,
            Some(br#"{"code":"auth_invalid","error":"invalid_bearer","reason":"invalid_bearer"}"#)
        ));

        let hits = Arc::new(AtomicUsize::new(0));
        let hits_clone = Arc::clone(&hits);
        let app = Router::new().route(
            "/api/v1/tunnel/connect",
            get(move || {
                let hits = Arc::clone(&hits_clone);
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    (
                        StatusCode::UNAUTHORIZED,
                        Json(json!({
                            "code": "tunnel_proof_invalid",
                            "error": "clock_skew",
                            "reason": "clock_skew",
                        })),
                    )
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let dir = tempfile::tempdir().unwrap();
        let desc = Arc::new(
            EnvironmentDescriptorService::new(dir.path().to_path_buf(), "Skew Host".into())
                .unwrap(),
        );
        let auth = Arc::new(EnvironmentAuthStore::load_or_init(dir.path()).unwrap());
        let connector = KivioLinkHostConnector::load(dir.path().to_path_buf(), desc, auth).unwrap();
        connector
            .save_config(StoredCloudLinkConfig {
                enabled: true,
                user_disabled: false,
                relay_url: format!("http://{addr}"),
                cloud_user_id: Some("user_alice".into()),
                cloud_mint_public_key: Some("pk".into()),
                environment_credential: Some("kvl_env_valid".into()),
                ..Default::default()
            })
            .unwrap();

        connector.attach_local_server(Router::new(), Some("127.0.0.1:3773".parse().unwrap()));

        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if hits.load(Ordering::SeqCst) >= 1 && connector.snapshot().last_error.is_some() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("connector should attempt tunnel connect and record transient error");

        let snap = connector.snapshot();
        assert!(snap.enabled, "clock_skew must NOT disable Kivio Link");
        assert!(
            snap.linked,
            "clock_skew must preserve environment_credential"
        );
        assert!(!snap.config.user_disabled);
        assert_ne!(snap.last_error.as_deref(), Some("environment_unlinked"));
        assert!(snap
            .last_error
            .as_deref()
            .is_some_and(|e| e.contains("clock_skew")));
        connector.shutdown();
    }

    #[tokio::test]
    async fn direct_link_fetches_email_switches_accounts_with_409_fallback_and_revokes_cloud_sessions(
    ) {
        use axum::{
            extract::State,
            http::{HeaderMap, StatusCode},
            routing::{delete, get, post},
            Json, Router,
        };
        use tokio::sync::Mutex as AsyncMutex;

        #[derive(Default)]
        struct MockState {
            owner: Option<String>,
            deleted_with_bearer: Vec<String>,
            relay_pub_pem: String,
        }

        let relay_key = EnvironmentSigningKey::generate().unwrap();
        let st = Arc::new(AsyncMutex::new(MockState {
            relay_pub_pem: relay_key.public_key_pem().to_owned(),
            ..Default::default()
        }));

        let app = Router::new()
            .route(
                "/api/v1/health",
                get(|State(st): State<Arc<AsyncMutex<MockState>>>| async move {
                    let pk = st.lock().await.relay_pub_pem.clone();
                    Json(json!({ "ok": true, "cloudMintPublicKey": pk }))
                }),
            )
            .route(
                "/api/v1/auth/me",
                get(|headers: HeaderMap| async move {
                    let auth = headers
                        .get("authorization")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("");
                    if auth == "Bearer tok_alice" {
                        (
                            StatusCode::OK,
                            Json(json!({ "user": { "userId": "user_alice", "email": "alice@example.com" } })),
                        )
                    } else {
                        // Simulate /auth/me 404 for Bob so `cloud_email` fallback is exercised!
                        (StatusCode::NOT_FOUND, Json(json!({ "ok": false })))
                    }
                }),
            )
            .route(
                "/api/v1/environments/link",
                post(
                    |State(st): State<Arc<AsyncMutex<MockState>>>,
                     headers: HeaderMap,
                     Json(_body): Json<Value>| async move {
                        let auth = headers
                            .get("authorization")
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("");
                        let mut guard = st.lock().await;
                        let (uid, cred) = if auth == "Bearer tok_alice" {
                            ("user_alice", "kvl_env_alice")
                        } else {
                            ("user_bob", "kvl_env_bob")
                        };
                        if guard.owner.as_deref().is_some_and(|o| o != uid) {
                            return (
                                StatusCode::CONFLICT,
                                Json(json!({ "code": "account_mismatch" })),
                            );
                        }
                        guard.owner = Some(uid.into());
                        (
                            StatusCode::OK,
                            Json(json!({
                                "ok": true,
                                "cloudUserId": uid,
                                "environmentCredential": cred,
                                "cloudMintPublicKey": guard.relay_pub_pem,
                            })),
                        )
                    },
                ),
            )
            .route(
                "/api/v1/environments/{env_id}",
                delete(
                    |State(st): State<Arc<AsyncMutex<MockState>>>, headers: HeaderMap| async move {
                        let auth = headers
                            .get("authorization")
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("")
                            .to_owned();
                        let mut guard = st.lock().await;
                        guard.deleted_with_bearer.push(auth);
                        guard.owner = None;
                        (StatusCode::OK, Json(json!({ "ok": true })))
                    },
                ),
            )
            .with_state(Arc::clone(&st));

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let relay_url = format!("http://{addr}");
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let dir = tempfile::tempdir().unwrap();
        let desc = Arc::new(
            EnvironmentDescriptorService::new(dir.path().to_path_buf(), "Switch Host".into())
                .unwrap(),
        );
        let auth = Arc::new(EnvironmentAuthStore::load_or_init(dir.path()).unwrap());
        let connector =
            KivioLinkHostConnector::load(dir.path().to_path_buf(), desc, Arc::clone(&auth))
                .unwrap();

        let revoked_events = Arc::new(Mutex::new(Vec::<(Vec<Uuid>, &'static str)>::new()));
        let revoked_clone = Arc::clone(&revoked_events);
        connector.set_session_revoked_listener(Arc::new(move |ids, reason| {
            revoked_clone.lock().push((ids.to_vec(), reason));
        }));

        // 1. Link as Alice -> `/auth/me` populates `linked_email = alice@example.com`.
        let snap_a = connector
            .update_host_config(KivioLinkHostUpdateInput {
                relay_url: Some(relay_url.clone()),
                cloud_token: Some("tok_alice".into()),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(snap_a.cloud_user_id.as_deref(), Some("user_alice"));
        assert_eq!(snap_a.linked_email.as_deref(), Some("alice@example.com"));

        // Seed an active cloud-connect DPoP session under Alice.
        let now = Utc::now();
        let dpop = super::super::crypto::DpopClientKeyPair::generate().unwrap();
        let (boot, _) = auth.issue_cloud_connect_credential(dpop.thumbprint(), now);
        let tok_url = "https://link.example.test/t/env/oauth/token";
        let proof = dpop
            .sign_proof("POST", tok_url, now.timestamp(), None, None)
            .unwrap();
        let alice_sess = auth
            .exchange_or_renew_oauth_token(
                &super::super::auth::OAuthTokenRequest {
                    grant_type: super::super::auth::GRANT_TYPE_TOKEN_EXCHANGE.into(),
                    subject_token: Some(boot),
                    subject_token_type: Some(super::super::auth::TOKEN_TYPE_BOOTSTRAP.into()),
                    requested_token_type: None,
                    client_label: Some("Alice Phone".into()),
                    client_device_type: None,
                    client_os: None,
                    scope: None,
                },
                Some(&proof),
                None,
                tok_url,
                None,
                |_, _| false,
                now,
            )
            .unwrap();
        assert!(auth.session_is_valid(alice_sess.session_id, now.timestamp_millis()));

        // 2. Link as Bob (server returns 409 first -> host self-unlinks with Alice's env cred & retries!).
        let snap_b = connector
            .update_host_config(KivioLinkHostUpdateInput {
                relay_url: Some(relay_url.clone()),
                cloud_token: Some("tok_bob".into()),
                cloud_email: Some("bob@example.com".into()),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(snap_b.cloud_user_id.as_deref(), Some("user_bob"));
        assert_eq!(snap_b.linked_email.as_deref(), Some("bob@example.com"));
        assert!(!auth.session_is_valid(alice_sess.session_id, now.timestamp_millis()));
        assert!(revoked_events
            .lock()
            .iter()
            .any(|(ids, reason)| *reason == "account_switched"
                && ids.contains(&alice_sess.session_id)));
        assert!(st
            .lock()
            .await
            .deleted_with_bearer
            .contains(&"Bearer kvl_env_alice".to_owned()));

        // 3. Unlink WITHOUT cloud_token -> falls back to self-unlink with `Bearer kvl_env_bob`!
        let snap_unlinked = connector
            .update_host_config(KivioLinkHostUpdateInput {
                unlink: Some(true),
                ..Default::default()
            })
            .await
            .unwrap();
        assert!(!snap_unlinked.linked);
        assert!(!snap_unlinked.enabled);
        assert!(!snap_unlinked.config.user_disabled);
        assert!(snap_unlinked.linked_email.is_none());
        assert!(st
            .lock()
            .await
            .deleted_with_bearer
            .contains(&"Bearer kvl_env_bob".to_owned()));
    }

    #[tokio::test]
    async fn late_unlink_with_mismatched_expected_cloud_user_id_is_ignored_and_label_clear_resets_to_os_hostname(
    ) {
        use axum::{extract::State, routing::post, Json, Router};
        use tokio::sync::Mutex as AsyncMutex;

        let pushed_prefs = Arc::new(AsyncMutex::new(Vec::<Value>::new()));
        let pushed_clone = Arc::clone(&pushed_prefs);
        let app =
            Router::new()
                .route(
                    "/api/v1/environments/{env_id}/preferences",
                    post(
                        |State(log): State<Arc<AsyncMutex<Vec<Value>>>>,
                         Json(body): Json<Value>| async move {
                            log.lock().await.push(body);
                            Json(json!({ "ok": true }))
                        },
                    ),
                )
                .with_state(pushed_clone);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let dir = tempfile::tempdir().unwrap();
        let desc = Arc::new(
            EnvironmentDescriptorService::new(dir.path().to_path_buf(), "My-MacBook".into())
                .unwrap(),
        );
        let auth = Arc::new(EnvironmentAuthStore::load_or_init(dir.path()).unwrap());
        let connector = KivioLinkHostConnector::load(dir.path().to_path_buf(), desc, auth).unwrap();
        connector
            .save_config(StoredCloudLinkConfig {
                enabled: true,
                relay_url: format!("http://{addr}"),
                cloud_user_id: Some("user_bob".into()),
                cloud_mint_public_key: Some("pk".into()),
                environment_credential: Some("kvl_env_bob".into()),
                label: Some("Custom Studio".into()),
                ..Default::default()
            })
            .unwrap();

        // 1. Late unlink from Alice must NOT unlink Bob's active binding.
        let still_bob = connector
            .update_host_config(KivioLinkHostUpdateInput {
                unlink: Some(true),
                expected_cloud_user_id: Some("user_alice".into()),
                ..Default::default()
            })
            .await
            .unwrap();
        assert!(still_bob.linked);
        assert_eq!(still_bob.cloud_user_id.as_deref(), Some("user_bob"));

        // 2. Clearing custom label resets snapshot label to OS hostname, sends it to `/preferences`,
        // saves cloud_link.json BEFORE the POST, notifies listeners, and does NOT bump reconcile!
        let reconcile_before = *connector.reconcile_tx.borrow();
        let notified = Arc::new(Mutex::new(Vec::<String>::new()));
        let notified_clone = Arc::clone(&notified);
        connector.set_snapshot_listener(Arc::new(move |snap| {
            notified_clone.lock().push(snap.label);
        }));
        let cleared = connector
            .update_host_config(KivioLinkHostUpdateInput {
                label: Some("   ".into()),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(cleared.label, "My-MacBook");
        assert!(cleared.config.custom_label.is_none());
        assert_eq!(
            *connector.reconcile_tx.borrow(),
            reconcile_before,
            "non-tunnel label edit must NOT drop the live tunnel"
        );
        assert_eq!(notified.lock().as_slice(), &["My-MacBook".to_owned()]);
        let prefs = pushed_prefs.lock().await;
        assert_eq!(prefs.last().unwrap()["label"], "My-MacBook");

        // 3. Matching `expected_cloud_user_id` proceeds with unlink.
        let unlinked = connector
            .update_host_config(KivioLinkHostUpdateInput {
                unlink: Some(true),
                expected_cloud_user_id: Some("user_bob".into()),
                ..Default::default()
            })
            .await
            .unwrap();
        assert!(!unlinked.linked);
        assert!(unlinked.cloud_user_id.is_none());

        // 4. `apply_link_response` never copies server-echoed label into `custom_label` when uncustomized.
        let base_cfg = StoredCloudLinkConfig::default();
        let applied = apply_link_response(
            &base_cfg,
            &format!("http://{addr}"),
            &format!("http://{addr}"),
            None,
            None,
            &json!({ "label": "My-MacBook", "environmentCredential": "kvl_env_x" }),
        );
        assert!(applied.label.is_none());
    }
}
