//! Official QQ Bot API v2 WebSocket Gateway adapter (`api.sgroup.qq.com` / `bots.qq.com`).
//!
//! - OAuth2 `getAppAccessToken` with automatic refresh 60s before expiry (`Authorization: QQBot {token}`).
//! - WebSocket Gateway v2: OpCode 10 Hello -> OpCode 2 Identify (`GROUP_AND_C2C_EVENT = 1 << 25`)
//!   -> OpCode 0 READY + OpCode 1 Heartbeat + OpCode 6 Resume on reconnect.
//! - Handles private messages, group messages and group mentions with attachment downloads.
//! - Replies via `/v2/users/{openid}/messages` & `/v2/groups/{group_openid}/messages` with incrementing `msg_seq`.

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, SystemTime};

use aes_gcm::{
    aead::{Aead, KeyInit},
    Aes256Gcm, Nonce,
};
use base64::Engine as _;
use futures::StreamExt;
use parking_lot::Mutex as SyncMutex;
use rand::RngCore;
use reqwest::StatusCode;
use serde_json::{json, Value};
use tokio::sync::{mpsc, Mutex};
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_util::sync::CancellationToken;

use super::{
    platform_https_url, read_response_bytes_limited, save_pending_attachment,
    ws::{self, backoff_delay, connect_wss},
    AdapterEvent, BoxFuture, ChannelRuntimeContext, ImOutboundClient, StreamHandle,
    IM_MAX_ATTACHMENT_BYTES,
};
use crate::format::{
    flatten_markdown_tables, markdown_to_plain_text, render_qr_svg, split_markdown_chunks,
};
use crate::host::ImBotHost;
use crate::types::{
    ImChannelSecrets, ImChannelStatus, ImInboundAttachment, ImInboundMessage, ImOutboundTarget,
    ImPendingAttachment, ImPlatform, ImPlatformOptions, ImQrPollResult, ImQrStartResult,
    ImTestResult,
};

const QQ_TOKEN_ENDPOINT: &str = "https://bots.qq.com/app/getAppAccessToken";
const QQ_QR_CREATE_ENDPOINT: &str = "https://q.qq.com/lite/create_bind_task";
const QQ_QR_POLL_ENDPOINT: &str = "https://q.qq.com/lite/poll_bind_result";
const QQ_QR_CONNECT_BASE: &str = "https://q.qq.com/qqbot/openclaw/connect.html";
/// `GROUP_AND_C2C_EVENT` intent bitmask (`1 << 25 = 33554432`).
const INTENT_GROUP_AND_C2C: u64 = 1 << 25;
const MSG_SEQ_CAPACITY: usize = 1024;
const QQ_DIRECT_UPLOAD_BYTES: usize = 5 * 1024 * 1024;
const QQ_IMAGE_SOFT_LIMIT: usize = 20 * 1024 * 1024;
const QQ_MD5_PREFIX_BYTES: usize = 10_002_432;
const INVALID_ACCESS_TOKEN: i64 = 11244;

struct CachedQqToken {
    token: String,
    expires_at: SystemTime,
}

struct QqOutbound {
    http: reqwest::Client,
    unredirected_http: reqwest::Client,
    api_base: String,
    app_id: String,
    app_secret: String,
    token_cache: Mutex<Option<Arc<CachedQqToken>>>,
    markdown_enabled: AtomicBool,
    /// Incrementing `msg_seq` counter per inbound `msg_id` (QQ deduplicates identical `(msg_id, msg_seq)`).
    msg_seqs: SyncMutex<MsgSequences>,
}

#[derive(Default)]
struct MsgSequence(AtomicU32);

type PassiveReply<'a> = Option<(&'a str, Arc<MsgSequence>)>;

impl MsgSequence {
    fn next_msg_seq(&self) -> u32 {
        self.0.fetch_add(1, Ordering::Relaxed) + 1
    }
}

#[derive(Default)]
struct MsgSequences {
    counters: HashMap<String, Arc<MsgSequence>>,
    order: VecDeque<String>,
}

impl MsgSequences {
    fn acquire(&mut self, msg_id: &str) -> Result<Arc<MsgSequence>, String> {
        if let Some(seq) = self.counters.get(msg_id) {
            return Ok(Arc::clone(seq));
        }
        if self.counters.len() == MSG_SEQ_CAPACITY {
            // An active reply keeps its counter alive across all of its REST requests.
            let oldest_idle = self
                .order
                .iter()
                .position(|id| Arc::strong_count(&self.counters[id]) == 1)
                .ok_or("QQ 并发回复已达上限，请稍后重试")?;
            if let Some(oldest) = self.order.remove(oldest_idle) {
                self.counters.remove(&oldest);
            }
        }
        let seq = Arc::new(MsgSequence::default());
        self.order.push_back(msg_id.to_string());
        self.counters.insert(msg_id.to_string(), Arc::clone(&seq));
        Ok(seq)
    }
}

fn qq_error_code(data: &Value) -> Option<i64> {
    ["err_code", "code", "biz_code"].iter().find_map(|field| {
        let value = data.get(field)?;
        value
            .as_i64()
            .or_else(|| value.as_str()?.parse().ok())
            .filter(|&code| code != 0)
    })
}

enum QqRequestError {
    Request(String),
    Unconfirmed(String),
    Rejected {
        operation: &'static str,
        status: StatusCode,
        code: Option<i64>,
        message: String,
    },
}

impl fmt::Display for QqRequestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Request(message) => f.write_str(message),
            Self::Unconfirmed(message) => f.write_str(message),
            Self::Rejected {
                operation,
                status,
                code,
                message,
            } => write!(
                f,
                "{operation}被拒 (HTTP {status}, code={}): {message}",
                code.unwrap_or(0)
            ),
        }
    }
}

impl QqRequestError {
    fn uncertain(&self) -> bool {
        matches!(self, Self::Unconfirmed(_))
            || matches!(self, Self::Rejected { status, .. }
            if *status == StatusCode::REQUEST_TIMEOUT || status.is_server_error())
    }

    fn delivery_error(&self) -> String {
        if self.uncertain() {
            super::uncertain_delivery(self)
        } else {
            self.to_string()
        }
    }

    fn message_rejection(&self) -> Option<(Option<i64>, &str)> {
        match self {
            Self::Rejected {
                status,
                code,
                message,
                ..
            } if (status.is_success() || status.is_client_error())
                && *status != StatusCode::UNAUTHORIZED
                && *status != StatusCode::REQUEST_TIMEOUT
                && *status != StatusCode::TOO_MANY_REQUESTS
                && *code != Some(INVALID_ACCESS_TOKEN) =>
            {
                Some((*code, message))
            }
            _ => None,
        }
    }

    fn markdown_not_allowed(&self) -> bool {
        self.message_rejection().is_some_and(|(code, message)| {
            let message = message.to_ascii_lowercase();
            matches!(code, Some(50056 | 40034012 | 40034090))
                || (message.contains("markdown")
                    && ["不允许", "无权限", "没有权限", "permission", "not allowed"]
                        .iter()
                        .any(|reason| message.contains(reason)))
        })
    }

    fn passive_reply_expired(&self) -> bool {
        !self.markdown_not_allowed()
            && self.message_rejection().is_some_and(|(code, message)| {
                let message = message.to_ascii_lowercase();
                matches!(code, Some(304103 | 40034005 | 40034128))
                    || (["msg_id", "passive repl", "被动回复", "被动消息"]
                        .iter()
                        .any(|context| message.contains(context))
                        && [
                            "expired",
                            "limit exceeded",
                            "过期",
                            "超时",
                            "超限",
                            "超出",
                            "超过",
                        ]
                        .iter()
                        .any(|reason| message.contains(reason)))
            })
    }
}

fn qq_media_info(path: &Path, bytes: &[u8]) -> (u8, String) {
    use image::ImageFormat;
    let mime = super::media_mime(path, bytes);
    let mut name =
        std::path::PathBuf::from(path.file_name().unwrap_or_else(|| "attachment".as_ref()));
    let kind = match ImageFormat::from_mime_type(&mime) {
        Some(
            format @ (ImageFormat::Jpeg
            | ImageFormat::Png
            | ImageFormat::Bmp
            | ImageFormat::Gif
            | ImageFormat::WebP),
        ) => {
            if ImageFormat::from_path(&name).ok() != Some(format) {
                name.set_extension(format.extensions_str()[0]);
            }
            if bytes.len() <= QQ_IMAGE_SOFT_LIMIT {
                1
            } else {
                4
            }
        }
        _ if mime == "video/mp4" => 2,
        _ => 4,
    };
    (kind, name.to_string_lossy().into_owned())
}

fn qq_upload_url(raw: &str) -> Option<reqwest::Url> {
    let url = platform_https_url(raw)?;
    let host = url.host_str()?;
    (host.ends_with(".myqcloud.com") && host.contains(".cos.")).then_some(url)
}

struct QqUploadPart {
    index: usize,
    url: reqwest::Url,
    range: std::ops::Range<usize>,
}

fn qq_upload_parts(data: &Value, len: usize) -> Option<Vec<QqUploadPart>> {
    let block = data["block_size"]
        .as_u64()
        .or_else(|| data["block_size"].as_str()?.parse().ok())
        .and_then(|n| usize::try_from(n).ok())
        .filter(|n| *n > 0)?;
    let parts = data["parts"].as_array()?;
    if parts.is_empty() || parts.len() != len.div_ceil(block) {
        return None;
    }
    let mut parts = parts
        .iter()
        .map(|part| {
            let raw = part.get("index").or_else(|| part.get("part_index"))?;
            let index = raw
                .as_u64()
                .and_then(|n| usize::try_from(n).ok())
                .or_else(|| raw.as_str()?.parse().ok())?;
            let url = qq_upload_url(part["presigned_url"].as_str()?)?;
            Some((index, url))
        })
        .collect::<Option<Vec<_>>>()?;
    parts.sort_unstable_by_key(|(index, _)| *index);
    // The HTTP docs use zero-based indices, Tencent's Node SDK uses one-based indices.
    let base = parts[0].0;
    if base > 1 {
        return None;
    }
    parts
        .into_iter()
        .enumerate()
        .map(|(position, (index, url))| {
            let start = position * block;
            let end = start.saturating_add(block).min(len);
            (index == base + position).then_some(QqUploadPart {
                index,
                url,
                range: start..end,
            })
        })
        .collect()
}

fn qq_stream_chunks(text: &str) -> impl Iterator<Item = String> {
    // Leave room for the DONE newline and one extra newline on retry.
    split_markdown_chunks(
        &flatten_markdown_tables(text),
        ImPlatform::Qq.max_text_chars() - 2,
    )
    .into_iter()
}

impl QqOutbound {
    async fn access_token(&self) -> Result<Arc<CachedQqToken>, String> {
        let mut guard = self.token_cache.lock().await;
        if let Some(ref cached) = *guard {
            if SystemTime::now() + Duration::from_secs(60) < cached.expires_at {
                return Ok(Arc::clone(cached));
            }
        }
        let resp = self
            .http
            .post(QQ_TOKEN_ENDPOINT)
            .timeout(Duration::from_secs(15))
            .json(&json!({
                "appId": self.app_id,
                "clientSecret": self.app_secret,
            }))
            .send()
            .await
            .map_err(|e| format!("获取 QQ Bot access_token 失败: {e}"))?;
        let status = resp.status();
        let data: Value = resp
            .json()
            .await
            .map_err(|e| format!("解析 QQ Bot 鉴权响应失败: {e}"))?;
        let token = data
            .get("access_token")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        let Some(token) = token.filter(|_| status.is_success() && qq_error_code(&data).is_none())
        else {
            let msg = data
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("请检查 AppID 与 AppSecret");
            return Err(format!("QQ Bot 鉴权失败 (HTTP {status}): {msg}"));
        };
        let expires_in = data
            .get("expires_in")
            .and_then(|v| {
                v.as_u64()
                    .or_else(|| v.as_str().and_then(|s| s.parse::<u64>().ok()))
            })
            .unwrap_or(7200);
        let token = Arc::new(CachedQqToken {
            token: token.to_string(),
            expires_at: SystemTime::now() + Duration::from_secs(expires_in),
        });
        *guard = Some(Arc::clone(&token));
        Ok(token)
    }

    async fn invalidate_token(&self, rejected: &Arc<CachedQqToken>) {
        let mut cache = self.token_cache.lock().await;
        if cache
            .as_ref()
            .is_some_and(|cached| Arc::ptr_eq(cached, rejected))
        {
            *cache = None;
        }
    }

    async fn request_json(
        &self,
        request: impl Fn() -> reqwest::RequestBuilder,
        operation: &'static str,
    ) -> Result<Value, QqRequestError> {
        let mut retry = true;
        loop {
            let token = self.access_token().await.map_err(QqRequestError::Request)?;
            let resp = request()
                .header("Authorization", format!("QQBot {}", token.token))
                .send()
                .await
                .map_err(|e| {
                    let unsent = e.is_connect() || e.is_builder();
                    let reason = format!("{operation}失败: {}", e.without_url());
                    if unsent {
                        QqRequestError::Request(reason)
                    } else {
                        QqRequestError::Unconfirmed(reason)
                    }
                })?;
            let status = resp.status();
            let data: Value = if status == reqwest::StatusCode::UNAUTHORIZED {
                Value::Null
            } else {
                resp.json().await.unwrap_or(Value::Null)
            };
            let code = qq_error_code(&data);
            if status == reqwest::StatusCode::UNAUTHORIZED || code == Some(INVALID_ACCESS_TOKEN) {
                self.invalidate_token(&token).await;
                if retry {
                    retry = false;
                    continue;
                }
            }
            if !status.is_success() || code.is_some() {
                return Err(QqRequestError::Rejected {
                    operation,
                    status,
                    code,
                    message: ["message", "err_msg", "errmsg"]
                        .iter()
                        .find_map(|key| data.get(key)?.as_str())
                        .unwrap_or("unknown")
                        .to_owned(),
                });
            }
            return Ok(data);
        }
    }

    async fn post_json(
        &self,
        url: &str,
        body: &Value,
        timeout: Duration,
        operation: &'static str,
    ) -> Result<Value, QqRequestError> {
        self.request_json(
            || self.http.post(url).timeout(timeout).json(body),
            operation,
        )
        .await
    }

    fn target_url(&self, target: &ImOutboundTarget, resource: &str) -> Result<String, String> {
        let chat_id = target.chat_id.trim();
        if chat_id.is_empty() || matches!(chat_id, "." | "..") {
            return Err("无效的 QQ 目标会话 ID".into());
        }
        let scope = if target.is_group { "groups" } else { "users" };
        let mut url =
            reqwest::Url::parse(&self.api_base).map_err(|_| "无效的 QQ API 地址".to_string())?;
        url.path_segments_mut()
            .map_err(|_| "无效的 QQ API 地址".to_string())?
            .pop_if_empty()
            .extend(["v2", scope, chat_id, resource]);
        Ok(url.into())
    }

    fn passive_reply<'a>(&self, target: &'a ImOutboundTarget) -> Result<PassiveReply<'a>, String> {
        target
            .reply_token
            .as_deref()
            .filter(|id| !id.is_empty())
            .map(|id| self.msg_seqs.lock().acquire(id).map(|seq| (id, seq)))
            .transpose()
    }

    async fn post_upload(
        &self,
        url: &str,
        body: &Value,
        operation: &'static str,
    ) -> Result<Value, String> {
        // Only the upload API's explicit transient rejection is retryable.
        // Message sends and ambiguous connection failures must not be replayed.
        let request = || self.post_json(url, body, Duration::from_secs(60), operation);
        let mut data = match request().await {
            Err(QqRequestError::Rejected {
                code: Some(40093001),
                ..
            }) => {
                tokio::time::sleep(Duration::from_secs(1)).await;
                request().await
            }
            other => other,
        }
        .map_err(|err| err.to_string())?;
        if data["data"].is_object() {
            Ok(data["data"].take())
        } else {
            Ok(data)
        }
    }

    async fn upload_parts(
        &self,
        target: &ImOutboundTarget,
        name: &str,
        kind: u8,
        bytes: bytes::Bytes,
    ) -> Result<String, String> {
        use super::wechat::{lowercase_hex, media_md5_hex};
        use ring::digest::{digest, SHA1_FOR_LEGACY_USE_ONLY};
        let raw = bytes.clone();
        let (md5, sha1, prefix_md5) = tokio::task::spawn_blocking(move || {
            let md5 = media_md5_hex(&raw);
            let sha1 = lowercase_hex(digest(&SHA1_FOR_LEGACY_USE_ONLY, &raw).as_ref());
            let prefix_md5 = raw
                .get(..QQ_MD5_PREFIX_BYTES)
                .map(media_md5_hex)
                .unwrap_or_else(|| md5.clone());
            (md5, sha1, prefix_md5)
        })
        .await
        .map_err(|_| "QQ 文件校验失败")?;
        let request = json!({
            "file_type": kind, "file_name": name, "file_size": bytes.len().to_string(),
            "md5": md5, "sha1": sha1, "md5_10m": prefix_md5,
        });
        let timeout = Duration::from_secs(60);
        let prepare = self.target_url(target, "upload_prepare")?;
        let data = self
            .post_upload(&prepare, &request, "QQ 预上传附件")
            .await?;
        let id = data["upload_id"]
            .as_str()
            .filter(|id| !id.is_empty())
            .ok_or("QQ 预上传响应缺少 upload_id")?;
        let parts = qq_upload_parts(&data, bytes.len()).ok_or("QQ 分片列表或上传地址无效")?;
        let finish = self.target_url(target, "upload_part_finish")?;
        for QqUploadPart { index, url, range } in parts {
            let part = bytes.slice(range);
            let len = part.len();
            let raw = part.clone();
            let md5 = tokio::task::spawn_blocking(move || media_md5_hex(&raw))
                .await
                .map_err(|_| "QQ 分片校验失败")?;
            // COS signs the PUT itself. Never forward QQ authorization, redirects or signed URLs in errors.
            #[cfg(test)]
            let url = if self.api_base.starts_with("http://127.0.0.1:")
                && url.host_str() == Some("mock.cos.test.myqcloud.com")
            {
                reqwest::Url::parse(&format!("{}{}", self.api_base, url.path())).unwrap()
            } else {
                url
            };
            let response = self
                .unredirected_http
                .put(url)
                .timeout(timeout)
                .body(part)
                .send()
                .await
                .map_err(|_| "QQ 文件分片上传失败")?;
            if !response.status().is_success() {
                return Err(format!("QQ 文件分片上传失败 (HTTP {})", response.status()));
            }
            let receipt = json!({
                "upload_id": id, "part_index": index, "block_size": len.to_string(), "md5": md5,
            });
            self.post_upload(&finish, &receipt, "QQ 确认分片").await?;
        }
        Ok(id.to_owned())
    }

    async fn post_message(
        &self,
        url: &str,
        mut body: Value,
        reply: &mut PassiveReply<'_>,
    ) -> Result<Value, QqRequestError> {
        body["msg_seq"] = json!(1);
        if let Some((id, seq)) = reply.as_ref() {
            body["msg_id"] = json!(id);
            body["msg_seq"] = json!(seq.next_msg_seq());
        }
        let timeout = Duration::from_secs(20);
        match self.post_json(url, &body, timeout, "QQ 发送消息").await {
            Err(err) if reply.is_some() && err.passive_reply_expired() => {
                *reply = None;
                body.as_object_mut().unwrap().remove("msg_id");
                body["msg_seq"] = json!(1);
                self.post_json(url, &body, timeout, "QQ 主动发送消息").await
            }
            result => result,
        }
    }

    async fn send_plain_text(
        &self,
        url: &str,
        reply: &mut PassiveReply<'_>,
        text: &str,
    ) -> Result<(), String> {
        let formatted = markdown_to_plain_text(text);
        for chunk in split_markdown_chunks(&formatted, ImPlatform::Qq.max_text_chars()) {
            self.post_message(url, json!({ "content": chunk, "msg_type": 0 }), reply)
                .await
                .map_err(|err| err.delivery_error())?;
        }
        Ok(())
    }

    async fn post_stream_chunk(
        &self,
        target: &ImOutboundTarget,
        handle: Option<&StreamHandle>,
        content: &str,
        done: bool,
    ) -> Result<(u32, Value), QqRequestError> {
        let (msg_id, seq) = self
            .passive_reply(target)
            .map_err(QqRequestError::Request)?
            .ok_or_else(|| QqRequestError::Request("QQ 流式回复需要有效的 msg_id".into()))?;
        let url = self
            .target_url(target, "stream_messages")
            .map_err(QqRequestError::Request)?;
        let mut content = content.to_owned();
        if done && !content.ends_with('\n') {
            content.push('\n');
        }
        let (msg_seq, stream_msg_id) = match handle {
            Some(handle) => match handle.platform_id.split_once(':') {
                Some((seq_str, sid)) => (
                    seq_str
                        .parse::<u32>()
                        .unwrap_or_else(|_| seq.next_msg_seq()),
                    Some(sid),
                ),
                None => (seq.next_msg_seq(), Some(handle.platform_id.as_str())),
            },
            None => (seq.next_msg_seq(), None),
        };
        let mut body = json!({
            "input_mode": "replace",
            "input_state": if done { 10 } else { 1 },
            "content_type": "markdown",
            "content_raw": content,
            "msg_id": msg_id,
            "msg_seq": msg_seq,
            "index": handle.map_or(0, |handle| handle.draft_id),
        });
        if let Some(sid) = stream_msg_id {
            body["stream_msg_id"] = json!(sid);
        }

        let post = async |body: &Value| {
            self.post_json(&url, body, Duration::from_secs(20), "QQ 发送流式消息")
                .await
        };
        let mut result = post(&body).await;
        if result.as_ref().err().is_some_and(|err| {
            err.message_rejection()
                .is_some_and(|(_, message)| message.contains("流式消息md分片需要"))
        }) {
            content.push('\n');
            body["content_raw"] = json!(content);
            result = post(&body).await;
        }
        result.map(|data| (msg_seq, data)).inspect_err(|err| {
            if err.markdown_not_allowed() {
                self.markdown_enabled.store(false, Ordering::Relaxed);
            }
        })
    }

    async fn fetch_gateway_url(&self) -> Result<String, String> {
        let url = format!("{}/gateway", self.api_base);
        let data = self
            .request_json(
                || self.http.get(&url).timeout(Duration::from_secs(15)),
                "获取 QQ Gateway 地址",
            )
            .await
            .map_err(|err| err.to_string())?;
        data.get("url")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| {
                "获取 QQ Gateway 失败: 未返回 gateway url（请确认 QQ 开放平台已配置 IP 白名单或沙箱权限）".into()
            })
    }
}

impl ImOutboundClient for QqOutbound {
    fn platform(&self) -> ImPlatform {
        ImPlatform::Qq
    }

    fn supports_markdown(&self) -> bool {
        self.markdown_enabled.load(Ordering::Relaxed)
    }

    fn send_text<'a>(
        &'a self,
        target: &'a ImOutboundTarget,
        text: &'a str,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            if text.trim().is_empty() {
                return Ok(());
            }
            let url = self.target_url(target, "messages")?;
            let mut reply = self.passive_reply(target)?;
            if !self.supports_markdown() {
                return self.send_plain_text(&url, &mut reply, text).await;
            }
            let formatted = flatten_markdown_tables(text);
            for (index, chunk) in split_markdown_chunks(&formatted, ImPlatform::Qq.max_text_chars())
                .into_iter()
                .enumerate()
            {
                if self.supports_markdown() {
                    let body = json!({ "markdown": { "content": chunk }, "msg_type": 2 });
                    match self.post_message(&url, body, &mut reply).await {
                        Ok(_) => continue,
                        Err(err) if err.markdown_not_allowed() => {
                            self.markdown_enabled.store(false, Ordering::Relaxed);
                        }
                        Err(err) => return Err(err.delivery_error()),
                    }
                }
                if index == 0 {
                    // Render the full source while no chunk has been delivered, so inline
                    // markup spanning the original chunk boundary stays intact for cleaning.
                    return self.send_plain_text(&url, &mut reply, text).await;
                }
                self.send_plain_text(&url, &mut reply, &chunk).await?;
            }
            Ok(())
        })
    }

    fn start_stream<'a>(
        &'a self,
        target: &'a ImOutboundTarget,
        initial_text: &'a str,
    ) -> BoxFuture<'a, Result<Option<StreamHandle>, String>> {
        Box::pin(async move {
            if target.is_group
                || !self.supports_markdown()
                || target.reply_token.as_deref().is_none_or(str::is_empty)
            {
                return Ok(None);
            }
            let Some(preview) = qq_stream_chunks(initial_text).next() else {
                return Ok(None);
            };
            let platform_id = match self.post_stream_chunk(target, None, &preview, false).await {
                Ok((seq, data)) => ["id", "stream_msg_id"].iter().find_map(|field| {
                    let id = data.get(field)?;
                    id.as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                        .or_else(|| id.as_u64().map(|n| n.to_string()))
                        .map(|id| format!("{seq}:{id}"))
                }),
                Err(error) if error.uncertain() => None,
                Err(_) => return Ok(None),
            };
            // After losing a receipt, a second start or a normal message
            // containing the same prefix can duplicate the entire first bubble.
            Ok(Some(StreamHandle {
                platform_id: platform_id.unwrap_or_default(),
                published_prefix: Some(preview),
                ..Default::default()
            }))
        })
    }

    fn update_stream<'a>(
        &'a self,
        target: &'a ImOutboundTarget,
        handle: &'a mut StreamHandle,
        full_text: &'a str,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            if handle.platform_id.is_empty() {
                return Ok(());
            }
            let Some(preview) = qq_stream_chunks(full_text).next() else {
                return Ok(());
            };
            handle.draft_id += 1;
            self.post_stream_chunk(target, Some(handle), &preview, false)
                .await
                .map_err(|err| err.delivery_error())?;
            handle.published_prefix = Some(preview);
            Ok(())
        })
    }

    fn finish_stream<'a>(
        &'a self,
        target: &'a ImOutboundTarget,
        mut handle: StreamHandle,
        final_text: &'a str,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let prefix = handle.published_prefix.as_deref();
            let send_tail = async || {
                let formatted = flatten_markdown_tables(final_text);
                let tail = prefix
                    .and_then(|prefix| formatted.trim_start().strip_prefix(prefix.trim()))
                    .unwrap_or(&formatted)
                    .trim();
                self.send_text(target, tail).await
            };
            if handle.platform_id.is_empty() {
                send_tail().await?;
                return Err(super::uncertain_delivery("QQ 未返回流式消息 ID"));
            }
            let mut chunks = qq_stream_chunks(final_text);
            let first = chunks.next();
            handle.draft_id += 1;
            if let Err(err) = self
                .post_stream_chunk(
                    target,
                    Some(&handle),
                    first.as_deref().unwrap_or("（已处理）"),
                    true,
                )
                .await
            {
                if final_text.trim().is_empty() || err.message_rejection().is_none() {
                    return Err(err.to_string());
                }
                return send_tail().await;
            }
            for chunk in chunks {
                self.send_text(target, &chunk).await?;
            }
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
            let bytes = super::read_local_media(file_path, IM_MAX_ATTACHMENT_BYTES).await?;
            let (kind, name) = qq_media_info(file_path, &bytes);
            let mut upload = json!({"file_type": kind, "file_name": name, "srv_send_msg": false});
            if bytes.len() <= QQ_DIRECT_UPLOAD_BYTES {
                upload["file_data"] =
                    json!(base64::engine::general_purpose::STANDARD.encode(bytes));
            } else {
                upload["upload_id"] =
                    json!(self.upload_parts(target, &name, kind, bytes.into()).await?);
            }
            let mut reply = self.passive_reply(target)?;
            let files_url = self.target_url(target, "files")?;
            let data = self.post_upload(&files_url, &upload, "QQ 上传附件").await?;
            let file_info = data["file_info"]
                .as_str()
                .filter(|info| !info.trim().is_empty())
                .ok_or("QQ 上传附件响应缺少 file_info")?;
            let mut message = json!({
                "msg_type": 7,
                "media": { "file_info": file_info },
            });
            if let Some(caption) = caption.filter(|caption| !caption.trim().is_empty()) {
                message["content"] = json!(caption);
            }
            let messages_url = self.target_url(target, "messages")?;
            let receipt = self
                .post_message(&messages_url, message, &mut reply)
                .await
                .map_err(|err| err.delivery_error())?;
            // msg_id refers to the incoming message, not the created media message.
            let confirmed = [&receipt, &receipt["data"]]
                .into_iter()
                .flat_map(|value| [&value["id"], &value["message_id"]])
                .any(|id| id.is_u64() || id.as_str().is_some_and(|s| !s.trim().is_empty()));
            if !confirmed {
                return Err(super::uncertain_delivery("QQ 未返回附件消息 ID"));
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
            let url = validate_qq_attachment_url(&pending.url_or_key)?;
            #[cfg(test)]
            let url = if self.api_base.starts_with("http://127.0.0.1:")
                && url.host_str() == Some("mock.qpic.cn")
            {
                reqwest::Url::parse(&format!(
                    "{}{}",
                    self.api_base,
                    &url[url::Position::BeforePath..]
                ))
                .unwrap()
            } else {
                url
            };
            let resp = self
                .unredirected_http
                .get(url)
                .timeout(Duration::from_secs(20))
                .send()
                .await
                .map_err(|e| format!("QQ 附件下载失败: {}", e.without_url()))?;
            if !resp.status().is_success() {
                return Err(format!("QQ 附件下载失败 (HTTP {})", resp.status()));
            }
            let bytes = read_response_bytes_limited(resp, IM_MAX_ATTACHMENT_BYTES).await?;
            save_pending_attachment(pending, inbox_dir, &bytes).await
        })
    }
}

fn validate_qq_attachment_url(raw: &str) -> Result<reqwest::Url, String> {
    // QQ sometimes omits the scheme. Only normalize bare hostnames, never an explicit URL.
    let normalized;
    let raw = if raw.starts_with("https://") {
        raw
    } else if raw.split('/').next().is_some_and(|host| {
        host.contains('.')
            && host
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-'))
    }) {
        normalized = format!("https://{raw}");
        &normalized
    } else {
        return Err("QQ 附件地址必须使用 https://".into());
    };
    let url = platform_https_url(raw).ok_or("无效的 QQ 附件 HTTPS 地址")?;
    let trusted = url.host_str().is_some_and(|host| {
        [
            ".qq.com",
            ".qq.com.cn",
            ".qpic.cn",
            ".qlogo.cn",
            ".gtimg.cn",
        ]
        .iter()
        .any(|suffix| host.ends_with(suffix))
    });
    if !trusted {
        return Err("QQ 附件地址不在受信任的 QQ CDN 域名范围内".into());
    }
    Ok(url)
}

pub async fn test_connection(
    http: &reqwest::Client,
    secrets: &ImChannelSecrets,
    options: &ImPlatformOptions,
) -> ImTestResult {
    let client = QqOutbound {
        http: http.clone(),
        unredirected_http: http.clone(),
        api_base: options.qq_api_base().to_string(),
        app_id: secrets.app_id.as_deref().unwrap_or("").trim().to_string(),
        app_secret: secrets
            .app_secret
            .as_deref()
            .unwrap_or("")
            .trim()
            .to_string(),
        token_cache: Mutex::new(None),
        markdown_enabled: AtomicBool::new(options.effective_qq_markdown()),
        msg_seqs: SyncMutex::default(),
    };
    match client.fetch_gateway_url().await {
        Ok(_url) => ImTestResult {
            ok: true,
            message: format!(
                "QQ Bot 鉴权与 Gateway 协商成功（{}）",
                if options.qq_sandbox {
                    "沙箱环境"
                } else {
                    "正式环境"
                }
            ),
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
    let host = ctx.host;
    let outbound = Arc::new(QqOutbound {
        http: ctx.http.clone(),
        unredirected_http: host.unredirected_http_client(),
        api_base: ctx.config.platform_options.qq_api_base().to_string(),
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
        markdown_enabled: AtomicBool::new(ctx.config.platform_options.effective_qq_markdown()),
        msg_seqs: SyncMutex::default(),
    });
    let channel_id = ctx.config.id.clone();
    let runner_out = Arc::clone(&outbound);

    host.runtime_handle().spawn(async move {
        let mut attempt = 0u32;
        let mut session_id: Option<String> = None;
        let mut last_seq: Option<u64> = None;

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
                bot_username: Some(runner_out.app_id.clone()),
                reconnect_attempt: attempt,
            });
            match run_qq_session(
                host.as_ref(),
                &channel_id,
                &runner_out,
                &events_tx,
                &cancel,
                &mut attempt,
                &mut session_id,
                &mut last_seq,
            )
            .await
            {
                Ok(()) => break,
                Err(error) => {
                    let (status, message, terminal) = match error {
                        SessionError::Retry(message) => {
                            (ImChannelStatus::Reconnecting, message, false)
                        }
                        SessionError::Closed(code) => {
                            if non_resumable_close(code) {
                                session_id = None;
                                last_seq = None;
                            }
                            let terminal = is_terminal_close(code);
                            match code {
                                4004 => (
                                    ImChannelStatus::Error,
                                    "QQ Gateway access_token 无效 (4004)，将刷新凭证并重连".into(),
                                    terminal,
                                ),
                                4914 => (
                                    ImChannelStatus::Error,
                                    "QQ 机器人已下线 (4914)，请检查开放平台状态与沙箱配置".into(),
                                    terminal,
                                ),
                                4915 => (
                                    ImChannelStatus::Error,
                                    "QQ 机器人已被封禁 (4915)，请检查开放平台状态".into(),
                                    terminal,
                                ),
                                _ => (
                                    ImChannelStatus::Reconnecting,
                                    format!("QQ Gateway 收到 Close 帧 (code={code})"),
                                    terminal,
                                ),
                            }
                        }
                    };
                    if terminal {
                        let _ = events_tx.send(AdapterEvent::Status {
                            status,
                            error: Some(message),
                            bot_username: Some(runner_out.app_id.clone()),
                            reconnect_attempt: 0,
                        });
                        return;
                    }
                    attempt = attempt.saturating_add(1);
                    let _ = events_tx.send(AdapterEvent::Status {
                        status,
                        error: Some(message),
                        bot_username: Some(runner_out.app_id.clone()),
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

enum SessionError {
    Retry(String),
    Closed(u16),
}

impl From<String> for SessionError {
    fn from(message: String) -> Self {
        Self::Retry(message)
    }
}

fn non_resumable_close(code: u16) -> bool {
    // QQ Gateway v2: 4009 连接过期可 Resume；4004/4006/4007 与 4900..=4915 不可 Resume。
    matches!(code, 4004 | 4006 | 4007 | 4900..=4915)
}

fn is_terminal_close(code: u16) -> bool {
    matches!(code, 4914 | 4915)
}

async fn run_qq_session(
    host: &dyn ImBotHost,
    channel_id: &str,
    client: &QqOutbound,
    events_tx: &mpsc::UnboundedSender<AdapterEvent>,
    cancel: &CancellationToken,
    attempt: &mut u32,
    session_id: &mut Option<String>,
    last_seq: &mut Option<u64>,
) -> Result<(), SessionError> {
    let Some(ws_url) = cancel.run_until_cancelled(client.fetch_gateway_url()).await else {
        return Ok(());
    };
    let ws_url = ws_url?;
    let Some(ws_stream) = cancel.run_until_cancelled(connect_wss(host, &ws_url)).await else {
        return Ok(());
    };
    let ws_stream = ws_stream?;
    let (mut ws_sink, mut ws_source) = ws_stream.split();

    let mut heartbeat_ms: u64 = 41250;
    let mut heartbeat = tokio::time::interval(Duration::from_millis(heartbeat_ms));
    heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    heartbeat.tick().await;
    let mut heartbeat_active = false;
    let mut heartbeat_acked = true;
    let mut socket_token = None;
    let hello_deadline = tokio::time::sleep(Duration::from_secs(15));
    tokio::pin!(hello_deadline);

    loop {
        tokio::select! {
            _ = cancel.cancelled() => {
                ws::close_timed(&mut ws_sink).await;
                return Ok(());
            }
            _ = &mut hello_deadline, if !heartbeat_active => {
                ws::close_timed(&mut ws_sink).await;
                return Err(SessionError::Retry("QQ Gateway 等待 Hello 超时".into()));
            }
            _ = heartbeat.tick(), if heartbeat_active => {
                if !heartbeat_acked {
                    return Err(SessionError::Retry("QQ Gateway 心跳确认超时".into()));
                }
                let hb = json!({ "op": 1, "d": *last_seq });
                ws::send_timed(&mut ws_sink, WsMessage::Text(hb.to_string().into()))
                    .await
                    .map_err(|e| format!("QQ Gateway 心跳发送失败: {e}"))?;
                heartbeat_acked = false;
            }
            next = ws_source.next() => {
                let Some(msg) = next else {
                    return Err(SessionError::Retry("QQ Gateway 长连接已关闭".into()));
                };
                let txt = match msg.map_err(|e| format!("QQ Gateway 读取失败: {e}"))? {
                    WsMessage::Text(txt) => txt,
                    WsMessage::Ping(payload) => {
                        ws::send_timed(&mut ws_sink, WsMessage::Pong(payload))
                            .await
                            .map_err(|e| format!("QQ Gateway 心跳响应失败: {e}"))?;
                        continue;
                    }
                    WsMessage::Close(Some(frame)) => {
                        let code = u16::from(frame.code);
                        if matches!(code, 4004 | 4914) {
                            if let Some(token) = &socket_token {
                                client.invalidate_token(token).await;
                            } else {
                                *client.token_cache.lock().await = None;
                            }
                        }
                        return Err(SessionError::Closed(code));
                    }
                    WsMessage::Close(None) => return Err(SessionError::Retry("QQ Gateway 收到 Close 帧".into())),
                    _ => continue,
                };
                let Ok(payload) = serde_json::from_str::<Value>(&txt) else {
                    continue;
                };
                if let Some(s) = payload.get("s").and_then(Value::as_u64) {
                    *last_seq = Some(s);
                }
                let op = payload.get("op").and_then(Value::as_u64).unwrap_or(99);
                match op {
                    10 => {
                        // Hello: configure heartbeat & send Identify (or Resume).
                        if let Some(ms) = payload.pointer("/d/heartbeat_interval").and_then(Value::as_u64) {
                            heartbeat_ms = ms.max(5000);
                            heartbeat = tokio::time::interval(Duration::from_millis(heartbeat_ms));
                            heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                            heartbeat.tick().await;
                        }
                        heartbeat_active = true;
                        let Some(token) = cancel.run_until_cancelled(client.access_token()).await
                        else {
                            ws::close_timed(&mut ws_sink).await;
                            return Ok(());
                        };
                        let token = token?;
                        let auth_frame = if let (Some(ref sid), Some(seq)) = (session_id.as_ref(), *last_seq) {
                            json!({
                                "op": 6,
                                "d": {
                                    "token": format!("QQBot {}", token.token),
                                    "session_id": sid,
                                    "seq": seq,
                                }
                            })
                        } else {
                            json!({
                                "op": 2,
                                "d": {
                                    "token": format!("QQBot {}", token.token),
                                    "intents": INTENT_GROUP_AND_C2C,
                                    "shard": [0, 1],
                                    "properties": {
                                        "$os": std::env::consts::OS,
                                        "$browser": "kivio",
                                        "$device": "kivio",
                                    }
                                }
                            })
                        };
                        socket_token = Some(token);
                        ws::send_timed(&mut ws_sink, WsMessage::Text(auth_frame.to_string().into()))
                            .await
                            .map_err(|e| format!("QQ Gateway 鉴权发送失败: {e}"))?;
                    }
                    11 => heartbeat_acked = true,
                    7 => {
                        // Reconnect requested by server; keep session_id/seq for Resume.
                        return Err(SessionError::Retry("QQ Gateway 要求重连".into()));
                    }
                    9 => {
                        // Invalid session: clear resume state and reconnect fresh.
                        *session_id = None;
                        *last_seq = None;
                        return Err(SessionError::Retry("QQ Gateway 会话失效，将重新鉴权".into()));
                    }
                    0 => {
                        // Dispatch event
                        let event_name = payload.get("t").and_then(Value::as_str).unwrap_or("");
                        let d = payload.get("d").cloned().unwrap_or(Value::Null);
                        match event_name {
                            "READY" => {
                                *attempt = 0;
                                if let Some(sid) = d.get("session_id").and_then(Value::as_str) {
                                    *session_id = Some(sid.to_string());
                                }
                                let uname = d
                                    .pointer("/user/username")
                                    .and_then(Value::as_str)
                                    .map(str::to_string)
                                    .or_else(|| Some(client.app_id.clone()));
                                let _ = events_tx.send(AdapterEvent::Status {
                                    status: ImChannelStatus::Connected,
                                    error: None,
                                    bot_username: uname,
                                    reconnect_attempt: 0,
                                });
                            }
                            "RESUMED" => {
                                *attempt = 0;
                                let _ = events_tx.send(AdapterEvent::Status {
                                    status: ImChannelStatus::Connected,
                                    error: None,
                                    bot_username: Some(client.app_id.clone()),
                                    reconnect_attempt: 0,
                                });
                            }
                            _ => {
                                if let Some(inbound) = parse_qq_event(channel_id, event_name, &d) {
                                    let _ = events_tx.send(AdapterEvent::Inbound(inbound));
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }
}

fn qq_author_name(author: &Value) -> Option<&str> {
    ["member_nickname", "username"]
        .into_iter()
        .filter_map(|key| author[key].as_str())
        .map(str::trim)
        .find(|name| !name.is_empty())
}

fn qq_group_text(content: &str, mentions: &[Value], wait_on_bare: bool) -> String {
    static TAG: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r#"<qqbot-at-user\s+id="([^"]+)"\s*/>|<@!?([^>\s]+)>"#).unwrap()
    });
    let names: HashMap<_, _> = mentions
        .iter()
        .filter_map(|user| {
            let id = user["id"].as_str()?;
            let label = (user["is_you"] != true)
                .then(|| format!("@{}", qq_author_name(user).unwrap_or(id)));
            Some((id, label))
        })
        .collect();
    let tags = TAG.captures_iter(content).filter_map(|caps| {
        let tag = caps.get(0)?;
        let id = caps.get(1).or_else(|| caps.get(2))?.as_str();
        Some((tag.start(), tag.end(), names.get(id)?.as_deref()))
    });
    super::clean_mentions(content, tags, wait_on_bare).0
}

fn qq_attachments(message: &Value) -> impl Iterator<Item = ImPendingAttachment> + '_ {
    message["attachments"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|a| a.is_object())
        .map(|att| {
            let field = |keys: &[&str]| {
                keys.iter()
                    .filter_map(|key| att[*key].as_str())
                    .map(str::trim)
                    .find(|value| !value.is_empty())
            };
            let name = field(&["filename", "name"]).unwrap_or("qq_attachment");
            let mime = field(&["content_type", "contentType"]).map(str::to_ascii_lowercase);
            let image = mime
                .as_deref()
                .is_some_and(|mime| mime.starts_with("image"))
                || crate::media::mime_type_for_attachment(name).starts_with("image/");
            ImPendingAttachment {
                file_name: name.into(),
                mime_type: mime,
                url_or_key: field(&["url"]).unwrap_or_default().into(),
                aes_key: None,
                kind: if image { "image" } else { "file" }.into(),
                extra: Value::Null,
            }
        })
}

fn parse_qq_event(channel_id: &str, event_name: &str, d: &Value) -> Option<ImInboundMessage> {
    let is_group = match event_name {
        "C2C_MESSAGE_CREATE" => false,
        "GROUP_MESSAGE_CREATE" | "GROUP_AT_MESSAGE_CREATE" => true,
        _ => return None,
    };
    let author = &d["author"];
    if author["bot"] == true || author["is_you"] == true {
        return None;
    }
    let msg_id = d["id"].as_str()?.to_owned();
    let sender_keys = if is_group {
        ["member_openid", "user_openid", "id"]
    } else {
        ["user_openid", "member_openid", "id"]
    };
    let sender_id = sender_keys
        .into_iter()
        .filter_map(|key| author[key].as_str())
        .find(|id| !id.is_empty())?
        .to_owned();
    let chat_id = if is_group {
        d.get("group_openid")
            .or_else(|| d.get("group_id"))
            .and_then(Value::as_str)?
            .to_string()
    } else {
        sender_id.clone()
    };

    let quote =
        (d["message_type"] == 103 || d["message_type"] == "103").then(|| &d["msg_elements"][0]);
    let mut pending_attachments: Vec<_> = qq_attachments(d).collect();
    for file in quote.into_iter().flat_map(qq_attachments) {
        if !file.url_or_key.is_empty()
            && !pending_attachments
                .iter()
                .any(|current| current.url_or_key == file.url_or_key)
        {
            pending_attachments.push(file);
        }
    }
    let quoted_text = quote
        .and_then(|q| q["content"].as_str())
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(|text| text.chars().take(1200).collect());
    let mentions = d["mentions"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let mentioned_bot = !is_group
        || event_name == "GROUP_AT_MESSAGE_CREATE"
        || mentions.iter().any(|user| user["is_you"] == true);
    let content = d["content"].as_str().unwrap_or_default();
    let text = if is_group && !mentions.is_empty() {
        qq_group_text(
            content,
            mentions,
            pending_attachments.is_empty() && quoted_text.is_none(),
        )
    } else {
        content.trim().to_owned()
    };
    if text.is_empty() && pending_attachments.is_empty() && !(is_group && mentioned_bot) {
        return None;
    }

    Some(ImInboundMessage {
        pending_attachments,
        channel_id: channel_id.to_string(),
        platform: ImPlatform::Qq,
        platform_message_id: msg_id.clone(),
        chat_id: chat_id.clone(),
        thread_key: format!("qq:{}:{chat_id}", if is_group { "g" } else { "c" }),
        thread_id: None,
        is_group,
        mentioned_bot,
        is_at_all: false,
        quoted_text,
        quoted_sender: quote
            .and_then(|q| qq_author_name(&q["author"]))
            .map(str::to_owned),
        sender_id,
        sender_name: qq_author_name(author).map(str::to_owned),
        text,
        attachments: Vec::new(),
        reply_token: Some(msg_id),
        action_payload: None,
    })
}

/// Start QQ official QR code bot creation/binding session (`q.qq.com/lite/create_bind_task`).
pub async fn start_qr_bind(
    http: &reqwest::Client,
) -> Result<(ImQrStartResult, String, String), String> {
    let mut key_bytes = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut key_bytes);
    let key_b64 = base64::engine::general_purpose::STANDARD.encode(key_bytes);

    let resp = http
        .post(QQ_QR_CREATE_ENDPOINT)
        .header("Accept", "application/json")
        .timeout(Duration::from_secs(12))
        .json(&json!({ "key": key_b64 }))
        .send()
        .await
        .map_err(|e| format!("发起 QQ 扫码绑定失败: {e}"))?;
    let status = resp.status();
    let data: Value = resp
        .json()
        .await
        .map_err(|e| format!("解析 QQ 扫码响应失败 ({status}): {e}"))?;
    if !status.is_success() || data["retcode"].as_i64() != Some(0) {
        let msg = data["msg"].as_str().unwrap_or("create_bind_task failed");
        return Err(format!("生成 QQ 绑定二维码失败 ({status}): {msg}"));
    }
    let task_id = data["data"]["task_id"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "QQ 扫码接口未返回 task_id".to_string())?
        .to_string();

    let mut connect_url = reqwest::Url::parse(QQ_QR_CONNECT_BASE)
        .map_err(|e| format!("构造 QQ 绑定链接失败: {e}"))?;
    connect_url
        .query_pairs_mut()
        .append_pair("task_id", &task_id)
        .append_pair("_wv", "2");
    let qr_url = connect_url.to_string();
    let qr_svg = render_qr_svg(&qr_url)?;

    let session_id = format!("qqqr_{}", uuid::Uuid::new_v4().simple());
    Ok((
        ImQrStartResult {
            session_id,
            qr_url,
            qr_svg,
            expires_in_secs: 300,
        },
        task_id,
        key_b64,
    ))
}

/// Poll QQ QR code bind status (`q.qq.com/lite/poll_bind_result`) and decrypt `AppSecret` via AES-256-GCM.
pub async fn poll_qr_bind(http: &reqwest::Client, task_id: &str, key_b64: &str) -> ImQrPollResult {
    let resp = match http
        .post(QQ_QR_POLL_ENDPOINT)
        .header("Accept", "application/json")
        .timeout(Duration::from_secs(12))
        .json(&json!({ "task_id": task_id }))
        .send()
        .await
    {
        Ok(r) => r,
        Err(err) => {
            return ImQrPollResult {
                status: "error".into(),
                message: Some(format!("轮询 QQ 扫码状态失败: {err}")),
                secrets: None,
                platform_options: None,
                suggested_name: None,
            };
        }
    };
    let status = resp.status();
    let data: Value = match resp.json().await {
        Ok(v) => v,
        Err(err) => {
            return ImQrPollResult {
                status: "error".into(),
                message: Some(format!("解析 QQ 扫码状态失败 ({status}): {err}")),
                secrets: None,
                platform_options: None,
                suggested_name: None,
            };
        }
    };
    if !status.is_success() {
        return ImQrPollResult {
            status: "error".into(),
            message: Some(format!("轮询 QQ 扫码状态异常 ({status})")),
            secrets: None,
            platform_options: None,
            suggested_name: None,
        };
    }
    parse_qq_bind_poll(&data, key_b64)
}

fn parse_qq_bind_poll(data: &Value, key_b64: &str) -> ImQrPollResult {
    if data["retcode"].as_i64() != Some(0) {
        let msg = data["msg"].as_str().unwrap_or("poll_bind_result failed");
        return ImQrPollResult {
            status: "error".into(),
            message: Some(format!("查询 QQ 绑定结果失败: {msg}")),
            secrets: None,
            platform_options: None,
            suggested_name: None,
        };
    }
    let payload = &data["data"];
    match payload["status"].as_i64() {
        Some(0) => ImQrPollResult {
            status: "pending".into(),
            message: Some("等待手机 QQ 扫码…".into()),
            secrets: None,
            platform_options: None,
            suggested_name: None,
        },
        Some(1) => ImQrPollResult {
            status: "scanned".into(),
            message: Some("已扫码，请在手机 QQ 上确认授权或创建机器人…".into()),
            secrets: None,
            platform_options: None,
            suggested_name: None,
        },
        Some(2) => {
            let app_id = payload["bot_appid"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .or_else(|| payload["bot_appid"].as_u64().map(|n| n.to_string()))
                .unwrap_or_default();
            let enc_secret = payload["bot_encrypt_secret"]
                .as_str()
                .map(str::trim)
                .unwrap_or("");
            if app_id.is_empty() || enc_secret.is_empty() {
                return ImQrPollResult {
                    status: "error".into(),
                    message: Some("QQ 绑定完成但未返回完整 AppID / 密钥".into()),
                    secrets: None,
                    platform_options: None,
                    suggested_name: None,
                };
            }
            match decrypt_qq_bind_secret(enc_secret, key_b64) {
                Ok(app_secret) => ImQrPollResult {
                    status: "confirmed".into(),
                    message: Some("QQ 机器人绑定成功，已自动回填 AppID 与 AppSecret".into()),
                    secrets: Some(ImChannelSecrets {
                        app_id: Some(app_id.clone()),
                        app_secret: Some(app_secret),
                        ..Default::default()
                    }),
                    platform_options: None,
                    suggested_name: Some(format!("QQ 机器人 ({app_id})")),
                },
                Err(err) => ImQrPollResult {
                    status: "error".into(),
                    message: Some(err),
                    secrets: None,
                    platform_options: None,
                    suggested_name: None,
                },
            }
        }
        Some(3) => ImQrPollResult {
            status: "expired".into(),
            message: Some("二维码已过期，请重新生成".into()),
            secrets: None,
            platform_options: None,
            suggested_name: None,
        },
        other => ImQrPollResult {
            status: "error".into(),
            message: Some(match other {
                Some(status) => format!("未知的 QQ 绑定状态: {status}"),
                None => "QQ 绑定响应缺少有效的 status 字段".into(),
            }),
            secrets: None,
            platform_options: None,
            suggested_name: None,
        },
    }
}

/// Decrypt QQ `bot_encrypt_secret` (`base64(nonce[12] || ciphertext || gcm_tag[16])`) using the 32-byte AES-256-GCM key.
fn decrypt_qq_bind_secret(encrypted_b64: &str, key_b64: &str) -> Result<String, String> {
    let key = base64::engine::general_purpose::STANDARD
        .decode(key_b64.trim())
        .map_err(|e| format!("QQ 绑定密钥解码失败: {e}"))?;
    if key.len() != 32 {
        return Err("QQ 绑定密钥长度无效（预期 32 字节）".into());
    }
    let raw = base64::engine::general_purpose::STANDARD
        .decode(encrypted_b64.trim())
        .map_err(|e| format!("QQ 加密凭据解码失败: {e}"))?;
    if raw.len() <= 12 + 16 {
        return Err("QQ 加密凭据长度无效".into());
    }
    let cipher =
        Aes256Gcm::new_from_slice(&key).map_err(|e| format!("初始化 AES-256-GCM 失败: {e}"))?;
    let nonce = Nonce::from_slice(&raw[..12]);
    let plaintext = cipher
        .decrypt(nonce, &raw[12..])
        .map_err(|_| "解密 QQ AppSecret 失败（GCM 校验不通过）".to_string())?;
    String::from_utf8(plaintext).map_err(|e| format!("QQ AppSecret 非有效 UTF-8: {e}"))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn outbound(api_base: String, markdown_enabled: bool) -> QqOutbound {
        QqOutbound {
            http: reqwest::Client::builder().no_proxy().build().unwrap(),
            unredirected_http: super::super::test_unredirected_http(),
            api_base,
            app_id: String::new(),
            app_secret: String::new(),
            token_cache: Mutex::new(Some(Arc::new(CachedQqToken {
                token: "test-token".into(),
                expires_at: SystemTime::now() + Duration::from_secs(3600),
            }))),
            markdown_enabled: AtomicBool::new(markdown_enabled),
            msg_seqs: SyncMutex::default(),
        }
    }

    pub(crate) async fn mock_qq(
        responses: Vec<(StatusCode, Value)>,
    ) -> (
        impl ImOutboundClient,
        mpsc::UnboundedReceiver<(String, Value)>,
    ) {
        use axum::{Json, Router};
        use http::{HeaderMap, Uri};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let api_base = format!("http://{}", listener.local_addr().unwrap());
        let responses = Arc::new(SyncMutex::new(responses.into_iter()));
        let (tx, rx) = mpsc::unbounded_channel();
        let parts = tx.clone();
        let app = Router::new()
            .route(
                "/parts/{index}",
                axum::routing::put(move |request: axum::extract::Request| {
                    let parts = parts.clone();
                    async move {
                        assert!(!request.headers().contains_key("authorization"));
                        let path = request.uri().path().to_owned();
                        let bytes =
                            axum::body::to_bytes(request.into_body(), IM_MAX_ATTACHMENT_BYTES)
                                .await
                                .unwrap();
                        let md5 = super::super::wechat::media_md5_hex(&bytes);
                        parts
                            .send((path, json!({"size":bytes.len(),"md5":md5})))
                            .unwrap();
                        StatusCode::OK
                    }
                }),
            )
            .route(
                "/redirect",
                axum::routing::put(|request: axum::extract::Request| async move {
                    // Drain the entire PUT before replying. Otherwise the server
                    // may reset the connection while the client is still writing.
                    let bytes = axum::body::to_bytes(request.into_body(), IM_MAX_ATTACHMENT_BYTES)
                        .await
                        .unwrap();
                    assert_eq!(bytes.len(), QQ_DIRECT_UPLOAD_BYTES + 1);
                    axum::response::Redirect::temporary("/parts/leak")
                }),
            )
            .fallback(
                move |uri: Uri, headers: HeaderMap, Json(body): Json<Value>| {
                    let response = responses.lock().next();
                    assert_eq!(headers["authorization"], "QQBot test-token");
                    tx.send((uri.path().to_string(), body)).unwrap();
                    async move {
                        let (status, data) =
                            response.unwrap_or((StatusCode::INTERNAL_SERVER_ERROR, Value::Null));
                        (status, Json(data))
                    }
                },
            );
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (outbound(api_base, true), rx)
    }

    fn target(is_group: bool) -> ImOutboundTarget {
        ImOutboundTarget {
            chat_id: "recipient".into(),
            thread_id: None,
            is_group,
            reply_to_message_id: None,
            reply_token: Some("inbound".into()),
        }
    }

    #[tokio::test]
    async fn markdown_permission_rejection_retries_as_plain_text_and_is_cached() {
        let (outbound, mut requests) = mock_qq(vec![
            (StatusCode::FORBIDDEN, json!({"err_code": "40034012"})),
            (StatusCode::OK, json!({})),
            (StatusCode::OK, json!({})),
            (StatusCode::OK, json!({})),
        ])
        .await;
        let target = target(true);
        assert!(outbound.supports_markdown());
        let tail = "x".repeat(ImPlatform::Qq.max_text_chars());
        let text = format!(
            "### Report\n**Ready**\n\n| Name | Status |\n| --- | --- |\n| Build | Green |\n**{tail}**"
        );
        outbound.send_text(&target, &text).await.unwrap();
        assert!(!outbound.supports_markdown());
        let long_bold = format!("**{}**", "新".repeat(ImPlatform::Qq.max_text_chars()));
        outbound.send_text(&target, &long_bold).await.unwrap();

        let (path, body) = requests.try_recv().unwrap();
        assert_eq!(path, "/v2/groups/recipient/messages");
        assert_eq!(
            body,
            json!({
                "msg_type": 2, "msg_id": "inbound", "msg_seq": 1,
                "markdown": { "content": "### Report\n**Ready**\n\n• Name: Build · Status: Green" },
            })
        );
        for (seq, expected) in [
            (
                2,
                "Report\n\nReady\n\n• Name: Build · Status: Green".to_owned(),
            ),
            (3, tail),
            (4, "新".repeat(ImPlatform::Qq.max_text_chars())),
        ] {
            let (_, body) = requests.try_recv().unwrap();
            assert_eq!(
                body,
                json!({
                    "content": expected, "msg_type": 0, "msg_id": "inbound", "msg_seq": seq,
                })
            );
        }
        assert!(requests.try_recv().is_err());
    }

    #[tokio::test]
    async fn only_explicit_passive_reply_limits_retry_without_message_id() {
        let (outbound, mut requests) = mock_qq(vec![
            (StatusCode::BAD_REQUEST, json!({"code": 40034128})),
            (StatusCode::OK, json!({})),
            (
                StatusCode::TOO_MANY_REQUESTS,
                json!({"message": "rate limit exceeded"}),
            ),
        ])
        .await;
        outbound
            .send_text(&target(false), "**Hello**")
            .await
            .unwrap();
        let (_, reply) = requests.try_recv().unwrap();
        let (path, active) = requests.try_recv().unwrap();
        assert_eq!(path, "/v2/users/recipient/messages");
        assert_eq!(reply["msg_id"], "inbound");
        assert!(active.get("msg_id").is_none());
        assert_eq!(active["markdown"], reply["markdown"]);
        assert!(outbound.send_text(&target(false), "next").await.is_err());
        let (_, rate_limited) = requests.try_recv().unwrap();
        assert_eq!(rate_limited["msg_id"], "inbound");
        assert!(requests.try_recv().is_err());
    }

    #[tokio::test]
    async fn c2c_replaces_stream_frames_and_sends_only_final_overflow_as_a_message() {
        let (outbound, mut requests) = mock_qq(vec![
            (
                StatusCode::BAD_REQUEST,
                json!({"message": "流式消息md分片需要\\n结束"}),
            ),
            (StatusCode::OK, json!({"stream_msg_id": "stream"})),
            (StatusCode::OK, json!({})),
            (
                StatusCode::BAD_REQUEST,
                json!({"message": "流式消息md分片需要\\n结束"}),
            ),
            (StatusCode::OK, json!({})),
            (StatusCode::OK, json!({})),
        ])
        .await;
        assert!(outbound
            .start_stream(&target(true), "group")
            .await
            .unwrap()
            .is_none());
        let mut target = target(false);
        target.reply_token = None;
        assert!(outbound
            .start_stream(&target, "no context")
            .await
            .unwrap()
            .is_none());
        target.reply_token = Some("inbound".into());

        let mut stream = outbound
            .start_stream(&target, "Start")
            .await
            .unwrap()
            .unwrap();
        let table = "| Name | Status |\n| --- | --- |\n| Build | Green |";
        outbound
            .update_stream(&target, &mut stream, table)
            .await
            .unwrap();
        let first = "字".repeat(ImPlatform::Qq.max_text_chars() - 2);
        outbound
            .finish_stream(&target, stream, &format!("{first}\n{table}"))
            .await
            .unwrap();

        for (index, seq, state, content) in [
            (0, 1, 1, "Start".into()),
            (0, 1, 1, "Start\n".into()),
            (1, 1, 1, "• Name: Build · Status: Green".into()),
            (2, 1, 10, format!("{first}\n")),
            (2, 1, 10, format!("{first}\n\n")),
        ] {
            let (path, received) = requests.try_recv().unwrap();
            assert_eq!(path, "/v2/users/recipient/stream_messages");
            let mut expected = json!({
                "input_mode": "replace", "input_state": state, "content_type": "markdown",
                "content_raw": content, "msg_id": "inbound", "msg_seq": seq, "index": index,
            });
            if index > 0 {
                expected["stream_msg_id"] = json!("stream");
            }
            assert_eq!(received, expected);
        }
        let (path, overflow) = requests.try_recv().unwrap();
        assert_eq!(path, "/v2/users/recipient/messages");
        assert_eq!(
            overflow,
            json!({
                "msg_type": 2, "msg_id": "inbound", "msg_seq": 2,
                "markdown": { "content": "• Name: Build · Status: Green" },
            })
        );
        assert!(requests.try_recv().is_err());
    }

    #[tokio::test]
    async fn numeric_stream_receipts_edit_the_preview_instead_of_sending_again() {
        let (outbound, mut requests) = mock_qq(vec![
            (StatusCode::OK, json!({"id":12345})),
            (StatusCode::OK, json!({})),
        ])
        .await;
        let target = target(false);
        let stream = outbound
            .start_stream(&target, "第一句")
            .await
            .unwrap()
            .unwrap();
        outbound
            .finish_stream(&target, stream, "第一句。第二句。")
            .await
            .unwrap();
        let (start, first) = requests.try_recv().unwrap();
        let (finish, last) = requests.try_recv().unwrap();
        assert_eq!(start, "/v2/users/recipient/stream_messages");
        assert_eq!(start, finish);
        assert_eq!(first["msg_seq"], last["msg_seq"]);
        assert_eq!(last["stream_msg_id"], "12345");
        assert_eq!(last["input_state"], 10);
        assert!(requests.try_recv().is_err());
    }

    #[tokio::test]
    async fn stream_permission_denials_allow_regular_reply_delivery() {
        let permission_denied = (
            StatusCode::FORBIDDEN,
            json!({"message": "不允许发送原生 markdown"}),
        );
        for fail_on_finish in [false, true] {
            let mut responses = Vec::new();
            if fail_on_finish {
                responses.push((StatusCode::OK, json!({"id": "stream"})));
            }
            responses.extend([permission_denied.clone(), (StatusCode::OK, json!({}))]);
            let (outbound, mut requests) = mock_qq(responses).await;
            let target = target(false);
            let stream = outbound.start_stream(&target, "Start").await.unwrap();
            assert_eq!(stream.is_some(), fail_on_finish);
            if let Some(stream) = stream {
                outbound
                    .finish_stream(&target, stream, "**Complete**")
                    .await
                    .unwrap();
                assert!(requests.try_recv().unwrap().0.ends_with("/stream_messages"));
            } else {
                outbound.send_text(&target, "**Complete**").await.unwrap();
            }
            assert!(!outbound.supports_markdown());
            assert!(requests.try_recv().unwrap().0.ends_with("/stream_messages"));
            let (path, body) = requests.try_recv().unwrap();
            assert_eq!(path, "/v2/users/recipient/messages");
            assert_eq!(body["msg_id"], "inbound");
            assert_eq!(body["msg_type"], 0);
            assert_eq!(body["content"], "Complete");
            assert!(outbound
                .start_stream(&target, "again")
                .await
                .unwrap()
                .is_none());
            assert!(requests.try_recv().is_err());
        }
    }

    #[tokio::test]
    async fn lost_first_frame_receipts_never_replay_the_qq_preview() {
        for status in [
            StatusCode::OK,
            StatusCode::REQUEST_TIMEOUT,
            StatusCode::BAD_GATEWAY,
        ] {
            for tail in ["", "第二句。"] {
                let (outbound, mut requests) =
                    mock_qq(vec![(status, json!({})), (StatusCode::OK, json!({}))]).await;
                let target = target(false);
                let mut handle = outbound
                    .start_stream(&target, "第一句。")
                    .await
                    .unwrap()
                    .unwrap();
                outbound
                    .update_stream(&target, &mut handle, "第一句。第")
                    .await
                    .unwrap();
                let error = outbound
                    .finish_stream(&target, handle, &format!("第一句。{tail}"))
                    .await
                    .unwrap_err();
                assert!(super::super::is_uncertain_delivery(&error));
                assert!(requests.try_recv().unwrap().0.ends_with("/stream_messages"));
                if !tail.is_empty() {
                    let (url, data) = requests.try_recv().unwrap();
                    assert!(url.ends_with("/messages"));
                    assert_eq!(data["markdown"]["content"], tail);
                }
                assert!(requests.try_recv().is_err());
            }
        }
    }

    #[tokio::test]
    async fn qq_text_distinguishes_lost_receipts_from_definite_rejections() {
        let (outbound, requests) = mock_qq(vec![
            (StatusCode::REQUEST_TIMEOUT, json!({})),
            (StatusCode::FORBIDDEN, json!({"code":50056})),
            (StatusCode::BAD_GATEWAY, json!({})),
            (StatusCode::BAD_REQUEST, json!({"message":"invalid"})),
        ])
        .await;
        for (count, uncertain) in [(1, true), (3, true), (4, false)] {
            let error = outbound
                .send_text(&target(true), "第一句")
                .await
                .unwrap_err();
            assert_eq!(super::super::is_uncertain_delivery(&error), uncertain);
            assert_eq!(requests.len(), count);
        }
    }

    #[tokio::test]
    async fn qq_timeout_finishing_a_stream_does_not_publish_a_second_message() {
        let (outbound, mut requests) = mock_qq(vec![
            (StatusCode::OK, json!({"id":"stream"})),
            (StatusCode::REQUEST_TIMEOUT, json!({})),
            (StatusCode::OK, json!({})),
        ])
        .await;
        let target = target(false);
        let stream = outbound
            .start_stream(&target, "第一句")
            .await
            .unwrap()
            .unwrap();
        assert!(outbound
            .finish_stream(&target, stream, "第一句。第二句。")
            .await
            .is_err());
        assert_eq!(requests.len(), 2);
        assert!(requests.try_recv().unwrap().0.ends_with("/stream_messages"));
        assert!(requests.try_recv().unwrap().0.ends_with("/stream_messages"));
    }

    #[tokio::test]
    async fn ambiguous_stream_finish_does_not_resend_the_entire_reply() {
        let (outbound, mut requests) = mock_qq(vec![
            (StatusCode::OK, json!({"id":"stream"})),
            (StatusCode::BAD_GATEWAY, json!({})),
            (StatusCode::OK, json!({})),
        ])
        .await;
        let target = target(false);
        let stream = outbound
            .start_stream(&target, "Start")
            .await
            .unwrap()
            .unwrap();
        let result = outbound.finish_stream(&target, stream, "Complete").await;
        assert_eq!(requests.len(), 2);
        assert!(requests.try_recv().unwrap().0.ends_with("/stream_messages"));
        assert!(requests.try_recv().unwrap().0.ends_with("/stream_messages"));
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn blank_final_text_closes_a_c2c_stream() {
        let (outbound, mut requests) = mock_qq(vec![
            (StatusCode::OK, json!({"id": "stream"})),
            (StatusCode::OK, json!({})),
        ])
        .await;
        let target = target(false);
        let stream = outbound
            .start_stream(&target, "Start")
            .await
            .unwrap()
            .unwrap();
        outbound
            .finish_stream(&target, stream, " \n ")
            .await
            .unwrap();

        let (_, started) = requests.try_recv().unwrap();
        let (path, done) = requests.try_recv().unwrap();
        assert!(path.ends_with("/stream_messages"));
        assert_eq!(done["input_state"], 10);
        assert_eq!(done["stream_msg_id"], "stream");
        assert_eq!(done["msg_seq"], started["msg_seq"]);
        assert_eq!(done["content_raw"], "（已处理）\n");
        assert!(requests.try_recv().is_err());
    }

    #[tokio::test]
    async fn qq_media_needs_its_own_message_id_and_never_retries_a_missing_receipt() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("document.pdf");
        std::fs::write(&path, b"%PDF-1.4").unwrap();
        for (group, receipt, accepted) in [
            (true, json!({}), false),
            (
                false,
                json!({"msg_id":"inbound","file_info":"uploaded"}),
                false,
            ),
            (true, json!({"id":"sent"}), true),
            (false, json!({"data":{"id":1234}}), true),
        ] {
            let (client, mut requests) = mock_qq(vec![
                (StatusCode::OK, json!({"file_info":"uploaded"})),
                (StatusCode::OK, receipt),
            ])
            .await;
            let result = client.send_media_file(&target(group), &path, None).await;
            if accepted {
                result.unwrap();
            } else {
                assert!(super::super::is_uncertain_delivery(&result.unwrap_err()));
            }
            assert!(requests.try_recv().unwrap().0.ends_with("/files"));
            assert!(requests.try_recv().unwrap().0.ends_with("/messages"));
            assert!(requests.try_recv().is_err());
        }
    }

    #[tokio::test]
    async fn media_classifies_and_uploads_files_before_sending_rich_messages() {
        let (outbound, mut requests) = mock_qq(
            [
                (StatusCode::OK, json!({"file_info": "uploaded"})),
                (StatusCode::OK, json!({"id":"uploaded-message"})),
            ]
            .into_iter()
            .cycle()
            .take(6)
            .collect(),
        )
        .await;
        let temp = tempfile::tempdir().unwrap();
        for (name, file_type, seq, group, scope, caption) in [
            ("t2i-report.png", 1, 1, false, "users", Some("Caption")),
            ("clip.mp4", 2, 2, true, "groups", None),
            ("report.pdf", 4, 3, true, "groups", Some(" \n ")),
        ] {
            let path = temp.path().join(name);
            if file_type == 1 {
                image::RgbImage::from_pixel(2, 2, image::Rgb([255, 0, 0]))
                    .save(&path)
                    .unwrap();
            } else {
                std::fs::write(&path, b"abc").unwrap();
            }
            outbound
                .send_media_file(&target(group), &path, caption)
                .await
                .unwrap();
            let (path, upload) = requests.try_recv().unwrap();
            assert_eq!(path, format!("/v2/{scope}/recipient/files"));
            assert_eq!(upload["file_type"], file_type);
            let uploaded = base64::engine::general_purpose::STANDARD
                .decode(upload["file_data"].as_str().unwrap())
                .unwrap();
            assert_eq!(uploaded, std::fs::read(temp.path().join(name)).unwrap());
            assert_eq!(upload["srv_send_msg"], false);
            assert_eq!(upload["file_name"], name);
            let (path, message) = requests.try_recv().unwrap();
            assert_eq!(path, format!("/v2/{scope}/recipient/messages"));
            let mut expected = json!({
                "msg_type": 7, "msg_id": "inbound", "msg_seq": seq,
                "media": { "file_info": "uploaded" },
            });
            if seq == 1 {
                expected["content"] = json!("Caption");
            }
            assert_eq!(message, expected);
        }

        let oversized = temp.path().join("oversized.png");
        std::fs::File::create(&oversized)
            .unwrap()
            .set_len(IM_MAX_ATTACHMENT_BYTES as u64 + 1)
            .unwrap();
        let error = outbound
            .send_media_file(&target(false), &oversized, None)
            .await
            .unwrap_err();
        assert!(
            error.contains(&IM_MAX_ATTACHMENT_BYTES.to_string()),
            "{error}"
        );
        assert!(requests.try_recv().is_err());
    }

    #[tokio::test]
    async fn qq_upload_recognizes_image_bytes_and_supplies_matching_filenames() {
        for (name, format, expected_name, group) in [
            ("inline", image::ImageFormat::Png, "inline.png", false),
            ("output.bin", image::ImageFormat::Jpeg, "output.jpg", true),
            ("wrong.jpg", image::ImageFormat::Png, "wrong.png", true),
        ] {
            let (outbound, mut requests) = mock_qq(vec![
                (StatusCode::OK, json!({"file_info":"photo"})),
                (StatusCode::OK, json!({"id":"photo-message"})),
            ])
            .await;
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join(name);
            image::RgbImage::from_pixel(2, 2, image::Rgb([1, 2, 3]))
                .save_with_format(&path, format)
                .unwrap();
            outbound
                .send_media_file(&target(group), &path, None)
                .await
                .unwrap();
            let (url, upload) = requests.try_recv().unwrap();
            assert!(url.ends_with("/files"));
            assert_eq!(upload["file_type"], 1);
            assert_eq!(upload["file_name"], expected_name);
            assert_eq!(upload["srv_send_msg"], false);
            assert_eq!(
                upload["file_data"],
                base64::engine::general_purpose::STANDARD.encode(std::fs::read(path).unwrap())
            );
            let (_, reply) = requests.try_recv().unwrap();
            assert_eq!(
                reply,
                json!({"msg_type":7,"msg_id":"inbound","msg_seq":1,"media":{"file_info":"photo"}})
            );
            assert!(requests.try_recv().is_err());
        }
    }

    #[tokio::test]
    async fn qq_retries_only_an_explicit_transient_media_rejection() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.pdf");
        std::fs::write(&path, b"%PDF-1.4").unwrap();
        let (outbound, mut requests) = mock_qq(vec![
            (StatusCode::OK, json!({"biz_code":"40093001"})),
            (StatusCode::OK, json!({"data":{"file_info":"receipt"}})),
            (StatusCode::OK, json!({"id":"sent"})),
            (StatusCode::OK, json!({"biz_code":"40093002"})),
        ])
        .await;
        outbound
            .send_media_file(&target(true), &path, None)
            .await
            .unwrap();
        assert!(outbound
            .send_media_file(&target(true), &path, None)
            .await
            .is_err());
        for endpoint in ["/files", "/files", "/messages", "/files"] {
            assert!(requests.try_recv().unwrap().0.ends_with(endpoint));
        }
        assert!(requests.try_recv().is_err());
    }

    #[tokio::test]
    async fn qq_large_originals_use_signed_put_then_merge_in_the_same_conversation() {
        for (group, name, kind, base) in [(true, "archive.zip", 4, 0), (false, "photo.bmp", 1, 1)] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join(name);
            if group {
                std::fs::write(&path, b"PK\x03\x04").unwrap();
                std::fs::OpenOptions::new()
                    .write(true)
                    .open(&path)
                    .unwrap()
                    .set_len(10_002_433)
                    .unwrap();
            } else {
                image::RgbImage::from_pixel(1440, 1280, image::Rgb([1, 2, 3]))
                    .save(&path)
                    .unwrap();
            }
            let bytes = std::fs::read(&path).unwrap();
            let (outbound, mut requests) = mock_qq(vec![
                (StatusCode::OK, json!({"code":0,"data":{
                    "upload_id":"upload","block_size":QQ_DIRECT_UPLOAD_BYTES.to_string(),
                    "parts":[
                        {"part_index":(base+1).to_string(),"presigned_url":"https://mock.cos.test.myqcloud.com/parts/second?signature=private"},
                        {"index":base,"presigned_url":"https://mock.cos.test.myqcloud.com/parts/first?signature=private"}
                    ]
                }})),
                (StatusCode::OK, json!({})), (StatusCode::OK, json!({})),
                (StatusCode::OK, json!({"data":{"file_info":"receipt"}})), (StatusCode::OK, json!({"id":"sent"})),
            ]).await;
            outbound
                .send_media_file(&target(group), &path, None)
                .await
                .unwrap();
            let scope = if group { "groups" } else { "users" };
            let mut next = |endpoint: &str| {
                let (url, body) = requests.try_recv().unwrap();
                if endpoint.starts_with("/parts/") {
                    assert_eq!(url, endpoint);
                } else {
                    assert_eq!(url, format!("/v2/{scope}/recipient/{endpoint}"));
                }
                body
            };
            let prepare = next("upload_prepare");
            assert_eq!(prepare["file_size"], bytes.len().to_string());
            assert_eq!(prepare["file_name"], name);
            assert_eq!(prepare["file_type"], kind);
            if group {
                assert_eq!(prepare["md5"], "e3b126f011982efebb0556e5af4ebb10");
                assert_eq!(prepare["sha1"], "67091d833d51db74b296adffd5bf7be5f8a95172");
                assert_eq!(prepare["md5_10m"], "00898ff02a73f62d81a2434a6e077bff");
            } else {
                assert_eq!(prepare["md5_10m"], prepare["md5"]);
            }
            for (position, part) in bytes.chunks(QQ_DIRECT_UPLOAD_BYTES).enumerate() {
                let sent = next(["/parts/first", "/parts/second"][position]);
                let md5 = super::super::wechat::media_md5_hex(part);
                assert_eq!(sent, json!({"md5":md5,"size":part.len()}));
                assert_eq!(
                    next("upload_part_finish"),
                    json!({
                        "upload_id":"upload","part_index":base+position,"block_size":part.len().to_string(),"md5":md5
                    })
                );
            }
            assert_eq!(
                next("files"),
                json!({
                    "upload_id":"upload","file_type":kind,"file_name":name,"srv_send_msg":false
                })
            );
            assert_eq!(
                next("messages"),
                json!({
                    "msg_type":7,"msg_id":"inbound","msg_seq":1,"media":{"file_info":"receipt"}
                })
            );
            assert!(requests.try_recv().is_err());
        }
    }

    #[tokio::test]
    async fn qq_upload_rejects_invalid_plans_and_never_follows_signed_redirects() {
        let url = "https://mock.cos.test.myqcloud.com/redirect?signature=private";
        for bad in [
            "http://mock.cos.test.myqcloud.com/a",
            "https://evil.com/a",
            "https://127.0.0.1/private",
            "https://user@mock.cos.test.myqcloud.com/a",
            "https://mock.cos.test.myqcloud.com.evil.net/a",
            "https://mock.cos.test.myqcloud.com:8080/a",
        ] {
            assert!(qq_upload_url(bad).is_none());
        }
        let duplicate = json!({"block_size":4,"parts":[{"index":0,"presigned_url":url},{"index":0,"presigned_url":url}]});
        assert!(qq_upload_parts(&duplicate, 8).is_none());
        let (outbound, mut requests) = mock_qq(vec![
            (StatusCode::OK,json!({"upload_id":"id","block_size":"10485760","parts":[{"index":0,"presigned_url":url}]})),
        ]).await;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("file.pdf");
        std::fs::File::create(&path)
            .unwrap()
            .set_len(QQ_DIRECT_UPLOAD_BYTES as u64 + 1)
            .unwrap();
        let error = outbound
            .send_media_file(&target(true), &path, None)
            .await
            .unwrap_err();
        assert!(
            error.contains("307") && !error.contains("private"),
            "{error}"
        );
        assert!(requests.try_recv().unwrap().0.ends_with("/upload_prepare"));
        assert!(requests.try_recv().is_err());
    }

    #[test]
    fn invalid_qq_bind_status_is_an_error() {
        for payload in [json!({}), json!({"status": "0"}), json!({"status": null})] {
            let result = parse_qq_bind_poll(&json!({"retcode": 0, "data": payload}), "");
            assert_eq!(result.status, "error");
            assert!(result.message.unwrap().contains("status"));
        }
    }

    #[test]
    fn ordinary_qq_groups_keep_their_route_without_forcing_a_wake() {
        let mut payload = json!({
            "id":"m1", "group_openid":"room",
            "author":{"user_openid":"user","member_openid":"u1","member_nickname":"群友"},
            "content":"今天讨论什么？"
        });
        let group = parse_qq_event("channel", "GROUP_MESSAGE_CREATE", &payload).unwrap();
        assert!(group.is_group && !group.mentioned_bot);
        assert_eq!(group.chat_id, "room");
        assert_eq!(group.thread_key, "qq:g:room");
        assert_eq!(group.sender_id, "u1");
        assert_eq!(group.sender_name.as_deref(), Some("群友"));
        payload["content"] = json!("请继续");
        payload["mentions"] = json!([{"id":"other"},{"id":"bot","is_you":true}]);
        let tagged = parse_qq_event("channel", "GROUP_MESSAGE_CREATE", &payload).unwrap();
        assert!(tagged.is_group && tagged.mentioned_bot);
        assert_eq!(tagged.reply_token.as_deref(), Some("m1"));
        assert!(parse_qq_event("channel", "UNKNOWN", &payload).is_none());
        payload["author"]["bot"] = json!(true);
        assert!(parse_qq_event("channel", "GROUP_MESSAGE_CREATE", &payload).is_none());
    }

    #[test]
    fn qq_group_cleans_only_the_confirmed_bot_tag_and_preserves_peers() {
        let mut payload = json!({
            "id":"m1","group_openid":"room","author":{"member_openid":"u1"},
            "mentions":[{"id":"peer","username":"小王"},{"id":"bot","is_you":true}]
        });
        for tag in ["<@bot>", "<@!bot>", r#"<qqbot-at-user id="bot" />"#] {
            payload["content"] = json!(format!("{tag} /help"));
            let command = parse_qq_event("channel", "GROUP_AT_MESSAGE_CREATE", &payload).unwrap();
            assert_eq!(command.text, "/help");
            payload["content"] = json!(format!("before{tag}after"));
            let inline = parse_qq_event("channel", "GROUP_AT_MESSAGE_CREATE", &payload).unwrap();
            assert_eq!(inline.text, "before after");
            payload["content"] = json!(format!("<@peer> {tag} 一起看下 <@bot2>"));
            let group = parse_qq_event("channel", "GROUP_AT_MESSAGE_CREATE", &payload).unwrap();
            assert_eq!(group.text, "@小王 一起看下 <@bot2>");
            payload["content"] = json!(tag);
            let bare = parse_qq_event("channel", "GROUP_AT_MESSAGE_CREATE", &payload).unwrap();
            assert!(bare.mentioned_bot && bare.text.is_empty());
            payload["content"] = json!(format!("<@peer> {tag}"));
            let bare = parse_qq_event("channel", "GROUP_AT_MESSAGE_CREATE", &payload).unwrap();
            assert!(bare.mentioned_bot && bare.text.is_empty());
            payload["attachments"] = json!([{"url":"gchat.qpic.cn/img.png"}]);
            let image = parse_qq_event("channel", "GROUP_AT_MESSAGE_CREATE", &payload).unwrap();
            assert_eq!(image.text, "@小王");
            payload["attachments"] = json!([]);
        }
    }

    #[test]
    fn qq_media_keeps_native_names_and_quoted_files_without_duplicate_downloads() {
        let photo = json!({"name":"示意图","url":"gchat.qpic.cn/photo","contentType":"image/png"});
        let payload = json!({
            "id":"new","group_openid":"room","author":{"member_openid":"person"},
            "content":"比较一下", "message_type":103,
            "attachments":[photo,{"filename":"报告.pdf","url":"https://file.qq.com/new"}],
            "msg_elements":[{"id":"old","attachments":[photo,
                {"filename":"报告.pdf","url":"https://file.qq.com/old","content_type":"application/pdf"}
            ]}]
        });
        let message = parse_qq_event("channel", "GROUP_AT_MESSAGE_CREATE", &payload).unwrap();
        assert_eq!(message.reply_token.as_deref(), Some("new"));
        let files = message.pending_attachments;
        assert_eq!(files.len(), 3);
        assert_eq!(files[0].file_name, "示意图");
        assert_eq!(files[0].mime_type.as_deref(), Some("image/png"));
        assert_eq!(files[0].kind, "image");
        assert_eq!(files[1].url_or_key, "https://file.qq.com/new");
        assert_eq!(files[2].url_or_key, "https://file.qq.com/old");
    }

    #[test]
    fn qq_quotes_are_context_and_never_replace_the_current_reply_target() {
        let mut payload = json!({
            "id":"new","group_openid":"room","author":{"member_openid":"u1"},
            "content":"看下这条","message_type":103,
            "msg_elements":[{"id":"old","content":"之前的信息","author":{"username":"甲"}}]
        });
        for kind in [json!(103), json!("103")] {
            payload["message_type"] = kind;
            let msg = parse_qq_event("channel", "GROUP_AT_MESSAGE_CREATE", &payload).unwrap();
            assert_eq!(msg.quoted_text.as_deref(), Some("之前的信息"));
            assert_eq!(msg.quoted_sender.as_deref(), Some("甲"));
            assert_eq!(msg.text, "看下这条");
            assert_eq!(msg.reply_token.as_deref(), Some("new"));
        }
        payload["message_type"] = json!(0);
        assert!(
            parse_qq_event("channel", "GROUP_AT_MESSAGE_CREATE", &payload)
                .unwrap()
                .quoted_text
                .is_none()
        );
    }

    #[test]
    fn parses_qq_c2c_and_group_at_events() {
        let c2c = json!({
            "id": "msg_c2c_1",
            "content": "  你好小K  ",
            "author": { "user_openid": "OPENID_U1" }
        });
        let parsed = parse_qq_event("im_qq", "C2C_MESSAGE_CREATE", &c2c).unwrap();
        assert!(!parsed.is_group);
        assert_eq!(parsed.chat_id, "OPENID_U1");
        assert_eq!(parsed.sender_id, "OPENID_U1");
        assert_eq!(parsed.text, "你好小K");

        let mut grp = json!({
            "id": "msg_grp_1",
            "content": "看下构建",
            "group_openid": "OPENID_G1",
            "author": { "member_openid": "OPENID_M1" }
        });
        let parsed_g = parse_qq_event("im_qq", "GROUP_AT_MESSAGE_CREATE", &grp).unwrap();
        assert!(parsed_g.is_group);
        assert_eq!(parsed_g.chat_id, "OPENID_G1");
        assert_eq!(parsed_g.sender_id, "OPENID_M1");
        grp["content"] = json!(" ");
        let empty_mention = parse_qq_event("im_qq", "GROUP_AT_MESSAGE_CREATE", &grp).unwrap();
        assert!(empty_mention.is_group && empty_mention.mentioned_bot);
        assert!(empty_mention.text.is_empty());
    }
    #[test]
    fn close_codes_discard_resume_state_only_when_non_resumable() {
        for code in [4004, 4006, 4007, 4900, 4913, 4914, 4915] {
            assert!(non_resumable_close(code), "code {code}");
        }
        for code in [1000, 1006, 4000, 4008, 4009] {
            assert!(!non_resumable_close(code), "code {code}");
        }
        assert!(is_terminal_close(4914));
        assert!(is_terminal_close(4915));
        assert!(!is_terminal_close(4004));
        assert!(!is_terminal_close(4009));
    }

    #[test]
    fn sequence_cache_evicts_fifo_and_preserves_recent_counters() {
        let mut seqs = MsgSequences::default();
        for i in 0..1024 {
            assert_eq!(seqs.acquire(&format!("msg{i}")).unwrap().next_msg_seq(), 1);
        }
        assert_eq!(seqs.acquire("msg0").unwrap().next_msg_seq(), 2);
        assert_eq!(seqs.acquire("msg1023").unwrap().next_msg_seq(), 2);
        assert_eq!(seqs.acquire("new").unwrap().next_msg_seq(), 1);
        assert_eq!(seqs.acquire("msg1023").unwrap().next_msg_seq(), 3);
        assert_eq!(seqs.acquire("msg1").unwrap().next_msg_seq(), 2);
        assert_eq!(seqs.acquire("msg0").unwrap().next_msg_seq(), 1);
        assert_eq!(seqs.acquire("new").unwrap().next_msg_seq(), 2);
    }

    #[test]
    fn an_in_flight_reply_retains_its_counter_under_fifo_pressure() {
        let mut seqs = MsgSequences::default();
        let active = seqs.acquire("active").unwrap();
        assert_eq!(active.next_msg_seq(), 1);
        for i in 0..1024 {
            seqs.acquire(&format!("msg{i}")).unwrap().next_msg_seq();
        }
        assert_eq!(seqs.acquire("active").unwrap().next_msg_seq(), 2);
        assert_eq!(active.next_msg_seq(), 3);
        assert_eq!(seqs.acquire("msg0").unwrap().next_msg_seq(), 1);
        assert_eq!(seqs.counters.len(), 1024);
    }

    #[tokio::test]
    async fn qq_media_downloads_originals_and_rejects_bad_responses() {
        use axum::{routing::get, Router};
        let tmp = tempfile::tempdir().unwrap();
        let image = tmp.path().join("input.png");
        image::RgbImage::from_pixel(2, 2, image::Rgb([1, 2, 3]))
            .save(&image)
            .unwrap();
        let bytes = std::fs::read(image).unwrap();
        let photo = bytes.clone();
        let api = super::super::mock_http(
            Router::new()
                .route(
                    "/photo",
                    get(move |headers: http::HeaderMap, uri: http::Uri| async move {
                        assert!(headers.get("authorization").is_none());
                        assert_eq!(uri.query(), Some("ticket=a%2Fb"));
                        photo
                    }),
                )
                .route("/one", get(|| async { b"%PDF-1.4 first".as_slice() }))
                .route("/two", get(|| async { b"%PDF-1.4 second".as_slice() }))
                .route("/empty", get(|| async { "" }))
                .route(
                    "/redirect",
                    get(|| async { axum::response::Redirect::temporary("/one") }),
                )
                .route("/blocked", get(|| async { StatusCode::FORBIDDEN })),
        )
        .await;
        let client = outbound(api.as_str().trim_end_matches('/').into(), true);
        let payload = json!({
            "id":"new","author":{"user_openid":"person"},"message_type":103,
            "attachments":[
                {"name":"示意图","url":"mock.qpic.cn/photo?ticket=a%2Fb","contentType":"image/png"},
                {"filename":"报告.pdf","url":"https://mock.qpic.cn/one","content_type":"application/pdf"}],
            "msg_elements":[{"id":"old","attachments":[
                {"filename":"报告.pdf","url":"https://mock.qpic.cn/two","content_type":"application/pdf"}]}]
        });
        let msg = parse_qq_event("im", "C2C_MESSAGE_CREATE", &payload).unwrap();
        let dir = tmp.path().join("inbox");
        let mut saved = Vec::new();
        for file in &msg.pending_attachments {
            saved.push(
                client
                    .download_pending_attachment(file, &dir)
                    .await
                    .unwrap()
                    .unwrap(),
            );
        }
        assert_eq!(saved.len(), 3);
        for (file, (name, mime, data)) in saved.iter().zip([
            ("示意图.png", "image/png", bytes.as_slice()),
            ("报告.pdf", "application/pdf", b"%PDF-1.4 first".as_slice()),
            ("报告.pdf", "application/pdf", b"%PDF-1.4 second".as_slice()),
        ]) {
            assert_eq!(file.file_name, name);
            assert_eq!(file.mime_type.as_deref(), Some(mime));
            assert_eq!(std::fs::read(&file.local_path).unwrap(), data);
        }
        assert_ne!(saved[1].local_path, saved[2].local_path);
        for url in [
            "",
            "mock.qpic.cn/empty",
            "mock.qpic.cn/blocked",
            "mock.qpic.cn/redirect",
            "https://invalid.example/denied",
        ] {
            let event = json!({"id":"x","author":{"user_openid":"person"},"attachments":[{"url":url,"filename":"x.pdf"}]});
            let msg = parse_qq_event("im", "C2C_MESSAGE_CREATE", &event).unwrap();
            assert!(client
                .download_pending_attachment(&msg.pending_attachments[0], &dir)
                .await
                .is_err());
        }
        assert_eq!(std::fs::read_dir(dir).unwrap().count(), 3);
    }

    #[tokio::test]
    async fn qq_media_rejection_is_not_hidden_by_a_successful_upload() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("文档.pdf");
        std::fs::write(&path, b"%PDF-1.4").unwrap();
        for (upload, posts) in [
            (json!({"file_info":"   "}), 1),
            (json!({"file_info":"uploaded"}), 2),
        ] {
            let (client, mut requests) = mock_qq(vec![
                (StatusCode::OK, upload),
                (StatusCode::OK, json!({"code":40001,"message":"denied"})),
            ])
            .await;
            assert!(client
                .send_media_file(&target(true), &path, None)
                .await
                .is_err());
            assert_eq!(requests.len(), posts);
            let (_, upload) = requests.try_recv().unwrap();
            assert_eq!(upload["file_name"], "文档.pdf");
            assert_eq!(upload["file_data"], "JVBERi0xLjQ=");
            if posts == 2 {
                let (url, message) = requests.try_recv().unwrap();
                assert_eq!(url, "/v2/groups/recipient/messages");
                assert_eq!(message["media"]["file_info"], "uploaded");
            }
        }
    }

    #[tokio::test]
    async fn pending_attachments_reject_non_https_urls_before_download() {
        let outbound = outbound(String::new(), true);
        let tmp = tempfile::tempdir().unwrap();
        for url in [
            "http://127.0.0.1/attachment",
            "file:///tmp/attachment",
            "//cdn.test/attachment",
        ] {
            let message = json!({
                "id": "message", "author": {"user_openid": "user"},
                "attachments": [{"url": url, "filename": "image.png", "content_type": "image/png"}]
            });
            let inbound = parse_qq_event("im", "C2C_MESSAGE_CREATE", &message).unwrap();
            assert!(inbound.attachments.is_empty());
            let [pending] = inbound.pending_attachments.as_slice() else {
                panic!("expected one pending attachment");
            };
            assert_eq!(pending.url_or_key, url);
            assert_eq!(pending.file_name, "image.png");
            let result = outbound
                .download_pending_attachment(pending, tmp.path())
                .await;
            assert_eq!(result.unwrap_err(), "QQ 附件地址必须使用 https://");
        }
        assert!(std::fs::read_dir(tmp.path()).unwrap().next().is_none());
    }

    #[test]
    fn decrypts_qq_bind_secret_and_maps_poll_statuses() {
        let key_bytes = [0x42u8; 32];
        let key_b64 = base64::engine::general_purpose::STANDARD.encode(key_bytes);
        let nonce_bytes = [0x11u8; 12];
        let cipher = Aes256Gcm::new_from_slice(&key_bytes).unwrap();
        let ct_and_tag = cipher
            .encrypt(
                Nonce::from_slice(&nonce_bytes),
                b"secret_qq_token_xyz".as_ref(),
            )
            .unwrap();
        let mut combined = Vec::with_capacity(12 + ct_and_tag.len());
        combined.extend_from_slice(&nonce_bytes);
        combined.extend_from_slice(&ct_and_tag);
        let enc_b64 = base64::engine::general_purpose::STANDARD.encode(&combined);

        assert_eq!(
            decrypt_qq_bind_secret(&enc_b64, &key_b64).unwrap(),
            "secret_qq_token_xyz"
        );
        assert!(decrypt_qq_bind_secret("short", &key_b64).is_err());

        let wait = parse_qq_bind_poll(&json!({"retcode": 0, "data": {"status": 0}}), &key_b64);
        assert_eq!(wait.status, "pending");

        let scanned = parse_qq_bind_poll(&json!({"retcode": 0, "data": {"status": 1}}), &key_b64);
        assert_eq!(scanned.status, "scanned");

        let done = parse_qq_bind_poll(
            &json!({
                "retcode": 0,
                "data": {
                    "status": 2,
                    "bot_appid": 102030405u64,
                    "bot_encrypt_secret": enc_b64
                }
            }),
            &key_b64,
        );
        assert_eq!(done.status, "confirmed");
        let secrets = done.secrets.unwrap();
        assert_eq!(secrets.app_id.as_deref(), Some("102030405"));
        assert_eq!(secrets.app_secret.as_deref(), Some("secret_qq_token_xyz"));

        let expired = parse_qq_bind_poll(&json!({"retcode": 0, "data": {"status": 3}}), &key_b64);
        assert_eq!(expired.status, "expired");
    }

    #[test]
    fn qq_attachment_url_enforces_https_and_cdn_allowlist() {
        assert_eq!(
            validate_qq_attachment_url("gchat.qpic.cn/gchatpic_new/1/2/0")
                .unwrap()
                .as_str(),
            "https://gchat.qpic.cn/gchatpic_new/1/2/0"
        );
        for trusted in [
            "https://multimedia.nt.qq.com.cn/download?appid=1407",
            "https://gchat.qpic.cn/gchatpic_new/1/2/0",
            "https://c2cpicdw.qpic.cn/offpic_new/1/2/0",
            "https://cdn.gtimg.cn/img.png",
        ] {
            assert!(
                validate_qq_attachment_url(trusted).is_ok(),
                "rejected {trusted}"
            );
        }
        for untrusted in [
            "http://gchat.qpic.cn/img.png",
            "//gchat.qpic.cn/img.png",
            "evil.example/img.png",
            "https://127.0.0.1/secret",
            "https://[::1]/secret",
            "https://evil.example/img.png",
            "https://evilqq.com/img.png",
            "https://gchat.qpic.cn:8443/img.png",
            "https://user@gchat.qpic.cn/img.png",
            "https://gchat.qpic.cn/img.png#frag",
        ] {
            assert!(
                validate_qq_attachment_url(untrusted).is_err(),
                "accepted {untrusted}"
            );
        }
    }

    #[test]
    fn target_url_percent_encodes_chat_id_and_rejects_traversal_segments() {
        let client = outbound("https://api.sgroup.qq.com".into(), true);
        let mut target = target(false);
        target.chat_id = "../groups/victim?x=1#frag".into();
        let url = client.target_url(&target, "messages").unwrap();
        assert_eq!(
            url,
            "https://api.sgroup.qq.com/v2/users/..%2Fgroups%2Fvictim%3Fx=1%23frag/messages"
        );
        for bad in ["", " ", ".", ".."] {
            target.chat_id = bad.into();
            assert!(
                client.target_url(&target, "messages").is_err(),
                "accepted {bad:?}"
            );
        }
    }
}
