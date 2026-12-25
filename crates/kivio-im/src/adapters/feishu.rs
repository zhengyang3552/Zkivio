//! Feishu / Lark Open Platform adapter:
//! - Persistent WebSocket long connection (`POST /callback/ws/endpoint`) using exact `pbbp2`
//!   Protobuf binary framing via `prost` (zero public IP / zero external SDK required).
//! - Frame ACKs and multipart reassembly (`sum`/`seq`).
//! - CardKit streaming with interactive message PATCH as a compatibility path.
//! - Interactive approval card buttons (`card.action.trigger`).
//! - Inbound/outbound media download & upload.
//! - One-click QR app registration (RFC 8628 device flow).

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use futures::{SinkExt, StreamExt};
use prost::Message as ProstMessage;
use reqwest::{Method, Response};
use serde_json::{json, Value};
use tokio::sync::{mpsc, Mutex};
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_util::sync::CancellationToken;

use super::{
    read_local_media, read_response_bytes_limited, save_inbound_file, send_with_rate_limit_retry,
    ws::{backoff_delay, connect_wss},
    AdapterEvent, BoxFuture, ChannelRuntimeContext, ImOutboundClient, StreamHandle,
    IM_MAX_ATTACHMENT_BYTES, IM_MAX_UPLOAD_BYTES, IM_MEDIA_DOWNLOAD_TIMEOUT,
    IM_MEDIA_UPLOAD_TIMEOUT,
};
use crate::format::{render_qr_svg, split_markdown_chunks};
use crate::host::ImBotHost;
use crate::types::{
    ImApprovalAction, ImChannelSecrets, ImChannelStatus, ImInboundAttachment, ImInboundMessage,
    ImOutboundTarget, ImPendingAttachment, ImPlatform, ImPlatformOptions, ImQrPollResult,
    ImQrStartResult, ImTestResult,
};

// ===== Exact Feishu `pbbp2.proto` binary frame definition =====

#[derive(Clone, PartialEq, ProstMessage)]
pub struct PbHeader {
    #[prost(string, tag = "1")]
    pub key: String,
    #[prost(string, tag = "2")]
    pub value: String,
}

#[derive(Clone, PartialEq, ProstMessage)]
pub struct PbFrame {
    #[prost(uint64, tag = "1")]
    pub seq_id: u64,
    #[prost(uint64, tag = "2")]
    pub log_id: u64,
    #[prost(int32, tag = "3")]
    pub service: i32,
    /// `0` = Control (`ping`/`pong`), `1` = Data (`event`/`card`).
    #[prost(int32, tag = "4")]
    pub method: i32,
    #[prost(message, repeated, tag = "5")]
    pub headers: Vec<PbHeader>,
    #[prost(string, tag = "6")]
    pub payload_encoding: String,
    #[prost(string, tag = "7")]
    pub payload_type: String,
    #[prost(bytes = "vec", tag = "8")]
    pub payload: Vec<u8>,
    #[prost(string, tag = "9")]
    pub log_id_new: String,
}

const FRAME_METHOD_CONTROL: i32 = 0;
const FRAME_METHOD_DATA: i32 = 1;
const CARD_MARKDOWN_BYTES: usize = 22_000;
const FRAME_TTL: Duration = Duration::from_secs(60);
const MAX_PENDING_FRAMES: usize = 256;
const MAX_FRAME_PARTS: usize = 128;
const MAX_EVENT_BYTES: usize = 1024 * 1024;
const MAX_CHAT_TYPES: usize = 4096;
const WS_WRITE_TIMEOUT: Duration = Duration::from_secs(10);

impl PbFrame {
    pub fn header(&self, key: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|h| h.key == key)
            .map(|h| h.value.as_str())
    }

    pub fn set_header(&mut self, key: &str, value: impl Into<String>) {
        let val = value.into();
        if let Some(h) = self.headers.iter_mut().find(|h| h.key == key) {
            h.value = val;
        } else {
            self.headers.push(PbHeader {
                key: key.to_string(),
                value: val,
            });
        }
    }

    pub fn new_ping(service: i32) -> Self {
        Self {
            seq_id: 0,
            log_id: 0,
            service,
            method: FRAME_METHOD_CONTROL,
            headers: vec![PbHeader {
                key: "type".into(),
                value: "ping".into(),
            }],
            payload_encoding: String::new(),
            payload_type: String::new(),
            payload: Vec::new(),
            log_id_new: String::new(),
        }
    }

    fn make_ack(&self, code: u16, biz_rt_ms: u128, card_action: bool) -> Self {
        let mut ack = self.clone();
        ack.set_header("biz_rt", biz_rt_ms.to_string());
        let mut response = json!({ "code": code });
        if card_action {
            let toast = json!({ "toast": { "type": "info", "content": "已收到审批操作" } });
            response["data"] = json!(BASE64.encode(toast.to_string()));
        }
        ack.payload = response.to_string().into_bytes();
        ack
    }
}

#[derive(Default)]
struct ChatTypes(HashMap<String, (bool, Instant)>);

impl ChatTypes {
    fn record(&mut self, chat_id: &str, is_group: bool) {
        if self.0.len() == MAX_CHAT_TYPES && !self.0.contains_key(chat_id) {
            if let Some(oldest) = self
                .0
                .iter()
                .min_by_key(|(_, (_, seen_at))| *seen_at)
                .map(|(id, _)| id.clone())
            {
                self.0.remove(&oldest);
            }
        }
        self.0
            .insert(chat_id.to_owned(), (is_group, Instant::now()));
    }

    fn is_group(&self, chat_id: &str) -> bool {
        self.0.get(chat_id).is_some_and(|&(is_group, _)| is_group)
    }
}

struct MultipartFrame {
    received_at: Instant,
    parts: Vec<Option<Vec<u8>>>,
    bytes: usize,
}

#[derive(Default)]
struct ChunkCache(HashMap<String, MultipartFrame>);

impl ChunkCache {
    fn prune(&mut self, now: Instant) {
        self.0
            .retain(|_, entry| now.duration_since(entry.received_at) < FRAME_TTL);
    }

    fn assemble(&mut self, frame: &PbFrame, now: Instant) -> Option<Vec<u8>> {
        let sum = frame
            .header("sum")
            .map(str::parse::<usize>)
            .transpose()
            .ok()?
            .unwrap_or(1);
        if !(1..=MAX_FRAME_PARTS).contains(&sum) || frame.payload.len() > MAX_EVENT_BYTES {
            return None;
        }
        if sum == 1 {
            return Some(frame.payload.clone());
        }
        let id = frame.header("message_id").filter(|id| !id.is_empty())?;
        let seq = frame
            .header("seq")?
            .parse::<usize>()
            .ok()
            .filter(|&seq| seq < sum)?;
        self.prune(now);
        if self.0.len() == MAX_PENDING_FRAMES && !self.0.contains_key(id) {
            if let Some(oldest) = self
                .0
                .iter()
                .min_by_key(|(_, entry)| entry.received_at)
                .map(|(id, _)| id.clone())
            {
                self.0.remove(&oldest);
            }
        }
        let entry = self.0.entry(id.into()).or_insert_with(|| MultipartFrame {
            received_at: now,
            parts: vec![None; sum],
            bytes: 0,
        });
        if entry.parts.len() != sum {
            return None;
        }
        let slot = &mut entry.parts[seq];
        if slot.is_none() {
            entry.bytes += frame.payload.len();
            if entry.bytes > MAX_EVENT_BYTES {
                self.0.remove(id);
                return None;
            }
            *slot = Some(frame.payload.clone());
        }
        if entry.parts.iter().any(Option::is_none) {
            return None;
        }
        let entry = self.0.remove(id)?;
        let mut assembled = Vec::with_capacity(entry.bytes);
        for part in entry.parts.into_iter().flatten() {
            assembled.extend(part);
        }
        Some(assembled)
    }
}

#[derive(Debug)]
enum FeishuError {
    Rejected(String),
    Other(String),
}

impl From<FeishuError> for String {
    fn from(error: FeishuError) -> Self {
        match error {
            FeishuError::Rejected(message) | FeishuError::Other(message) => message,
        }
    }
}

fn is_feishu_invalid_token(status: reqwest::StatusCode, code: Option<i64>) -> bool {
    status == reqwest::StatusCode::UNAUTHORIZED
        || matches!(code, Some(99991661 | 99991663 | 99991668 | 99991671))
}

async fn parse_feishu_api_response(
    resp: Response,
    operation: &str,
) -> Result<Value, (FeishuError, bool)> {
    let status = resp.status();
    let data: Value = resp.json().await.map_err(|err| {
        (
            FeishuError::Other(format!("{operation}响应解析失败 ({status}): {err}")),
            status == reqwest::StatusCode::UNAUTHORIZED,
        )
    })?;
    let code = data["code"].as_i64();
    if status.is_success() && code == Some(0) {
        return Ok(data);
    }
    let token_invalid = is_feishu_invalid_token(status, code);
    let msg = data["msg"].as_str().unwrap_or("unknown error");
    let message = format!("{operation}失败 ({status}, code={}): {msg}", data["code"]);
    // Only a confirmed rejection makes it safe to create a second message.
    let err = if (status.is_success() || status.is_client_error())
        && !matches!(status.as_u16(), 408 | 429)
        && code.is_some_and(|code| code != 0)
    {
        FeishuError::Rejected(message)
    } else {
        FeishuError::Other(message)
    };
    Err((err, token_invalid))
}

async fn feishu_api_response(resp: Response, operation: &str) -> Result<Value, FeishuError> {
    parse_feishu_api_response(resp, operation)
        .await
        .map_err(|(err, _)| err)
}

struct CachedTenantToken {
    token: String,
    expires_at: SystemTime,
}

struct FeishuOutbound {
    http: reqwest::Client,
    api_base: String,
    app_id: String,
    app_secret: String,
    token_cache: Mutex<Option<Arc<CachedTenantToken>>>,
}

impl FeishuOutbound {
    async fn tenant_access_token_arc(&self) -> Result<Arc<CachedTenantToken>, String> {
        let mut guard = self.token_cache.lock().await;
        if let Some(ref cached) = *guard {
            if SystemTime::now() + Duration::from_secs(120) < cached.expires_at {
                return Ok(Arc::clone(cached));
            }
        }
        let url = format!(
            "{}/open-apis/auth/v3/tenant_access_token/internal",
            self.api_base
        );
        let resp = self
            .http
            .post(&url)
            .timeout(Duration::from_secs(15))
            .json(&json!({
                "app_id": self.app_id,
                "app_secret": self.app_secret,
            }))
            .send()
            .await
            .map_err(|e| format!("获取飞书 tenant_access_token 失败: {e}"))?;
        let data: Value = resp
            .json()
            .await
            .map_err(|e| format!("解析飞书鉴权响应失败: {e}"))?;
        let code = data.get("code").and_then(Value::as_i64).unwrap_or(-1);
        if code != 0 {
            let msg = data.get("msg").and_then(Value::as_str).unwrap_or("unknown");
            return Err(format!("飞书鉴权失败 (code={code}): {msg}"));
        }
        let token = data
            .get("tenant_access_token")
            .and_then(Value::as_str)
            .ok_or("飞书响应缺少 tenant_access_token")?
            .to_string();
        let expire_secs = data.get("expire").and_then(Value::as_u64).unwrap_or(7200);
        let cached = Arc::new(CachedTenantToken {
            token,
            expires_at: SystemTime::now() + Duration::from_secs(expire_secs),
        });
        *guard = Some(Arc::clone(&cached));
        Ok(cached)
    }

    async fn tenant_access_token(&self) -> Result<String, String> {
        Ok(self.tenant_access_token_arc().await?.token.clone())
    }

    async fn invalidate_token(&self, rejected: &Arc<CachedTenantToken>) {
        let mut guard = self.token_cache.lock().await;
        if guard
            .as_ref()
            .is_some_and(|cached| Arc::ptr_eq(cached, rejected))
        {
            *guard = None;
        }
    }

    async fn call_api(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
        operation: &str,
    ) -> Result<Value, FeishuError> {
        let mut can_retry_auth = true;
        loop {
            let token = self
                .tenant_access_token_arc()
                .await
                .map_err(FeishuError::Other)?;
            let mut request = self
                .http
                .request(method.clone(), format!("{}{path}", self.api_base))
                .bearer_auth(&token.token)
                .timeout(Duration::from_secs(20));
            if let Some(ref body) = body {
                request = request.json(body);
            }
            let resp = send_with_rate_limit_retry(request)
                .await
                .map_err(|err| FeishuError::Other(format!("{operation}失败: {err}")))?;
            match parse_feishu_api_response(resp, operation).await {
                Ok(data) => return Ok(data),
                Err((_, true)) if can_retry_auth => {
                    self.invalidate_token(&token).await;
                    can_retry_auth = false;
                }
                Err((err, _)) => return Err(err),
            }
        }
    }

    async fn fetch_bot_info(&self) -> Result<Value, String> {
        self.call_api(
            Method::GET,
            "/open-apis/bot/v3/info",
            None,
            "获取飞书机器人信息",
        )
        .await
        .map_err(String::from)
    }

    async fn load_reply(
        &self,
        msg: &mut ImInboundMessage,
        parent_id: &str,
        bot_open_id: Option<&str>,
    ) {
        let Some(item) = self.fetch_quoted_message(parent_id).await else {
            return;
        };
        // The bot's own cards have an author even if the card body isn't readable as text.
        let sender = item["sender"]["id"].as_str().filter(|id| !id.is_empty());
        msg.mentioned_bot |= is_bot_id(sender, bot_open_id) || sender == Some(self.app_id.as_str());
        msg.quoted_sender = sender.map(str::to_owned);
        let Some(content) = item["body"]["content"]
            .as_str()
            .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
        else {
            return;
        };
        let mentions = item["mentions"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        let include_media = !msg.text.trim().is_empty() && msg.pending_attachments.is_empty();
        let text = match item["msg_type"].as_str().or(item["message_type"].as_str()) {
            Some("post") => {
                let (text, media, _, _) = parse_post(&content, parent_id, mentions, None);
                if include_media {
                    msg.pending_attachments = media;
                }
                text
            }
            Some("text") | None => {
                render_mentions(content["text"].as_str().unwrap_or_default(), mentions, None)
            }
            Some(kind) if include_media => {
                msg.pending_attachments
                    .extend(message_resource(&content, parent_id, kind));
                return;
            }
            _ => return,
        };
        let text = text.trim();
        msg.quoted_text = (!text.is_empty()).then(|| text.chars().take(1200).collect());
    }

    async fn fetch_quoted_message(&self, parent_id: &str) -> Option<Value> {
        if !is_feishu_message_id(parent_id) {
            return None;
        }
        let path = format!("/open-apis/im/v1/messages/{parent_id}");
        let response = tokio::time::timeout(
            Duration::from_secs(4),
            self.call_api(Method::GET, &path, None, "获取飞书引用消息"),
        )
        .await
        .ok()?
        .ok()?;
        response["data"]["items"].as_array()?.first().cloned()
    }

    async fn send_im_message(
        &self,
        target: &ImOutboundTarget,
        msg_type: &str,
        content_json: String,
    ) -> Result<String, FeishuError> {
        let mut body = json!({"msg_type": msg_type, "content": content_json});
        let path = if let Some(root) = target.thread_id.as_deref() {
            if !root.strip_prefix("om_").is_some_and(is_feishu_message_id) {
                return Err(FeishuError::Other("无效的飞书话题根消息 ID".into()));
            }
            body["reply_in_thread"] = json!(true);
            format!("/open-apis/im/v1/messages/{root}/reply")
        } else {
            let receive_id_type = if target.chat_id.starts_with("ou_") {
                "open_id"
            } else if target.chat_id.starts_with("on_") {
                "union_id"
            } else {
                "chat_id"
            };
            body["receive_id"] = json!(target.chat_id);
            format!("/open-apis/im/v1/messages?receive_id_type={receive_id_type}")
        };
        let data = self
            .call_api(Method::POST, &path, Some(body), "飞书发送消息")
            .await?;
        Ok(data["data"]["message_id"]
            .as_str()
            .unwrap_or_default()
            .to_owned())
    }

    async fn send_card_chunk(&self, target: &ImOutboundTarget, chunk: &str) -> Result<(), String> {
        let card = build_markdown_card(chunk, false, false);
        match self.send_im_message(target, "interactive", card).await {
            Ok(_) => Ok(()),
            Err(FeishuError::Rejected(_)) => {
                let plain = json!({ "text": chunk }).to_string();
                self.send_im_message(target, "text", plain).await?;
                Ok(())
            }
            Err(FeishuError::Other(err)) => Err(err),
        }
    }

    async fn patch_card_message(
        &self,
        message_id: &str,
        card_json: String,
    ) -> Result<(), FeishuError> {
        self.call_api(
            Method::PATCH,
            &format!("/open-apis/im/v1/messages/{message_id}"),
            Some(json!({ "content": card_json })),
            "飞书更新交互卡片",
        )
        .await?;
        Ok(())
    }

    async fn create_streaming_card(&self, markdown: &str) -> Result<String, String> {
        let data = self.call_api(
            Method::POST,
            "/open-apis/cardkit/v1/cards",
            Some(json!({ "type": "card_json", "data": build_markdown_card(markdown, true, false) })),
            "飞书创建 CardKit 卡片",
        ).await?;
        data["data"]["card_id"]
            .as_str()
            .filter(|id| !id.is_empty())
            .map(str::to_owned)
            .ok_or_else(|| "飞书 CardKit 响应缺少 card_id".into())
    }

    async fn update_streaming_card(
        &self,
        card_id: &str,
        text: &str,
        sequence: i64,
    ) -> Result<(), FeishuError> {
        self.call_api(
            Method::PUT,
            &format!("/open-apis/cardkit/v1/cards/{card_id}/elements/md_body/content"),
            Some(json!({ "content": text, "sequence": sequence })),
            "飞书更新 CardKit 正文",
        )
        .await?;
        Ok(())
    }

    async fn close_streaming_card(&self, card_id: &str, sequence: i64) -> Result<(), String> {
        let settings = json!({ "config": { "streaming_mode": false } }).to_string();
        self.call_api(
            Method::PATCH,
            &format!("/open-apis/cardkit/v1/cards/{card_id}/settings"),
            Some(json!({ "settings": settings, "sequence": sequence })),
            "飞书结束 CardKit 流式更新",
        )
        .await?;
        Ok(())
    }

    async fn fetch_ws_endpoint(&self) -> Result<(String, u64), String> {
        let url = format!("{}/callback/ws/endpoint", self.api_base);
        let resp = self
            .http
            .post(&url)
            .header("locale", "zh")
            .timeout(Duration::from_secs(15))
            .json(&json!({
                "AppID": self.app_id,
                "AppSecret": self.app_secret,
            }))
            .send()
            .await
            .map_err(|e| format!("获取飞书长连接地址失败: {e}"))?;
        let data: Value = resp
            .json()
            .await
            .map_err(|e| format!("解析飞书长连接地址响应失败: {e}"))?;
        let code = data.get("code").and_then(Value::as_i64).unwrap_or(-1);
        if code != 0 {
            let msg = data.get("msg").and_then(Value::as_str).unwrap_or("unknown");
            return Err(format!("飞书长连接协商失败 (code={code}): {msg}"));
        }
        let ws_url = data
            .pointer("/data/URL")
            .and_then(Value::as_str)
            .ok_or("飞书长连接响应缺少 data.URL（请确认已在飞书后台开启「长连接接收事件」）")?
            .to_string();
        let ping_secs = data
            .pointer("/data/ClientConfig")
            .and_then(ping_interval_secs)
            .unwrap_or(90);
        Ok((ws_url, ping_secs))
    }
}

fn ping_interval_secs(config: &Value) -> Option<u64> {
    config["PingInterval"]
        .as_u64()
        .filter(|secs| (1..=3600).contains(secs))
}

fn markdown_json_char_bytes(ch: char) -> usize {
    // Card JSON is encoded again as a string in the request body.
    match ch {
        '"' | '\\' => 4,
        '\n' | '\r' | '\t' | '\u{8}' | '\u{c}' => 3,
        '\u{0}'..='\u{1f}' => 7,
        _ => ch.len_utf8(),
    }
}

fn card_markdown_prefix(markdown: &str) -> &str {
    let mut remaining = CARD_MARKDOWN_BYTES;
    for (idx, ch) in markdown.char_indices() {
        let size = markdown_json_char_bytes(ch);
        if size > remaining {
            return &markdown[..idx];
        }
        remaining -= size;
    }
    markdown
}

fn split_card_markdown(markdown: &str) -> Vec<String> {
    let mut result = Vec::new();
    for chunk in split_markdown_chunks(markdown, CARD_MARKDOWN_BYTES) {
        if card_markdown_prefix(&chunk).len() == chunk.len() {
            result.push(chunk);
        } else {
            // Reuse fence-aware splitting with a limit that also covers newlines it inserts.
            let max_char_bytes = chunk
                .chars()
                .map(markdown_json_char_bytes)
                .max()
                .unwrap_or(1)
                .max(markdown_json_char_bytes('\n'));
            result.extend(split_markdown_chunks(
                &chunk,
                CARD_MARKDOWN_BYTES / max_char_bytes,
            ));
        }
    }
    result
}

fn build_markdown_card(markdown: &str, streaming_mode: bool, show_generating: bool) -> String {
    let body = if show_generating {
        format!("{markdown}\n\n*正在生成…*")
    } else {
        markdown.to_string()
    };
    let mut card = json!({
        "schema": "2.0",
        "config": {
            "wide_screen_mode": true,
            "update_multi": true,
        },
        "body": {
            "elements": [{ "tag": "markdown", "content": body }]
        }
    });
    if streaming_mode {
        card["config"]["streaming_mode"] = json!(true);
        card["body"]["elements"][0]["element_id"] = json!("md_body");
    }
    card.to_string()
}

fn build_approval_card(text: &str, thread_key: &str, actions: &[ImApprovalAction]) -> String {
    let buttons: Vec<Value> = actions
        .iter()
        .enumerate()
        .map(|(idx, action)| {
            let btn_type = if action.payload.starts_with("deny:") {
                "danger"
            } else if idx == 0 {
                "primary"
            } else {
                "default"
            };
            json!({
                "tag": "button",
                "text": { "tag": "plain_text", "content": action.label },
                "type": btn_type,
                "value": { "kivio_action": action.payload, "thread_key": thread_key },
            })
        })
        .collect();
    json!({
        "config": { "wide_screen_mode": true },
        "header": {
            "title": { "tag": "plain_text", "content": "工具执行审批请求" },
            "template": "orange",
        },
        "elements": [
            {
                "tag": "markdown",
                "content": text,
            },
            {
                "tag": "action",
                "actions": buttons,
            }
        ]
    })
    .to_string()
}

impl ImOutboundClient for FeishuOutbound {
    fn platform(&self) -> ImPlatform {
        ImPlatform::Feishu
    }

    fn send_reaction<'a>(
        &'a self,
        target: &'a ImOutboundTarget,
        emoji: &'a str,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let Some(id) = target
                .reply_to_message_id
                .as_deref()
                .filter(|id| is_feishu_message_id(id))
            else {
                return;
            };
            let path = format!("/open-apis/im/v1/messages/{id}/reactions");
            let result = tokio::time::timeout(
                Duration::from_secs(5),
                self.call_api(
                    Method::POST,
                    &path,
                    Some(json!({"reaction_type": {"emoji_type": emoji}})),
                    "发送飞书表情回复",
                ),
            )
            .await;
            if !matches!(result, Ok(Ok(_))) {
                eprintln!("[im] Feishu reaction failed");
            }
        })
    }

    fn send_text<'a>(
        &'a self,
        target: &'a ImOutboundTarget,
        text: &'a str,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            for chunk in split_card_markdown(text) {
                self.send_card_chunk(target, &chunk).await?;
            }
            Ok(())
        })
    }

    fn download_pending_attachment<'a>(
        &'a self,
        pending: &'a ImPendingAttachment,
        inbox_dir: &'a Path,
    ) -> BoxFuture<'a, Result<Option<ImInboundAttachment>, String>> {
        Box::pin(async move {
            let message_id = pending.extra["message_id"]
                .as_str()
                .ok_or("飞书附件缺少消息 ID")?;
            let resource_type = pending.extra["type"]
                .as_str()
                .filter(|kind| matches!(*kind, "image" | "file"))
                .ok_or("飞书附件类型无效")?;
            let mut url =
                reqwest::Url::parse(&format!("{}/open-apis/im/v1/messages/", self.api_base))
                    .map_err(|err| err.to_string())?;
            url.path_segments_mut()
                .map_err(|()| "飞书附件地址无效")?
                .pop_if_empty()
                .extend([message_id, "resources", &pending.url_or_key]);
            url.query_pairs_mut().append_pair("type", resource_type);
            let mut can_retry_auth = true;
            let resp = loop {
                let token = self.tenant_access_token_arc().await?;
                let resp = send_with_rate_limit_retry(
                    self.http
                        .get(url.clone())
                        .bearer_auth(&token.token)
                        .timeout(IM_MEDIA_DOWNLOAD_TIMEOUT),
                )
                .await
                .map_err(|err| format!("飞书下载附件失败: {}", err.without_url()))?;
                if resp.status() == reqwest::StatusCode::UNAUTHORIZED && can_retry_auth {
                    self.invalidate_token(&token).await;
                    can_retry_auth = false;
                    continue;
                }
                break resp;
            };
            if !resp.status().is_success() {
                return Err(format!("飞书下载附件失败 (HTTP {})", resp.status()));
            }
            let mime_type = if resource_type == "image" {
                Some("image/png".to_owned())
            } else {
                resp.headers()
                    .get(reqwest::header::CONTENT_TYPE)
                    .and_then(|value| value.to_str().ok())
                    .filter(|mime| *mime != "application/octet-stream")
                    .map(str::to_owned)
                    .or_else(|| pending.mime_type.clone())
            };
            let bytes = read_response_bytes_limited(resp, IM_MAX_ATTACHMENT_BYTES).await?;
            save_inbound_file(inbox_dir, &pending.file_name, mime_type.as_deref(), &bytes)
                .await
                .map(Some)
        })
    }

    fn start_stream<'a>(
        &'a self,
        target: &'a ImOutboundTarget,
        initial_text: &'a str,
    ) -> BoxFuture<'a, Result<Option<StreamHandle>, String>> {
        Box::pin(async move {
            let preview = card_markdown_prefix(initial_text);
            let (platform_id, used_fallback_message) =
                match self.create_streaming_card(preview).await {
                    Ok(card_id) => {
                        let content = json!({ "type": "card", "data": { "card_id": card_id } });
                        self.send_im_message(target, "interactive", content.to_string())
                            .await?;
                        (card_id, false)
                    }
                    Err(_) => {
                        let card = build_markdown_card(preview, false, true);
                        let message_id = self.send_im_message(target, "interactive", card).await?;
                        (message_id, true)
                    }
                };
            Ok(Some(StreamHandle {
                platform_id,
                draft_id: 0,
                used_fallback_message,
                ..Default::default()
            }))
        })
    }

    fn update_stream<'a>(
        &'a self,
        _target: &'a ImOutboundTarget,
        handle: &'a mut StreamHandle,
        full_text: &'a str,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            if handle.platform_id.is_empty() {
                return Ok(());
            }
            let preview = card_markdown_prefix(full_text);
            if handle.used_fallback_message {
                let card = build_markdown_card(preview, false, true);
                return self
                    .patch_card_message(&handle.platform_id, card)
                    .await
                    .map_err(String::from);
            }
            // Advance before sending so an indeterminate response cannot cause sequence reuse.
            handle.draft_id += 1;
            self.update_streaming_card(&handle.platform_id, preview, handle.draft_id)
                .await
                .map_err(String::from)
        })
    }

    fn finish_stream<'a>(
        &'a self,
        target: &'a ImOutboundTarget,
        handle: StreamHandle,
        final_text: &'a str,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let chunks = split_card_markdown(final_text);
            let mut closed = Ok(());
            let updated = if handle.used_fallback_message {
                match chunks.first().filter(|_| !handle.platform_id.is_empty()) {
                    Some(first) => {
                        let card = build_markdown_card(first, false, false);
                        Some(self.patch_card_message(&handle.platform_id, card).await)
                    }
                    None => None,
                }
            } else {
                let mut sequence = handle.draft_id + 1;
                let updated = if let Some(first) = chunks.first() {
                    let result = self
                        .update_streaming_card(&handle.platform_id, first, sequence)
                        .await;
                    sequence += 1;
                    Some(result)
                } else {
                    None
                };
                closed = self
                    .close_streaming_card(&handle.platform_id, sequence)
                    .await;
                updated
            };
            let skip_first = match updated {
                Some(Ok(())) => true,
                Some(Err(FeishuError::Other(err))) => {
                    closed = Err(err);
                    true
                }
                Some(Err(FeishuError::Rejected(_))) | None => false,
            };
            for chunk in chunks.iter().skip(usize::from(skip_first)) {
                self.send_card_chunk(target, chunk).await?;
            }
            closed
        })
    }

    fn send_approval_prompt<'a>(
        &'a self,
        target: &'a ImOutboundTarget,
        text: &'a str,
        actions: &'a [ImApprovalAction],
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let thread_key = feishu_thread_key(&target.chat_id, target.thread_id.as_deref());
            let card = build_approval_card(card_markdown_prefix(text), &thread_key, actions);
            self.send_im_message(target, "interactive", card).await?;
            Ok(())
        })
    }

    fn send_media_file<'a>(
        &'a self,
        target: &'a ImOutboundTarget,
        file_path: &'a Path,
        caption: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let token = self.tenant_access_token().await?;
            let file_name = file_path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("image.png")
                .to_string();
            let bytes = read_local_media(file_path, IM_MAX_ATTACHMENT_BYTES).await?;
            // Larger pictures are valid attachments even when image previews are not possible.
            let mime = super::media_mime(file_path, &bytes);
            let is_image = bytes.len() <= IM_MAX_UPLOAD_BYTES
                && matches!(
                    mime.as_str(),
                    "image/png"
                        | "image/jpeg"
                        | "image/webp"
                        | "image/gif"
                        | "image/bmp"
                        | "image/x-icon"
                        | "image/vnd.microsoft.icon"
                        | "image/tiff"
                        | "image/heic"
                );
            let (path, kind, key_field, form) = if is_image {
                (
                    "/open-apis/im/v1/images",
                    "image",
                    "image_key",
                    reqwest::multipart::Form::new().text("image_type", "message"),
                )
            } else {
                (
                    "/open-apis/im/v1/files",
                    "file",
                    "file_key",
                    reqwest::multipart::Form::new()
                        .text("file_type", "stream")
                        .text("file_name", file_name.clone()),
                )
            };
            let form = form.part(
                kind,
                reqwest::multipart::Part::bytes(bytes)
                    .file_name(file_name)
                    .mime_str(&mime)
                    .map_err(|_| "飞书附件 MIME 类型无效")?,
            );
            let resp = self
                .http
                .post(format!("{}{path}", self.api_base))
                .bearer_auth(&token)
                .timeout(IM_MEDIA_UPLOAD_TIMEOUT)
                .multipart(form)
                .send()
                .await
                .map_err(|err| format!("飞书上传附件失败: {err}"))?;
            let data = feishu_api_response(resp, "飞书上传附件").await?;
            let key = data["data"][key_field]
                .as_str()
                .filter(|key| !key.trim().is_empty())
                .ok_or_else(|| format!("飞书上传响应缺少 {key_field}"))?;
            let content = json!({ key_field: key }).to_string();
            let message_id = self.send_im_message(target, kind, content).await?;
            if message_id.trim().is_empty() {
                return Err(super::uncertain_delivery("飞书附件发送回执缺少 message_id"));
            }
            if let Some(caption) = caption.filter(|text| !text.trim().is_empty()) {
                self.send_text(target, caption).await?;
            }
            Ok(())
        })
    }
}

pub async fn test_connection(
    http: &reqwest::Client,
    secrets: &ImChannelSecrets,
    options: &ImPlatformOptions,
) -> ImTestResult {
    let client = FeishuOutbound {
        http: http.clone(),
        api_base: options.feishu_api_base().to_string(),
        app_id: secrets.app_id.as_deref().unwrap_or("").trim().to_string(),
        app_secret: secrets
            .app_secret
            .as_deref()
            .unwrap_or("")
            .trim()
            .to_string(),
        token_cache: Mutex::new(None),
    };
    if let Err(err) = client.tenant_access_token().await {
        return ImTestResult {
            ok: false,
            message: err,
            bot_username: None,
        };
    }
    match client.fetch_ws_endpoint().await {
        Ok((_url, ping)) => ImTestResult {
            ok: true,
            message: format!("飞书鉴权与长连接端点校验通过（心跳周期 {ping}s）"),
            bot_username: Some(client.app_id.clone()),
        },
        Err(err) => ImTestResult {
            ok: false,
            message: err,
            bot_username: None,
        },
    }
}

pub fn spawn(
    ctx: ChannelRuntimeContext,
    events_tx: mpsc::UnboundedSender<AdapterEvent>,
    cancel: CancellationToken,
) -> Arc<dyn ImOutboundClient> {
    let outbound = Arc::new(FeishuOutbound {
        http: ctx.http.clone(),
        api_base: ctx.config.platform_options.feishu_api_base().to_string(),
        app_id: ctx
            .secrets
            .app_id
            .as_deref()
            .unwrap_or("")
            .trim()
            .to_string(),
        app_secret: ctx
            .secrets
            .app_secret
            .as_deref()
            .unwrap_or("")
            .trim()
            .to_string(),
        token_cache: Mutex::new(None),
    });
    let channel_id = ctx.config.id.clone();
    let runner_out = Arc::clone(&outbound);
    let host = Arc::clone(&ctx.host);

    host.runtime_handle().spawn(async move {
        let mut attempt = 0u32;
        let mut chat_types = ChatTypes::default();
        let mut bot_identity: Option<(String, String)> = None;
        loop {
            if cancel.is_cancelled() {
                break;
            }
            let _ = events_tx.send(AdapterEvent::Status {
                status: if attempt == 0 {
                    ImChannelStatus::Connecting
                } else {
                    ImChannelStatus::Reconnecting
                },
                error: None,
                bot_username: Some(
                    bot_identity
                        .as_ref()
                        .map(|(_, name)| name.clone())
                        .unwrap_or_else(|| runner_out.app_id.clone()),
                ),
                reconnect_attempt: attempt,
            });
            let started = Instant::now();
            match run_feishu_session(
                host.as_ref(),
                &channel_id,
                &runner_out,
                &mut chat_types,
                &mut bot_identity,
                &events_tx,
                &cancel,
                &mut attempt,
            )
            .await
            {
                Ok(()) => break,
                Err(err) => {
                    if started.elapsed() >= Duration::from_secs(60) {
                        attempt = 0;
                    }
                    attempt = attempt.saturating_add(1);
                    let _ = events_tx.send(AdapterEvent::Status {
                        status: ImChannelStatus::Reconnecting,
                        error: Some(err),
                        bot_username: Some(
                            bot_identity
                                .as_ref()
                                .map(|(_, name)| name.clone())
                                .unwrap_or_else(|| runner_out.app_id.clone()),
                        ),
                        reconnect_attempt: attempt,
                    });
                    tokio::select! {
                        _ = cancel.cancelled() => break,
                        _ = tokio::time::sleep(backoff_delay(attempt)) => {}
                    }
                }
            }
        }
        let _ = events_tx.send(AdapterEvent::Status {
            status: ImChannelStatus::Disconnected,
            error: None,
            bot_username: Some(runner_out.app_id.clone()),
            reconnect_attempt: 0,
        });
    });

    outbound
}

async fn run_feishu_session(
    host: &dyn ImBotHost,
    channel_id: &str,
    client: &Arc<FeishuOutbound>,
    chat_types: &mut ChatTypes,
    bot_identity: &mut Option<(String, String)>,
    events_tx: &mpsc::UnboundedSender<AdapterEvent>,
    cancel: &CancellationToken,
    attempt: &mut u32,
) -> Result<(), String> {
    let Some((endpoint, bot_info)) = cancel
        .run_until_cancelled(async {
            tokio::join!(client.fetch_ws_endpoint(), client.fetch_bot_info())
        })
        .await
    else {
        return Ok(());
    };
    let (ws_url, mut ping_secs) = endpoint?;
    match bot_info {
        Ok(info) => {
            let bot = info.get("bot").unwrap_or(&info["data"]["bot"]);
            let open_id = bot["open_id"]
                .as_str()
                .map(str::trim)
                .filter(|id| !id.is_empty());
            let app_name = bot["app_name"]
                .as_str()
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .unwrap_or(&client.app_id);
            if let Some(open_id) = open_id {
                *bot_identity = Some((open_id.to_owned(), app_name.to_owned()));
            } else if bot_identity.is_none() {
                return Err("飞书机器人信息缺少 open_id，无法识别群聊 @ 提及".into());
            }
        }
        Err(err) => {
            if bot_identity.is_none() {
                return Err(format!("获取飞书机器人信息失败: {err}"));
            }
        }
    }
    let bot_open_id = bot_identity.as_ref().map(|(id, _)| id.as_str());
    let bot_name = bot_identity
        .as_ref()
        .map(|(_, name)| name.as_str())
        .unwrap_or(&client.app_id);
    let service_id: i32 = url::Url::parse(&ws_url)
        .ok()
        .and_then(|u| {
            u.query_pairs()
                .find(|(k, _)| k == "service_id")
                .and_then(|(_, v)| v.parse::<i32>().ok())
        })
        .unwrap_or(0);

    let Some(ws_stream) = cancel.run_until_cancelled(connect_wss(host, &ws_url)).await else {
        return Ok(());
    };
    let (mut ws_sink, mut ws_source) = ws_stream?.split();
    let _ = events_tx.send(AdapterEvent::Status {
        status: ImChannelStatus::Connected,
        error: None,
        bot_username: Some(bot_name.to_owned()),
        reconnect_attempt: 0,
    });

    let mut last_pong = Instant::now();
    let mut next_ping = last_pong + Duration::from_secs(ping_secs);
    let mut prune_tick = tokio::time::interval_at((last_pong + FRAME_TTL).into(), FRAME_TTL);
    prune_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut chunk_cache = ChunkCache::default();

    loop {
        let pong_deadline = last_pong + Duration::from_secs(ping_secs * 2 + 10);
        tokio::select! {
            _ = cancel.cancelled() => {
                let _ = tokio::time::timeout(WS_WRITE_TIMEOUT, ws_sink.close()).await;
                return Ok(());
            }
            _ = tokio::time::sleep_until(pong_deadline.into()) => {
                return Err("飞书长连接心跳超时".into());
            }
            _ = prune_tick.tick() => chunk_cache.prune(Instant::now()),
            _ = tokio::time::sleep_until(next_ping.into()) => {
                let ping_bytes = PbFrame::new_ping(service_id).encode_to_vec();
                tokio::time::timeout(WS_WRITE_TIMEOUT, ws_sink.send(WsMessage::Binary(ping_bytes.into())))
                    .await.map_err(|_| "飞书心跳发送超时")?
                    .map_err(|err| format!("飞书心跳发送失败: {err}"))?;
                next_ping = Instant::now() + Duration::from_secs(ping_secs);
            }
            next = ws_source.next() => {
                let msg = next.ok_or("飞书长连接已被服务端关闭")?
                    .map_err(|err| format!("飞书长连接读取异常: {err}"))?;
                match msg {
                    WsMessage::Binary(bytes) => {
                        let Ok(frame) = PbFrame::decode(bytes.as_ref()) else {
                            continue;
                        };
                        if frame.method == FRAME_METHOD_CONTROL && frame.header("type") == Some("pong") {
                            *attempt = 0;
                            last_pong = Instant::now();
                            if let Some(new_interval) = pong_ping_interval(&frame.payload).filter(|&secs| secs != ping_secs) {
                                ping_secs = new_interval;
                                next_ping = last_pong + Duration::from_secs(ping_secs);
                            }
                        }
                        if frame.method != FRAME_METHOD_DATA {
                            continue;
                        }
                        let received_at = Instant::now();
                        let Some(payload) = chunk_cache.assemble(&frame, received_at) else {
                            continue;
                        };
                        let payload = serde_json::from_slice::<Value>(&payload);
                        let card_action = frame.header("type") == Some("card")
                            || payload.as_ref().is_ok_and(|event| feishu_event_type(event) == "card.action.trigger");
                        let ack = frame.make_ack(200, received_at.elapsed().as_millis(), card_action);
                        tokio::time::timeout(WS_WRITE_TIMEOUT, ws_sink.send(WsMessage::Binary(ack.encode_to_vec().into())))
                            .await.map_err(|_| "飞书 ACK 回包超时")?
                            .map_err(|err| format!("飞书 ACK 回包失败: {err}"))?;
                        if let Ok(payload) = payload {
                            if let Some(mut inbound) = parse_feishu_event(channel_id, &payload, bot_open_id, chat_types) {
                                if let Some(parent_id) = payload
                                    .pointer("/event/message/parent_id")
                                    .and_then(Value::as_str)
                                    .filter(|id| !id.trim().is_empty())
                                    .map(str::to_owned)
                                {
                                    // 异步拉取引用消息，避免 4 秒 HTTP 查询阻塞后续 WS 事件的 3 秒 ACK 窗口。
                                    let client = Arc::clone(client);
                                    let events_tx = events_tx.clone();
                                    let cancel = cancel.clone();
                                    let bot_open_id = bot_open_id.map(str::to_owned);
                                    tokio::spawn(async move {
                                        if cancel
                                            .run_until_cancelled(client.load_reply(
                                                &mut inbound,
                                                &parent_id,
                                                bot_open_id.as_deref(),
                                            ))
                                            .await
                                            .is_some()
                                        {
                                            let _ = events_tx.send(AdapterEvent::Inbound(inbound));
                                        }
                                    });
                                } else {
                                    let _ = events_tx.send(AdapterEvent::Inbound(inbound));
                                }
                            }
                        }
                    }
                    WsMessage::Ping(p) => {
                        tokio::time::timeout(WS_WRITE_TIMEOUT, ws_sink.send(WsMessage::Pong(p)))
                            .await.map_err(|_| "飞书 WebSocket Pong 发送超时")?
                            .map_err(|err| format!("飞书 WebSocket Pong 发送失败: {err}"))?;
                    }
                    WsMessage::Close(_) => return Err("飞书长连接收到 Close 帧".into()),
                    _ => {}
                }
            }
        }
    }
}

fn pong_ping_interval(payload: &[u8]) -> Option<u64> {
    let data = serde_json::from_slice::<Value>(payload).ok()?;
    ping_interval_secs(data.get("ClientConfig").unwrap_or(&data))
}

fn feishu_event_type(payload: &Value) -> &str {
    payload["header"]["event_type"].as_str().unwrap_or_default()
}

fn is_feishu_message_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

fn is_bot_id(id: Option<&str>, bot_open_id: Option<&str>) -> bool {
    id.zip(bot_open_id).is_some_and(|(id, bot)| id == bot)
}

fn mention_open_id(mention: &Value) -> Option<&str> {
    mention["id"]["open_id"]
        .as_str()
        .or_else(|| mention["id"].as_str())
}

fn is_at_all_mention(mention: &Value) -> bool {
    mention["key"].as_str() == Some("@_all") || mention_open_id(mention) == Some("all")
}

fn render_mentions(text: &str, mentions: &[Value], bot_open_id: Option<&str>) -> String {
    let mut output = String::with_capacity(text.len());
    let mut cursor = 0;
    for (position, _) in text.match_indices('@') {
        if position < cursor {
            continue;
        }
        let matched = mentions
            .iter()
            .filter_map(|mention| {
                let key = mention["key"].as_str().filter(|&key| !key.is_empty())?;
                let tail = text[position..].strip_prefix(key)?;
                // User placeholders are numbered. An unknown @_user_12 must not become "2".
                if key.starts_with("@_user_") && tail.starts_with(|c: char| c.is_ascii_digit()) {
                    return None;
                }
                Some((key, mention))
            })
            .max_by_key(|(key, _)| key.len());
        if let Some((key, mention)) = matched {
            output.push_str(&text[cursor..position]);
            cursor = position + key.len();
            if !is_at_all_mention(mention) && is_bot_id(mention_open_id(mention), bot_open_id) {
                continue;
            }
            if let Some(name) = mention["name"]
                .as_str()
                .map(str::trim)
                .filter(|name| !name.is_empty())
            {
                output.push('@');
                output.push_str(name.trim_start_matches('@'));
            } else {
                output.push_str(key);
            }
        }
    }
    output.push_str(&text[cursor..]);
    output.trim().to_owned()
}

fn pending_resource(
    content: &Value,
    message_id: &str,
    kind: &str,
    default_name: String,
) -> Option<ImPendingAttachment> {
    let (resource_type, key_name) = if kind == "image" {
        ("image", "image_key")
    } else {
        ("file", "file_key")
    };
    let key = content[key_name].as_str().filter(|key| !key.is_empty())?;
    Some(ImPendingAttachment {
        file_name: content["file_name"]
            .as_str()
            .filter(|name| !name.trim().is_empty())
            .map(str::to_owned)
            .unwrap_or(default_name),
        mime_type: content["mime_type"].as_str().map(str::to_owned),
        url_or_key: key.into(),
        kind: kind.into(),
        aes_key: None,
        extra: json!({ "message_id": message_id, "type": resource_type }),
    })
}

fn message_resource(
    content: &Value,
    message_id: &str,
    msg_type: &str,
) -> Option<ImPendingAttachment> {
    let (kind, default_name) = match msg_type {
        "image" => ("image", format!("feishu_{message_id}.png")),
        "audio" => ("audio", format!("feishu_{message_id}.opus")),
        "media" => ("video", format!("feishu_{message_id}.mp4")),
        "file" => ("file", "feishu_attachment.bin".into()),
        _ => return None,
    };
    pending_resource(content, message_id, kind, default_name)
}

fn post_locale(content: &Value) -> &Value {
    [content, &content["zh_cn"], &content["en_us"]]
        .into_iter()
        .chain(content.as_object().into_iter().flat_map(|map| map.values()))
        .find(|locale| locale["content"].is_array())
        .unwrap_or(content)
}

fn parse_post(
    content: &Value,
    message_id: &str,
    mentions: &[Value],
    bot_open_id: Option<&str>,
) -> (String, Vec<ImPendingAttachment>, bool, bool) {
    let locale = post_locale(content);
    let paragraphs = locale["content"].as_array();
    let mut lines = Vec::new();
    if let Some(title) = locale["title"]
        .as_str()
        .filter(|title| !title.trim().is_empty())
    {
        lines.push(title.to_owned());
    }
    let mut attachments = Vec::new();
    let mut mentioned_bot = false;
    let mut is_at_all = false;
    for paragraph in paragraphs.into_iter().flatten().filter_map(Value::as_array) {
        let mut line = String::new();
        for element in paragraph {
            match element["tag"].as_str() {
                Some("at") => {
                    let user_id = element["user_id"].as_str();
                    let mention = user_id.and_then(|id| {
                        mentions.iter().find(|m| {
                            m["key"].as_str() == Some(id) || mention_open_id(m) == Some(id)
                        })
                    });
                    if matches!(user_id, Some("all" | "@_all"))
                        || mention.is_some_and(is_at_all_mention)
                    {
                        is_at_all = true;
                        line.push_str("@all");
                    } else if is_bot_id(user_id, bot_open_id)
                        || is_bot_id(mention.and_then(mention_open_id), bot_open_id)
                    {
                        mentioned_bot = true;
                    } else if let Some(name) = element["user_name"]
                        .as_str()
                        .or_else(|| mention.and_then(|m| m["name"].as_str()))
                        .or(user_id)
                    {
                        line.push('@');
                        line.push_str(name.trim_start_matches('@'));
                    }
                }
                Some("img" | "media") => {
                    let index = attachments.len();
                    let (kind, extension) = if element["tag"] == "img" {
                        ("image", "png")
                    } else {
                        ("video", "mp4")
                    };
                    attachments.extend(pending_resource(
                        element,
                        message_id,
                        kind,
                        format!("feishu_{message_id}_{index}.{extension}"),
                    ));
                }
                Some("a") => {
                    let label = element["text"].as_str().unwrap_or_default();
                    line.push_str(label);
                    if let Some(href) = element["href"]
                        .as_str()
                        .filter(|s| !s.is_empty() && *s != label)
                    {
                        if label.is_empty() {
                            line.push_str(href);
                        } else {
                            line.push('(');
                            line.push_str(href);
                            line.push(')');
                        }
                    }
                }
                _ => {
                    if let Some(text) = element["text"].as_str() {
                        line.push_str(text);
                    }
                }
            }
        }
        lines.push(line);
    }
    (
        lines.join("\n").trim().to_owned(),
        attachments,
        mentioned_bot,
        is_at_all,
    )
}

fn feishu_thread_key(chat_id: &str, root_id: Option<&str>) -> String {
    match root_id {
        Some(root_id) => format!("fs:{chat_id}:{root_id}"),
        None => format!("fs:{chat_id}"),
    }
}

fn parse_feishu_event(
    channel_id: &str,
    payload: &Value,
    bot_open_id: Option<&str>,
    chat_types: &mut ChatTypes,
) -> Option<ImInboundMessage> {
    let event_type = feishu_event_type(payload);
    if event_type == "card.action.trigger" {
        let event = payload.get("event")?;
        let action_val = event
            .pointer("/action/value/kivio_action")
            .and_then(Value::as_str)?;
        let sender_id = event
            .pointer("/operator/open_id")
            .and_then(Value::as_str)?
            .to_owned();
        let chat_id = event
            .pointer("/context/open_chat_id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .unwrap_or(&sender_id)
            .to_owned();
        let event_id = payload["header"]["event_id"]
            .as_str()
            .filter(|id| !id.trim().is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| uuid::Uuid::new_v4().simple().to_string());
        let base_thread = feishu_thread_key(&chat_id, None);
        let thread_id = event
            .pointer("/action/value/thread_key")
            .and_then(Value::as_str)
            .and_then(|key| key.strip_prefix(&base_thread)?.strip_prefix(':'))
            .filter(|id| !id.is_empty())
            .map(str::to_owned);
        return Some(ImInboundMessage {
            pending_attachments: Vec::new(),
            channel_id: channel_id.to_owned(),
            platform: ImPlatform::Feishu,
            platform_message_id: format!("card_{event_id}"),
            thread_key: feishu_thread_key(&chat_id, thread_id.as_deref()),
            thread_id,
            is_group: chat_types.is_group(&chat_id),
            chat_id,
            mentioned_bot: true,
            is_at_all: false,
            quoted_text: None,
            quoted_sender: None,
            sender_id,
            sender_name: None,
            text: String::new(),
            attachments: Vec::new(),
            reply_token: None,
            action_payload: Some(action_val.to_owned()),
        });
    }

    if event_type != "im.message.receive_v1" {
        return None;
    }
    let event = payload.get("event")?;
    let msg = event.get("message")?;
    let chat_id = msg["chat_id"].as_str()?.to_owned();
    let is_group = match msg["chat_type"].as_str() {
        Some(chat_type @ ("group" | "p2p")) => {
            let is_group = chat_type == "group";
            chat_types.record(&chat_id, is_group);
            is_group
        }
        _ => chat_types.is_group(&chat_id),
    };
    let sender = event.get("sender")?;
    if sender["sender_type"].as_str() == Some("app") {
        return None;
    }
    let sender_id = sender["sender_id"]["open_id"]
        .as_str()
        .or_else(|| sender["sender_id"]["user_id"].as_str())?
        .to_owned();
    let message_id = msg["message_id"].as_str()?.to_owned();
    let msg_type = msg["message_type"].as_str().unwrap_or("text");
    let content: Value = serde_json::from_str(msg["content"].as_str()?).ok()?;

    let mentions = msg["mentions"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let mut is_at_all = mentions.iter().any(is_at_all_mention);
    let mut mentioned_bot = !is_group
        || mentions
            .iter()
            .any(|m| !is_at_all_mention(m) && is_bot_id(mention_open_id(m), bot_open_id));

    let mut text = String::new();
    let mut pending_attachments = Vec::new();
    let mut allows_empty_mention = false;
    match msg_type {
        "text" => {
            allows_empty_mention = true;
            let raw = content["text"].as_str().unwrap_or_default();
            text = render_mentions(raw, mentions, bot_open_id);
        }
        "post" => {
            allows_empty_mention = true;
            let (post_text, media, post_mentioned_bot, post_at_all) =
                parse_post(&content, &message_id, mentions, bot_open_id);
            text = post_text;
            pending_attachments = media;
            mentioned_bot |= post_mentioned_bot;
            is_at_all |= post_at_all;
        }
        _ => pending_attachments.extend(message_resource(&content, &message_id, msg_type)),
    }

    if text.is_empty()
        && pending_attachments.is_empty()
        && !(is_group && mentioned_bot && allows_empty_mention)
    {
        return None;
    }

    // Ordinary quotes also have a root_id. Only a native thread_id identifies
    // a topic. Keep its root message ID as our binding key and reply endpoint.
    let thread_id = msg["thread_id"]
        .as_str()
        .filter(|id| !id.trim().is_empty())
        .map(|_| {
            msg["root_id"]
                .as_str()
                .filter(|id| !id.is_empty())
                .unwrap_or(&message_id)
                .to_owned()
        });
    let thread_key = feishu_thread_key(&chat_id, thread_id.as_deref());
    Some(ImInboundMessage {
        pending_attachments,
        channel_id: channel_id.to_owned(),
        platform: ImPlatform::Feishu,
        platform_message_id: message_id.clone(),
        chat_id,
        thread_key,
        thread_id,
        is_group,
        mentioned_bot,
        is_at_all: is_group && is_at_all,
        quoted_text: None,
        quoted_sender: None,
        sender_id,
        sender_name: None,
        text,
        attachments: Vec::new(),
        reply_token: Some(message_id),
        action_payload: None,
    })
}

// ===== Feishu One-Click QR App Registration (RFC 8628 Device Grant) =====

pub async fn start_qr_registration(
    http: &reqwest::Client,
    options: &ImPlatformOptions,
) -> Result<(ImQrStartResult, String), String> {
    let url = format!(
        "{}/oauth/v1/app/registration",
        options.feishu_accounts_base()
    );
    let resp = http
        .post(&url)
        .timeout(Duration::from_secs(15))
        .form(&[("action", "begin"), ("archetype", "PersonalAgent")])
        .send()
        .await
        .map_err(|e| format!("发起飞书一键扫码建应用失败: {e}"))?;
    let data: Value = resp
        .json()
        .await
        .map_err(|e| format!("解析飞书扫码注册响应失败: {e}"))?;
    let device_code = data
        .get("device_code")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            let err = data
                .get("error_description")
                .or_else(|| data.get("error"))
                .and_then(Value::as_str)
                .unwrap_or("飞书开放平台暂未返回 device_code，可改为手动填写 App ID / Secret");
            err.to_string()
        })?
        .to_string();
    let qr_url = data
        .get("verification_uri_complete")
        .or_else(|| data.get("verification_uri"))
        .and_then(Value::as_str)
        .ok_or("飞书响应缺少授权二维码链接")?
        .to_string();
    let expires_in = data
        .get("expires_in")
        .and_then(Value::as_u64)
        .unwrap_or(300);
    let qr_svg = render_qr_svg(&qr_url)?;
    let session_id = format!("fsqr_{}", uuid::Uuid::new_v4().simple());
    Ok((
        ImQrStartResult {
            session_id,
            qr_url,
            qr_svg,
            expires_in_secs: expires_in,
        },
        device_code,
    ))
}

pub async fn poll_qr_registration(
    http: &reqwest::Client,
    options: &ImPlatformOptions,
    device_code: &str,
) -> ImQrPollResult {
    let url = format!(
        "{}/oauth/v1/app/registration",
        options.feishu_accounts_base()
    );
    let resp = match http
        .post(&url)
        .timeout(Duration::from_secs(15))
        .form(&[("action", "poll"), ("device_code", device_code)])
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => {
            return ImQrPollResult {
                status: "error".into(),
                message: Some(format!("查询飞书扫码状态失败: {e}")),
                secrets: None,
                platform_options: None,
                suggested_name: None,
            }
        }
    };
    let data: Value = match resp.json().await {
        Ok(v) => v,
        Err(e) => {
            return ImQrPollResult {
                status: "error".into(),
                message: Some(format!("解析飞书扫码状态失败: {e}")),
                secrets: None,
                platform_options: None,
                suggested_name: None,
            }
        }
    };

    if let (Some(client_id), Some(client_secret)) = (
        data.get("client_id").and_then(Value::as_str),
        data.get("client_secret").and_then(Value::as_str),
    ) {
        return ImQrPollResult {
            status: "confirmed".into(),
            message: Some("飞书应用创建并授权成功，已自动回填 App ID 与 App Secret".into()),
            secrets: Some(ImChannelSecrets {
                app_id: Some(client_id.to_string()),
                app_secret: Some(client_secret.to_string()),
                ..Default::default()
            }),
            platform_options: Some(options.clone()),
            suggested_name: Some("飞书机器人".into()),
        };
    }

    let err_code = data.get("error").and_then(Value::as_str).unwrap_or("");
    match err_code {
        "authorization_pending" | "slow_down" => ImQrPollResult {
            status: "pending".into(),
            message: Some("等待手机飞书扫码确认…".into()),
            secrets: None,
            platform_options: None,
            suggested_name: None,
        },
        "expired_token" | "access_denied" => ImQrPollResult {
            status: "expired".into(),
            message: Some("二维码已过期或已取消授权，请重新生成".into()),
            secrets: None,
            platform_options: None,
            suggested_name: None,
        },
        _ => ImQrPollResult {
            status: "error".into(),
            message: Some(
                data.get("error_description")
                    .and_then(Value::as_str)
                    .unwrap_or("飞书授权返回异常状态")
                    .to_string(),
            ),
            secrets: None,
            platform_options: None,
            suggested_name: None,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pbbp2_frame_round_trips_with_ack_headers() {
        let frame = PbFrame {
            seq_id: 42,
            log_id: 99,
            service: 7,
            method: FRAME_METHOD_DATA,
            headers: vec![
                PbHeader {
                    key: "type".into(),
                    value: "event".into(),
                },
                PbHeader {
                    key: "message_id".into(),
                    value: "om_123".into(),
                },
            ],
            payload_encoding: "json".into(),
            payload_type: "im.message.receive_v1".into(),
            payload: br#"{"ok":true}"#.to_vec(),
            log_id_new: "log_new_1".into(),
        };
        let encoded = frame.encode_to_vec();
        let decoded = PbFrame::decode(encoded.as_slice()).unwrap();
        assert_eq!(decoded, frame);
        assert_eq!(decoded.header("message_id"), Some("om_123"));

        let ack = decoded.make_ack(200, 12, false);
        assert_eq!(ack.header("biz_rt"), Some("12"));
        let ack_json: Value = serde_json::from_slice(&ack.payload).unwrap();
        assert_eq!(ack_json["code"], 200);
    }

    fn incoming_message(chat_id: &str, chat_type: &str, kind: &str, content: Value) -> Value {
        json!({
            "header": { "event_type": "im.message.receive_v1" },
            "event": {
                "sender": { "sender_id": { "open_id": "ou_sender" } },
                "message": {
                    "message_id": "om_123",
                    "chat_id": chat_id,
                    "chat_type": chat_type,
                    "message_type": kind,
                    "content": content.to_string(),
                },
            },
        })
    }

    fn card_action(chat_id: &str, event_id: &str) -> Value {
        json!({
            "header": { "event_type": "card.action.trigger", "event_id": event_id },
            "event": {
                "context": { "open_chat_id": chat_id },
                "operator": { "open_id": "ou_sender" },
                "action": { "value": { "kivio_action": "approve:decision" } },
            },
        })
    }

    #[test]
    fn lark_thread_scope_distinguishes_topics_from_ordinary_quotes() {
        let mut chats = ChatTypes::default();
        let mut event = incoming_message("oc_group", "group", "text", json!({"text":"hello"}));
        event["event"]["message"]["root_id"] = json!("om_root");
        event["event"]["message"]["parent_id"] = json!("om_previous");
        let quote = parse_feishu_event("channel", &event, None, &mut chats).unwrap();
        assert_eq!(quote.thread_id, None);
        assert_eq!(quote.thread_key, "fs:oc_group");
        event["event"]["message"]["thread_id"] = json!("omt_topic");
        let reply = parse_feishu_event("channel", &event, None, &mut chats).unwrap();
        assert_eq!(reply.thread_id.as_deref(), Some("om_root"));
        assert_eq!(reply.thread_key, "fs:oc_group:om_root");
        event["event"]["message"]["message_id"] = json!("om_root");
        event["event"]["message"]["root_id"] = json!("");
        event["event"]["message"]["parent_id"] = json!("");
        let root = parse_feishu_event("channel", &event, None, &mut chats).unwrap();
        assert_eq!(root.thread_key, reply.thread_key);
        assert_eq!(root.thread_id, reply.thread_id);
    }

    #[tokio::test]
    async fn lark_thread_sends_never_escape_to_the_main_chat() {
        use axum::{body::Bytes, http::Uri, Json, Router};
        let (tx, mut rx) = mpsc::unbounded_channel();
        let url = super::super::mock_http(Router::new().fallback(move |uri: Uri, bytes: Bytes| {
            let tx = tx.clone();
            async move {
                let data = match uri.path() {
                    "/open-apis/im/v1/files" => {
                        let form = String::from_utf8_lossy(&bytes);
                        assert!(form.contains("name=\"file_name\"") && form.contains("说明.pdf"));
                        assert!(form.contains("name=\"file_type\"") && form.contains("stream"));
                        if form.contains("reject-blank-key") {
                            return Json(json!({"code": 0, "data":{"file_key":" "}}));
                        }
                        assert!(form.contains("%PDF-1.4"));
                        json!({"file_key":"file_key"})
                    }
                    "/open-apis/im/v1/images" => {
                        let form = String::from_utf8_lossy(&bytes);
                        assert!(form.contains("name=\"image_type\"") && form.contains("message"));
                        assert!(form.contains("name=\"image\"") && form.contains("BM-test"));
                        json!({"image_key":"image_key"})
                    }
                    "/open-apis/cardkit/v1/cards" => json!({"card_id":"card_id"}),
                    path if path.starts_with("/open-apis/cardkit/") => json!({}),
                    _ => {
                        let body: Value = serde_json::from_slice(&bytes).unwrap();
                        let reject = body["msg_type"] == "interactive"
                            && body["content"].as_str().unwrap().contains("mock-reject");
                        let missing_id = body["receive_id"] == "oc_missing";
                        tx.send((uri.to_string(), body)).unwrap();
                        if reject {
                            return Json(json!({"code": 1, "msg":"invalid card"}));
                        }
                        if missing_id {
                            return Json(json!({"code":0, "data":{}}));
                        }
                        json!({"message_id":"om_sent"})
                    }
                };
                Json(json!({"code":0,"data":data}))
            }
        }))
        .await;
        let outbound = FeishuOutbound {
            http: reqwest::Client::builder().no_proxy().build().unwrap(),
            api_base: url.as_str().trim_end_matches('/').into(),
            app_id: String::new(),
            app_secret: String::new(),
            token_cache: Mutex::new(Some(Arc::new(CachedTenantToken {
                token: "mock-tenant".into(),
                expires_at: SystemTime::now() + Duration::from_secs(3600),
            }))),
        };
        let mut target = ImOutboundTarget {
            chat_id: "oc_group".into(),
            thread_id: Some("om_root".into()),
            is_group: true,
            reply_to_message_id: Some("om_child".into()),
            reply_token: None,
        };
        outbound.send_text(&target, "mock-reject").await.unwrap();
        let handle = outbound
            .start_stream(&target, "first")
            .await
            .unwrap()
            .unwrap();
        outbound
            .finish_stream(&target, handle, &"x".repeat(CARD_MARKDOWN_BYTES + 1))
            .await
            .unwrap();
        outbound
            .send_approval_prompt(
                &target,
                "Review",
                &[ImApprovalAction {
                    label: "Approve".into(),
                    payload: "approve:test".into(),
                }],
            )
            .await
            .unwrap();
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("说明.pdf");
        std::fs::write(&file, b"%PDF-1.4").unwrap();
        outbound
            .send_media_file(&target, &file, None)
            .await
            .unwrap();
        let image = temp.path().join("chart.BMP");
        std::fs::write(&image, b"BM-test").unwrap();
        outbound
            .send_media_file(&target, &image, Some("图表说明"))
            .await
            .unwrap();
        for kind in [
            "interactive",
            "text",
            "interactive",
            "interactive",
            "interactive",
            "file",
            "image",
            "interactive",
        ] {
            let (uri, body) = rx.try_recv().unwrap();
            assert_eq!(uri, "/open-apis/im/v1/messages/om_root/reply");
            assert_eq!(body["reply_in_thread"], true);
            assert!(body.get("receive_id").is_none());
            assert_eq!(body["msg_type"], kind);
            if kind == "file" || kind == "image" {
                let key = format!("{kind}_key");
                let content: Value =
                    serde_json::from_str(body["content"].as_str().unwrap()).unwrap();
                assert_eq!(content[&key], key);
            }
        }
        for invalid in [
            "om_",
            "omt_topic",
            "om_../invalid",
            "om_bad?query",
            "om_a%2Fb",
        ] {
            target.thread_id = Some(invalid.into());
            assert!(outbound.send_text(&target, "unsafe").await.is_err());
            assert!(rx.try_recv().is_err());
        }
        target.thread_id = None;
        outbound.send_text(&target, "normal").await.unwrap();
        let (uri, body) = rx.try_recv().unwrap();
        assert_eq!(uri, "/open-apis/im/v1/messages?receive_id_type=chat_id");
        assert_eq!(body["receive_id"], "oc_group");
        assert!(body.get("reply_in_thread").is_none());
        target.chat_id = "oc_missing".into();
        let result = outbound
            .send_media_file(&target, &image, Some("说明"))
            .await;
        assert_eq!(rx.try_recv().unwrap().1["msg_type"], "image");
        assert!(super::super::is_uncertain_delivery(&result.unwrap_err()));
        assert!(
            rx.try_recv().is_err(),
            "no caption or retry after an ambiguous send"
        );
        std::fs::write(&file, b"%PDF-1.4 reject-blank-key").unwrap();
        assert!(outbound
            .send_media_file(&target, &file, None)
            .await
            .unwrap_err()
            .contains("file_key"));
        assert!(
            rx.try_recv().is_err(),
            "no message without an upload handle"
        );
    }

    #[test]
    fn card_action_round_trips_the_thread_of_the_approval() {
        let card = build_approval_card(
            "Review changes",
            "fs:oc_group:om_root",
            &[ImApprovalAction {
                label: "Approve".into(),
                payload: "approve:decision".into(),
            }],
        );
        let value = serde_json::from_str::<Value>(&card).unwrap();
        let button = value["elements"]
            .as_array()
            .unwrap()
            .iter()
            .find_map(|element| {
                element["actions"]
                    .as_array()
                    .and_then(|actions| actions.first())
            })
            .unwrap();
        let mut event = card_action("oc_group", "evt_thread");
        event["event"]["action"]["value"] = button["value"].clone();
        let click = parse_feishu_event("channel", &event, None, &mut ChatTypes::default()).unwrap();
        assert_eq!(click.thread_key, "fs:oc_group:om_root");
        assert_eq!(click.thread_id.as_deref(), Some("om_root"));
    }

    #[test]
    fn card_actions_use_the_observed_chat_type_even_when_both_ids_start_with_oc() {
        let mut chats = ChatTypes::default();
        for (chat_id, chat_type, expected_group) in
            [("oc_dm", "p2p", false), ("oc_group", "group", true)]
        {
            let message = incoming_message(chat_id, chat_type, "text", json!({ "text": "hello" }));
            parse_feishu_event("channel", &message, None, &mut chats).unwrap();
            let action = card_action(chat_id, "evt_action");
            let click = parse_feishu_event("channel", &action, None, &mut chats).unwrap();
            assert_eq!(click.is_group, expected_group);
            assert_eq!(click.platform_message_id, "card_evt_action");
            assert_eq!(click.action_payload.as_deref(), Some("approve:decision"));
        }
        let unknown = card_action("oc_unseen", "evt_unseen");
        assert!(
            !parse_feishu_event("channel", &unknown, None, &mut chats)
                .unwrap()
                .is_group
        );
    }

    #[test]
    fn clicks_with_empty_event_ids_get_distinct_dedup_ids() {
        let action = card_action("oc_dm", "");
        let mut chats = ChatTypes::default();
        let first = parse_feishu_event("channel", &action, None, &mut chats).unwrap();
        let second = parse_feishu_event("channel", &action, None, &mut chats).unwrap();
        assert_ne!(first.platform_message_id, second.platform_message_id);
        for click in [first, second] {
            let id = click.platform_message_id.strip_prefix("card_").unwrap();
            assert_eq!(uuid::Uuid::parse_str(id).unwrap().get_version_num(), 4);
        }
    }

    #[test]
    fn card_ack_encodes_an_info_toast_in_the_wire_payload() {
        let mut frame = PbFrame::new_ping(7);
        frame.method = FRAME_METHOD_DATA;
        frame.set_header("type", "card");
        let ack = frame.make_ack(200, 12, true);
        let data: Value = serde_json::from_slice(&ack.payload).unwrap();
        let toast = BASE64.decode(data["data"].as_str().unwrap()).unwrap();
        assert_eq!(data["code"], 200);
        assert_eq!(
            serde_json::from_slice::<Value>(&toast).unwrap(),
            json!({ "toast": { "type": "info", "content": "已收到审批操作" } })
        );
    }

    #[test]
    fn a_group_message_only_counts_and_strips_the_exact_bot_open_id() {
        let mut chats = ChatTypes::default();
        let mut message = incoming_message(
            "oc_group",
            "group",
            "text",
            json!({ "text": "@_user_1 @_user_10 hello" }),
        );
        message["event"]["message"]["mentions"] = json!([
            { "key": "@_user_1", "id": { "open_id": "ou_bot" } },
            { "key": "@_user_10", "id": { "open_id": "ou_bot_coworker" } },
        ]);
        for bot_id in [None, Some("ou_other")] {
            let unaddressed = parse_feishu_event("channel", &message, bot_id, &mut chats).unwrap();
            assert!(!unaddressed.mentioned_bot);
            assert_eq!(unaddressed.text, "@_user_1 @_user_10 hello");
        }
        let addressed =
            parse_feishu_event("channel", &message, Some("ou_bot"), &mut chats).unwrap();
        assert!(addressed.mentioned_bot);
        assert_eq!(addressed.text, "@_user_10 hello");
    }

    #[test]
    fn distinguishes_broadcasts_and_admits_empty_direct_mentions() {
        let mut chats = ChatTypes::default();
        for (key, open_id) in [("@_all", "ou_bot"), ("@_user_1", "all")] {
            let mut event = incoming_message(
                "oc_group",
                "group",
                "text",
                json!({"text": format!("{key} hello")}),
            );
            event["event"]["message"]["mentions"] =
                json!([{"key": key, "id": {"open_id": open_id}}]);
            let broadcast =
                parse_feishu_event("channel", &event, Some("ou_bot"), &mut chats).unwrap();
            assert!(broadcast.is_at_all);
            assert!(!broadcast.mentioned_bot);
        }
        let mut event =
            incoming_message("oc_group", "group", "text", json!({"text": " @_user_1 "}));
        event["event"]["message"]["mentions"] =
            json!([{"key": "@_user_1", "id": {"open_id": "ou_bot"}}]);
        let direct = parse_feishu_event("channel", &event, Some("ou_bot"), &mut chats).unwrap();
        assert!(direct.is_group && direct.mentioned_bot);
        assert!(!direct.is_at_all);
        assert!(direct.text.is_empty());
    }

    #[tokio::test]
    async fn card_fallback_requires_an_explicit_rejection() {
        use axum::{http::StatusCode, Json, Router};
        let (tx, mut rx) = mpsc::unbounded_channel();
        let url =
            super::super::mock_http(Router::new().fallback(move |Json(body): Json<Value>| {
                tx.send(body["msg_type"].clone()).unwrap();
                async move {
                    if body["msg_type"] == "text" {
                        return (StatusCode::OK, Json(json!({"code":0})));
                    }
                    if body["receive_id"] == "rejected" {
                        return (StatusCode::OK, Json(json!({"code":1,"msg":"invalid card"})));
                    }
                    (StatusCode::BAD_GATEWAY, Json(json!({})))
                }
            }))
            .await;
        let outbound = FeishuOutbound {
            http: reqwest::Client::builder().no_proxy().build().unwrap(),
            api_base: url.as_str().trim_end_matches('/').into(),
            app_id: String::new(),
            app_secret: String::new(),
            token_cache: Mutex::new(Some(Arc::new(CachedTenantToken {
                token: "mock-tenant".into(),
                expires_at: SystemTime::now() + Duration::from_secs(3600),
            }))),
        };
        let mut target = ImOutboundTarget {
            chat_id: "rejected".into(),
            thread_id: None,
            is_group: true,
            reply_to_message_id: None,
            reply_token: None,
        };
        outbound.send_text(&target, "test").await.unwrap();
        assert_eq!(rx.try_recv().unwrap(), "interactive");
        assert_eq!(rx.try_recv().unwrap(), "text");
        target.chat_id = "unknown".into();
        let result = outbound.send_text(&target, "test").await;
        assert_eq!(rx.try_recv().unwrap(), "interactive");
        assert!(rx.try_recv().is_err());
        assert!(result.is_err());

        for used_fallback_message in [false, true] {
            let handle = StreamHandle {
                platform_id: "preview".into(),
                draft_id: 0,
                used_fallback_message,
                ..Default::default()
            };
            assert!(outbound
                .finish_stream(&target, handle, "final")
                .await
                .is_err());
            // Only the existing card update and (for CardKit) close are allowed.
            assert_eq!(rx.try_recv().unwrap(), Value::Null);
            if !used_fallback_message {
                assert_eq!(rx.try_recv().unwrap(), Value::Null);
            }
            assert!(rx.try_recv().is_err());
        }
    }

    #[tokio::test]
    async fn uses_tenant_auth_for_reactions_and_quoted_message_lookups() {
        use axum::{
            http::HeaderMap,
            routing::{get, post},
            Json, Router,
        };

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let api_base = format!("http://{}", listener.local_addr().unwrap());
        let (requests, mut received) = mpsc::unbounded_channel();
        let gif = BASE64
            .decode("R0lGODlhAQABAIAAAAAAAP///ywAAAAAAQABAAACAUwAOw==")
            .unwrap();
        let original = gif.clone();
        let app = Router::new()
            .route(
                "/open-apis/im/v1/messages/om_parent/resources/img_123",
                get(move |uri: http::Uri, headers:HeaderMap| async move {
                    assert_eq!(headers["authorization"], "Bearer mock-tenant");
                    assert_eq!(uri.query(),Some("type=image"));
                    original
                })
            )
            .route(
                "/open-apis/im/v1/messages/om_file/resources/file_123",
                get(|uri: http::Uri, headers:HeaderMap| async move {
                    assert_eq!(headers["authorization"],"Bearer mock-tenant");
                    assert_eq!(uri.query(),Some("type=file"));
                    ([("content-type","application/pdf")],"%PDF-1.4")
                })
            )
            .route(
                "/open-apis/im/v1/messages/om_parent/resources/img_expired",
                get(||async {Json(json!({"code":234002, "msg":"resource expired"}))})
            )
            .route(
                "/open-apis/im/v1/messages/om_child/reactions",
                post(
                    move |headers: HeaderMap, Json(body): Json<Value>| async move {
                        requests.send((headers, body)).unwrap();
                        Json(json!({"code": 0}))
                    },
                ),
            )
            .route(
                "/open-apis/im/v1/messages/om_card",
                get(|| async {Json(json!({"code":0,"data":{"items":[{
                    "msg_type":"interactive","sender":{"id":"app","sender_type":"app"},"body":{"content":"{}"}
                }]}}))}),
            )
            .route(
                "/open-apis/im/v1/messages/om_file",
                get(|| async {Json(json!({"code":0,"data":{"items":[{
                    "msg_type":"file","sender":{"id":"ou_author"},
                    "body":{"content":json!({"file_name":"周报.pdf","file_key":"file_123"}).to_string()}
                }]}}))}),
            )
            .route(
                "/open-apis/im/v1/messages/om_parent",
                get(|headers: HeaderMap| async move {
                    if headers["authorization"] != "Bearer mock-tenant" {
                        return Json(json!({"code": 1}));
                    }
                    Json(json!({"code": 0, "data": {"items": [{
                        "msg_type": "post",
                        "sender": {"id": "ou_author"},
                        "body": {"content": json!({
                            "title": "发布记录",
                            "content": [[{"tag": "text", "text": "已经完成"},
                                         {"tag":"img","image_key":"img_123"}]]
                        }).to_string()},
                    }]}}))
                }),
            );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let outbound = FeishuOutbound {
            http: reqwest::Client::builder().no_proxy().build().unwrap(),
            api_base,
            app_id: "app".into(),
            app_secret: "secret".into(),
            token_cache: Mutex::new(Some(Arc::new(CachedTenantToken {
                token: "mock-tenant".into(),
                expires_at: SystemTime::now() + Duration::from_secs(3600),
            }))),
        };
        outbound
            .send_reaction(
                &ImOutboundTarget {
                    chat_id: "oc_group".into(),
                    thread_id: None,
                    is_group: true,
                    reply_to_message_id: Some("om_child".into()),
                    reply_token: None,
                },
                "Typing",
            )
            .await;
        let (headers, body) = received.try_recv().unwrap();
        assert_eq!(headers["authorization"], "Bearer mock-tenant");
        assert_eq!(body, json!({"reaction_type": {"emoji_type": "Typing"}}));
        let event = incoming_message("oc_group", "group", "text", json!({"text":"继续"}));
        let mut msg =
            parse_feishu_event("channel", &event, Some("ou_bot"), &mut ChatTypes::default())
                .unwrap();
        outbound
            .load_reply(&mut msg, "om_parent", Some("ou_bot"))
            .await;
        assert!(!msg.mentioned_bot);
        assert_eq!(msg.quoted_text.as_deref(), Some("发布记录\n已经完成"));
        assert_eq!(msg.quoted_sender.as_deref(), Some("ou_author"));
        assert_eq!(msg.pending_attachments.len(), 1);
        let image = msg.pending_attachments.pop().unwrap();
        assert_eq!(image.url_or_key, "img_123");
        assert_eq!(
            image.extra,
            json!({"message_id":"om_parent","type":"image"})
        );
        let mut file_reply = msg.clone();
        outbound.load_reply(&mut file_reply, "om_file", None).await;
        assert_eq!(file_reply.pending_attachments.len(), 1);
        let file = file_reply.pending_attachments.pop().unwrap();
        assert_eq!(file.file_name, "周报.pdf");
        assert_eq!(file.url_or_key, "file_123");
        assert_eq!(file.extra, json!({"message_id":"om_file","type":"file"}));
        let dir = tempfile::tempdir().unwrap();
        let document = outbound
            .download_pending_attachment(&file, dir.path())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(document.file_name, "周报.pdf");
        assert_eq!(std::fs::read(document.local_path).unwrap(), b"%PDF-1.4");
        let photo = outbound
            .download_pending_attachment(&image, dir.path())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(photo.mime_type.as_deref(), Some("image/gif"));
        assert!(photo.file_name.ends_with(".gif"));
        assert_eq!(std::fs::read(photo.local_path).unwrap(), gif);
        let mut expired = image;
        expired.url_or_key = "img_expired".into();
        assert!(outbound
            .download_pending_attachment(&expired, dir.path())
            .await
            .is_err());
        file_reply.text.clear();
        outbound.load_reply(&mut file_reply, "om_file", None).await;
        assert!(file_reply.pending_attachments.is_empty());
        let mut own_post = msg.clone();
        outbound
            .load_reply(&mut own_post, "om_parent", Some("ou_author"))
            .await;
        assert!(own_post.mentioned_bot);
        msg.quoted_text = None;
        outbound
            .load_reply(&mut msg, "om_card", Some("ou_bot"))
            .await;
        assert!(msg.mentioned_bot);
        assert!(msg.quoted_text.is_none());
        assert_eq!(outbound.fetch_quoted_message("om_missing").await, None);
        server.abort();
    }

    #[test]
    fn card_sizes_include_utf8_and_json_escaping() {
        let input = "界🙂".repeat(6000);
        let prefix = card_markdown_prefix(&input);
        assert!(prefix.len() <= CARD_MARKDOWN_BYTES);
        assert!(
            prefix.len() + input[prefix.len()..].chars().next().unwrap().len_utf8()
                > CARD_MARKDOWN_BYTES
        );
        assert_eq!(split_card_markdown(&input).concat(), input);

        let escaped = "\"".repeat(15_000);
        let chunks = split_card_markdown(&escaped);
        assert!(chunks.len() > 1);
        assert_eq!(chunks.concat(), escaped);
        for chunk in chunks.into_iter().chain(split_card_markdown(&input)) {
            assert!(serde_json::to_string(&chunk).unwrap().len() - 2 <= CARD_MARKDOWN_BYTES);
            let send = json!({
                "receive_id": "oc_123",
                "msg_type": "interactive",
                "content": build_markdown_card(&chunk, false, true),
            });
            let create = json!({
                "type": "card_json",
                "data": build_markdown_card(&chunk, true, false),
            });
            assert!(send.to_string().len() < 30_000);
            assert!(create.to_string().len() < 30_000);
        }
    }

    #[test]
    fn lark_post_keeps_title_line_breaks_links_and_inline_video() {
        let mut chats = ChatTypes::default();
        let post = json!({"zh_cn":{"title":"发布说明", "content":[
            [{"tag":"at","user_id":"ou_bot"},{"tag":"text","text":"第一段"}],
            [],
            [{"tag":"a","text":"详情","href":"https://example.org/doc"},
             {"tag":"media","file_key":"video_key","file_name":"demo.mp4"}]
        ]}});
        let event = incoming_message("oc_group", "group", "post", post);
        let msg = parse_feishu_event("channel", &event, Some("ou_bot"), &mut chats).unwrap();
        assert!(msg.mentioned_bot);
        assert_eq!(
            msg.text,
            "发布说明\n第一段\n\n详情(https://example.org/doc)"
        );
        let [video] = msg.pending_attachments.as_slice() else {
            panic!("missing video")
        };
        assert_eq!(video.file_name, "demo.mp4");
        assert_eq!(video.url_or_key, "video_key");
        assert_eq!(video.extra["type"], "file");
    }

    #[test]
    fn lark_keeps_standalone_video_and_recognizable_voice_files() {
        for (kind, extension) in [("media", ".mp4"), ("audio", ".opus")] {
            let event = incoming_message("oc_peer", "p2p", kind, json!({"file_key": "media_key"}));
            let msg =
                parse_feishu_event("channel", &event, None, &mut ChatTypes::default()).unwrap();
            let [file] = msg.pending_attachments.as_slice() else {
                panic!("missing {kind}")
            };
            assert!(file.file_name.ends_with(extension));
            assert_eq!(file.extra["type"], "file");
        }
    }

    #[test]
    fn lark_replaces_only_exact_mention_tokens_with_peer_names() {
        let mut event = incoming_message(
            "oc_group",
            "group",
            "text",
            json!({"text":"@_user_1 请与 @_user_10 核对 @_user_12"}),
        );
        event["event"]["message"]["mentions"] = json!([
            {"key":"@_user_1","name":"助手","id":{"open_id":"ou_bot"}},
            {"key":"@_user_10","name":"林","id":{"open_id":"ou_peer"}}
        ]);
        let msg = parse_feishu_event("channel", &event, Some("ou_bot"), &mut ChatTypes::default())
            .unwrap();
        assert!(msg.mentioned_bot);
        assert_eq!(msg.text, "请与 @林 核对 @_user_12");
    }

    #[test]
    fn post_resolves_inline_mentions_and_leaves_images_for_admitted_download() {
        let mut chats = ChatTypes::default();
        let post = json!({
            "en_us": { "content": [[
                { "tag": "at", "user_id": "ou_bot", "user_name": "Bot" },
                { "tag": "text", "text": "Hello " },
                { "tag": "at", "user_id": "ou_alex", "user_name": "Alex" },
                { "tag": "img", "image_key": "img_inline" }
            ]] },
        });
        let event = incoming_message("oc_group", "group", "post", post);
        let msg = parse_feishu_event("channel", &event, Some("ou_bot"), &mut chats).unwrap();
        assert_eq!(msg.text, "Hello @Alex");
        assert!(msg.mentioned_bot);
        assert!(msg.attachments.is_empty());
        let [image] = msg.pending_attachments.as_slice() else {
            panic!("expected one image")
        };
        assert_eq!(image.url_or_key, "img_inline");
        assert_eq!(image.kind, "image");
        assert_eq!(
            image.extra,
            json!({ "message_id": "om_123", "type": "image" })
        );
    }

    fn part(id: &str, seq: usize, payload: &[u8]) -> PbFrame {
        let mut frame = PbFrame::new_ping(7);
        frame.method = FRAME_METHOD_DATA;
        frame.set_header("message_id", id);
        frame.set_header("sum", "2");
        frame.set_header("seq", seq.to_string());
        frame.payload = payload.to_vec();
        frame
    }

    #[test]
    fn expired_and_evicted_frame_parts_cannot_complete_a_later_event() {
        let mut cache = ChunkCache::default();
        let now = Instant::now();
        assert_eq!(cache.assemble(&part("expired", 0, b"stale"), now), None);
        let later = now + FRAME_TTL;
        assert_eq!(cache.assemble(&part("expired", 1, b"tail"), later), None);
        assert_eq!(
            cache.assemble(&part("expired", 0, b"fresh"), later),
            Some(b"freshtail".to_vec())
        );

        assert_eq!(cache.assemble(&part("oldest", 0, b"evicted"), later), None);
        let newer = later + Duration::from_millis(1);
        for i in 0..MAX_PENDING_FRAMES {
            assert_eq!(
                cache.assemble(&part(&i.to_string(), 0, b"head"), newer),
                None
            );
        }
        assert_eq!(cache.assemble(&part("oldest", 1, b"tail"), newer), None);
        cache.prune(newer + FRAME_TTL);
        assert_eq!(
            cache.assemble(&part("0", 1, b"tail"), newer + FRAME_TTL),
            None
        );
    }

    #[test]
    fn pong_accepts_flat_and_wrapped_intervals() {
        assert_eq!(pong_ping_interval(br#"{"PingInterval":30}"#), Some(30));
        assert_eq!(
            pong_ping_interval(br#"{"ClientConfig":{"PingInterval":45}}"#),
            Some(45)
        );
        assert_eq!(pong_ping_interval(br#"{"PingInterval":0}"#), None);
    }

    #[tokio::test]
    async fn call_api_refreshes_expired_tenant_token_once() {
        use axum::{
            http::HeaderMap,
            routing::{get, post},
            Json, Router,
        };
        use std::sync::atomic::{AtomicUsize, Ordering};

        let token_calls = Arc::new(AtomicUsize::new(0));
        let tc = Arc::clone(&token_calls);
        let server = Router::new()
            .route(
                "/open-apis/auth/v3/tenant_access_token/internal",
                post(move || {
                    let tc = Arc::clone(&tc);
                    async move {
                        let n = tc.fetch_add(1, Ordering::SeqCst);
                        Json(json!({
                            "code": 0,
                            "tenant_access_token": format!("tok-{n}"),
                            "expire": 7200
                        }))
                    }
                }),
            )
            .route(
                "/open-apis/bot/v3/info",
                get(|headers: HeaderMap| async move {
                    if headers.get("authorization").and_then(|v| v.to_str().ok())
                        == Some("Bearer tok-0")
                    {
                        Json(json!({"code": 99991663, "msg": "token expired"}))
                    } else {
                        Json(json!({"code": 0, "bot": {"open_id": "ou_bot", "app_name": "Kivio"}}))
                    }
                }),
            );
        let base = super::super::mock_http(server).await;
        let client = FeishuOutbound {
            http: reqwest::Client::builder().no_proxy().build().unwrap(),
            api_base: base.as_str().trim_end_matches('/').to_owned(),
            app_id: "cli_test".into(),
            app_secret: "secret".into(),
            token_cache: Mutex::new(None),
        };
        let info = client.fetch_bot_info().await.unwrap();
        assert_eq!(info["bot"]["open_id"], "ou_bot");
        assert_eq!(token_calls.load(Ordering::SeqCst), 2);
    }
}
