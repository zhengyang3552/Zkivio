//! WeCom (企业微信) AI Bot WebSocket Long-Connection adapter (`wss://openws.work.weixin.qq.com`).
//!
//! - Zero public IP, zero callback AES decryption (TLS WSS).
//! - Authenticates via `aibot_subscribe` (`bot_id` + `secret`).
//! - 30s `ping` / `pong` keepalive + exponential backoff reconnect.
//! - Native progressive streaming via `aibot_respond_msg` (`msgtype: "stream"`, `finish: false/true`).
//! - Proactive notifications via `aibot_send_msg`.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use aes::cipher::{Block, BlockDecrypt, KeyInit};
use aes::Aes256;
use base64::Engine;
use futures::{SinkExt, StreamExt};
use parking_lot::{Mutex, RwLock};
use serde_json::{json, Value};
use tokio::sync::{mpsc, oneshot};
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::{
    platform_https_url, read_local_media, read_response_bytes_limited, save_inbound_file,
    ws::{backoff_delay, connect_wss, WsStream},
    AdapterEvent, BoxFuture, ChannelRuntimeContext, ImOutboundClient, StreamHandle,
    IM_MAX_ATTACHMENT_BYTES,
};
use crate::format::{flatten_markdown_tables, split_markdown_chunks};
use crate::host::ImBotHost;
use crate::types::{
    ImApprovalAction, ImChannelSecrets, ImChannelStatus, ImInboundAttachment, ImInboundMessage,
    ImOutboundTarget, ImPendingAttachment, ImPlatform, ImTestResult,
};

const WECOM_WSS_URL: &str = "wss://openws.work.weixin.qq.com";
const STREAM_MAX_BYTES: usize = 20_480;
const CONSUMED_REQ_ID_CAPACITY: usize = 512;
const STREAMING_REQ_ID_CAPACITY: usize = 128;
const STREAMING_REQ_ID_TTL: Duration = Duration::from_secs(10 * 60);
const HEARTBEAT_TIMEOUT: Duration = Duration::from_secs(75);
const MEDIA_CHUNK_SIZE: usize = 512 * 1024;
const MEDIA_ACK_TIMEOUT: Duration = Duration::from_secs(20);
const REPLY_ACK_TIMEOUT: Duration = Duration::from_secs(5);
// 企微长连接命令并发冲突错误码：服务端明确未执行，允许在串行锁内短暂退避重试。
const WECOM_ERR_COMMAND_CONFLICT: i64 = 6000;
const WECOM_CONFLICT_MAX_RETRIES: usize = 3;
const WECOM_CONFLICT_RETRY_BASE: Duration = Duration::from_millis(200);
// A stream reuses one req_id. After a missing receipt we cannot tell a late
// preview ACK from a later frame's ACK, even if they arrive in order.
const PREVIEW_ACK_MISSING: i64 = -1;

#[derive(Debug)]
enum SendFailure {
    Rejected(String),
    Unconfirmed(String),
}

impl From<SendFailure> for String {
    fn from(error: SendFailure) -> Self {
        match error {
            SendFailure::Rejected(reason) => reason,
            SendFailure::Unconfirmed(reason) => super::uncertain_delivery(reason),
        }
    }
}

fn new_req_id(prefix: &str) -> String {
    format!("{prefix}_{}", Uuid::new_v4().simple())
}

#[derive(Default)]
struct WecomOutbound {
    unredirected_http: Option<reqwest::Client>,
    tx_slot: RwLock<Option<mpsc::UnboundedSender<String>>>,
    command_lock: tokio::sync::Mutex<()>,
    passive_requests: Mutex<PassiveRequests>,
    pending_acks: Mutex<HashMap<String, oneshot::Sender<Value>>>,
}

impl WecomOutbound {
    fn unredirected_http(&self) -> reqwest::Client {
        self.unredirected_http.clone().unwrap_or_else(|| {
            reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .expect("build WeCom unredirected HTTP client")
        })
    }
}

// Cancellation must release the receipt slot even before a timeout.
struct PendingAck<'a> {
    outbound: &'a WecomOutbound,
    req_id: &'a str,
}

impl Drop for PendingAck<'_> {
    fn drop(&mut self) {
        self.outbound.pending_acks.lock().remove(self.req_id);
    }
}

#[derive(Default)]
struct PassiveRequests {
    streaming: HashMap<String, Instant>,
    consumed: HashSet<String>,
    consumed_order: VecDeque<String>,
}

impl PassiveRequests {
    fn prune_stale_streams(&mut self, now: Instant) {
        self.streaming
            .retain(|_, started| now.saturating_duration_since(*started) < STREAMING_REQ_ID_TTL);
    }

    fn is_available(&mut self, req_id: &str) -> bool {
        self.prune_stale_streams(Instant::now());
        !self.streaming.contains_key(req_id) && !self.consumed.contains(req_id)
    }

    fn start_stream(&mut self, req_id: &str) {
        let now = Instant::now();
        self.prune_stale_streams(now);
        if !self.streaming.contains_key(req_id) && self.streaming.len() >= STREAMING_REQ_ID_CAPACITY
        {
            if let Some(oldest) = self
                .streaming
                .iter()
                .min_by_key(|(_, started)| **started)
                .map(|(id, _)| id.clone())
            {
                self.streaming.remove(&oldest);
            }
        }
        self.streaming.insert(req_id.to_owned(), now);
    }

    fn clear_streams(&mut self) {
        self.streaming.clear();
    }

    fn consume(&mut self, req_id: &str) {
        if self.consumed.insert(req_id.to_owned()) {
            self.consumed_order.push_back(req_id.to_owned());
            if self.consumed_order.len() > CONSUMED_REQ_ID_CAPACITY {
                if let Some(oldest) = self.consumed_order.pop_front() {
                    self.consumed.remove(&oldest);
                }
            }
        }
    }
}

impl WecomOutbound {
    fn accept_ack(&self, req_id: &str, frame: &Value) -> bool {
        let Some(tx) = self.pending_acks.lock().remove(req_id) else {
            return false;
        };
        let _ = tx.send(frame.clone());
        true
    }

    async fn request(&self, cmd: &str, req_id: &str, body: Value) -> Result<Value, SendFailure> {
        let _command_guard = self.command_lock.lock().await;
        let timeout = if cmd.starts_with("aibot_upload_media_") {
            MEDIA_ACK_TIMEOUT
        } else {
            REPLY_ACK_TIMEOUT
        };
        // Uploading a part never delivers a message. A failed upload still
        // permits the caller to send the original text instead of a card.
        let missing = |reason| {
            if cmd.starts_with("aibot_upload_media_") {
                SendFailure::Rejected(reason)
            } else {
                SendFailure::Unconfirmed(reason)
            }
        };

        for attempt in 0..=WECOM_CONFLICT_MAX_RETRIES {
            let (tx, rx) = oneshot::channel();
            {
                let mut pending = self.pending_acks.lock();
                if pending.contains_key(req_id) {
                    return Err(SendFailure::Rejected("企业微信请求正在等待回执".into()));
                }
                pending.insert(req_id.to_owned(), tx);
            }
            let frame = {
                let _request = PendingAck {
                    outbound: self,
                    req_id,
                };
                self.send_frame(cmd, req_id, body.clone())
                    .map_err(SendFailure::Rejected)?;
                tokio::time::timeout(timeout, rx)
                    .await
                    .map_err(|_| missing(format!("企业微信 {cmd} 回执超时")))?
                    .map_err(|_| missing("企业微信发送期间长连接断开".into()))?
            };
            match response_code(&frame) {
                Some(0) => return Ok(frame["body"].clone()),
                Some(WECOM_ERR_COMMAND_CONFLICT) if attempt < WECOM_CONFLICT_MAX_RETRIES => {
                    let backoff = WECOM_CONFLICT_RETRY_BASE
                        .saturating_mul(1u32 << attempt)
                        .min(Duration::from_secs(2));
                    eprintln!(
                        "[im/wecom] command conflict (errcode=6000), retrying cmd={cmd} req_id={req_id} attempt={}",
                        attempt + 1
                    );
                    tokio::time::sleep(backoff).await;
                    continue;
                }
                Some(code) => {
                    return Err(SendFailure::Rejected(format!(
                        "企业微信 {cmd} 失败 (errcode={code})"
                    )))
                }
                None => return Err(missing(format!("企业微信 {cmd} 回执缺少状态码"))),
            }
        }

        Err(SendFailure::Rejected(format!(
            "企业微信 {cmd} 失败 (errcode={WECOM_ERR_COMMAND_CONFLICT})"
        )))
    }

    async fn upload_media(&self, kind: &str, name: &str, bytes: &[u8]) -> Result<String, String> {
        let chunks = bytes.chunks(MEDIA_CHUNK_SIZE);
        if !(1..=100).contains(&chunks.len()) {
            return Err("企业微信附件为空或超过分片上限".into());
        }
        let init = self.request("aibot_upload_media_init", &new_req_id("init"), json!({
            "type":kind, "filename":name, "total_size":bytes.len(), "total_chunks":chunks.len(),
            "md5":super::wechat::media_md5_hex(bytes)
        })).await?;
        let upload_id = init["upload_id"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .ok_or("企业微信上传初始化未返回 upload_id")?;
        for (index, chunk) in chunks.enumerate() {
            self.request(
                "aibot_upload_media_chunk",
                &new_req_id("chunk"),
                json!({
                    "upload_id":upload_id, "chunk_index":index,
                    "base64_data":base64::engine::general_purpose::STANDARD.encode(chunk)
                }),
            )
            .await?;
        }
        let finish = self
            .request(
                "aibot_upload_media_finish",
                &new_req_id("finish"),
                json!({"upload_id":upload_id}),
            )
            .await?;
        finish["media_id"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .map(str::to_owned)
            .ok_or_else(|| "企业微信上传完成未返回 media_id".into())
    }

    fn send_frame(&self, cmd: &str, req_id: &str, body: Value) -> Result<(), String> {
        let frame = json!({"cmd":cmd, "headers":{"req_id":req_id}, "body":body});
        let guard = self.tx_slot.read();
        let tx = guard
            .as_ref()
            .ok_or_else(|| "企业微信长连接当前未就绪，请等待自动重连".to_string())?;
        let text =
            serde_json::to_string(&frame).map_err(|e| format!("序列化企业微信报文失败: {e}"))?;
        tx.send(text)
            .map_err(|_| "企业微信长连接发送通道已关闭".to_string())
    }

    fn reserve_passive<'a>(&self, target: &'a ImOutboundTarget) -> Option<&'a str> {
        let req_id = target.reply_token.as_deref().filter(|s| !s.is_empty())?;
        let mut requests = self.passive_requests.lock();
        if !requests.is_available(req_id) {
            return None;
        }
        requests.consume(req_id);
        Some(req_id)
    }

    async fn push_chunks(
        &self,
        target: &ImOutboundTarget,
        chunks: impl IntoIterator<Item = String>,
    ) -> Result<(), String> {
        for chunk in chunks {
            self.request(
                "aibot_send_msg",
                &new_req_id("push"),
                json!({
                    "chatid": target.chat_id,
                    "chat_type": if target.is_group { 2 } else { 1 },
                    "msgtype": "markdown",
                    "markdown": { "content": chunk }
                }),
            )
            .await?;
        }
        Ok(())
    }

    async fn send_preview(
        &self,
        req_id: &str,
        handle: &mut StreamHandle,
        content: &str,
    ) -> Result<(), SendFailure> {
        if handle.draft_id == PREVIEW_ACK_MISSING {
            return Ok(());
        }
        let body = stream_body(&handle.platform_id, content, false);
        match self.request("aibot_respond_msg", req_id, body).await {
            Ok(_) => Ok(()),
            Err(error @ SendFailure::Unconfirmed(_)) => {
                handle.draft_id = PREVIEW_ACK_MISSING;
                Err(error)
            }
            Err(error) => Err(error),
        }
    }
}

fn stream_body(stream_id: &str, content: &str, finish: bool) -> Value {
    json!({"msgtype":"stream","stream":{"id":stream_id, "content":content, "finish":finish}})
}

impl ImOutboundClient for WecomOutbound {
    fn platform(&self) -> ImPlatform {
        ImPlatform::Wecom
    }

    fn send_text<'a>(
        &'a self,
        target: &'a ImOutboundTarget,
        text: &'a str,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let formatted = flatten_markdown_tables(text);
            let chunks = split_markdown_chunks(&formatted, ImPlatform::Wecom.max_text_chars());
            let mut chunks = chunks.into_iter().peekable();
            if let Some(first) = chunks.peek() {
                if let Some(req_id) = self.reserve_passive(target) {
                    self.request(
                        "aibot_respond_msg",
                        req_id,
                        stream_body(&new_req_id("stream"), first, true),
                    )
                    .await?;
                    chunks.next();
                }
            }
            self.push_chunks(target, chunks).await
        })
    }

    fn send_approval_prompt<'a>(
        &'a self,
        target: &'a ImOutboundTarget,
        text: &'a str,
        _actions: &'a [ImApprovalAction],
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let formatted = flatten_markdown_tables(text);
            self.push_chunks(
                target,
                split_markdown_chunks(&formatted, ImPlatform::Wecom.max_text_chars()),
            )
            .await
        })
    }

    fn send_media_file<'a>(
        &'a self,
        target: &'a ImOutboundTarget,
        path: &'a Path,
        caption: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let name = path
                .file_name()
                .ok_or("企业微信附件缺少文件名")?
                .to_string_lossy();
            let bytes = read_local_media(path, IM_MAX_ATTACHMENT_BYTES).await?;
            let kind = match super::media_mime(path, &bytes).as_str() {
                "image/jpeg" | "image/png" | "image/gif" => "image",
                "video/mp4" => "video",
                "audio/amr" => "voice",
                _ => "file",
            };
            let media_id = self.upload_media(kind, &name, &bytes).await?;
            let mut body = json!({"msgtype":kind, (kind):{"media_id":media_id}});
            if let Some(req_id) = self.reserve_passive(target) {
                self.request("aibot_respond_msg", req_id, body).await?;
            } else {
                body["chatid"] = json!(target.chat_id);
                self.request("aibot_send_msg", &new_req_id("media"), body)
                    .await?;
            }
            if let Some(caption) = caption.filter(|text| !text.trim().is_empty()) {
                self.send_text(target, caption).await?;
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
            let url = validate_wecom_attachment_url(&pending.url_or_key)?;
            let resp = self
                .unredirected_http()
                .get(url)
                .timeout(Duration::from_secs(30))
                .send()
                .await
                .map_err(|e| format!("企业微信附件下载失败: {}", e.without_url()))?;
            save_wecom_download(resp, pending, inbox_dir)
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
            let Some(req_id) = target.reply_token.as_deref().filter(|s| !s.is_empty()) else {
                return Ok(None);
            };
            {
                let mut requests = self.passive_requests.lock();
                if !requests.is_available(req_id) {
                    return Ok(None);
                }
                requests.start_stream(req_id);
            }
            let mut handle = StreamHandle {
                platform_id: new_req_id("stream"),
                draft_id: 0,
                ..Default::default()
            };
            let formatted = flatten_markdown_tables(initial_text);
            let content = &formatted[..formatted.floor_char_boundary(STREAM_MAX_BYTES)];
            if let Err(SendFailure::Rejected(error)) =
                self.send_preview(req_id, &mut handle, content).await
            {
                let mut requests = self.passive_requests.lock();
                requests.streaming.remove(req_id);
                requests.consume(req_id);
                return Err(error);
            }
            // An unconfirmed preview may already be visible. Retain the stream
            // so final delivery edits that message instead of creating a second.
            Ok(Some(handle))
        })
    }

    fn update_stream<'a>(
        &'a self,
        target: &'a ImOutboundTarget,
        handle: &'a mut StreamHandle,
        full_text: &'a str,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let Some(req_id) = target.reply_token.as_deref().filter(|s| !s.is_empty()) else {
                return Ok(());
            };
            let formatted = flatten_markdown_tables(full_text);
            let preview = &formatted[..formatted.floor_char_boundary(STREAM_MAX_BYTES)];
            self.send_preview(req_id, handle, preview)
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
            if let Some(req_id) = target.reply_token.as_deref().filter(|s| !s.is_empty()) {
                let formatted = flatten_markdown_tables(final_text);
                let (first, overflow) =
                    formatted.split_at(formatted.floor_char_boundary(STREAM_MAX_BYTES));
                {
                    let mut requests = self.passive_requests.lock();
                    // The first stream frame already owns this request, even if the final
                    // frame cannot be queued after a disconnect.
                    requests.streaming.remove(req_id);
                    requests.consume(req_id);
                }
                let body = stream_body(&handle.platform_id, first, true);
                let result = if handle.draft_id == PREVIEW_ACK_MISSING {
                    // Do not bind a late preview receipt to the final frame.
                    self.send_frame("aibot_respond_msg", req_id, body)?;
                    Err(super::uncertain_delivery(
                        "企业微信预览回执缺失，无法确认流式收尾",
                    ))
                } else {
                    self.request("aibot_respond_msg", req_id, body).await?;
                    Ok(())
                };
                self.push_chunks(
                    target,
                    split_markdown_chunks(overflow, ImPlatform::Wecom.max_text_chars()),
                )
                .await?;
                result
            } else {
                self.send_text(target, final_text).await
            }
        })
    }
}

async fn save_wecom_download(
    resp: reqwest::Response,
    pending: &ImPendingAttachment,
    inbox_dir: &Path,
) -> Result<ImInboundAttachment, String> {
    if !resp.status().is_success() {
        return Err(format!("企业微信附件下载失败 (HTTP {})", resp.status()));
    }
    // The standard file callback contains only url and aeskey. The CDN
    // identifies the original document in its Content-Disposition header.
    let mut file_name = pending.file_name.clone();
    if pending.kind == "file" && file_name.ends_with(".bin") {
        if let Some(name) = resp
            .headers()
            .get(reqwest::header::CONTENT_DISPOSITION)
            .and_then(|value| value.to_str().ok())
            .and_then(wecom_download_name)
        {
            file_name = name;
        }
    }
    // The size limit applies to plaintext. WeCom pads to a 32-byte boundary.
    let limit = IM_MAX_ATTACHMENT_BYTES + if pending.aes_key.is_some() { 32 } else { 0 };
    let mut bytes = read_response_bytes_limited(resp, limit).await?;
    if let Some(key) = pending.aes_key.as_deref() {
        decrypt_wecom_media(&mut bytes, key)?;
    }
    save_inbound_file(inbox_dir, &file_name, pending.mime_type.as_deref(), &bytes).await
}

fn wecom_download_name(disposition: &str) -> Option<String> {
    let mut fallback = None;
    for (key, value) in disposition
        .split(';')
        .filter_map(|part| part.trim().split_once('='))
    {
        let extended = key.trim().eq_ignore_ascii_case("filename*");
        let mut value = value.trim().trim_matches('"');
        if extended {
            let Some((charset, encoded)) = value.split_once("''") else {
                continue;
            };
            if !charset.eq_ignore_ascii_case("utf-8") {
                continue;
            }
            value = encoded;
        } else if !key.trim().eq_ignore_ascii_case("filename") {
            continue;
        }
        let Ok(decoded) = percent_encoding::percent_decode_str(value).decode_utf8() else {
            continue;
        };
        let name = decoded.trim();
        if matches!(name, "" | "." | "..")
            || name.contains(['/', '\\'])
            || name.chars().any(char::is_control)
        {
            continue;
        }
        if extended {
            return Some(name.to_owned());
        }
        fallback = Some(name.to_owned());
    }
    fallback
}

fn validate_wecom_attachment_url(raw: &str) -> Result<reqwest::Url, String> {
    if !raw.starts_with("https://") {
        return Err("企业微信附件地址必须使用 https://".into());
    }
    let url = platform_https_url(raw).ok_or("无效的企业微信附件 HTTPS 地址")?;
    let trusted = url.host_str().is_some_and(|host| {
        [
            ".weixin.qq.com",
            ".qpic.cn",
            ".wecom.work",
            ".gtimg.cn",
            ".qlogo.cn",
        ]
        .iter()
        .any(|suffix| host.ends_with(suffix))
    });
    if !trusted {
        return Err("企业微信附件地址不在受信任的企微 CDN 域名范围内".into());
    }
    Ok(url)
}

fn response_code(frame: &Value) -> Option<i64> {
    frame
        .get("errcode")
        .and_then(Value::as_i64)
        .or_else(|| frame.pointer("/body/errcode").and_then(Value::as_i64))
}

fn response_message(frame: &Value) -> &str {
    frame
        .get("errmsg")
        .or_else(|| frame.pointer("/body/errmsg"))
        .and_then(Value::as_str)
        .unwrap_or("unknown")
}

fn subscribe_ack(frame: &Value, sub_req_id: &str) -> Option<Result<(), String>> {
    if frame.pointer("/headers/req_id").and_then(Value::as_str) != Some(sub_req_id) {
        return None;
    }
    response_code(frame).map(|code| {
        if code == 0 {
            Ok(())
        } else {
            Err(format!(
                "企业微信订阅失败 (errcode={code}): {}",
                response_message(frame)
            ))
        }
    })
}

async fn subscribe(stream: &mut WsStream, bot_id: &str, secret: &str) -> Result<(), String> {
    let sub_req_id = new_req_id("sub");
    let frame = json!({
        "cmd": "aibot_subscribe",
        "headers": { "req_id": sub_req_id },
        "body": { "bot_id": bot_id, "secret": secret },
    });
    tokio::time::timeout(Duration::from_secs(10), async {
        stream
            .send(WsMessage::text(frame.to_string()))
            .await
            .map_err(|e| format!("企业微信订阅发送失败: {e}"))?;
        while let Some(msg) = stream.next().await {
            match msg.map_err(|e| format!("企业微信订阅读取失败: {e}"))? {
                WsMessage::Text(text) => {
                    if let Ok(frame) = serde_json::from_str(&text) {
                        if let Some(result) = subscribe_ack(&frame, &sub_req_id) {
                            return result;
                        }
                    }
                }
                WsMessage::Ping(payload) => stream
                    .send(WsMessage::Pong(payload))
                    .await
                    .map_err(|e| format!("企业微信心跳响应失败: {e}"))?,
                WsMessage::Close(_) => break,
                _ => {}
            }
        }
        Err("企业微信连接在订阅确认前关闭，请检查 Bot ID 与 Secret".into())
    })
    .await
    .map_err(|_| "企业微信订阅响应超时".to_string())?
}

pub async fn test_connection(host: &dyn ImBotHost, secrets: &ImChannelSecrets) -> ImTestResult {
    let bot_id = secrets.bot_id.as_deref().unwrap_or("").trim();
    let secret = secrets.secret.as_deref().unwrap_or("").trim();
    let result = async {
        let mut stream = connect_wss(host, WECOM_WSS_URL).await?;
        let res = subscribe(&mut stream, bot_id, secret).await;
        // 企微单个 Bot 仅允许一条活跃长连接：测试完立刻发 Close 释放名额，避免随后建真实连接撞车。
        let _ = stream.close(None).await;
        res
    }
    .await;
    match result {
        Ok(()) => ImTestResult {
            ok: true,
            message: "企业微信智能机器人长连接鉴权成功".into(),
            bot_username: Some(bot_id.to_string()),
        },
        Err(message) => ImTestResult {
            ok: false,
            message,
            bot_username: None,
        },
    }
}

pub fn spawn(
    ctx: ChannelRuntimeContext,
    events_tx: mpsc::UnboundedSender<AdapterEvent>,
    cancel: CancellationToken,
) -> Arc<dyn ImOutboundClient> {
    let bot_id = ctx
        .secrets
        .bot_id
        .as_deref()
        .unwrap_or("")
        .trim()
        .to_string();
    let secret = ctx
        .secrets
        .secret
        .as_deref()
        .unwrap_or("")
        .trim()
        .to_string();
    let host = ctx.host;
    let outbound = Arc::new(WecomOutbound {
        unredirected_http: Some(host.unredirected_http_client()),
        ..WecomOutbound::default()
    });
    let channel_id = ctx.config.id.clone();
    let runner_out = Arc::clone(&outbound);

    host.runtime_handle().spawn(async move {
        let mut attempt = 0u32;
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
                bot_username: Some(bot_id.clone()),
                reconnect_attempt: attempt,
            });
            let res = run_wecom_session(
                host.as_ref(),
                &channel_id,
                &bot_id,
                &secret,
                &runner_out,
                &events_tx,
                &cancel,
                &mut attempt,
            )
            .await;
            *runner_out.tx_slot.write() = None;
            runner_out.pending_acks.lock().clear();
            runner_out.passive_requests.lock().clear_streams();
            match res {
                Ok(()) => break,
                Err(err) => {
                    attempt = attempt.saturating_add(1);
                    let _ = events_tx.send(AdapterEvent::Status {
                        status: ImChannelStatus::Reconnecting,
                        error: Some(err),
                        bot_username: Some(bot_id.clone()),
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
            bot_username: Some(bot_id.clone()),
            reconnect_attempt: 0,
        });
    });

    outbound
}

async fn run_wecom_session(
    host: &dyn ImBotHost,
    channel_id: &str,
    bot_id: &str,
    secret: &str,
    outbound: &WecomOutbound,
    events_tx: &mpsc::UnboundedSender<AdapterEvent>,
    cancel: &CancellationToken,
    attempt: &mut u32,
) -> Result<(), String> {
    let mut ws_stream = tokio::select! {
        _ = cancel.cancelled() => return Ok(()),
        result = async {
            let mut stream = connect_wss(host, WECOM_WSS_URL).await?;
            subscribe(&mut stream, bot_id, secret).await?;
            Ok::<_, String>(stream)
        } => result?,
    };

    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<String>();
    *outbound.tx_slot.write() = Some(out_tx);
    *attempt = 0;
    let _ = events_tx.send(AdapterEvent::Status {
        status: ImChannelStatus::Connected,
        error: None,
        bot_username: Some(bot_id.to_string()),
        reconnect_attempt: 0,
    });

    let heartbeat_interval = Duration::from_secs(30);
    let mut last_pong = Instant::now();
    let mut ping_interval =
        tokio::time::interval_at(last_pong + heartbeat_interval, heartbeat_interval);
    ping_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        tokio::select! {
            _ = cancel.cancelled() => {
                let _ = ws_stream.close(None).await;
                return Ok(());
            }
            _ = tokio::time::sleep_until(last_pong + HEARTBEAT_TIMEOUT) => {
                return Err("企业微信长连接心跳响应超时".into());
            }
            _ = ping_interval.tick() => {
                let ping = json!({
                    "cmd": "ping",
                    "headers": { "req_id": new_req_id("ping") },
                });
                ws_stream
                    .send(WsMessage::text(ping.to_string()))
                    .await
                    .map_err(|e| format!("企业微信心跳失败: {e}"))?;
            }
            Some(payload) = out_rx.recv() => {
                ws_stream
                    .send(WsMessage::text(payload))
                    .await
                    .map_err(|e| format!("企业微信发送帧失败: {e}"))?;
            }
            next = ws_stream.next() => {
                let Some(msg) = next else {
                    return Err("企业微信长连接已断开".into());
                };
                match msg.map_err(|e| format!("企业微信读取异常: {e}"))? {
                    WsMessage::Text(txt) => {
                        let Ok(frame) = serde_json::from_str::<Value>(&txt) else {
                            continue;
                        };
                        let cmd = frame.get("cmd").and_then(Value::as_str).unwrap_or("");
                        let req_id = frame
                            .pointer("/headers/req_id")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        let code = response_code(&frame);
                        if !cmd.ends_with("_callback") && outbound.accept_ack(req_id, &frame) {
                            continue;
                        }
                        if matches!(cmd, "ping" | "pong") || (req_id.starts_with("ping_") && code == Some(0)) {
                            last_pong = Instant::now();
                        }
                        if is_wecom_disconnected_event(&frame) {
                            // 已被其他终端顶下线：适当拉大重连退避，避免两端每秒互踢死循环。
                            *attempt = (*attempt).max(3);
                            let _ = ws_stream.close(None).await;
                            return Err(
                                "企业微信长连接已被其他终端顶替下线，将稍后自动重连".into(),
                            );
                        }
                        if let Some(code) = code.filter(|&code| code != 0) {
                            eprintln!(
                                "[im/wecom] server ACK failed (channel={channel_id}, req_id={req_id}, errcode={code}): {}",
                                response_message(&frame)
                            );
                        }
                        if cmd == "aibot_msg_callback" {
                            if let Some(inbound) = parse_wecom_callback(channel_id, &frame) {
                                let _ = events_tx.send(AdapterEvent::Inbound(inbound));
                            }
                        }
                    }
                    WsMessage::Ping(payload) => {
                        last_pong = Instant::now();
                        ws_stream.send(WsMessage::Pong(payload)).await
                            .map_err(|e| format!("企业微信心跳响应失败: {e}"))?;
                    }
                    WsMessage::Pong(_) => last_pong = Instant::now(),
                    WsMessage::Close(_) => return Err("企业微信服务端关闭了连接".into()),
                    _ => {}
                }
            }
        }
    }
}

fn is_wecom_disconnected_event(frame: &Value) -> bool {
    if frame.get("cmd").and_then(Value::as_str) != Some("aibot_event_callback") {
        return false;
    }
    let event = frame.pointer("/body/event");
    let event_type = event
        .and_then(|value| {
            value
                .get("eventtype")
                .and_then(Value::as_str)
                .or_else(|| value.as_str())
        })
        .unwrap_or("");
    event_type == "disconnected_event"
}

fn wecom_media(message: &Value, kind: &str, fallback_name: String) -> Option<ImPendingAttachment> {
    let media = message.get(kind)?;
    let url = media
        .get("url")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())?;
    let mime_type = match kind {
        "image" => Some("image/jpeg"),
        "video" => Some("video/mp4"),
        _ => None,
    };
    Some(ImPendingAttachment {
        file_name: media
            .get("filename")
            .or_else(|| media.get("file_name"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map_or(fallback_name, str::to_string),
        mime_type: mime_type.map(str::to_string),
        url_or_key: url.to_string(),
        aes_key: media
            .get("aeskey")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(str::to_string),
        kind: kind.to_string(),
        extra: Value::Null,
    })
}

fn decrypt_wecom_media(bytes: &mut Vec<u8>, aes_key: &str) -> Result<(), String> {
    if bytes.is_empty() || bytes.len() % 16 != 0 {
        return Err("无效的企业微信 AES-256-CBC 密文长度".into());
    }
    let key = base64::engine::general_purpose::STANDARD_NO_PAD
        .decode(aes_key.trim().trim_end_matches('='))
        .map_err(|_| "无效的企业微信附件 AES 密钥编码")?;
    let cipher = Aes256::new_from_slice(&key).map_err(|_| "无效的企业微信附件 AES 密钥长度")?;
    let mut previous = Block::<Aes256>::clone_from_slice(&key[..16]);
    for chunk in bytes.chunks_exact_mut(16) {
        let encrypted = Block::<Aes256>::clone_from_slice(chunk);
        cipher.decrypt_block(Block::<Aes256>::from_mut_slice(chunk));
        for (byte, prev) in chunk.iter_mut().zip(previous) {
            *byte ^= prev;
        }
        previous = encrypted;
    }
    // WeCom uses PKCS#7 padding to a 32-byte boundary for media.
    let pad = usize::from(bytes[bytes.len() - 1]);
    if !(1..=32).contains(&pad)
        || pad > bytes.len()
        || bytes[bytes.len() - pad..]
            .iter()
            .any(|&byte| usize::from(byte) != pad)
    {
        return Err("无效的企业微信附件 PKCS#7 填充".into());
    }
    bytes.truncate(bytes.len() - pad);
    Ok(())
}

fn wecom_content(body: &Value, msg_id: &str) -> (String, Vec<ImPendingAttachment>) {
    let msgtype = body
        .get("msgtype")
        .and_then(Value::as_str)
        .unwrap_or("text");
    let mut pending_attachments = Vec::new();
    let text = match msgtype {
        "text" => body
            .pointer("/text/content")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string(),
        "mixed" => {
            let mut parts = Vec::new();
            if let Some(items) = body.pointer("/mixed/msg_item").and_then(Value::as_array) {
                for (index, item) in items.iter().enumerate() {
                    if let Some(t) = item.pointer("/text/content").and_then(Value::as_str) {
                        parts.push(t.trim().to_string());
                    }
                    if let Some(media) =
                        wecom_media(item, "image", format!("wecom_{msg_id}_{index}.jpg"))
                    {
                        pending_attachments.push(media);
                    }
                }
            }
            parts.join("\n")
        }
        "voice" => body
            .pointer("/voice/content")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string(),
        "image" | "file" | "video" => {
            let extension = match msgtype {
                "image" => "jpg",
                "video" => "mp4",
                _ => "bin",
            };
            if let Some(media) = wecom_media(body, msgtype, format!("wecom_{msg_id}.{extension}")) {
                pending_attachments.push(media);
            }
            String::new()
        }
        _ => String::new(),
    };
    (text, pending_attachments)
}

pub fn parse_wecom_callback(channel_id: &str, frame: &Value) -> Option<ImInboundMessage> {
    let id = |value: &Value| {
        value
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    let req_id = id(&frame["headers"]["req_id"]);
    let body = frame.get("body")?;
    let msg_id = id(&body["msgid"]).or_else(|| req_id.clone())?;
    let sender_id = id(&body["from"]["userid"])?;
    let is_group = body["chattype"] == "group";
    // A missing group destination must never route into the sender's private conversation.
    let chat_id = match id(&body["chatid"]) {
        Some(id) => id,
        None if !is_group => sender_id.clone(),
        None => return None,
    };

    let (text, mut pending_attachments) = wecom_content(body, &msg_id);
    let msgtype = body["msgtype"].as_str().unwrap_or("text");
    if text.is_empty() && pending_attachments.is_empty() && !(is_group && msgtype == "text") {
        return None;
    }

    let (quoted_text, quoted_sender) = ["quote", "quoted_msg"]
        .into_iter()
        .find_map(|key| {
            let quote = body.get(key)?;
            let (quoted, media) = wecom_content(quote, &msg_id);
            let quoted_text = [
                quote.as_str(),
                Some(quoted.as_str()),
                quote["text"].as_str(),
                quote["content"].as_str(),
            ]
            .into_iter()
            .flatten()
            .map(str::trim)
            .find(|text| !text.is_empty())
            .or_else(|| match quote["msgtype"].as_str()? {
                "image" | "mixed" => Some("[图片]"),
                "file" => Some("[文件]"),
                "video" => Some("[视频]"),
                _ => None,
            })?;
            if !text.trim().is_empty() && pending_attachments.is_empty() {
                pending_attachments = media;
            }
            let sender = quote.pointer("/from/userid").and_then(Value::as_str);
            Some((
                Some(quoted_text.chars().take(1200).collect()),
                sender.map(str::to_owned),
            ))
        })
        .unwrap_or_default();

    Some(ImInboundMessage {
        pending_attachments,
        channel_id: channel_id.to_string(),
        platform: ImPlatform::Wecom,
        platform_message_id: msg_id,
        chat_id: chat_id.clone(),
        thread_key: format!("wc:{chat_id}"),
        thread_id: None,
        is_group,
        // WeCom group AI bot callbacks are already `@bot`-scoped by the platform.
        mentioned_bot: true,
        is_at_all: false,
        quoted_text,
        quoted_sender,
        sender_id,
        sender_name: None,
        text,
        attachments: Vec::new(),
        reply_token: req_id,
        action_payload: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wecom_group_callbacks_require_a_group_route_and_a_stable_id() {
        let mut frame = json!({
            "headers": { "req_id": "req_987" },
            "body": {
                "msgid": "", "chattype": "group", "from": {"userid": "alice"},
                "msgtype": "text", "text": {"content": "群内问题"}
            }
        });
        assert!(parse_wecom_callback("im_wc", &frame).is_none());
        frame["body"]["chatid"] = json!("group_id");
        let msg = parse_wecom_callback("im_wc", &frame).unwrap();
        assert_eq!(msg.chat_id, "group_id");
        assert_eq!(msg.platform_message_id, "req_987");
        frame["headers"]["req_id"] = json!(" ");
        assert!(parse_wecom_callback("im_wc", &frame).is_none());
        frame["body"]["msgid"] = json!("msg_123");
        frame["body"]["from"]["userid"] = json!("");
        assert!(parse_wecom_callback("im_wc", &frame).is_none());
    }

    #[test]
    fn parses_wecom_aibot_msg_callback_text_and_req_id() {
        let mut frame = json!({
            "cmd": "aibot_msg_callback",
            "headers": { "req_id": "req_987" },
            "body": {
                "msgid": "msg_111",
                "chattype": "single",
                "from": { "userid": "zhangsan" },
                "msgtype": "text",
                "text": { "content": "帮我总结周报" }
            }
        });
        let parsed = parse_wecom_callback("im_wc", &frame).unwrap();
        assert_eq!(parsed.sender_id, "zhangsan");
        assert_eq!(parsed.chat_id, "zhangsan");
        assert_eq!(parsed.text, "帮我总结周报");
        assert_eq!(parsed.reply_token.as_deref(), Some("req_987"));
        assert_eq!(parsed.quoted_text, None);
        for key in ["quote", "quoted_msg"] {
            frame["body"][key] = json!({
                "text": { "content": "上周周报" },
                "from": { "userid": "alice" },
            });
            let parsed = parse_wecom_callback("im_wc", &frame).unwrap();
            assert_eq!(parsed.quoted_text.as_deref(), Some("上周周报"));
            assert_eq!(parsed.quoted_sender.as_deref(), Some("alice"));
            frame["body"].as_object_mut().unwrap().remove(key);
        }
    }
    #[test]
    fn wecom_rich_quotes_preserve_voice_files_and_mixed_images() {
        let mut frame = json!({
            "headers":{"req_id":"req"},
            "body":{"msgid":"msg", "from":{"userid":"user"}, "msgtype":"text",
                "text":{"content":"请总结引用的消息"},
                "quote":{"msgtype":"voice", "voice":{"content":"语音转写"}}
            }
        });
        let parsed = parse_wecom_callback("im", &frame).unwrap();
        assert_eq!(parsed.quoted_text.as_deref(), Some("语音转写"));
        let media = json!({"url":"https://wwcdn.weixin.qq.com/content", "aeskey":"key"});
        for kind in ["file", "image", "mixed"] {
            frame["body"]["quote"] = if kind == "mixed" {
                json!({"msgtype":"mixed","mixed":{"msg_item":[
                    {"msgtype":"text","text":{"content":"报表"}},
                    {"msgtype":"image","image":media}
                ]}})
            } else {
                json!({"msgtype":kind,(kind):media})
            };
            let parsed = parse_wecom_callback("im", &frame).unwrap();
            assert_eq!(parsed.text, "请总结引用的消息");
            assert_eq!(parsed.pending_attachments.len(), 1, "{kind}");
            assert_eq!(
                parsed.pending_attachments[0].aes_key.as_deref(),
                Some("key")
            );
            if kind == "mixed" {
                assert!(parsed.quoted_text.unwrap().contains("报表"));
            }
        }
        frame["body"]["text"]["content"] = json!(" ");
        assert!(parse_wecom_callback("im", &frame).is_none());
    }

    #[tokio::test]
    async fn wecom_file_callback_recovers_the_downloaded_document_name() {
        let msg = parse_wecom_callback(
            "im",
            &json!({"body":{
                "msgid":"msg","from":{"userid":"user"}, "msgtype":"file",
                "file":{"url":"https://wwcdn.weixin.qq.com/content"}
            }}),
        )
        .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let oversized =
            reqwest::Response::from(http::Response::new(vec![0u8; IM_MAX_ATTACHMENT_BYTES + 1]));
        assert!(
            save_wecom_download(oversized, &msg.pending_attachments[0], dir.path())
                .await
                .is_err()
        );
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
        for (header, expected) in [
            (
                "attachment; filename=report.csv; filename*=UTF-8''%E5%91%A8%E6%8A%A5.pdf",
                "周报.pdf",
            ),
            (
                "attachment; filename=\"sales report.xlsx\"",
                "sales report.xlsx",
            ),
            (
                "attachment; filename*=UTF-8''..%2Fnot-a-file.txt",
                "wecom_msg.bin",
            ),
        ] {
            let resp = reqwest::Response::from(
                http::Response::builder()
                    .header("Content-Disposition", header)
                    .body("test data")
                    .unwrap(),
            );
            let saved = save_wecom_download(resp, &msg.pending_attachments[0], dir.path())
                .await
                .unwrap();
            assert_eq!(saved.file_name, expected);
            assert_eq!(
                Path::new(&saved.local_path).extension(),
                Path::new(expected).extension()
            );
            assert_eq!(std::fs::read(saved.local_path).unwrap(), b"test data");
        }
    }

    #[tokio::test]
    async fn decrypts_wecom_cbc_media_with_padded_and_unpadded_keys() {
        use aes::cipher::BlockEncrypt;

        let key = *b"0123456789abcdef0123456789abcdef";
        let encoded_key = base64::engine::general_purpose::STANDARD.encode(key);
        let cipher = Aes256::new_from_slice(&key).unwrap();
        let png = base64::engine::general_purpose::STANDARD.decode(
            "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4z8AAAAMBAQDJ/pLvAAAAAElFTkSuQmCC"
        ).unwrap();
        let dir = tempfile::tempdir().unwrap();
        for plain in [
            b"short media".as_slice(),
            b"an exactly 32-byte media payload",
            png.as_slice(),
        ] {
            let pad = 32 - plain.len() % 32;
            let mut ciphertext = plain.to_vec();
            ciphertext.resize(plain.len() + pad, pad as u8);
            let mut previous: [u8; 16] = key[..16].try_into().unwrap();
            for chunk in ciphertext.chunks_exact_mut(16) {
                for (byte, prev) in chunk.iter_mut().zip(previous) {
                    *byte ^= prev;
                }
                cipher.encrypt_block(Block::<Aes256>::from_mut_slice(chunk));
                previous.copy_from_slice(chunk);
            }

            for encoded in [&encoded_key, encoded_key.trim_end_matches('=')] {
                let mut decrypted = ciphertext.clone();
                decrypt_wecom_media(&mut decrypted, encoded).unwrap();
                assert_eq!(decrypted, plain);
            }

            let kind = if plain == png.as_slice() {
                "image"
            } else {
                "file"
            };
            let frame = json!({"body":{
                "msgid":"msg","from":{"userid":"user"},"msgtype":kind,
                (kind):{"url":"https://wwcdn.weixin.qq.com/download", "aeskey":encoded_key}
            }});
            let event = parse_wecom_callback("im", &frame).unwrap();
            let resp = reqwest::Response::from(
                http::Response::builder()
                    .header(
                        "Content-Disposition",
                        "attachment; filename*=UTF-8''%E5%91%A8%E6%8A%A5.txt",
                    )
                    .body(ciphertext.clone())
                    .unwrap(),
            );
            let file = save_wecom_download(resp, &event.pending_attachments[0], dir.path())
                .await
                .unwrap();
            assert_eq!(std::fs::read(&file.local_path).unwrap(), plain);
            if kind == "image" {
                assert!(file.file_name.ends_with(".png"));
                assert_eq!(file.mime_type.as_deref(), Some("image/png"));
            } else {
                assert_eq!(file.file_name, "周报.txt");
            }

            // Changing the preceding block's last byte makes the final pad byte invalid.
            let preceding = ciphertext.len() - 17;
            ciphertext[preceding] ^= pad as u8;
            assert!(decrypt_wecom_media(&mut ciphertext, &encoded_key).is_err());
        }
    }

    #[test]
    fn subscribe_requires_matching_request_and_explicit_success() {
        assert!(subscribe_ack(&json!({"headers": {"req_id": "sub"}}), "sub").is_none());
        assert!(subscribe_ack(
            &json!({"headers": {"req_id": "another"}, "errcode": 0}),
            "sub"
        )
        .is_none());
        for response in [json!({"errcode": 0}), json!({"body": {"errcode": 0}})] {
            let mut frame = response;
            frame["headers"] = json!({"req_id": "sub"});
            assert_eq!(subscribe_ack(&frame, "sub"), Some(Ok(())));
        }
        let rejected =
            json!({"headers": {"req_id": "sub"}, "errcode": 42, "errmsg": "bad credentials"});
        let error = subscribe_ack(&rejected, "sub").unwrap().unwrap_err();
        assert!(error.contains("errcode=42"));
        assert!(error.contains("bad credentials"));
    }

    #[tokio::test]
    async fn wecom_outbound_media_starts_chunk_upload_and_waits_for_ack() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let outbound = WecomOutbound {
            tx_slot: RwLock::new(Some(tx)),
            ..Default::default()
        };
        let target = ImOutboundTarget {
            chat_id: "group".into(),
            thread_id: None,
            is_group: true,
            reply_to_message_id: None,
            reply_token: None,
        };
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("报告.pdf");
        std::fs::write(&path, b"abc").unwrap();
        let mut send = outbound.send_media_file(&target, &path, None);
        let frame = tokio::select! {
            value = rx.recv() => serde_json::from_str::<Value>(&value.unwrap()).unwrap(),
            result = &mut send => panic!("media returned before init ack: {result:?}"),
        };
        assert_eq!(frame["cmd"], "aibot_upload_media_init");
        assert_eq!(
            frame["body"],
            json!({
                "type":"file","filename":"报告.pdf","total_size":3,"total_chunks":1,
                "md5":"900150983cd24fb0d6963f7d28e17f72"
            })
        );
        assert!(!outbound.accept_ack("wrong-request", &json!({"errcode":0})));
        assert!(outbound.accept_ack(
            frame["headers"]["req_id"].as_str().unwrap(),
            &json!({"errcode":42})
        ));
        assert!(send.await.unwrap_err().contains("errcode=42"));
        assert!(outbound.pending_acks.lock().is_empty());
        assert!(rx.try_recv().is_err());

        let mut pending = Box::pin(outbound.request("mock", "canceled", json!({})));
        tokio::select! {
            value = rx.recv() => assert!(value.is_some()),
            result = &mut pending => panic!("unexpected early receipt: {result:?}"),
        };
        drop(pending);
        assert!(outbound.pending_acks.lock().is_empty());
    }

    #[tokio::test]
    async fn wecom_sends_media_only_after_all_chunks_and_checks_the_final_receipt() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let outbound = WecomOutbound {
            tx_slot: RwLock::new(Some(tx)),
            ..Default::default()
        };
        let target = ImOutboundTarget {
            chat_id: "group".into(),
            thread_id: None,
            is_group: true,
            reply_to_message_id: None,
            reply_token: Some("inbound".into()),
        };
        let dir = tempfile::tempdir().unwrap();
        for (filename, kind, passive) in [("图.PNG", "image", true), ("表格.xlsx", "file", false)]
        {
            let path = dir.path().join(filename);
            let mut bytes = vec![12u8; MEDIA_CHUNK_SIZE + 1];
            if kind == "image" {
                bytes[..8].copy_from_slice(b"\x89PNG\r\n\x1a\n");
            }
            std::fs::write(&path, &bytes).unwrap();
            let mut send = outbound.send_media_file(&target, &path, None);
            for step in 0..5 {
                let frame = tokio::select! {
                    value = rx.recv() => serde_json::from_str::<Value>(&value.unwrap()).unwrap(),
                    result = &mut send => panic!("missing step {step}: {result:?}"),
                };
                let req = frame["headers"]["req_id"].as_str().unwrap();
                let body = &frame["body"];
                let ack = match step {
                    0 => {
                        assert_eq!(frame["cmd"], "aibot_upload_media_init");
                        assert_eq!(body["type"], kind);
                        assert_eq!(body["filename"], filename);
                        assert_eq!(body["total_chunks"], 2);
                        json!({"errcode":0,"body":{"upload_id":"upload"}})
                    }
                    1 | 2 => {
                        assert_eq!(frame["cmd"], "aibot_upload_media_chunk");
                        assert_eq!(body["chunk_index"], step - 1);
                        assert_eq!(body["upload_id"], "upload");
                        let decoded = base64::engine::general_purpose::STANDARD
                            .decode(body["base64_data"].as_str().unwrap())
                            .unwrap();
                        assert_eq!(
                            decoded,
                            bytes.chunks(MEDIA_CHUNK_SIZE).nth(step - 1).unwrap()
                        );
                        json!({"errcode":0})
                    }
                    3 => {
                        assert_eq!(frame["cmd"], "aibot_upload_media_finish");
                        assert_eq!(body["upload_id"], "upload");
                        json!({"errcode":0,"body":{"media_id":"uploaded"}})
                    }
                    _ => {
                        assert_eq!(body["msgtype"], kind);
                        assert_eq!(body[kind]["media_id"], "uploaded");
                        if passive {
                            assert_eq!(req, "inbound");
                            assert_eq!(frame["cmd"], "aibot_respond_msg");
                            json!({"errcode":0})
                        } else {
                            assert_eq!(frame["cmd"], "aibot_send_msg");
                            assert_eq!(body["chatid"], "group");
                            json!({"errcode":66})
                        }
                    }
                };
                assert!(rx.try_recv().is_err());
                assert!(outbound.accept_ack(req, &ack));
            }
            let result = send.await;
            if passive {
                result.unwrap();
            } else {
                assert!(result.unwrap_err().contains("errcode=66"));
            }
            assert!(outbound.pending_acks.lock().is_empty());
            assert!(rx.try_recv().is_err());
        }
    }

    #[tokio::test]
    async fn wecom_passive_and_active_text_wait_for_the_matching_receipt() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let outbound = WecomOutbound {
            tx_slot: RwLock::new(Some(tx)),
            ..Default::default()
        };
        let target = ImOutboundTarget {
            chat_id: "group".into(),
            is_group: true,
            thread_id: None,
            reply_to_message_id: None,
            reply_token: Some("incoming".into()),
        };
        let text = "x".repeat(ImPlatform::Wecom.max_text_chars() + 1);
        for (kind, mut send) in [
            ("aibot_respond_msg", outbound.send_text(&target, &text)),
            ("aibot_send_msg", outbound.send_text(&target, &text)),
            (
                "aibot_send_msg",
                outbound.send_approval_prompt(&target, "approve?", &[]),
            ),
        ] {
            let frame = tokio::select! {
                value = rx.recv() => serde_json::from_str::<Value>(&value.unwrap()).unwrap(),
                result = &mut send => panic!("text completed before server receipt: {result:?}"),
            };
            assert_eq!(frame["cmd"], kind);
            assert!(rx.try_recv().is_err());
            assert!(!outbound.accept_ack("unrelated", &json!({"errcode":0})));
            assert!(outbound.accept_ack(
                frame["headers"]["req_id"].as_str().unwrap(),
                &json!({"errcode":42})
            ));
            assert!(send.await.unwrap_err().contains("errcode=42"));
            assert!(rx.try_recv().is_err());
        }
    }

    #[tokio::test(start_paused = true)]
    async fn wecom_unknown_receipts_stop_retries_and_drop_pending_requests() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let outbound = WecomOutbound {
            tx_slot: RwLock::new(Some(tx)),
            ..Default::default()
        };
        let target = ImOutboundTarget {
            chat_id: "user".into(),
            is_group: false,
            thread_id: None,
            reply_to_message_id: None,
            reply_token: None,
        };
        for cause in ["timeout", "disconnected", "malformed"] {
            let mut send = outbound.send_text(&target, "private contents");
            let frame = tokio::select! {
                value = rx.recv() => serde_json::from_str::<Value>(&value.unwrap()).unwrap(),
                result = &mut send => panic!("missing server receipt: {result:?}"),
            };
            let req = frame["headers"]["req_id"].as_str().unwrap();
            match cause {
                "disconnected" => outbound.pending_acks.lock().clear(),
                "malformed" => {
                    assert!(outbound.accept_ack(req, &json!({"errmsg":"private contents"})))
                }
                _ => {}
            }
            let error = send.await.unwrap_err();
            assert!(super::super::is_uncertain_delivery(&error));
            assert!(!error.contains("private contents"));
            assert!(outbound.pending_acks.lock().is_empty());
            assert!(!outbound.accept_ack(req, &json!({"errcode":0})));
            assert!(rx.try_recv().is_err());
        }
    }

    #[tokio::test(start_paused = true)]
    async fn wecom_stream_waits_for_receipts_without_replaying_an_uncertain_final_frame() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let outbound = WecomOutbound {
            tx_slot: RwLock::new(Some(tx)),
            ..Default::default()
        };
        let target = ImOutboundTarget {
            chat_id: "group".into(),
            is_group: true,
            thread_id: None,
            reply_to_message_id: None,
            reply_token: Some("incoming".into()),
        };
        let mut start = outbound.start_stream(&target, "thinking");
        let first = tokio::select! {
            value = rx.recv() => serde_json::from_str::<Value>(&value.unwrap()).unwrap(),
            _ = &mut start => panic!("stream opened before server receipt"),
        };
        assert!(outbound.accept_ack("incoming", &json!({"errcode":0})));
        let mut handle = start.await.unwrap().unwrap();
        let mut update = outbound.update_stream(&target, &mut handle, "preview");
        let preview = tokio::select! {
            value = rx.recv() => serde_json::from_str::<Value>(&value.unwrap()).unwrap(),
            _ = &mut update => panic!("stream preview completed before server receipt"),
        };
        assert_eq!(
            first["body"]["stream"]["id"],
            preview["body"]["stream"]["id"]
        );
        assert!(outbound.accept_ack("incoming", &json!({"errcode":0})));
        update.await.unwrap();
        let result = outbound.finish_stream(&target, handle, "final").await;
        assert!(super::super::is_uncertain_delivery(&result.unwrap_err()));
        let final_frame: Value = serde_json::from_str(&rx.try_recv().unwrap()).unwrap();
        assert_eq!(final_frame["body"]["stream"]["finish"], true);
        assert_eq!(
            first["body"]["stream"]["id"],
            final_frame["body"]["stream"]["id"]
        );
        assert!(!outbound.accept_ack("incoming", &json!({"errcode":0})));
        assert!(rx.try_recv().is_err());
    }

    fn acknowledged_outbound() -> (Arc<WecomOutbound>, mpsc::UnboundedReceiver<String>) {
        let (tx, mut rx) = mpsc::unbounded_channel::<String>();
        let (capture, frames) = mpsc::unbounded_channel();
        let outbound = Arc::new(WecomOutbound {
            tx_slot: RwLock::new(Some(tx)),
            ..Default::default()
        });
        let weak = Arc::downgrade(&outbound);
        tokio::spawn(async move {
            while let Some(payload) = rx.recv().await {
                let frame: Value = serde_json::from_str(&payload).unwrap();
                capture.send(payload).unwrap();
                let req = frame["headers"]["req_id"].as_str().unwrap();
                assert!(weak
                    .upgrade()
                    .unwrap()
                    .accept_ack(req, &json!({"errcode":0})));
            }
        });
        (outbound, frames)
    }

    #[tokio::test(start_paused = true)]
    async fn wecom_late_preview_ack_cannot_confirm_the_final_frame() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let outbound = WecomOutbound {
            tx_slot: RwLock::new(Some(tx)),
            ..Default::default()
        };
        let target = ImOutboundTarget {
            chat_id: "group".into(),
            is_group: true,
            thread_id: None,
            reply_to_message_id: None,
            reply_token: Some("incoming".into()),
        };
        let mut handle = outbound
            .start_stream(&target, "thinking")
            .await
            .unwrap()
            .unwrap();
        let start: Value = serde_json::from_str(&rx.try_recv().unwrap()).unwrap();
        assert!(outbound.pending_acks.lock().is_empty());
        outbound
            .update_stream(&target, &mut handle, "stale")
            .await
            .unwrap();
        assert!(rx.try_recv().is_err());
        assert!(outbound
            .finish_stream(&target, handle, "done")
            .await
            .is_err());
        let finish: Value = serde_json::from_str(&rx.try_recv().unwrap()).unwrap();
        assert_eq!(
            finish["body"]["stream"]["id"],
            start["body"]["stream"]["id"]
        );
        assert_eq!(finish["body"]["stream"]["content"], "done");
        assert_eq!(finish["body"]["stream"]["finish"], true);
        assert!(!outbound.accept_ack("incoming", &json!({"errcode":0})));
        assert!(rx.try_recv().is_err());
        assert!(outbound.pending_acks.lock().is_empty());
    }

    #[tokio::test]
    async fn only_first_reply_chunk_uses_the_passive_request() {
        let (outbound, mut rx) = acknowledged_outbound();
        let mut target = ImOutboundTarget {
            chat_id: "group".into(),
            thread_id: None,
            is_group: true,
            reply_to_message_id: None,
            reply_token: Some("inbound".into()),
        };
        let text = "🧪".repeat(STREAM_MAX_BYTES / 4 + 17);

        outbound.send_text(&target, &text).await.unwrap();
        let mut read_frame = || serde_json::from_str::<Value>(&rx.try_recv().unwrap()).unwrap();
        let first = read_frame();
        assert_eq!(first["cmd"], "aibot_respond_msg");
        assert_eq!(first["headers"]["req_id"], "inbound");
        assert_eq!(first["body"]["stream"]["finish"], true);
        let second = read_frame();
        assert_eq!(second["cmd"], "aibot_send_msg");
        assert_eq!(second["body"]["chatid"], "group");
        assert_eq!(second["body"]["chat_type"], 2);
        let first_text = first["body"]["stream"]["content"].as_str().unwrap();
        let second_text = second["body"]["markdown"]["content"].as_str().unwrap();
        assert_eq!(
            first_text.chars().count(),
            ImPlatform::Wecom.max_text_chars()
        );
        assert_eq!(format!("{first_text}{second_text}"), text);

        outbound.send_text(&target, "Next bubble").await.unwrap();
        let next = read_frame();
        assert_eq!(next["cmd"], "aibot_send_msg");
        assert_eq!(next["body"]["markdown"]["content"], "Next bubble");
        assert!(outbound
            .start_stream(&target, "Duplicate")
            .await
            .unwrap()
            .is_none());

        target.reply_token = Some("another-inbound".into());
        let stream = outbound
            .start_stream(&target, "Working")
            .await
            .unwrap()
            .unwrap();
        let started = read_frame();
        assert!(outbound
            .start_stream(&target, "Duplicate")
            .await
            .unwrap()
            .is_none());
        outbound.send_text(&target, "Desktop prompt").await.unwrap();
        let prompt = read_frame();
        assert_eq!(prompt["cmd"], "aibot_send_msg");
        assert_eq!(prompt["body"]["markdown"]["content"], "Desktop prompt");
        outbound
            .send_approval_prompt(&target, "Approve?", &[])
            .await
            .unwrap();
        let approval = read_frame();
        assert_eq!(approval["cmd"], "aibot_send_msg");
        assert_ne!(approval["headers"]["req_id"], "another-inbound");
        assert_eq!(approval["body"]["markdown"]["content"], "Approve?");

        outbound
            .finish_stream(&target, stream, &text)
            .await
            .unwrap();
        let finished = read_frame();
        assert_eq!(finished["headers"]["req_id"], "another-inbound");
        assert_eq!(
            finished["body"]["stream"]["id"],
            started["body"]["stream"]["id"]
        );
        assert_eq!(finished["body"]["stream"]["finish"], true);
        let first_text = finished["body"]["stream"]["content"].as_str().unwrap();
        assert_eq!(first_text.len(), STREAM_MAX_BYTES);
        let overflow = read_frame();
        assert_eq!(overflow["cmd"], "aibot_send_msg");
        let overflow_text = overflow["body"]["markdown"]["content"].as_str().unwrap();
        assert_eq!(format!("{first_text}{overflow_text}"), text);
        outbound.send_text(&target, "After finish").await.unwrap();
        assert_eq!(read_frame()["body"]["markdown"]["content"], "After finish");
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn active_streams_remain_reserved_when_old_consumed_requests_are_evicted() {
        let (outbound, mut rx) = acknowledged_outbound();
        let active = ImOutboundTarget {
            chat_id: "recipient".into(),
            thread_id: None,
            is_group: false,
            reply_to_message_id: None,
            reply_token: Some("active".into()),
        };
        let stream = outbound
            .start_stream(&active, "Start")
            .await
            .unwrap()
            .unwrap();
        rx.try_recv().unwrap();
        let mut target = active.clone();
        for index in 0..=CONSUMED_REQ_ID_CAPACITY {
            target.reply_token = Some(format!("reply-{index}"));
            outbound.send_text(&target, "First reply").await.unwrap();
            rx.try_recv().unwrap();
        }
        outbound.send_text(&active, "Prompt").await.unwrap();
        let prompt: Value = serde_json::from_str(&rx.try_recv().unwrap()).unwrap();
        assert_eq!(prompt["cmd"], "aibot_send_msg");
        outbound
            .finish_stream(&active, stream, "Done")
            .await
            .unwrap();
        let finished: Value = serde_json::from_str(&rx.try_recv().unwrap()).unwrap();
        assert_eq!(finished["headers"]["req_id"], "active");
        assert_eq!(finished["body"]["stream"]["finish"], true);
        target.reply_token = Some("reply-0".into());
        outbound.send_text(&target, "Old request").await.unwrap();
        let oldest: Value = serde_json::from_str(&rx.try_recv().unwrap()).unwrap();
        assert_eq!(oldest["cmd"], "aibot_respond_msg");
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn pushed_and_streamed_messages_flatten_wide_tables() {
        let (outbound, mut rx) = acknowledged_outbound();
        let mut target = ImOutboundTarget {
            chat_id: "recipient".into(),
            thread_id: None,
            is_group: false,
            reply_to_message_id: None,
            reply_token: None,
        };
        let table = "| Name | Status | Owner | ETA |\n| --- | --- | --- | --- |\n| **Build** | Green | Lin | Today |";
        let expected = "• **Build**\n  Status: Green\n  Owner: Lin\n  ETA: Today";
        outbound.send_text(&target, table).await.unwrap();
        let mut read_frame = || serde_json::from_str::<Value>(&rx.try_recv().unwrap()).unwrap();
        assert_eq!(read_frame()["body"]["markdown"]["content"], expected);

        target.reply_token = Some("inbound".into());
        let mut stream = outbound
            .start_stream(&target, table)
            .await
            .unwrap()
            .unwrap();
        outbound
            .update_stream(&target, &mut stream, table)
            .await
            .unwrap();
        outbound
            .finish_stream(&target, stream, table)
            .await
            .unwrap();
        for finish in [false, false, true] {
            let frame = read_frame();
            assert_eq!(frame["body"]["stream"]["content"], expected);
            assert_eq!(frame["body"]["stream"]["finish"], finish);
        }
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn preserves_media_only_callbacks_until_download() {
        for kind in ["image", "file", "video", "mixed"] {
            let image = json!({"url": "https://example.com/content", "aeskey": "encoded-key"});
            let mut frame = json!({
                "headers": {"req_id": "req"},
                "body": {"msgtype": kind, "from": {"userid": "user"}}
            });
            frame["body"][kind] = if kind == "mixed" {
                json!({"msg_item": [{"msgtype": "image", "image": image}]})
            } else {
                image
            };
            let msg = parse_wecom_callback("im", &frame).unwrap();
            assert!(msg.attachments.is_empty());
            let [pending] = msg.pending_attachments.as_slice() else {
                panic!("expected one pending attachment");
            };
            assert_eq!(pending.url_or_key, "https://example.com/content");
            assert_eq!(pending.aes_key.as_deref(), Some("encoded-key"));
            assert_eq!(pending.kind, if kind == "mixed" { "image" } else { kind });
        }
    }

    #[test]
    fn wecom_attachment_url_enforces_https_and_cdn_allowlist() {
        for trusted in [
            "https://wwcdn.weixin.qq.com/node/wework/images/a.png",
            "https://qyapi.weixin.qq.com/cgi-bin/media/get",
            "https://p.qpic.cn/wework/a.jpg",
            "https://files.wecom.work/download/123",
        ] {
            assert!(
                validate_wecom_attachment_url(trusted).is_ok(),
                "rejected {trusted}"
            );
        }
        for untrusted in [
            "http://wwcdn.weixin.qq.com/a.png",
            "https://127.0.0.1/secret",
            "https://[::1]/secret",
            "https://evil.example/a.png",
            "https://evilweixin.qq.com/a.png",
            "https://wwcdn.weixin.qq.com:8443/a.png",
            "https://user@wwcdn.weixin.qq.com/a.png",
        ] {
            assert!(
                validate_wecom_attachment_url(untrusted).is_err(),
                "accepted {untrusted}"
            );
        }
    }

    #[tokio::test]
    async fn passive_streaming_requests_are_bounded_when_never_finished() {
        let mut requests = PassiveRequests::default();
        for index in 0..=STREAMING_REQ_ID_CAPACITY {
            requests.start_stream(&format!("stream-{index}"));
        }
        assert_eq!(requests.streaming.len(), STREAMING_REQ_ID_CAPACITY);
        requests.clear_streams();
        assert!(requests.streaming.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn wecom_request_retries_errcode_6000_conflict_and_serializes_concurrent_calls() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let outbound = Arc::new(WecomOutbound {
            tx_slot: RwLock::new(Some(tx)),
            ..Default::default()
        });

        let out_server = Arc::clone(&outbound);
        let server = tokio::spawn(async move {
            // 第一条请求连续两次遇 6000 冲突，第三次成功；期间第二条并发请求必须等待串行锁，不提前发出。
            let mut attempts = 0usize;
            while let Some(raw) = rx.recv().await {
                let frame: Value = serde_json::from_str(&raw).unwrap();
                let req_id = frame["headers"]["req_id"].as_str().unwrap().to_string();
                if req_id == "req_first" {
                    attempts += 1;
                    let code = if attempts <= 2 { 6000 } else { 0 };
                    assert!(out_server.accept_ack(
                        &req_id,
                        &json!({ "headers": { "req_id": req_id }, "errcode": code, "body": { "attempt": attempts } })
                    ));
                } else {
                    assert_eq!(req_id, "req_second");
                    assert_eq!(attempts, 3, "second command must wait until first finishes");
                    assert!(out_server.accept_ack(
                        &req_id,
                        &json!({ "headers": { "req_id": req_id }, "errcode": 0, "body": { "ok": true } })
                    ));
                    break;
                }
            }
        });

        let o1 = Arc::clone(&outbound);
        let o2 = Arc::clone(&outbound);
        let first = tokio::spawn(async move {
            o1.request("aibot_send_msg", "req_first", json!({"content": "1"}))
                .await
        });
        // 让出调度确保第一个请求先拿到锁，再发起第二个并发请求。
        tokio::task::yield_now().await;
        let second = tokio::spawn(async move {
            o2.request("aibot_send_msg", "req_second", json!({"content": "2"}))
                .await
        });

        let r1 = first.await.unwrap().unwrap();
        let r2 = second.await.unwrap().unwrap();
        assert_eq!(r1["attempt"], 3);
        assert_eq!(r2["ok"], true);
        server.await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn wecom_request_stops_after_max_6000_conflict_retries() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let outbound = Arc::new(WecomOutbound {
            tx_slot: RwLock::new(Some(tx)),
            ..Default::default()
        });
        let out_server = Arc::clone(&outbound);
        let server = tokio::spawn(async move {
            let mut count = 0usize;
            while let Some(raw) = rx.recv().await {
                let frame: Value = serde_json::from_str(&raw).unwrap();
                let req_id = frame["headers"]["req_id"].as_str().unwrap();
                count += 1;
                assert!(out_server.accept_ack(
                    req_id,
                    &json!({ "headers": { "req_id": req_id }, "errcode": 6000 })
                ));
                if count > WECOM_CONFLICT_MAX_RETRIES {
                    break;
                }
            }
            count
        });

        let err = outbound
            .request("aibot_send_msg", "req_conflict", json!({}))
            .await
            .unwrap_err();
        assert!(matches!(err, SendFailure::Rejected(msg) if msg.contains("errcode=6000")));
        assert_eq!(server.await.unwrap(), WECOM_CONFLICT_MAX_RETRIES + 1);
    }

    #[test]
    fn detects_wecom_disconnected_event_callback() {
        assert!(is_wecom_disconnected_event(&json!({
            "cmd": "aibot_event_callback",
            "body": { "event": { "eventtype": "disconnected_event" } }
        })));
        assert!(is_wecom_disconnected_event(&json!({
            "cmd": "aibot_event_callback",
            "body": { "event": "disconnected_event" }
        })));
        assert!(!is_wecom_disconnected_event(&json!({
            "cmd": "aibot_event_callback",
            "body": { "event": { "eventtype": "enter_chat" } }
        })));
        assert!(!is_wecom_disconnected_event(&json!({
            "cmd": "aibot_msg_callback",
            "body": { "event": { "eventtype": "disconnected_event" } }
        })));
    }
}
