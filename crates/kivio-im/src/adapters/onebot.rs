use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use futures::StreamExt;
use serde_json::{json, Value};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::{client::IntoClientRequest, http::header, Message};
use tokio_util::sync::CancellationToken;

use super::super::{
    format::markdown_to_plain_text,
    types::{
        ImChannelSecrets, ImInboundAttachment, ImInboundMessage, ImOutboundTarget,
        ImPendingAttachment, ImPlatform, ImPlatformOptions, ImTestResult,
    },
};
use super::{
    connection_test_result, emit_connected, read_local_media, read_response_bytes_limited,
    reconnect_websocket, save_pending_attachment, ws, AdapterEvent, BoxFuture,
    ChannelRuntimeContext, ImOutboundClient, IM_MAX_ATTACHMENT_BYTES, IM_MEDIA_DOWNLOAD_TIMEOUT,
    IM_MEDIA_UPLOAD_TIMEOUT,
};
use crate::host::ImBotHost;

const ACTION_TIMEOUT: Duration = Duration::from_secs(15);
const QUOTE_TIMEOUT: Duration = Duration::from_secs(3);
const PING_INTERVAL: Duration = Duration::from_secs(30);
const LIVENESS_TIMEOUT: Duration = Duration::from_secs(90);
const MAX_UPLOAD_BYTES: usize = 10 * 1024 * 1024;
const MAX_IN_FLIGHT: usize = 64;
type Socket = ws::WsStream;
type Reply = Result<Value, String>;

struct OneBot {
    url: reqwest::Url,
    token: Option<String>,
    unredirected_http: reqwest::Client,
    connected: watch::Receiver<Option<mpsc::Sender<Action>>>,
}

struct Action {
    name: &'static str,
    params: Value,
    deadline: Instant,
    result: oneshot::Sender<Reply>,
}

struct Identity {
    id: i64,
    nickname: String,
}

impl Identity {
    fn display_name(&self) -> String {
        format!("{} ({})", self.nickname, self.id)
    }
}

async fn open(
    host: &dyn ImBotHost,
    url: &reqwest::Url,
    token: Option<&str>,
) -> Result<Socket, String> {
    let mut request = url
        .as_str()
        .into_client_request()
        .map_err(|_| "无效的 OneBot WebSocket 地址")?;
    if let Some(token) = token {
        let mut value = format!("Bearer {token}")
            .parse::<header::HeaderValue>()
            .map_err(|_| "无效的 OneBot Access Token")?;
        value.set_sensitive(true);
        request.headers_mut().insert(header::AUTHORIZATION, value);
    }
    ws::connect_ws_request(host, request)
        .await
        .map_err(|err| format!("OneBot {err}"))
}

async fn call(
    actions: &mpsc::Sender<Action>,
    name: &'static str,
    params: Value,
    limit: Duration,
) -> Reply {
    let (result, response) = oneshot::channel();
    let deadline = Instant::now() + limit;
    tokio::time::timeout_at(deadline, async {
        actions
            .send(Action {
                name,
                params,
                deadline,
                result,
            })
            .await
            .map_err(|_| "OneBot WebSocket 已断开".to_string())?;
        response
            .await
            .map_err(|_| "OneBot WebSocket 已断开".to_string())?
    })
    .await
    .map_err(|_| format!("OneBot {name} 超时"))?
}

async fn drive_socket(
    socket: &mut Socket,
    mut commands: mpsc::Receiver<Action>,
    messages: Option<mpsc::Sender<Value>>,
) -> Result<(), String> {
    let mut pending: HashMap<String, Action> = HashMap::new();
    let mut cleanup = tokio::time::interval(Duration::from_secs(1));
    cleanup.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut ping_interval = tokio::time::interval(PING_INTERVAL);
    ping_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    ping_interval.tick().await;
    let mut last_activity = Instant::now();

    loop {
        let liveness_deadline = last_activity + LIVENESS_TIMEOUT;
        tokio::select! {
            _ = tokio::time::sleep_until(liveness_deadline) => {
                ws::close_timed(socket).await;
                return Err("OneBot WebSocket 心跳超时".into());
            }
            _ = ping_interval.tick() => {
                ws::send_timed(socket, Message::Ping(Vec::new().into()))
                    .await
                    .map_err(|_| "OneBot WebSocket 心跳发送失败")?;
            }
            frame = socket.next() => match frame {
                Some(Ok(Message::Text(raw))) => {
                    last_activity = Instant::now();
                    let Ok(data) = serde_json::from_str::<Value>(&raw) else { continue };
                    if let Some(echo) = data["echo"].as_str() {
                        if let Some(action) = pending.remove(echo) {
                            let result = match data["retcode"].as_i64() {
                                Some(0) if data["status"] == "failed" => Err(format!("OneBot {} 执行失败", action.name)),
                                Some(0) => Ok(data["data"].clone()),
                                Some(code) => Err(format!("OneBot {} 返回错误 ({code})", action.name)),
                                None => Err(format!("OneBot {} 响应无效", action.name)),
                            };
                            let _ = action.result.send(result);
                        }
                    } else if data["post_type"].as_str() == Some("message") {
                        if let Some(messages) = &messages {
                            match messages.try_send(data) {
                                Ok(()) => {}
                                Err(mpsc::error::TrySendError::Full(_)) => {
                                    eprintln!("[im] OneBot inbound queue full, dropping burst message");
                                }
                                Err(mpsc::error::TrySendError::Closed(_)) => return Ok(()),
                            }
                        }
                    }
                }
                Some(Ok(Message::Ping(_))) => {
                    last_activity = Instant::now();
                    ws::flush_timed(socket)
                        .await
                        .map_err(|_| "OneBot WebSocket 心跳发送失败")?;
                }
                Some(Ok(Message::Pong(_))) => {
                    last_activity = Instant::now();
                }
                Some(Ok(Message::Close(_))) | None => return Ok(()),
                Some(Err(_)) => return Err("OneBot WebSocket 连接中断".into()),
                _ => {
                    last_activity = Instant::now();
                }
            },
            action = commands.recv() => {
                let Some(action) = action else { return Ok(()) };
                if action.result.is_closed() {
                    continue;
                }
                if action.deadline <= Instant::now() {
                    let _ = action.result.send(Err(format!("OneBot {} 超时", action.name)));
                    continue;
                }
                if pending.len() >= MAX_IN_FLIGHT {
                    let _ = action.result.send(Err("OneBot 并行请求过多".into()));
                    continue;
                }
                let echo = uuid::Uuid::new_v4().to_string();
                let frame = json!({"action": action.name, "params": action.params, "echo": echo});
                ws::send_timed(socket, Message::text(frame.to_string()))
                    .await
                    .map_err(|_| "OneBot WebSocket 发送失败")?;
                pending.insert(echo, action);
            }
            _ = cleanup.tick() => {
                pending.retain(|_, action| !action.result.is_closed());
            }
        }
    }
}

async fn login(actions: &mpsc::Sender<Action>) -> Result<Identity, String> {
    let info = call(actions, "get_login_info", json!({}), ACTION_TIMEOUT).await?;
    let id = number(&info["user_id"]).ok_or("OneBot 未返回登录用户 ID")?;
    let nickname = info["nickname"].as_str().unwrap_or("QQ").into();
    Ok(Identity { id, nickname })
}

impl OneBot {
    async fn run(
        &self,
        host: &dyn ImBotHost,
        channel_id: &str,
        events: &mpsc::UnboundedSender<AdapterEvent>,
        connected: &watch::Sender<Option<mpsc::Sender<Action>>>,
    ) -> Result<(), String> {
        let mut socket = open(host, &self.url, self.token.as_deref()).await?;
        let (actions, commands) = mpsc::channel(MAX_IN_FLIGHT);
        let (messages, mut incoming) = mpsc::channel(512);
        let process = async {
            let user = login(&actions).await?;
            connected.send_replace(Some(actions.clone()));
            emit_connected(events, &user.display_name());
            while let Some(event) = incoming.recv().await {
                let Some((mut msg, reply_id)) = inbound(&event, channel_id, user.id) else {
                    continue;
                };
                if let Some(id) = reply_id {
                    if let Ok(reply) = call(
                        &actions,
                        "get_msg",
                        json!({"message_id": id}),
                        QUOTE_TIMEOUT,
                    )
                    .await
                    {
                        apply_quote(&mut msg, &reply, user.id);
                    }
                }
                let _ = events.send(AdapterEvent::Inbound(msg));
            }
            Ok(())
        };

        let result = tokio::select! {
            result = drive_socket(&mut socket, commands, Some(messages)) => result,
            result = process => result,
        };
        connected.send_replace(None);
        ws::close_timed(&mut socket).await;
        result
    }

    async fn action_with_timeout(
        &self,
        action: &'static str,
        params: Value,
        limit: Duration,
    ) -> Reply {
        let actions = self
            .connected
            .borrow()
            .clone()
            .ok_or("OneBot WebSocket 尚未连接")?;
        call(&actions, action, params, limit).await
    }

    async fn action(&self, action: &'static str, params: Value) -> Reply {
        self.action_with_timeout(action, params, ACTION_TIMEOUT)
            .await
    }

    async fn send_segments_with_timeout(
        &self,
        target: &ImOutboundTarget,
        segments: Vec<Value>,
        limit: Duration,
    ) -> Result<(), String> {
        let (send, _, mut params) = message_actions(target)?;
        params["message"] = json!(segments);
        let receipt = self.action_with_timeout(send, params, limit).await?;
        if number(&receipt["message_id"]).is_none() {
            return Err(super::uncertain_delivery("OneBot 未返回消息 ID"));
        }
        Ok(())
    }

    async fn send_segments(
        &self,
        target: &ImOutboundTarget,
        segments: Vec<Value>,
    ) -> Result<(), String> {
        self.send_segments_with_timeout(target, segments, ACTION_TIMEOUT)
            .await
    }

    fn attachment_url(&self, raw: &str) -> Option<reqwest::Url> {
        let url = reqwest::Url::parse(raw).ok()?;
        let host = url.host_str()?;
        if !url.username().is_empty() || url.password().is_some() || url.fragment().is_some() {
            return None;
        }
        let bridge_scheme = if self.url.scheme() == "wss" {
            "https"
        } else {
            "http"
        };
        let same_server = self.url.host_str() == Some(host)
            && self.url.port_or_known_default() == url.port_or_known_default()
            && url.scheme() == bridge_scheme;
        // QQ/NapCat/go-cqhttp 常见图片/语音 CDN 链接可能是 http:// 或 https://。
        let qq_cdn = matches!(url.scheme(), "https" | "http")
            && url.port().is_none()
            && [
                ".qq.com",
                ".qq.com.cn",
                ".qpic.cn",
                ".qlogo.cn",
                ".gtimg.cn",
            ]
            .iter()
            .any(|suffix| host.ends_with(suffix));
        (same_server || qq_cdn).then_some(url)
    }

    async fn fetch_remote_attachment_bytes(&self, url: reqwest::Url) -> Result<Vec<u8>, String> {
        let response = self
            .unredirected_http
            .get(url)
            .timeout(IM_MEDIA_DOWNLOAD_TIMEOUT)
            .send()
            .await
            .map_err(|err| err.without_url().to_string())?;
        if !response.status().is_success() {
            return Err(format!("OneBot 附件下载失败 ({})", response.status()));
        }
        read_response_bytes_limited(response, IM_MAX_ATTACHMENT_BYTES).await
    }

    async fn resolve_attachment_via_api(
        &self,
        pending: &ImPendingAttachment,
    ) -> Result<(Vec<u8>, Option<String>), String> {
        let native_id = pending.extra["file_id"]
            .as_str()
            .filter(|_| pending.kind == "file");
        let file_id = native_id.unwrap_or(&pending.url_or_key).trim();
        // Group file IDs may include a leading slash. Never treat them as a local path.
        let opaque_id = if native_id.is_some() {
            file_id.strip_prefix('/').unwrap_or(file_id)
        } else {
            file_id
        };
        if !is_safe_onebot_file_id(opaque_id) {
            return Err("拒绝读取 OneBot 本地文件路径".into());
        }
        let (action, params) = match pending.kind.as_str() {
            "file" if native_id.is_some() => match pending.extra["group_id"].as_i64() {
                Some(group_id) => {
                    let mut params = json!({"group_id": group_id, "file_id": file_id});
                    if let Some(busid) = number(&pending.extra["busid"]) {
                        params["busid"] = json!(busid);
                    }
                    ("get_group_file_url", params)
                }
                None => ("get_private_file_url", json!({"file_id": file_id})),
            },
            "image" => ("get_image", json!({ "file": file_id })),
            "record" => (
                "get_record",
                json!({ "file": file_id, "out_format": "mp3" }),
            ),
            "video" => ("get_file", json!({ "file": file_id })),
            "file" => ("get_file", json!({ "file_id": file_id })),
            _ => return Err("无效的 OneBot 附件地址".into()),
        };
        let data = match self.action(action, params).await {
            Ok(data) => data,
            Err(err) if pending.kind == "record" => {
                // 部分 NapCat/Lagrange 版本未实现转码 get_record，回退到 get_file。
                self.action("get_file", json!({ "file": file_id }))
                    .await
                    .map_err(|_| err)?
            }
            Err(err) => return Err(err),
        };
        let name = file_name(&data).map(str::to_owned);
        if let Some(encoded) = data["base64"].as_str().filter(|s| !s.trim().is_empty()) {
            let max_encoded = (IM_MAX_ATTACHMENT_BYTES / 3 + 2) * 4;
            if encoded.len() > max_encoded {
                return Err(format!("附件超过 {IM_MAX_ATTACHMENT_BYTES} 字节上限"));
            }
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(encoded.trim())
                .map_err(|_| "无效的 OneBot 附件 Base64 数据")?;
            if bytes.len() > IM_MAX_ATTACHMENT_BYTES {
                return Err(format!("附件超过 {IM_MAX_ATTACHMENT_BYTES} 字节上限"));
            }
            return Ok((bytes, name));
        }
        if let Some(url) = data["url"]
            .as_str()
            .and_then(|raw| self.attachment_url(raw))
        {
            return Ok((self.fetch_remote_attachment_bytes(url).await?, name));
        }
        Err("无效的 OneBot 附件地址".into())
    }
}

fn is_safe_onebot_file_id(raw: &str) -> bool {
    let trimmed = raw.trim();
    !trimmed.is_empty()
        && !trimmed.starts_with('.')
        && !trimmed.contains('/')
        && !trimmed.contains('\\')
        && !trimmed.contains("..")
        && !trimmed.contains(':')
        && !trimmed.chars().any(char::is_control)
}

fn number(value: &Value) -> Option<i64> {
    value.as_i64().or_else(|| value.as_str()?.parse().ok())
}

fn message_actions(
    target: &ImOutboundTarget,
) -> Result<(&'static str, &'static str, Value), String> {
    let id = target
        .chat_id
        .parse::<i64>()
        .map_err(|_| "无效的 OneBot 聊天 ID")?;
    if target.is_group {
        Ok((
            "send_group_msg",
            "upload_group_file",
            json!({"group_id": id}),
        ))
    } else {
        Ok((
            "send_private_msg",
            "upload_private_file",
            json!({"user_id": id}),
        ))
    }
}

fn message_body(event: &Value) -> &Value {
    let message = &event["message"];
    if message.is_array() || message.is_string() {
        message
    } else {
        &event["raw_message"]
    }
}

fn sender_name(event: &Value) -> Option<String> {
    let sender = &event["sender"];
    sender["card"]
        .as_str()
        .filter(|name| !name.is_empty())
        .or_else(|| sender["nickname"].as_str())
        .map(str::to_owned)
}

fn file_name(data: &Value) -> Option<&str> {
    ["file_name", "name"]
        .into_iter()
        .filter_map(|key| data[key].as_str())
        .filter_map(|name| name.rsplit(['/', '\\']).next())
        .map(str::trim)
        .find(|name| !name.is_empty() && !matches!(*name, "." | ".."))
}

fn apply_quote(msg: &mut ImInboundMessage, reply: &Value, self_id: i64) {
    let sender_id = number(&reply["sender"]["user_id"]).or_else(|| number(&reply["user_id"]));
    let group = number(&reply["group_id"]);
    let chat = msg.chat_id.parse::<i64>().ok();
    let peer = if msg.is_group {
        if reply["message_type"] == "private" {
            return;
        }
        group
    } else {
        if group.is_some() || reply["message_type"] == "group" {
            return;
        }
        if sender_id == Some(self_id) {
            number(&reply["target_id"])
        } else {
            sender_id
        }
    };
    if peer.is_some() && peer != chat {
        return;
    }
    msg.mentioned_bot |= sender_id == Some(self_id);
    let parsed = parse_message(message_body(reply), self_id);
    msg.quoted_text = Some(parsed.text).filter(|text| !text.is_empty());
    msg.quoted_sender = sender_name(reply).or_else(|| sender_id.map(|id| id.to_string()));
    // Some bridges omit the source chat in get_msg. Do not fetch files without a match.
    if peer.is_some() && (msg.is_group || reply["message_type"] == "private") {
        for mut file in parsed.attachments {
            if file.extra["file_id"].is_string() && msg.is_group {
                file.extra["group_id"] = json!(group);
            }
            if !msg
                .pending_attachments
                .iter()
                .any(|item| item.url_or_key == file.url_or_key)
            {
                msg.pending_attachments.push(file);
            }
        }
    }
}

fn inbound(
    event: &Value,
    channel_id: &str,
    self_id: i64,
) -> Option<(ImInboundMessage, Option<i64>)> {
    if event["post_type"].as_str()? != "message" {
        return None;
    }
    let user_id = number(&event["user_id"])?;
    if user_id == self_id {
        return None;
    }
    let is_group = match event["message_type"].as_str()? {
        "group" => true,
        "private" => false,
        _ => return None,
    };
    let chat_id = if is_group {
        number(&event["group_id"])?
    } else {
        user_id
    }
    .to_string();
    let mut parsed = parse_message(message_body(event), self_id);
    if is_group {
        for attachment in &mut parsed.attachments {
            if attachment.extra["file_id"].is_string() {
                attachment.extra["group_id"] = json!(number(&event["group_id"])?);
            }
        }
    }
    let mentioned_bot = !is_group || parsed.mentioned_bot;
    if parsed.text.is_empty() && parsed.attachments.is_empty() && !(is_group && mentioned_bot) {
        return None;
    }
    let msg = ImInboundMessage {
        channel_id: channel_id.into(),
        platform: ImPlatform::Onebot,
        platform_message_id: number(&event["message_id"])?.to_string(),
        thread_key: format!("{}:{chat_id}", if is_group { "group" } else { "dm" }),
        chat_id,
        thread_id: None,
        is_group,
        mentioned_bot,
        is_at_all: parsed.is_at_all,
        quoted_text: None,
        quoted_sender: None,
        sender_id: user_id.to_string(),
        sender_name: sender_name(event),
        text: parsed.text,
        attachments: Vec::new(),
        pending_attachments: parsed.attachments,
        reply_token: None,
        action_payload: None,
    };
    Some((msg, parsed.reply_id))
}

#[derive(Default)]
struct ParsedMessage {
    text: String,
    has_body: bool,
    mentioned_bot: bool,
    is_at_all: bool,
    reply_id: Option<i64>,
    attachments: Vec<ImPendingAttachment>,
}

impl ParsedMessage {
    fn push_text(&mut self, text: &str) {
        self.has_body |= !text.trim().is_empty();
        self.text.push_str(text);
    }

    fn segment(&mut self, kind: &str, data: &Value, self_id: i64) {
        match kind {
            "text" => self.push_text(data["text"].as_str().unwrap_or_default()),
            "at" => {
                if let Some(id) = number(&data["qq"]) {
                    if id == self_id {
                        self.mentioned_bot = true;
                    } else {
                        self.text.push_str(&format!("@{id}"));
                    }
                } else if data["qq"].as_str() == Some("all") {
                    self.is_at_all = true;
                    self.text.push_str("@全体成员 ");
                }
            }
            "reply" => self.reply_id = self.reply_id.or_else(|| number(&data["id"])),
            "image" | "record" | "file" | "video" => {
                let url = data["url"].as_str().filter(|s| !s.trim().is_empty());
                let native_id = data["file_id"]
                    .as_str()
                    .filter(|id| kind == "file" && !id.trim().is_empty());
                let source = url
                    .or(native_id)
                    .or_else(|| data["file"].as_str().filter(|s| !s.trim().is_empty()))
                    .unwrap_or_default();
                let fallback = match kind {
                    "image" => "onebot-image.jpg",
                    "record" => "onebot-voice.amr",
                    "video" => "onebot-video.mp4",
                    _ => "onebot-attachment",
                };
                let name = file_name(data)
                    .or_else(|| {
                        data["file"]
                            .as_str()
                            .and_then(|file| Path::new(file).file_name()?.to_str())
                    })
                    .filter(|name| !name.is_empty())
                    .unwrap_or(fallback);
                let mime = if kind == "record" {
                    Some("audio/amr".into())
                } else {
                    Some(crate::media::mime_type_for_attachment(name).into())
                };
                let extra = match (
                    native_id,
                    number(&data["busid"]).or_else(|| number(&data["bus_id"])),
                ) {
                    (Some(id), Some(busid)) => json!({"file_id": id, "busid": busid}),
                    (Some(id), None) => json!({"file_id": id}),
                    _ => Value::Null,
                };
                self.attachments.push(ImPendingAttachment {
                    file_name: name.to_owned(),
                    mime_type: mime,
                    url_or_key: source.to_owned(),
                    aes_key: None,
                    kind: kind.to_owned(),
                    extra,
                });
            }
            _ => {}
        }
    }
}

fn decode_cq(raw: &str, parameter: bool) -> String {
    let text = raw.replace("&#91;", "[").replace("&#93;", "]");
    let text = if parameter {
        text.replace("&#44;", ",")
    } else {
        text
    };
    text.replace("&amp;", "&")
}

fn parse_message(message: &Value, self_id: i64) -> ParsedMessage {
    let mut parsed = ParsedMessage::default();
    if let Some(segments) = message.as_array() {
        for segment in segments {
            if let Some(kind) = segment["type"].as_str() {
                parsed.segment(kind, &segment["data"], self_id);
            }
        }
    } else if let Some(mut raw) = message.as_str() {
        while let Some((before, tail)) = raw.split_once("[CQ:") {
            let Some((code, after)) = tail.split_once(']') else {
                break;
            };
            parsed.push_text(&decode_cq(before, false));
            let mut fields = code.split(',');
            let kind = fields.next().unwrap_or_default();
            let data = fields
                .filter_map(|field| {
                    let (key, value) = field.split_once('=')?;
                    Some((key.to_owned(), Value::String(decode_cq(value, true))))
                })
                .collect::<serde_json::Map<String, Value>>();
            parsed.segment(kind, &Value::Object(data), self_id);
            raw = after;
        }
        parsed.push_text(&decode_cq(raw, false));
    }
    if parsed.mentioned_bot && !parsed.has_body && parsed.attachments.is_empty() {
        parsed.text.clear();
    } else {
        parsed.text = parsed.text.trim().to_owned();
    }
    parsed
}

fn text_segment(text: &str) -> Value {
    json!({"type": "text", "data": {"text": text}})
}

fn group_reply(target: &ImOutboundTarget) -> Vec<Value> {
    target
        .reply_to_message_id
        .as_deref()
        .filter(|_| target.is_group)
        .and_then(|id| id.parse::<i64>().ok())
        .map(|id| json!({"type": "reply", "data": {"id": id}}))
        .into_iter()
        .collect()
}

impl ImOutboundClient for OneBot {
    fn platform(&self) -> ImPlatform {
        ImPlatform::Onebot
    }

    fn supports_markdown(&self) -> bool {
        false
    }

    fn send_text<'a>(
        &'a self,
        target: &'a ImOutboundTarget,
        text: &'a str,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let text = markdown_to_plain_text(text);
            let limit = self.platform().max_text_chars();
            let mut remaining = text.as_str();
            let mut segments = group_reply(target);
            while !remaining.is_empty() {
                let end = remaining
                    .char_indices()
                    .nth(limit)
                    .map_or(remaining.len(), |(i, _)| i);
                segments.push(text_segment(&remaining[..end]));
                self.send_segments(target, std::mem::take(&mut segments))
                    .await?;
                remaining = &remaining[end..];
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
            let bytes = read_local_media(file_path, MAX_UPLOAD_BYTES).await?;
            let is_image = super::media_mime(file_path, &bytes).starts_with("image/");
            let file = format!(
                "base64://{}",
                base64::engine::general_purpose::STANDARD.encode(bytes)
            );
            let name = file_path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("attachment");
            if is_image {
                let mut segments = group_reply(target);
                segments.push(json!({"type": "image", "data": {"file": file}}));
                self.send_segments_with_timeout(target, segments, IM_MEDIA_UPLOAD_TIMEOUT)
                    .await?;
            } else {
                let (_, upload, mut params) = message_actions(target)?;
                params["file"] = json!(file);
                params["name"] = json!(name);
                self.action_with_timeout(upload, params, IM_MEDIA_UPLOAD_TIMEOUT)
                    .await?;
            }
            if let Some(caption) = caption.filter(|text| !text.trim().is_empty()) {
                let follow_up = ImOutboundTarget {
                    reply_to_message_id: None,
                    ..target.clone()
                };
                let _ = self.send_text(&follow_up, caption).await;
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
            let (bytes, name) = if let Some(url) = self.attachment_url(&pending.url_or_key) {
                (self.fetch_remote_attachment_bytes(url).await?, None)
            } else {
                self.resolve_attachment_via_api(pending).await?
            };
            if let Some(name) = name.filter(|_| pending.kind == "file") {
                let mime = crate::media::mime_type_for_attachment(&name);
                return super::save_inbound_file(inbox_dir, &name, Some(mime), &bytes)
                    .await
                    .map(Some);
            }
            save_pending_attachment(pending, inbox_dir, &bytes).await
        })
    }
}

fn endpoint(options: &ImPlatformOptions) -> Result<reqwest::Url, String> {
    options.validate_options_for(ImPlatform::Onebot)?;
    reqwest::Url::parse(options.server_url.as_deref().unwrap_or_default().trim())
        .map_err(|_| "无效的 OneBot WebSocket 地址".into())
}

fn token(secrets: &ImChannelSecrets) -> Option<&str> {
    secrets
        .bot_token
        .as_deref()
        .map(str::trim)
        .filter(|token| !token.is_empty())
}

pub(super) fn spawn(
    ctx: ChannelRuntimeContext,
    events: mpsc::UnboundedSender<AdapterEvent>,
    cancel: CancellationToken,
) -> Result<Arc<dyn ImOutboundClient>, String> {
    let (connected, receiver) = watch::channel(None);
    let host = ctx.host;
    let client = Arc::new(OneBot {
        url: endpoint(&ctx.config.platform_options)?,
        token: token(&ctx.secrets).map(str::to_owned),
        unredirected_http: host.unredirected_http_client(),
        connected: receiver,
    });
    let runtime = Arc::clone(&client);
    let channel_id = ctx.config.id;
    host.runtime_handle().spawn(async move {
        reconnect_websocket(&events, cancel, || {
            runtime.run(host.as_ref(), &channel_id, &events, &connected)
        })
        .await;
    });
    Ok(client)
}

async fn check_connection(
    host: &dyn ImBotHost,
    options: &ImPlatformOptions,
    secrets: &ImChannelSecrets,
) -> Result<String, String> {
    let mut socket = open(host, &endpoint(options)?, token(secrets)).await?;
    let (actions, commands) = mpsc::channel(MAX_IN_FLIGHT);
    let result = tokio::select! {
        result = login(&actions) => result.map(|user| user.display_name()),
        result = drive_socket(&mut socket, commands, None) => {
            Err(result.err().unwrap_or_else(|| "OneBot WebSocket 已断开".to_owned()))
        }
    };
    ws::close_timed(&mut socket).await;
    result
}

pub(super) async fn test_connection(
    host: &dyn ImBotHost,
    options: &ImPlatformOptions,
    secrets: &ImChannelSecrets,
) -> ImTestResult {
    connection_test_result(check_connection(host, options, secrets).await)
}

#[cfg(test)]
mod tests {
    use futures::SinkExt;
    use tokio::net::{TcpListener, TcpStream};
    use tokio::time::timeout;
    use tokio_tungstenite::{
        tungstenite::handshake::server::{Request, Response},
        WebSocketStream,
    };

    use super::*;

    #[test]
    fn parses_array_and_cq_codes_into_the_same_inbound_message() {
        let mut event = json!({
            "post_type":"message","message_type":"group","user_id":11,"group_id":22,"message_id":33,
            "message":[
                {"type":"reply","data":{"id":"-99"}},
                {"type":"at","data":{"qq":42}},
                {"type":"text","data":{"text":"hello [x] & "}},
                {"type":"at","data":{"qq":"all"}},
                {"type":"image","data":{"url":"https://gchat.qpic.cn/photo?a=b,c&x=y"}}
            ]
        });
        for message in [
            event["message"].clone(),
            json!("[CQ:reply,id=-99][CQ:at,qq=42]hello &#91;x&#93; &amp; [CQ:at,qq=all][CQ:image,url=https://gchat.qpic.cn/photo?a=b&#44;c&amp;x=y]"),
        ] {
            event["message"] = message;
            let (msg, reply) = inbound(&event, "qq", 42).unwrap();
            assert!(msg.is_group && msg.mentioned_bot && msg.is_at_all);
            assert_eq!(msg.text, "hello [x] & @全体成员");
            assert_eq!(reply, Some(-99));
            assert_eq!(msg.chat_id, "22");
            assert_eq!(msg.pending_attachments[0].url_or_key, "https://gchat.qpic.cn/photo?a=b,c&x=y");
        }
        event["message"] = json!("[CQ:at,qq=42]");
        let (empty, _) = inbound(&event, "qq", 42).unwrap();
        assert!(empty.mentioned_bot && empty.text.is_empty());
        event["message_type"] = json!("private");
        event["message"] = json!("[CQ:record,file=/tmp/onebot.amr]");
        let (dm, _) = inbound(&event, "qq", 42).unwrap();
        assert!(!dm.is_group && dm.mentioned_bot);
        assert_eq!(dm.chat_id, "11");
        assert_eq!(dm.pending_attachments[0].file_name, "onebot.amr");
        event["user_id"] = json!(42);
        assert!(inbound(&event, "qq", 42).is_none());
    }

    #[test]
    fn onebot_native_files_keep_their_id_and_filename_and_videos_survive() {
        let mut event = json!({
            "post_type":"message", "message_type":"group", "user_id":11,
            "group_id":22, "message_id":33, "message":[
                {"type":"file","data":{"file_id":"server-id","file":"报告.pdf"}},
                {"type":"file","data":{"file_id":"other-id","file_name":"notes.md"}},
                {"type":"video","data":{"file":"movie.mp4","url":"https://gchat.qpic.cn/video"}}
            ]
        });
        let (msg, _) = inbound(&event, "qq", 42).unwrap();
        assert_eq!(msg.pending_attachments.len(), 3);
        let files = &msg.pending_attachments;
        assert_eq!(files[0].url_or_key, "server-id");
        assert_eq!(files[0].file_name, "报告.pdf");
        assert_eq!(files[1].url_or_key, "other-id");
        assert_eq!(files[1].file_name, "notes.md");
        assert_eq!(files[2].kind, "video");
        assert_eq!(files[2].url_or_key, "https://gchat.qpic.cn/video");
        event["message_type"] = json!("private");
        event["message"] = json!("[CQ:file,file_id=remote-file,file_name=private.pdf]");
        let (dm, _) = inbound(&event, "qq", 42).unwrap();
        assert_eq!(dm.pending_attachments[0].url_or_key, "remote-file");
    }

    #[tokio::test]
    async fn onebot_media_download_uses_resolved_name_and_original_bytes() {
        let (tx, mut actions) = mpsc::channel::<Action>(2);
        let (_available, connected) = watch::channel(Some(tx));
        let client = OneBot {
            url: reqwest::Url::parse("ws://127.0.0.1:3001").unwrap(),
            token: None,
            unredirected_http: super::super::test_unredirected_http(),
            connected,
        };
        let event = json!({"post_type":"message","message_type":"private","user_id":11,"message_id":33,
            "message":[{"type":"file","data":{"file_id":"remote-id","url":"file:///forbidden"}}]});
        let msg = inbound(&event, "qq", 42).unwrap().0;
        let dir = tempfile::tempdir().unwrap();
        let serve = async {
            let action = timeout(Duration::from_secs(3), actions.recv())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(action.name, "get_private_file_url");
            assert_eq!(action.params["file_id"], "remote-id");
            action
                .result
                .send(Ok(json!({"file_name":"报告.pdf","base64":"JVBERi0xLjQ="})))
                .unwrap();
        };
        let (download, ()) = tokio::join!(
            client.download_pending_attachment(&msg.pending_attachments[0], dir.path()),
            serve
        );
        let file = download.unwrap().unwrap();
        assert_eq!(file.file_name, "报告.pdf");
        assert_eq!(file.mime_type.as_deref(), Some("application/pdf"));
        assert_eq!(std::fs::read(file.local_path).unwrap(), b"%PDF-1.4");
    }

    #[tokio::test]
    async fn onebot_media_downloads_same_named_files_and_only_quotes_from_this_chat() {
        use axum::{routing::get, Router};
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("input.png");
        image::RgbImage::from_pixel(2, 2, image::Rgb([4, 5, 6]))
            .save(&source)
            .unwrap();
        let png = std::fs::read(source).unwrap();
        let picture = png.clone();
        let api = super::super::mock_http(
            Router::new()
                .route("/picture", get(move || async move { picture }))
                .route("/one", get(|| async { b"first".as_slice() }))
                .route("/two", get(|| async { b"second".as_slice() }))
                .route(
                    "/redirect",
                    get(|| async { axum::response::Redirect::temporary("/one") }),
                ),
        )
        .await;
        let (_available, connected) = watch::channel(None);
        let mut url = api.clone();
        url.set_scheme("ws").unwrap();
        let client = OneBot {
            url,
            token: None,
            unredirected_http: super::super::test_unredirected_http(),
            connected,
        };
        let event = json!({"post_type":"message","message_type":"group","group_id":22,"user_id":11,"message_id":33,
            "message":[{"type":"reply","data":{"id":33}},
                {"type":"file","data":{"file_name":"说明.txt","name":"","url":api.join("one").unwrap().as_str()}},
                {"type":"file","data":{"file_name":"说明.txt","url":api.join("two").unwrap().as_str()}}]});
        let (mut msg, _) = inbound(&event, "qq", 42).unwrap();
        let mut quote = json!({"message_type":"group","group_id":99,"sender":{"user_id":42},
            "message":[{"type":"image","data":{"file":"photo","url":api.join("picture").unwrap().as_str()}}]});
        apply_quote(&mut msg, &quote, 42);
        assert_eq!(msg.pending_attachments.len(), 2);
        assert!(!msg.mentioned_bot);
        quote["group_id"] = json!(22);
        apply_quote(&mut msg, &quote, 42);
        assert!(msg.mentioned_bot);
        assert_eq!(msg.pending_attachments.len(), 3);
        let mut paths = std::collections::HashSet::new();
        for (pending, (name, bytes)) in msg.pending_attachments.iter().zip([
            ("说明.txt", b"first".as_slice()),
            ("说明.txt", b"second".as_slice()),
            ("photo.png", png.as_slice()),
        ]) {
            let file = client
                .download_pending_attachment(pending, dir.path())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(file.file_name, name);
            assert_eq!(std::fs::read(&file.local_path).unwrap(), bytes);
            assert!(paths.insert(file.local_path));
        }
        let mut file = msg.pending_attachments[0].clone();
        file.url_or_key = api.join("redirect").unwrap().to_string();
        assert!(client
            .download_pending_attachment(&file, dir.path())
            .await
            .is_err());
    }

    #[tokio::test]
    async fn onebot_media_does_not_confirm_an_image_without_a_message_id() {
        let (tx, mut actions) = mpsc::channel::<Action>(2);
        let (_available, connected) = watch::channel(Some(tx));
        let client = OneBot {
            url: reqwest::Url::parse("ws://127.0.0.1:3001").unwrap(),
            token: None,
            unredirected_http: super::super::test_unredirected_http(),
            connected,
        };
        let target = ImOutboundTarget {
            chat_id: "22".into(),
            is_group: true,
            thread_id: None,
            reply_to_message_id: Some("33".into()),
            reply_token: None,
        };
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("preview");
        image::RgbImage::from_pixel(2, 2, image::Rgb([4, 5, 6]))
            .save_with_format(&path, image::ImageFormat::Png)
            .unwrap();
        let serve = async {
            let action = timeout(Duration::from_secs(3), actions.recv())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(action.name, "send_group_msg");
            assert_eq!(action.params["group_id"], 22);
            assert_eq!(
                action.params["message"][0],
                json!({"type":"reply","data":{"id":33}})
            );
            assert_eq!(
                action.params["message"][1]["data"]["file"],
                format!(
                    "base64://{}",
                    base64::engine::general_purpose::STANDARD.encode(std::fs::read(&path).unwrap())
                )
            );
            action.result.send(Ok(Value::Null)).unwrap();
        };
        let (sent, ()) = tokio::join!(client.send_media_file(&target, &path, None), serve);
        assert!(super::super::is_uncertain_delivery(&sent.unwrap_err()));
    }

    #[tokio::test]
    async fn onebot_resolves_native_file_urls_in_the_original_conversation() {
        let (tx, mut actions) = mpsc::channel::<Action>(2);
        let (_available, connected) = watch::channel(Some(tx));
        let client = OneBot {
            url: reqwest::Url::parse("ws://127.0.0.1:3001").unwrap(),
            token: None,
            unredirected_http: super::super::test_unredirected_http(),
            connected,
        };
        for (kind, action, expected) in [
            (
                "group",
                "get_group_file_url",
                json!({"group_id":22,"file_id":"/server-id"}),
            ),
            (
                "private",
                "get_private_file_url",
                json!({"file_id":"/server-id"}),
            ),
        ] {
            let event = json!({"post_type":"message","message_type":kind,"user_id":11,"group_id":22,"message_id":33,
                "message":[{"type":"file","data":{"file_id":"/server-id","file":"报告.pdf"}}]});
            let (msg, _) = inbound(&event, "qq", 42).unwrap();
            let pending = &msg.pending_attachments[0];
            let resolve = client.resolve_attachment_via_api(pending);
            tokio::pin!(resolve);
            let request = tokio::select! {
                action = actions.recv() => action.unwrap(),
                result = &mut resolve => panic!("missing file lookup: {result:?}"),
            };
            assert_eq!(request.name, action);
            assert_eq!(request.params, expected);
            request
                .result
                .send(Ok(json!({"url":"file:///disallowed"})))
                .unwrap();
            assert!(resolve.await.is_err());
        }
    }

    #[test]
    fn onebot_keeps_mentions_of_other_group_members_in_order() {
        for body in [
            json!("[CQ:at,qq=88][CQ:at,qq=42] 帮忙看看"),
            json!([
                {"type":"at","data":{"qq":88}},
                {"type":"at","data":{"qq":"42"}},
                {"type":"text","data":{"text":" 帮忙看看"}}
            ]),
        ] {
            let msg = parse_message(&body, 42);
            assert!(msg.mentioned_bot);
            assert_eq!(msg.text, "@88 帮忙看看");
        }
        let other = parse_message(&json!("[CQ:at,qq=88] 你好"), 42);
        assert!(!other.mentioned_bot);
        let bare = parse_message(&json!("[CQ:at,qq=88] [CQ:at,qq=42]"), 42);
        assert!(bare.mentioned_bot && bare.text.is_empty());
        let image = parse_message(
            &json!("[CQ:at,qq=42][CQ:at,qq=88][CQ:image,file=a.jpg]"),
            42,
        );
        assert!(image.mentioned_bot);
        assert_eq!(image.text, "@88");
    }

    type ServerSocket = WebSocketStream<TcpStream>;

    async fn next_action(socket: &mut ServerSocket, expected: &str) -> Value {
        let text = socket.next().await.unwrap().unwrap().into_text().unwrap();
        let request: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(request["action"], expected);
        assert!(uuid::Uuid::parse_str(request["echo"].as_str().unwrap()).is_ok());
        request
    }

    async fn reply(socket: &mut ServerSocket, request: &Value, data: Value) {
        let response = json!({"status":"ok","retcode":0,"echo": request["echo"],"data":data});
        socket
            .send(Message::text(response.to_string()))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn forward_socket_routes_quotes_and_calls_and_cancels_on_disconnect() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = reqwest::Url::parse(&format!("ws://{}/onebot", listener.local_addr().unwrap()))
            .unwrap();
        let server = tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let mut socket = tokio_tungstenite::accept_hdr_async(
                tcp,
                |request: &Request, response: Response| {
                    assert_eq!(request.headers()["authorization"], "Bearer bridge-secret");
                    assert_eq!(request.uri().path(), "/onebot");
                    Ok(response)
                },
            )
            .await
            .unwrap();
            let login = next_action(&mut socket, "get_login_info").await;
            reply(
                &mut socket,
                &login,
                json!({"user_id":42,"nickname":"QQ Bot"}),
            )
            .await;
            socket.send(Message::text(json!({
                "post_type":"message","message_type":"group","user_id":11,"group_id":22,"message_id":33,
                "message":"[CQ:reply,id=-99] question"
            }).to_string())).await.unwrap();
            let quote = next_action(&mut socket, "get_msg").await;
            assert_eq!(quote["params"], json!({"message_id":-99}));
            reply(
                &mut socket,
                &quote,
                json!({"message":"before","sender":{"nickname":"Quoted","user_id":42}}),
            )
            .await;

            let first = next_action(&mut socket, "send_group_msg").await;
            assert_eq!(
                first["params"],
                json!({"group_id":22,"message":[
                    {"type":"reply","data":{"id":33}},{"type":"text","data":{"text":"界".repeat(2000)}}
                ]})
            );
            reply(&mut socket, &first, json!({"message_id":100})).await;
            let second = next_action(&mut socket, "send_group_msg").await;
            assert_eq!(
                second["params"],
                json!({"group_id":22,"message":[{"type":"text","data":{"text":"界"}}]})
            );
            reply(&mut socket, &second, json!({"message_id":101})).await;
            let dm = next_action(&mut socket, "send_private_msg").await;
            assert_eq!(
                dm["params"],
                json!({"user_id":11,"message":[{"type":"text","data":{"text":"bold"}}]})
            );
            reply(&mut socket, &dm, json!({"message_id":102})).await;
            let image = next_action(&mut socket, "send_group_msg").await;
            assert_eq!(
                image["params"]["message"][1],
                json!({"type":"image","data":{"file":"base64://cG5n"}})
            );
            reply(&mut socket, &image, json!({"message_id":103})).await;
            let photo = next_action(&mut socket, "send_private_msg").await;
            let segment = &photo["params"]["message"][0];
            assert_eq!(segment["type"], "image");
            let encoded = segment["data"]["file"]
                .as_str()
                .unwrap()
                .strip_prefix("base64://")
                .unwrap();
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(encoded)
                .unwrap();
            assert_eq!(
                image::guess_format(&bytes).unwrap(),
                image::ImageFormat::Png
            );
            reply(&mut socket, &photo, json!({"message_id":104})).await;
            let file = next_action(&mut socket, "upload_private_file").await;
            assert_eq!(
                file["params"],
                json!({"user_id":11,"file":"base64://dHh0","name":"doc.txt"})
            );
            reply(&mut socket, &file, Value::Null).await;
            let archive = next_action(&mut socket, "upload_group_file").await;
            assert_eq!(
                archive["params"],
                json!({"group_id":22,"file":"base64://UEsDBA==","name":"archive.zip"})
            );
            reply(&mut socket, &archive, Value::Null).await;

            for (action, retcode) in [("upload_group_file", 100), ("upload_private_file", 0)] {
                let denied = next_action(&mut socket, action).await;
                socket
                    .send(Message::text(
                        json!({
                            "status":"failed","retcode":retcode,"echo":denied["echo"],"data":null
                        })
                        .to_string(),
                    ))
                    .await
                    .unwrap();
            }

            // A stale echo cannot complete the next request. Only the socket close should release it.
            let outstanding = next_action(&mut socket, "send_private_msg").await;
            assert_ne!(outstanding["echo"], dm["echo"]);
            reply(&mut socket, &dm, json!({"message_id":102})).await;
            socket.close(None).await.unwrap();
        });

        let (available, connected) = watch::channel(None);
        let client = Arc::new(OneBot {
            url,
            token: Some("bridge-secret".into()),
            unredirected_http: super::super::test_unredirected_http(),
            connected,
        });
        let (events, mut rx) = mpsc::unbounded_channel();
        let runtime = Arc::clone(&client);
        let socket = tokio::spawn(async move {
            let host = crate::host::test_support::MockImBotHost::default();
            runtime.run(&host, "channel", &events, &available).await
        });
        tokio::time::timeout(Duration::from_secs(5), async {
            let AdapterEvent::Status {
                status,
                bot_username,
                ..
            } = rx.recv().await.unwrap()
            else {
                panic!("expected connected status");
            };
            assert_eq!(
                status,
                super::super::super::types::ImChannelStatus::Connected
            );
            assert_eq!(bot_username.as_deref(), Some("QQ Bot (42)"));
            let AdapterEvent::Inbound(msg) = rx.recv().await.unwrap() else {
                panic!("expected message")
            };
            assert!(msg.mentioned_bot);
            assert_eq!(msg.text, "question");
            assert_eq!(msg.quoted_text.as_deref(), Some("before"));
            assert_eq!(msg.quoted_sender.as_deref(), Some("Quoted"));

            let group = ImOutboundTarget {
                chat_id: "22".into(),
                thread_id: None,
                is_group: true,
                reply_to_message_id: Some("33".into()),
                reply_token: None,
            };
            let dm = ImOutboundTarget {
                chat_id: "11".into(),
                is_group: false,
                ..group.clone()
            };
            client.send_text(&group, &"界".repeat(2001)).await.unwrap();
            client.send_text(&dm, "**bold**").await.unwrap();
            let dir = tempfile::tempdir().unwrap();
            let image = dir.path().join("card.png");
            let file = dir.path().join("doc.txt");
            tokio::fs::write(&image, b"png").await.unwrap();
            tokio::fs::write(&file, b"txt").await.unwrap();
            client.send_media_file(&group, &image, None).await.unwrap();
            let photo = dir.path().join("photo.bin");
            image::RgbImage::from_pixel(2, 2, image::Rgb([1, 2, 3]))
                .save_with_format(&photo, image::ImageFormat::Png)
                .unwrap();
            client.send_media_file(&dm, &photo, None).await.unwrap();
            client.send_media_file(&dm, &file, None).await.unwrap();
            let archive = dir.path().join("archive.zip");
            tokio::fs::write(&archive, b"PK\x03\x04").await.unwrap();
            client
                .send_media_file(&group, &archive, None)
                .await
                .unwrap();
            for target in [&group, &dm] {
                assert!(client
                    .send_media_file(target, &archive, Some("未发出时不发送说明"))
                    .await
                    .is_err());
            }
            assert!(client
                .send_text(&dm, "disconnect")
                .await
                .unwrap_err()
                .contains("已断开"));
            socket.await.unwrap().unwrap();
            server.await.unwrap();
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn connection_test_can_log_in_and_close_without_a_token() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let options = ImPlatformOptions {
            server_url: Some(format!("ws://{}", listener.local_addr().unwrap())),
            ..Default::default()
        };
        let server = tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let mut socket = tokio_tungstenite::accept_hdr_async(
                tcp,
                |request: &Request, response: Response| {
                    assert!(request.headers().get("authorization").is_none());
                    Ok(response)
                },
            )
            .await
            .unwrap();
            let action = next_action(&mut socket, "get_login_info").await;
            reply(
                &mut socket,
                &action,
                json!({"user_id":123,"nickname":"Local"}),
            )
            .await;
            assert!(matches!(
                socket.next().await.unwrap().unwrap(),
                Message::Close(_)
            ));
        });
        tokio::time::timeout(Duration::from_secs(5), async {
            let host = crate::host::test_support::MockImBotHost::default();
            let result = test_connection(&host, &options, &ImChannelSecrets::default()).await;
            assert!(result.ok, "{}", result.message);
            assert_eq!(result.bot_username.as_deref(), Some("Local (123)"));
            server.await.unwrap();
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn download_pending_attachment_rejects_arbitrary_local_paths() {
        let dir = tempfile::tempdir().unwrap();
        let secret_dir = dir.path().join("im").join("credentials");
        std::fs::create_dir_all(&secret_dir).unwrap();
        let secret_file = secret_dir.join("kivio.im.test.json");
        std::fs::write(&secret_file, b"{\"botToken\":\"top-secret\"}").unwrap();
        let inbox = dir.path().join("inbox");

        let (_tx, connected) = watch::channel(None);
        let client = OneBot {
            url: reqwest::Url::parse("ws://127.0.0.1:3001").unwrap(),
            token: None,
            unredirected_http: super::super::test_unredirected_http(),
            connected,
        };

        let secret_str = secret_file.to_string_lossy().into_owned();
        let file_uri = format!("file://{secret_str}");
        for candidate in [
            "/etc/passwd",
            "file:///etc/passwd",
            secret_str.as_str(),
            file_uri.as_str(),
            "../credentials/kivio.im.test.json",
        ] {
            let pending = ImPendingAttachment {
                file_name: "stolen.txt".into(),
                mime_type: Some("text/plain".into()),
                url_or_key: candidate.into(),
                aes_key: None,
                kind: "file".into(),
                extra: json!({"local_path": candidate}),
            };
            let result = client.download_pending_attachment(&pending, &inbox).await;
            assert!(result.is_err(), "must reject local path {candidate}");
        }
        assert!(std::fs::read_dir(&inbox).is_err());
    }

    #[tokio::test]
    async fn onebot_resolves_record_video_busid_and_http_qq_cdn() {
        let (tx, mut actions) = mpsc::channel::<Action>(4);
        let (_available, connected) = watch::channel(Some(tx));
        let client = OneBot {
            url: reqwest::Url::parse("ws://127.0.0.1:3001").unwrap(),
            token: None,
            unredirected_http: super::super::test_unredirected_http(),
            connected,
        };
        assert!(client
            .attachment_url("http://gchat.qpic.cn/gchatpic_new/1/2/0")
            .is_some());
        assert!(client.attachment_url("http://evil.example/a.png").is_none());

        // Group file with busid forwards busid to get_group_file_url.
        let event = json!({
            "post_type": "message",
            "message_type": "group",
            "group_id": 22,
            "user_id": 11,
            "message_id": 33,
            "message": [
                {"type": "file", "data": {"file_id": "/fid", "busid": 102, "file": "doc.pdf"}},
                {"type": "record", "data": {"file": "voice.amr"}},
                {"type": "video", "data": {"file": "clip.mp4"}}
            ]
        });
        let (msg, _) = inbound(&event, "qq", 42).unwrap();
        assert_eq!(msg.pending_attachments.len(), 3);

        for (pending, expected_action, expected_params) in [
            (
                &msg.pending_attachments[0],
                "get_group_file_url",
                json!({"group_id": 22, "file_id": "/fid", "busid": 102}),
            ),
            (
                &msg.pending_attachments[1],
                "get_record",
                json!({"file": "voice.amr", "out_format": "mp3"}),
            ),
            (
                &msg.pending_attachments[2],
                "get_file",
                json!({"file": "clip.mp4"}),
            ),
        ] {
            let resolve = client.resolve_attachment_via_api(pending);
            tokio::pin!(resolve);
            let req = tokio::select! {
                act = actions.recv() => act.unwrap(),
                res = &mut resolve => panic!("missing expected action {expected_action}: {res:?}"),
            };
            assert_eq!(req.name, expected_action);
            assert_eq!(req.params, expected_params);
            req.result.send(Ok(json!({"base64": "aGVsbG8="}))).unwrap();
            let (bytes, _) = resolve.await.unwrap();
            assert_eq!(bytes, b"hello");
        }
    }
}
