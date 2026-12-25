//! Discord Gateway v10 inbound transport and Bot REST API delivery.

use std::{path::Path, sync::Arc, time::Duration};

use futures::StreamExt;
use parking_lot::Mutex as SyncMutex;
use rand::Rng;
use reqwest::{multipart, Client, RequestBuilder, Url};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::mpsc;
use tokio::time::{self, Instant, MissedTickBehavior};
use tokio_tungstenite::{tungstenite::Message, WebSocketStream};
use tokio_util::sync::CancellationToken;

use super::super::format::outbound_markdown_chunks;
use super::super::types::{
    ImChannelSecrets, ImChannelStatus, ImInboundAttachment, ImInboundMessage, ImOutboundTarget,
    ImPendingAttachment, ImPlatform, ImTestResult,
};
use super::{
    fatal_channel_error, platform_https_url, read_local_media, read_response_bytes_limited,
    reconnect_websocket, save_pending_attachment, send_with_rate_limit_retry, ws, AdapterEvent,
    BoxFuture, ChannelRuntimeContext, ImOutboundClient, IM_MAX_ATTACHMENT_BYTES,
    IM_MEDIA_DOWNLOAD_TIMEOUT, IM_MEDIA_UPLOAD_TIMEOUT,
};
use crate::host::ImBotHost;

const API_BASE: &str = "https://discord.com/api/v10";
const GATEWAY_URL: &str = "wss://gateway.discord.gg";
const DISCORD_USER_AGENT: &str = "DiscordBot (https://github.com/kivio-app/kivio, 1.0)";
const INTENTS: u32 = 37377; // GUILDS | GUILD_MESSAGES | DIRECT_MESSAGES | MESSAGE_CONTENT
const HTTP_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_UPLOAD_BYTES: usize = 10 * 1024 * 1024;

#[derive(Clone)]
struct ResumeState {
    session_id: String,
    resume_gateway_url: Option<Url>,
    sequence: u64,
}

struct DiscordOutbound {
    http: Client,
    unredirected_http: Client,
    api_base: Url,
    token: String,
    resume_state: SyncMutex<Option<ResumeState>>,
}

impl DiscordOutbound {
    fn new(http: Client, unredirected_http: Client, secrets: &ImChannelSecrets) -> Self {
        Self {
            http,
            unredirected_http,
            api_base: Url::parse(API_BASE).expect("valid Discord API base URL"),
            token: secrets
                .bot_token
                .as_deref()
                .unwrap_or_default()
                .trim()
                .to_owned(),
            resume_state: SyncMutex::new(None),
        }
    }

    fn request(&self, method: reqwest::Method, segments: &[&str]) -> RequestBuilder {
        let mut url = self.api_base.clone();
        url.path_segments_mut()
            .expect("HTTP URL has a path")
            .extend(segments.iter().copied());
        self.http
            .request(method, url)
            .header("Authorization", format!("Bot {}", self.token))
            .header("User-Agent", DISCORD_USER_AGENT)
            .timeout(HTTP_TIMEOUT)
    }

    async fn identity(&self) -> Result<DiscordUser, String> {
        discord_response(self.request(reqwest::Method::GET, &["users", "@me"]))
            .await?
            .json()
            .await
            .map_err(|err| format!("Discord 用户响应无效: {}", err.without_url()))
    }

    async fn test_connection(&self) -> ImTestResult {
        match self.identity().await {
            Ok(user) => ImTestResult {
                ok: true,
                message: "Discord Bot 鉴权成功".into(),
                bot_username: Some(user.name.username),
            },
            Err(message) => ImTestResult {
                ok: false,
                message,
                bot_username: None,
            },
        }
    }

    async fn gateway_url(&self) -> Result<Url, String> {
        let response: GatewayDiscovery =
            discord_response(self.request(reqwest::Method::GET, &["gateway", "bot"]))
                .await?
                .json()
                .await
                .map_err(|err| format!("Discord Gateway 响应无效: {}", err.without_url()))?;
        if response
            .session_start_limit
            .is_some_and(|limit| limit.remaining == 0)
        {
            return Err("Discord Gateway 会话启动额度已用尽，等待恢复".into());
        }
        validate_discord_gateway_url(response.url.as_deref().unwrap_or(GATEWAY_URL))
    }

    async fn connect(
        &self,
        host: &dyn ImBotHost,
        channel_id: &str,
        events: &mpsc::UnboundedSender<AdapterEvent>,
    ) -> Result<(), String> {
        let bot = self.identity().await?;
        let resume_url = self
            .resume_state
            .lock()
            .as_ref()
            .and_then(|state| state.resume_gateway_url.clone());
        let url = match resume_url {
            Some(url) => url,
            None => self.gateway_url().await?,
        };
        let mut socket = match ws::connect_wss(host, url.as_str()).await {
            Ok(socket) => socket,
            Err(err) => {
                // 若 resume_gateway_url 连接失败，下次退回标准 gateway_url。
                if let Some(state) = self.resume_state.lock().as_mut() {
                    state.resume_gateway_url = None;
                }
                return Err(err);
            }
        };
        self.run_gateway(&mut socket, channel_id, &bot, events)
            .await
    }

    async fn run_gateway<S: AsyncRead + AsyncWrite + Unpin>(
        &self,
        socket: &mut WebSocketStream<S>,
        channel_id: &str,
        bot: &DiscordUser,
        events: &mpsc::UnboundedSender<AdapterEvent>,
    ) -> Result<(), String> {
        let hello = time::timeout(HTTP_TIMEOUT, read_gateway_frame(socket))
            .await
            .map_err(|_| "Discord Gateway 等待 Hello 超时")?
            .map_err(|err| self.handle_gateway_read_error(err))?;
        let heartbeat_ms = hello.data["heartbeat_interval"]
            .as_u64()
            .filter(|ms| *ms > 0 && *ms <= 300_000)
            .filter(|_| hello.op == 10)
            .ok_or("Discord Gateway Hello 无效")?;
        let resume = self.resume_state.lock().clone();
        let (auth_frame, mut sequence) = if let Some(ref state) = resume {
            (
                json!({
                    "op": 6,
                    "d": {
                        "token": self.token,
                        "session_id": state.session_id,
                        "seq": state.sequence,
                    }
                }),
                Some(state.sequence),
            )
        } else {
            (
                json!({
                    "op": 2,
                    "d": {
                        "token": self.token, "intents": INTENTS,
                        "properties": {"os": "macos", "browser": "kivio", "device": "kivio"}
                    }
                }),
                None,
            )
        };
        send_gateway_frame(socket, auth_frame).await?;

        // The read loop owns heartbeats so the sequence and ACK state follow this socket.
        let jitter_ms = rand::random::<u64>() % heartbeat_ms;
        let mut heartbeat = time::interval_at(
            Instant::now() + Duration::from_millis(jitter_ms),
            Duration::from_millis(heartbeat_ms),
        );
        heartbeat.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let ready_timeout = time::sleep(Duration::from_secs(30));
        tokio::pin!(ready_timeout);
        let (mut awaiting_ack, mut ready) = (false, false);
        loop {
            tokio::select! {
                _ = &mut ready_timeout, if !ready => return Err("Discord Gateway 等待 READY 超时".into()),
                _ = heartbeat.tick() => {
                    if awaiting_ack {
                        return Err("Discord Gateway 心跳未确认".into());
                    }
                    send_gateway_frame(socket, json!({"op": 1, "d": sequence})).await?;
                    awaiting_ack = true;
                }
                frame = read_gateway_frame(socket) => {
                    let frame = frame.map_err(|err| self.handle_gateway_read_error(err))?;
                    match (frame.op, frame.event.as_deref()) {
                        (0, event) => {
                            if let Some(seq) = frame.sequence {
                                sequence = Some(seq);
                                if let Some(state) = self.resume_state.lock().as_mut() {
                                    state.sequence = seq;
                                }
                            }
                            match event {
                                Some("READY") => {
                                    ready = true;
                                    if let Some(sid) = frame.data["session_id"]
                                        .as_str()
                                        .map(str::trim)
                                        .filter(|s| !s.is_empty())
                                    {
                                        let resume_gateway_url = frame.data["resume_gateway_url"]
                                            .as_str()
                                            .and_then(|raw| validate_discord_gateway_url(raw).ok());
                                        *self.resume_state.lock() = Some(ResumeState {
                                            session_id: sid.to_owned(),
                                            resume_gateway_url,
                                            sequence: sequence.unwrap_or(0),
                                        });
                                    }
                                    let _ = events.send(AdapterEvent::Status {
                                        status: ImChannelStatus::Connected, error: None,
                                        bot_username: Some(bot.name.username.clone()), reconnect_attempt: 0,
                                    });
                                }
                                Some("RESUMED") => {
                                    ready = true;
                                    let _ = events.send(AdapterEvent::Status {
                                        status: ImChannelStatus::Connected, error: None,
                                        bot_username: Some(bot.name.username.clone()), reconnect_attempt: 0,
                                    });
                                }
                                Some("MESSAGE_CREATE") if ready => {
                                    if let Some(message) = parse_message(frame.data, channel_id, &bot.id) {
                                        let _ = events.send(AdapterEvent::Inbound(message));
                                    }
                                }
                                _ => {}
                            }
                        }
                        (1, _) => {
                            send_gateway_frame(socket, json!({"op": 1, "d": sequence})).await?;
                            awaiting_ack = true;
                            heartbeat.reset();
                        }
                        (11, _) => awaiting_ack = false,
                        (7, _) => {
                            ws::close_timed(socket).await;
                            return Ok(());
                        }
                        (9, _) => {
                            let resumable = frame.data.as_bool().unwrap_or(false);
                            if !resumable {
                                *self.resume_state.lock() = None;
                            }
                            ws::close_timed(socket).await;
                            let delay_ms = rand::thread_rng().gen_range(1000..=5000);
                            time::sleep(Duration::from_millis(delay_ms)).await;
                            return Ok(());
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    fn handle_gateway_read_error(&self, err: GatewayReadError) -> String {
        match err {
            GatewayReadError::Closed(Some(code)) => {
                if is_discord_fatal_close(code) {
                    *self.resume_state.lock() = None;
                    let msg = match code {
                        4004 => "Discord Bot Token 无效 (4004)，请检查凭据配置".to_string(),
                        4014 => "Discord Gateway 拒绝特权权限，请启用 Message Content Intent"
                            .to_string(),
                        _ => format!("Discord Gateway 致命断开 ({code})，请检查机器人配置"),
                    };
                    fatal_channel_error(msg)
                } else {
                    if is_discord_non_resumable_close(code) {
                        *self.resume_state.lock() = None;
                    }
                    format!("Discord Gateway 已关闭 ({code})")
                }
            }
            GatewayReadError::Closed(None) => "Discord Gateway 已关闭".into(),
            GatewayReadError::Message(msg) => msg,
        }
    }

    async fn post_message(&self, chat_id: &str, payload: Value) -> Result<(), String> {
        discord_response(
            self.request(reqwest::Method::POST, &["channels", chat_id, "messages"])
                .json(&payload),
        )
        .await?;
        Ok(())
    }
}

fn validate_discord_gateway_url(raw: &str) -> Result<Url, String> {
    let mut url = Url::parse(raw).map_err(|_| "Discord Gateway 地址无效")?;
    if url.scheme() != "wss"
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || !url
            .host_str()
            .is_some_and(|host| host.ends_with(".discord.gg"))
    {
        return Err("Discord Gateway 地址无效".into());
    }
    url.set_path("/");
    url.set_query(Some("v=10&encoding=json"));
    url.set_fragment(None);
    Ok(url)
}

fn is_discord_fatal_close(code: u16) -> bool {
    matches!(code, 4004 | 4010..=4014)
}

fn is_discord_non_resumable_close(code: u16) -> bool {
    matches!(code, 4003 | 4007 | 4009)
}

async fn discord_response(request: RequestBuilder) -> Result<reqwest::Response, String> {
    let response = send_with_rate_limit_retry(request)
        .await
        .map_err(|err| format!("Discord 请求失败: {}", err.without_url()))?;
    if !response.status().is_success() {
        return Err(format!("Discord 请求失败 (HTTP {})", response.status()));
    }
    Ok(response)
}

fn message_payload(content: Option<&str>, reply_id: Option<&str>) -> Value {
    let mut payload = json!({"allowed_mentions": {"parse": [], "replied_user": false}});
    if let Some(content) = content {
        payload["content"] = json!(content);
    }
    if let Some(id) = reply_id {
        payload["message_reference"] = json!({"message_id": id, "fail_if_not_exists": false});
    }
    payload
}

impl ImOutboundClient for DiscordOutbound {
    fn platform(&self) -> ImPlatform {
        ImPlatform::Discord
    }

    fn send_text<'a>(
        &'a self,
        target: &'a ImOutboundTarget,
        text: &'a str,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let mut reply = target.reply_to_message_id.as_deref();
            for chunk in outbound_markdown_chunks(self.platform(), text) {
                self.post_message(&target.chat_id, message_payload(Some(&chunk), reply.take()))
                    .await?;
            }
            Ok(())
        })
    }

    fn send_typing<'a>(&'a self, target: &'a ImOutboundTarget) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let _ = self
                .request(
                    reqwest::Method::POST,
                    &["channels", &target.chat_id, "typing"],
                )
                .send()
                .await;
        })
    }

    fn send_reaction<'a>(
        &'a self,
        target: &'a ImOutboundTarget,
        emoji: &'a str,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            if let Some(id) = target.reply_to_message_id.as_deref() {
                let _ = self
                    .request(
                        reqwest::Method::PUT,
                        &[
                            "channels",
                            &target.chat_id,
                            "messages",
                            id,
                            "reactions",
                            emoji,
                            "@me",
                        ],
                    )
                    .send()
                    .await;
            }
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
            let mime = super::media_mime(file_path, &bytes);
            let name = file_path.file_name().ok_or("Discord 附件缺少文件名")?;
            let file = multipart::Part::bytes(bytes)
                .file_name(name.to_string_lossy().into_owned())
                .mime_str(&mime)
                .map_err(|_| "Discord 附件类型无效")?;
            let chunks = outbound_markdown_chunks(self.platform(), caption.unwrap_or_default());
            let mut chunks = chunks.iter();
            let payload = message_payload(
                chunks.next().map(String::as_str),
                target.reply_to_message_id.as_deref(),
            );
            let form = multipart::Form::new()
                .part("files[0]", file)
                .text("payload_json", payload.to_string());
            let response = discord_response(
                self.request(
                    reqwest::Method::POST,
                    &["channels", &target.chat_id, "messages"],
                )
                .timeout(IM_MEDIA_UPLOAD_TIMEOUT)
                .multipart(form),
            )
            .await?;
            let receipt: Value = response
                .json()
                .await
                .map_err(|_| super::uncertain_delivery("Discord 附件回执无效"))?;
            if !receipt["id"].as_str().is_some_and(|id| !id.is_empty())
                || !receipt["attachments"][0]["id"]
                    .as_str()
                    .is_some_and(|id| !id.is_empty())
            {
                return Err(super::uncertain_delivery("Discord 未确认附件已发送"));
            }
            for chunk in chunks {
                self.post_message(&target.chat_id, message_payload(Some(chunk), None))
                    .await?;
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
            let url = attachment_url(&pending.url_or_key).ok_or("Discord 附件地址无效")?;
            download_cdn_file(&self.unredirected_http, url, pending, inbox_dir).await
        })
    }
}

async fn download_cdn_file(
    http: &Client,
    url: Url,
    pending: &ImPendingAttachment,
    inbox_dir: &Path,
) -> Result<Option<ImInboundAttachment>, String> {
    let response = discord_response(
        http.get(url)
            .header("User-Agent", DISCORD_USER_AGENT)
            .timeout(IM_MEDIA_DOWNLOAD_TIMEOUT),
    )
    .await?;
    let bytes = read_response_bytes_limited(response, IM_MAX_ATTACHMENT_BYTES).await?;
    save_pending_attachment(pending, inbox_dir, &bytes).await
}

fn attachment_url(raw: &str) -> Option<Url> {
    let url = platform_https_url(raw)?;
    matches!(
        url.host_str(),
        Some("cdn.discordapp.com" | "media.discordapp.net")
    )
    .then_some(url)
}

#[derive(Deserialize)]
struct GatewayDiscovery {
    url: Option<String>,
    session_start_limit: Option<SessionStartLimit>,
}

#[derive(Deserialize)]
struct SessionStartLimit {
    remaining: u64,
}

#[derive(Deserialize)]
struct GatewayFrame {
    op: u8,
    #[serde(default, rename = "d")]
    data: Value,
    #[serde(rename = "s")]
    sequence: Option<u64>,
    #[serde(rename = "t")]
    event: Option<String>,
}

enum GatewayReadError {
    Closed(Option<u16>),
    Message(String),
}

async fn read_gateway_frame<S: AsyncRead + AsyncWrite + Unpin>(
    socket: &mut WebSocketStream<S>,
) -> Result<GatewayFrame, GatewayReadError> {
    while let Some(message) = socket.next().await {
        match message.map_err(|_| GatewayReadError::Message("Discord Gateway 收包失败".into()))?
        {
            Message::Text(text) => {
                if let Ok(frame) = serde_json::from_str(&text) {
                    return Ok(frame);
                }
            }
            Message::Ping(_) => ws::flush_timed(socket)
                .await
                .map_err(|_| GatewayReadError::Message("Discord Gateway Pong 失败".into()))?,
            Message::Close(frame) => {
                return Err(GatewayReadError::Closed(
                    frame.map(|frame| u16::from(frame.code)),
                ));
            }
            _ => {}
        }
    }
    Err(GatewayReadError::Message("Discord Gateway 已断开".into()))
}

async fn send_gateway_frame<S: AsyncRead + AsyncWrite + Unpin>(
    socket: &mut WebSocketStream<S>,
    frame: Value,
) -> Result<(), String> {
    ws::send_timed(socket, Message::text(frame.to_string()))
        .await
        .map_err(|_| "Discord Gateway 发包失败".into())
}

#[derive(Deserialize)]
struct DiscordUser {
    id: String,
    #[serde(flatten)]
    name: DiscordName,
    #[serde(default)]
    bot: bool,
}

#[derive(Deserialize)]
struct DiscordName {
    username: String,
    global_name: Option<String>,
}

impl DiscordName {
    fn display_name(self) -> String {
        self.global_name.unwrap_or(self.username)
    }
}

#[derive(Deserialize)]
struct DiscordMention {
    id: String,
}

#[derive(Deserialize)]
struct DiscordMessage {
    id: String,
    #[serde(rename = "type")]
    kind: Option<u8>,
    channel_id: String,
    guild_id: Option<String>,
    author: DiscordUser,
    #[serde(default)]
    content: String,
    #[serde(default)]
    mentions: Vec<DiscordMention>,
    mention_everyone: Option<bool>,
    #[serde(default)]
    attachments: Vec<DiscordAttachment>,
    referenced_message: Option<DiscordReference>,
}

#[derive(Deserialize)]
struct DiscordAttachment {
    url: String,
    filename: Option<String>,
    content_type: Option<String>,
    size: Option<usize>,
}

#[derive(Deserialize)]
struct DiscordReference {
    #[serde(default)]
    attachments: Vec<DiscordAttachment>,
    content: Option<String>,
    author: Option<DiscordReferencedAuthor>,
}

#[derive(Deserialize)]
struct DiscordReferencedAuthor {
    id: Option<String>,
    #[serde(flatten)]
    name: DiscordName,
}

fn parse_message(data: Value, channel_id: &str, bot_id: &str) -> Option<ImInboundMessage> {
    let mut message: DiscordMessage = serde_json::from_value(data).ok()?;
    if message.author.bot || message.author.id == bot_id {
        return None;
    }
    // 忽略没有正文与附件的系统事件（如 pin/join/boost/thread_created）。
    if message.kind.is_some_and(|kind| !matches!(kind, 0 | 19))
        && message.content.trim().is_empty()
        && message.attachments.is_empty()
    {
        return None;
    }
    let is_group = message.guild_id.is_some();
    // A REPLY can suppress the ping. Other references (e.g. pinned messages) aren't replies.
    let reply_to_bot = message.kind == Some(19)
        && message
            .referenced_message
            .as_ref()
            .and_then(|reference| reference.author.as_ref())
            .and_then(|author| author.id.as_deref())
            == Some(bot_id);
    let mentioned_bot =
        !is_group || reply_to_bot || message.mentions.iter().any(|user| user.id == bot_id);
    let mut text = message
        .content
        .replace(&format!("<@{bot_id}>"), "")
        .replace(&format!("<@!{bot_id}>"), "");
    if is_group
        && mentioned_bot
        && message.attachments.is_empty()
        && message.referenced_message.is_none()
        && message.kind != Some(19)
        && text.trim_end().ends_with('>')
        && text.trim_end().split_terminator('>').all(|tag| {
            tag.trim_start().strip_prefix("<@").is_some_and(|raw| {
                let id = raw.strip_prefix('!').unwrap_or(raw);
                message.mentions.iter().any(|user| user.id == id)
            })
        })
    {
        text.clear();
    }
    if message.kind == Some(19)
        && message.attachments.is_empty()
        && !message.content.trim().is_empty()
    {
        if let Some(reference) = message.referenced_message.as_mut() {
            message.attachments = std::mem::take(&mut reference.attachments);
        }
    }
    let pending_attachments = message
        .attachments
        .into_iter()
        .filter_map(|file| {
            let url = attachment_url(&file.url)?;
            if file.size.is_some_and(|size| size > IM_MAX_ATTACHMENT_BYTES) {
                return None;
            }
            Some(ImPendingAttachment {
                file_name: file
                    .filename
                    .filter(|name| !name.trim().is_empty())
                    .or_else(|| {
                        url.path_segments()?
                            .next_back()
                            .filter(|name| !name.is_empty())
                            .map(str::to_owned)
                    })
                    .unwrap_or_else(|| "attachment".into()),
                mime_type: file.content_type,
                url_or_key: file.url,
                aes_key: None,
                kind: "file".into(),
                extra: Value::Null,
            })
        })
        .collect();
    let (quoted_text, quoted_sender) =
        message
            .referenced_message
            .map_or((None, None), |reference| {
                (
                    reference.content.filter(|text| !text.trim().is_empty()),
                    reference.author.map(|user| user.name.display_name()),
                )
            });
    Some(ImInboundMessage {
        channel_id: channel_id.to_owned(),
        platform: ImPlatform::Discord,
        platform_message_id: message.id,
        chat_id: message.channel_id.clone(),
        thread_key: message.channel_id,
        thread_id: None,
        is_group,
        mentioned_bot,
        is_at_all: message.mention_everyone == Some(true),
        quoted_text,
        quoted_sender,
        sender_name: Some(message.author.name.display_name()),
        sender_id: message.author.id,
        text: text.trim().to_owned(),
        attachments: Vec::new(),
        pending_attachments,
        reply_token: None,
        action_payload: None,
    })
}

pub(super) fn spawn(
    ctx: ChannelRuntimeContext,
    events: mpsc::UnboundedSender<AdapterEvent>,
    cancel: CancellationToken,
) -> Arc<dyn ImOutboundClient> {
    let host = Arc::clone(&ctx.host);
    let outbound = Arc::new(DiscordOutbound::new(
        ctx.http,
        host.unredirected_http_client(),
        &ctx.secrets,
    ));
    let runtime = Arc::clone(&outbound);
    let channel_id = ctx.config.id;
    host.runtime_handle().spawn(async move {
        reconnect_websocket(&events, cancel, || {
            runtime.connect(host.as_ref(), &channel_id, &events)
        })
        .await;
    });
    outbound
}

pub(super) async fn test_connection(http: &Client, secrets: &ImChannelSecrets) -> ImTestResult {
    DiscordOutbound::new(http.clone(), http.clone(), secrets)
        .test_connection()
        .await
}

#[cfg(test)]
mod tests {
    const PNG: &[u8] = include_bytes!("../../../../src-tauri/icons/32x32.png");

    use super::*;
    use axum::{
        body::Bytes,
        extract::OriginalUri,
        http::{HeaderMap, StatusCode},
        routing::{get, post, put},
        Json, Router,
    };
    use futures::SinkExt;
    use tokio_tungstenite::tungstenite::protocol::Role;

    fn mock_client() -> DiscordOutbound {
        DiscordOutbound::new(
            Client::builder().no_proxy().build().unwrap(),
            super::super::test_unredirected_http(),
            &ImChannelSecrets {
                bot_token: Some("test-token".into()),
                ..Default::default()
            },
        )
    }

    fn inbound() -> Value {
        json!({
            "id": "100", "channel_id": "200",
            "author": {"id": "7", "username": "ada", "global_name": "Ada"},
            "content": "hello"
        })
    }

    #[test]
    fn discord_multiple_addresses_wait_only_without_content_or_quote() {
        let mut guild = inbound();
        guild["guild_id"] = json!("300");
        guild["mentions"] = json!([{"id":"42"},{"id":"8"}]);
        guild["content"] = json!("<@8> <@!42>");
        let empty = parse_message(guild.clone(), "channel", "42").unwrap();
        assert!(empty.mentioned_bot && empty.text.is_empty());
        guild["content"] = json!("<@42> <@8> 看看");
        assert_eq!(
            parse_message(guild.clone(), "channel", "42").unwrap().text,
            "<@8> 看看"
        );
        guild["content"] = json!("<@42> <@8>");
        guild["referenced_message"] = json!({"content":"original"});
        assert_eq!(parse_message(guild, "channel", "42").unwrap().text, "<@8>");
    }

    #[test]
    fn replying_to_our_discord_message_wakes_without_a_ping() {
        let mut guild = inbound();
        guild["guild_id"] = json!("300");
        guild["type"] = json!(19);
        guild["referenced_message"] = json!({
            "author": {"id": "42", "username": "bot"}, "content": "previous"
        });
        let reply = parse_message(guild.clone(), "configured", "42").unwrap();
        assert!(reply.mentioned_bot);
        assert_eq!(reply.quoted_text.as_deref(), Some("previous"));
        guild["referenced_message"]["author"]["id"] = json!("43");
        assert!(
            !parse_message(guild.clone(), "configured", "42")
                .unwrap()
                .mentioned_bot
        );
        guild["referenced_message"]["author"]["id"] = json!("42");
        guild["type"] = json!(6);
        assert!(
            !parse_message(guild, "configured", "42")
                .unwrap()
                .mentioned_bot
        );
    }

    #[test]
    fn parses_dm_guild_mentions_quotes_and_filters_discord_bots() {
        let message = parse_message(inbound(), "configured", "42").unwrap();
        assert_eq!(message.channel_id, "configured");
        assert_eq!(message.chat_id, "200");
        assert_eq!(message.thread_key, "200");
        assert_eq!(message.platform_message_id, "100");
        assert_eq!(message.sender_id, "7");
        assert_eq!(message.sender_name.as_deref(), Some("Ada"));
        assert_eq!(message.text, "hello");
        assert!(!message.is_group);
        assert!(message.mentioned_bot);
        assert!(!message.is_at_all);

        let mut guild = inbound();
        guild["guild_id"] = json!("300");
        assert!(
            !parse_message(guild.clone(), "configured", "42")
                .unwrap()
                .mentioned_bot
        );

        guild["mentions"] = json!([{"id":"42"},{"id":"8"}]);
        guild["mention_everyone"] = json!(true);
        guild["content"] = json!("<@42> Hi <@8>, <@!42> @everyone");
        guild["referenced_message"] = json!({
            "content": "original message",
            "author": {"username": "grace", "global_name": "Grace"}
        });
        let message = parse_message(guild.clone(), "configured", "42").unwrap();
        assert!(message.is_group && message.is_at_all && message.mentioned_bot);
        assert_eq!(message.text, "Hi <@8>,  @everyone");
        assert_eq!(message.quoted_text.as_deref(), Some("original message"));
        assert_eq!(message.quoted_sender.as_deref(), Some("Grace"));

        guild["content"] = json!(" <@!42> ");
        guild["mention_everyone"] = json!(false);
        guild["referenced_message"]["author"]["global_name"] = Value::Null;
        let empty = parse_message(guild.clone(), "configured", "42").unwrap();
        assert!(empty.mentioned_bot && empty.text.is_empty());
        assert_eq!(empty.quoted_sender.as_deref(), Some("grace"));

        guild["author"]["bot"] = json!(true);
        assert!(parse_message(guild.clone(), "configured", "42").is_none());
        guild["author"]["bot"] = json!(false);
        guild["author"]["id"] = json!("42");
        assert!(parse_message(guild, "configured", "42").is_none());
    }

    #[test]
    fn discord_attachment_quote_retains_all_files_only_for_a_real_reply() {
        let mut event = inbound();
        event["type"] = json!(19);
        event["referenced_message"] = json!({"content":"文件", "attachments":[
            {"url":"https://cdn.discordapp.com/attachments/original.png","filename":"原图.png"},
            {"url":"https://cdn.discordapp.com/attachments/notes.pdf","filename":"notes.pdf"},
            {"url":"https://cdn.discordapp.com.evil.test/spoof","filename":"spoof"}
        ]});
        let parse = |event: &Value| parse_message(event.clone(), "c", "42").unwrap();
        let msg = parse(&event);
        assert_eq!(msg.pending_attachments.len(), 2);
        assert_eq!(msg.pending_attachments[0].file_name, "原图.png");
        event["type"] = json!(6);
        assert!(parse(&event).pending_attachments.is_empty());
        event["type"] = json!(19);
        event["attachments"] =
            json!([{"url":"https://cdn.discordapp.com/attachments/new.png","filename":"new.png"}]);
        let own = parse(&event);
        assert_eq!(own.pending_attachments.len(), 1);
        assert_eq!(own.pending_attachments[0].file_name, "new.png");
    }

    #[tokio::test]
    async fn discord_cdn_keeps_both_originals_without_sending_bot_credentials() {
        let base = super::super::mock_http(Router::new().fallback(get(
            |headers: HeaderMap, OriginalUri(uri): OriginalUri| async move {
                assert!(!headers.contains_key("authorization"));
                match uri.path() {
                    "/first" => PNG,
                    "/second" => b"%PDF-1.4\n",
                    _ => b"",
                }
            },
        )))
        .await;
        let mut event = inbound();
        event["attachments"] = json!([
            {"url":"https://cdn.discordapp.com/first","filename":"画稿.bin"},
            {"url":"https://cdn.discordapp.com/second"},
            {"url":"https://media.discordapp.net/empty","filename":"empty.png"}
        ]);
        let msg = parse_message(event, "channel", "42").unwrap();
        let dir = tempfile::tempdir().unwrap();
        let [image, pdf, empty] = msg.pending_attachments.as_slice() else {
            panic!("missing files")
        };
        for (pending, name, bytes) in [(image, "画稿.png", PNG), (pdf, "second.pdf", b"%PDF-1.4\n")]
        {
            let cdn = attachment_url(&pending.url_or_key).unwrap();
            let saved = download_cdn_file(
                &super::super::test_unredirected_http(),
                base.join(cdn.path()).unwrap(),
                pending,
                dir.path(),
            )
            .await
            .unwrap()
            .unwrap();
            assert_eq!(saved.file_name, name);
            assert_eq!(std::fs::read(saved.local_path).unwrap(), bytes);
        }
        assert!(download_cdn_file(
            &super::super::test_unredirected_http(),
            base.join("empty").unwrap(),
            empty,
            dir.path(),
        )
        .await
        .is_err());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
    }

    #[test]
    fn admits_attachments_only_from_discord_cdn_within_the_size_cap() {
        let mut message = inbound();
        message["content"] = json!("");
        message["attachments"] = json!([
            {"url":"https://cdn.discordapp.com/attachments/voice.ogg?ex=123", "filename":"voice.ogg", "content_type":"audio/ogg", "size":123},
            {"url":"https://media.discordapp.net/attachments/image.png", "filename":"image.png"},
            {"url":"https://cdn.discordapp.com.evil.test/file", "filename":"spoof"},
            {"url":"http://cdn.discordapp.com/file", "filename":"plain-http"},
            {"url":"https://cdn.discordapp.com/file", "filename":"oversize", "size":IM_MAX_ATTACHMENT_BYTES+1}
        ]);
        let message = parse_message(message, "configured", "42").unwrap();
        assert_eq!(message.pending_attachments.len(), 2);
        let voice = &message.pending_attachments[0];
        assert_eq!(voice.file_name, "voice.ogg");
        assert_eq!(voice.mime_type.as_deref(), Some("audio/ogg"));
        assert!(voice.url_or_key.ends_with("?ex=123"));
        assert_eq!(message.pending_attachments[1].file_name, "image.png");
    }

    async fn send_frame<S: AsyncRead + AsyncWrite + Unpin>(
        socket: &mut WebSocketStream<S>,
        frame: Value,
    ) {
        socket.send(Message::text(frame.to_string())).await.unwrap();
    }

    async fn next_frame<S: AsyncRead + AsyncWrite + Unpin>(
        socket: &mut WebSocketStream<S>,
    ) -> Value {
        let text = socket.next().await.unwrap().unwrap().into_text().unwrap();
        serde_json::from_str(&text).unwrap()
    }

    #[tokio::test(start_paused = true)]
    async fn gateway_identifies_publishes_ready_replies_to_heartbeats_and_reconnects() {
        let (client, server) = tokio::io::duplex(8192);
        let mut server = WebSocketStream::from_raw_socket(server, Role::Server, None).await;
        let (tx, mut rx) = mpsc::unbounded_channel();
        let task = tokio::spawn(async move {
            let mut client = WebSocketStream::from_raw_socket(client, Role::Client, None).await;
            let bot = serde_json::from_value(json!({"id":"42", "username":"kivio"})).unwrap();
            mock_client()
                .run_gateway(&mut client, "channel", &bot, &tx)
                .await
        });
        time::timeout(Duration::from_secs(3), async {
            send_frame(&mut server, json!({"op":10, "d":{"heartbeat_interval":45_000}})).await;
            assert_eq!(next_frame(&mut server).await, json!({
                "op": 2,
                "d": {
                    "token":"test-token",
                    "intents":37377,
                    "properties":{"os":"macos","browser":"kivio","device":"kivio"}
                }
            }));
            send_frame(&mut server, json!({"op":0,"s":1,"t":"READY","d":{}})).await;
            assert!(matches!(
                rx.recv().await,
                Some(AdapterEvent::Status {status: ImChannelStatus::Connected, bot_username: Some(name), ..}) if name == "kivio"
            ));
            send_frame(&mut server, json!({"op":0,"s":9,"t":"MESSAGE_CREATE","d":inbound()})).await;
            assert!(matches!(
                rx.recv().await,
                Some(AdapterEvent::Inbound(message)) if message.channel_id == "channel" && message.text == "hello"
            ));
            send_frame(&mut server, json!({"op":1})).await;
            loop {
                let reply = next_frame(&mut server).await;
                assert_eq!(reply["op"], 1);
                send_frame(&mut server, json!({"op":11})).await;
                if reply["d"] == 9 {
                    break;
                }
            }
            send_frame(&mut server, json!({"op":7})).await;
            assert!(matches!(server.next().await, Some(Ok(Message::Close(_)))));
            task.await.unwrap().unwrap();
        }).await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn gateway_reconnects_when_the_heartbeat_is_not_acknowledged() {
        let (client, server) = tokio::io::duplex(8192);
        let mut server = WebSocketStream::from_raw_socket(server, Role::Server, None).await;
        let (tx, _rx) = mpsc::unbounded_channel();
        let task = tokio::spawn(async move {
            let mut client = WebSocketStream::from_raw_socket(client, Role::Client, None).await;
            let bot = serde_json::from_value(json!({"id":"42", "username":"kivio"})).unwrap();
            mock_client()
                .run_gateway(&mut client, "channel", &bot, &tx)
                .await
        });
        time::timeout(Duration::from_secs(5), async {
            send_frame(
                &mut server,
                json!({"op":10, "d":{"heartbeat_interval":1000}}),
            )
            .await;
            assert_eq!(next_frame(&mut server).await["op"], 2);
            assert_eq!(next_frame(&mut server).await, json!({"op":1,"d":null}));
            assert_eq!(
                task.await.unwrap().unwrap_err(),
                "Discord Gateway 心跳未确认"
            );
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn rest_authenticates_sends_chunked_replies_and_encodes_reactions() {
        let (tx, mut calls) = mpsc::unbounded_channel();
        let (effects_tx, mut effects) = mpsc::unbounded_channel();
        let typing_tx = effects_tx.clone();
        let server = Router::new()
            .route(
                "/api/v10/users/@me",
                get(|headers: HeaderMap| async move {
                    assert_eq!(headers["authorization"], "Bot test-token");
                    Json(json!({"id":"42","username":"kivio"}))
                }),
            )
            .route(
                "/api/v10/gateway/bot",
                get(|headers: HeaderMap| async move {
                    assert_eq!(headers["authorization"], "Bot test-token");
                    Json(json!({"session_start_limit": {"remaining": 100}}))
                }),
            )
            .route(
                "/api/v10/channels/200/messages",
                post(move |headers: HeaderMap, Json(body): Json<Value>| {
                    let tx = tx.clone();
                    async move {
                        assert_eq!(headers["authorization"], "Bot test-token");
                        tx.send(body).unwrap();
                        StatusCode::CREATED
                    }
                }),
            )
            .route(
                "/api/v10/channels/200/messages/100/reactions/{emoji}/@me",
                put(move |headers: HeaderMap, OriginalUri(uri): OriginalUri| {
                    let effects_tx = effects_tx.clone();
                    async move {
                        assert_eq!(headers["authorization"], "Bot test-token");
                        effects_tx.send(uri.path().to_owned()).unwrap();
                        StatusCode::NO_CONTENT
                    }
                }),
            )
            .route(
                "/api/v10/channels/200/typing",
                post(move |headers: HeaderMap| {
                    let typing_tx = typing_tx.clone();
                    async move {
                        assert_eq!(headers["authorization"], "Bot test-token");
                        typing_tx.send("typing".to_owned()).unwrap();
                        StatusCode::NO_CONTENT
                    }
                }),
            );
        let mut client = mock_client();
        client.api_base = super::super::mock_http(server)
            .await
            .join("api/v10")
            .unwrap();
        let target = ImOutboundTarget {
            chat_id: "200".into(),
            thread_id: None,
            is_group: true,
            reply_to_message_id: Some("100".into()),
            reply_token: None,
        };

        let identity = client.test_connection().await;
        assert!(identity.ok, "{}", identity.message);
        assert_eq!(identity.bot_username.as_deref(), Some("kivio"));
        assert_eq!(
            client.gateway_url().await.unwrap().as_str(),
            "wss://gateway.discord.gg/?v=10&encoding=json"
        );
        let content = format!("```rs\n{}\n```", "x".repeat(2000));
        client.send_text(&target, &content).await.unwrap();
        client.send_reaction(&target, "🤔").await;
        client.send_typing(&target).await;
        assert_eq!(
            effects.try_recv().unwrap(),
            "/api/v10/channels/200/messages/100/reactions/%F0%9F%A4%94/@me"
        );
        assert_eq!(effects.try_recv().unwrap(), "typing");

        let first = calls.try_recv().unwrap();
        let second = calls.try_recv().unwrap();
        assert!(calls.try_recv().is_err());
        assert_eq!(
            first["message_reference"],
            json!({"message_id":"100","fail_if_not_exists":false})
        );
        assert!(second.get("message_reference").is_none());
        for message in [&first, &second] {
            let text = message["content"].as_str().unwrap();
            assert!(text.starts_with("```rs\n") && text.ends_with("\n```"));
            assert!(text.chars().count() <= 1950);
            assert_eq!(message["allowed_mentions"]["parse"], json!([]));
        }
        assert_eq!(
            first["content"].as_str().unwrap().matches('x').count()
                + second["content"].as_str().unwrap().matches('x').count(),
            2000
        );
    }

    #[tokio::test]
    async fn discord_attachment_receipt_requires_the_uploaded_file() {
        let server = Router::new().route(
            "/channels/200/messages",
            post(|| async { Json(json!({"id":"101","channel_id":"200","attachments":[]})) }),
        );
        let mut client = mock_client();
        client.api_base = super::super::mock_http(server).await;
        let target = ImOutboundTarget {
            chat_id: "200".into(),
            thread_id: None,
            is_group: true,
            reply_to_message_id: None,
            reply_token: None,
        };
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("image.bin");
        std::fs::write(&file, PNG).unwrap();
        let error = client
            .send_media_file(&target, &file, Some("caption"))
            .await
            .unwrap_err();
        assert!(super::super::is_uncertain_delivery(&error));
    }

    #[tokio::test]
    async fn media_upload_carries_caption_and_reply_and_rejects_oversized_files() {
        let (tx, mut uploads) = mpsc::unbounded_channel();
        let server = Router::new().route(
            "/channels/200/messages",
            post(move |headers: HeaderMap, body: Bytes| {
                let tx = tx.clone();
                async move {
                    assert_eq!(headers["authorization"], "Bot test-token");
                    assert!(headers["content-type"]
                        .to_str()
                        .unwrap()
                        .starts_with("multipart/form-data; boundary="));
                    tx.send(body).unwrap();
                    Json(json!({"id":"101","attachments":[{"id":"attachment"}]}))
                }
            }),
        );
        let mut client = mock_client();
        client.api_base = super::super::mock_http(server).await;
        let target = ImOutboundTarget {
            chat_id: "200".into(),
            thread_id: None,
            is_group: false,
            reply_to_message_id: Some("100".into()),
            reply_token: None,
        };
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("voice.ogg");
        std::fs::write(&file, b"OggS-voice-bytes").unwrap();
        client
            .send_media_file(&target, &file, Some("Voice message"))
            .await
            .unwrap();
        let body = uploads.try_recv().unwrap();
        let body = std::str::from_utf8(&body).unwrap();
        assert!(body.contains("name=\"files[0]\"; filename=\"voice.ogg\""));
        assert!(body.to_lowercase().contains("content-type: audio/ogg"));
        assert!(body.contains("OggS-voice-bytes"));
        assert!(body.contains("name=\"payload_json\""));
        assert!(body.contains("\"content\":\"Voice message\""));
        assert!(body.contains("\"message_id\":\"100\""));

        std::fs::OpenOptions::new()
            .write(true)
            .open(&file)
            .unwrap()
            .set_len(MAX_UPLOAD_BYTES as u64 + 1)
            .unwrap();
        assert!(client
            .send_media_file(&target, &file, None)
            .await
            .unwrap_err()
            .contains("上限"));
        assert!(uploads.try_recv().is_err());
    }

    #[tokio::test]
    async fn gateway_resumes_after_op7_and_stops_fatally_on_4014() {
        use tokio_tungstenite::tungstenite::protocol::{frame::coding::CloseCode, CloseFrame};

        let client = mock_client();
        let bot: DiscordUser =
            serde_json::from_value(json!({"id":"42", "username":"kivio"})).unwrap();
        let (tx, mut rx) = mpsc::unbounded_channel();

        // Session 1: READY saves session_id + seq, then op 7 closes cleanly for RESUME.
        let (c1, s1) = tokio::io::duplex(8192);
        let mut s1 = WebSocketStream::from_raw_socket(s1, Role::Server, None).await;
        let mut c1 = WebSocketStream::from_raw_socket(c1, Role::Client, None).await;
        let server1 = tokio::spawn(async move {
            send_frame(
                &mut s1,
                json!({"op": 10, "d": {"heartbeat_interval": 45_000}}),
            )
            .await;
            assert_eq!(next_frame(&mut s1).await["op"], 2);
            send_frame(
                &mut s1,
                json!({
                    "op": 0, "s": 7, "t": "READY",
                    "d": {"session_id": "sess-1", "resume_gateway_url": "wss://gateway-us-east1.discord.gg"}
                }),
            )
            .await;
            send_frame(&mut s1, json!({"op": 7})).await;
            let _ = s1.next().await;
        });
        client
            .run_gateway(&mut c1, "channel", &bot, &tx)
            .await
            .unwrap();
        server1.await.unwrap();
        let _ = rx.try_recv().unwrap();

        // Session 2: sends op 6 RESUME with saved session_id & seq, then receives fatal 4014 close.
        let (c2, s2) = tokio::io::duplex(8192);
        let mut s2 = WebSocketStream::from_raw_socket(s2, Role::Server, None).await;
        let mut c2 = WebSocketStream::from_raw_socket(c2, Role::Client, None).await;
        let server2 = tokio::spawn(async move {
            send_frame(
                &mut s2,
                json!({"op": 10, "d": {"heartbeat_interval": 45_000}}),
            )
            .await;
            let frame = next_frame(&mut s2).await;
            assert_eq!(frame["op"], 6);
            assert_eq!(frame["d"]["session_id"], "sess-1");
            assert_eq!(frame["d"]["seq"], 7);
            s2.close(Some(CloseFrame {
                code: CloseCode::Library(4014),
                reason: "disallowed intents".into(),
            }))
            .await
            .unwrap();
        });
        let err = client
            .run_gateway(&mut c2, "channel", &bot, &tx)
            .await
            .unwrap_err();
        server2.await.unwrap();
        assert!(
            super::super::strip_fatal_channel_error(&err).is_some(),
            "{err}"
        );
        assert!(client.resume_state.lock().is_none());
    }

    #[test]
    fn discord_filters_empty_system_messages_and_empty_quotes() {
        let mut sys = inbound();
        sys["type"] = json!(7);
        sys["content"] = json!("");
        assert!(parse_message(sys, "c", "42").is_none());

        let mut msg = inbound();
        msg["referenced_message"] = json!({"content": "   ", "author": {"username": "ada"}});
        let parsed = parse_message(msg, "c", "42").unwrap();
        assert!(parsed.quoted_text.is_none());
    }
}
