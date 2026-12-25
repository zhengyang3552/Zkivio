use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use futures::StreamExt;
use parking_lot::Mutex as SyncMutex;
use serde_json::{json, Value};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::mpsc;
use tokio::time::{sleep, Instant};
use tokio_tungstenite::{tungstenite::Message, WebSocketStream};
use tokio_util::sync::CancellationToken;

use super::super::{
    format::outbound_markdown_chunks,
    types::{
        ImChannelSecrets, ImInboundAttachment, ImInboundMessage, ImOutboundTarget,
        ImPendingAttachment, ImPlatform, ImTestResult,
    },
};
use super::{
    connection_test_result, emit_connected, platform_https_url, read_local_media,
    read_response_bytes_limited, reconnect_websocket, save_pending_attachment,
    send_with_rate_limit_retry, ws, AdapterEvent, BoxFuture, ChannelRuntimeContext,
    ImOutboundClient, IM_MAX_ATTACHMENT_BYTES, IM_MEDIA_DOWNLOAD_TIMEOUT, IM_MEDIA_UPLOAD_TIMEOUT,
};
use crate::host::ImBotHost;

const API: &str = "https://www.kookapp.cn/api/v3";
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(30);
const HEARTBEAT_TIMEOUT: Duration = Duration::from_secs(6);
const SN_GAP_FLUSH_DELAY: Duration = Duration::from_secs(2);
const MAX_BUFFERED_EVENTS: usize = 64;

#[derive(Clone, Default)]
struct KookResume {
    session_id: String,
    last_sn: u64,
}

struct Kook {
    http: reqwest::Client,
    unredirected_http: reqwest::Client,
    api: String,
    bot_token: String,
    resume_state: SyncMutex<Option<KookResume>>,
}

struct Identity {
    id: String,
    username: String,
}

impl Kook {
    fn new(
        http: reqwest::Client,
        unredirected_http: reqwest::Client,
        secrets: &ImChannelSecrets,
    ) -> Self {
        Self {
            http,
            unredirected_http,
            api: API.into(),
            bot_token: secrets
                .bot_token
                .as_deref()
                .unwrap_or_default()
                .trim()
                .to_owned(),
            resume_state: SyncMutex::new(None),
        }
    }

    fn request(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        self.http
            .request(method, format!("{}/{path}", self.api))
            .header(
                reqwest::header::AUTHORIZATION,
                format!("Bot {}", self.bot_token),
            )
            .timeout(Duration::from_secs(20))
    }

    async fn data(request: reqwest::RequestBuilder) -> Result<Value, String> {
        let response = send_with_rate_limit_retry(request)
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(|err| format!("KOOK API: {}", err.without_url()))?;
        let body: Value = response
            .json()
            .await
            .map_err(|err| format!("KOOK API: {}", err.without_url()))?;
        match body["code"].as_i64() {
            Some(0) => Ok(body["data"].clone()),
            Some(code) => Err(format!("KOOK API 错误 ({code})")),
            None => Err("KOOK API 响应无效".into()),
        }
    }

    async fn identity(&self) -> Result<Identity, String> {
        let user = Self::data(self.request(reqwest::Method::GET, "user/me")).await?;
        let id = user["id"]
            .as_str()
            .filter(|id| !id.is_empty())
            .ok_or("KOOK user/me 未返回 Bot ID")?;
        Ok(Identity {
            id: id.into(),
            username: user["username"].as_str().unwrap_or(id).into(),
        })
    }

    async fn connect(
        &self,
        host: &dyn ImBotHost,
        channel_id: &str,
        events: &mpsc::UnboundedSender<AdapterEvent>,
    ) -> Result<(), String> {
        let identity = self.identity().await?;
        let gateway =
            Self::data(self.request(reqwest::Method::GET, "gateway/index?compress=0")).await?;
        let raw_url = gateway["url"].as_str().ok_or("KOOK 未返回 Gateway 地址")?;
        let mut resume = self.resume_state.lock().clone();
        let ws_url = build_kook_ws_url(raw_url, resume.as_ref())?;
        let mut socket = ws::connect_wss(host, &ws_url).await?;
        let result =
            run_gateway_with_resume(&mut socket, channel_id, &identity, events, &mut resume).await;
        *self.resume_state.lock() = resume;
        result
    }

    async fn check_connection(&self) -> ImTestResult {
        connection_test_result(self.identity().await.map(|user| user.username))
    }

    async fn send_message(
        &self,
        target: &ImOutboundTarget,
        kind: u64,
        content: &str,
        quote: Option<&str>,
    ) -> Result<(), String> {
        let path = if target.is_group {
            "message/create"
        } else {
            "direct-message/create"
        };
        let mut body = json!({"type": kind, "target_id": target.chat_id, "content": content});
        if let Some(quote) = quote {
            body["quote"] = json!(quote);
        }
        let receipt = Self::data(self.request(reqwest::Method::POST, path).json(&body)).await?;
        if receipt["msg_id"]
            .as_str()
            .is_none_or(|id| id.trim().is_empty())
        {
            return Err(super::uncertain_delivery("KOOK 未返回消息 ID"));
        }
        Ok(())
    }
}

fn build_kook_ws_url(raw_url: &str, resume: Option<&KookResume>) -> Result<String, String> {
    let mut url = reqwest::Url::parse(raw_url).map_err(|_| "KOOK Gateway 地址无效")?;
    if let Some(state) = resume.filter(|s| !s.session_id.is_empty() && s.last_sn > 0) {
        url.query_pairs_mut()
            .append_pair("resume", "1")
            .append_pair("sn", &state.last_sn.to_string())
            .append_pair("session_id", &state.session_id);
    }
    Ok(url.into())
}

#[cfg(test)]
async fn run_gateway<S: AsyncRead + AsyncWrite + Unpin>(
    socket: &mut WebSocketStream<S>,
    channel_id: &str,
    identity: &Identity,
    events: &mpsc::UnboundedSender<AdapterEvent>,
) -> Result<(), String> {
    let mut resume = None;
    run_gateway_with_resume(socket, channel_id, identity, events, &mut resume).await
}

async fn run_gateway_with_resume<S: AsyncRead + AsyncWrite + Unpin>(
    socket: &mut WebSocketStream<S>,
    channel_id: &str,
    identity: &Identity,
    events: &mpsc::UnboundedSender<AdapterEvent>,
    resume: &mut Option<KookResume>,
) -> Result<(), String> {
    let heartbeat = sleep(HEARTBEAT_TIMEOUT);
    let pong_deadline = sleep(HEARTBEAT_TIMEOUT);
    let gap_flush = sleep(SN_GAP_FLUSH_DELAY);
    tokio::pin!(heartbeat, pong_deadline, gap_flush);
    let mut connected = false;
    let mut awaiting_pong = false;
    let mut last_sn = resume.as_ref().map_or(0, |s| s.last_sn);
    let mut buffered: BTreeMap<u64, Value> = BTreeMap::new();

    let emit_signal = |signal: &Value| {
        if let Some(msg) = inbound(signal, channel_id, &identity.id) {
            let _ = events.send(AdapterEvent::Inbound(msg));
        }
    };

    loop {
        tokio::select! {
            _ = &mut heartbeat => {
                if !connected {
                    return Err("KOOK Gateway 握手超时".into());
                }
                ws::send_timed(socket, Message::text(json!({"s": 2, "sn": last_sn}).to_string()))
                    .await
                    .map_err(|_| "KOOK Gateway 心跳发送失败")?;
                heartbeat.as_mut().reset(Instant::now() + HEARTBEAT_INTERVAL);
                pong_deadline.as_mut().reset(Instant::now() + HEARTBEAT_TIMEOUT);
                awaiting_pong = true;
            }
            _ = &mut pong_deadline, if awaiting_pong => {
                ws::close_timed(socket).await;
                return Err("KOOK Gateway 心跳超时".into());
            }
            _ = &mut gap_flush, if !buffered.is_empty() => {
                // 乱序缺号超过窗口未补齐时按序号顺序刷出，避免永久阻塞后续事件。
                let pending = std::mem::take(&mut buffered);
                for (sn, signal) in pending {
                    last_sn = last_sn.max(sn);
                    emit_signal(&signal);
                }
                if let Some(state) = resume.as_mut() {
                    state.last_sn = last_sn;
                }
            }
            frame = socket.next() => match frame {
                Some(Ok(Message::Text(raw))) => {
                    let Ok(signal) = serde_json::from_str::<Value>(&raw) else { continue };
                    match signal["s"].as_u64() {
                        Some(1) if !connected => {
                            if let Some(code) = signal["d"]["code"].as_i64().filter(|code| *code != 0) {
                                *resume = None;
                                return Err(format!("KOOK Gateway 握手失败 ({code})"));
                            }
                            if let Some(sid) = signal["d"]["session_id"]
                                .as_str()
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                            {
                                *resume = Some(KookResume {
                                    session_id: sid.to_owned(),
                                    last_sn,
                                });
                            }
                            connected = true;
                            heartbeat.as_mut().reset(Instant::now() + HEARTBEAT_INTERVAL);
                            emit_connected(events, &identity.username);
                        }
                        Some(6) if !connected => {
                            if let Some(code) = signal["d"]["code"].as_i64().filter(|code| *code != 0) {
                                *resume = None;
                                return Err(format!("KOOK Gateway Resume 失败 ({code})"));
                            }
                            connected = true;
                            heartbeat.as_mut().reset(Instant::now() + HEARTBEAT_INTERVAL);
                            emit_connected(events, &identity.username);
                        }
                        Some(0) if connected => {
                            if let Some(sn) = signal["sn"].as_u64() {
                                if last_sn == 0 || sn == last_sn + 1 {
                                    last_sn = sn;
                                    emit_signal(&signal);
                                    while let Some(next_signal) = buffered.remove(&(last_sn + 1)) {
                                        last_sn += 1;
                                        emit_signal(&next_signal);
                                    }
                                    if !buffered.is_empty() {
                                        gap_flush.as_mut().reset(Instant::now() + SN_GAP_FLUSH_DELAY);
                                    }
                                    if let Some(state) = resume.as_mut() {
                                        state.last_sn = last_sn;
                                    }
                                } else if sn > last_sn + 1 {
                                    let was_empty = buffered.is_empty();
                                    buffered.insert(sn, signal);
                                    if was_empty {
                                        gap_flush.as_mut().reset(Instant::now() + SN_GAP_FLUSH_DELAY);
                                    }
                                    while buffered.len() > MAX_BUFFERED_EVENTS {
                                        if let Some((oldest_sn, oldest)) = buffered.pop_first() {
                                            last_sn = last_sn.max(oldest_sn);
                                            emit_signal(&oldest);
                                        }
                                    }
                                    if let Some(state) = resume.as_mut() {
                                        state.last_sn = last_sn;
                                    }
                                }
                            } else {
                                emit_signal(&signal);
                            }
                        }
                        Some(3) => awaiting_pong = false,
                        Some(5) => {
                            // 服务端要求 RECONNECT，清空会话从头建连。
                            *resume = None;
                            ws::close_timed(socket).await;
                            return Ok(());
                        }
                        _ => {}
                    }
                }
                Some(Ok(Message::Ping(_))) => ws::flush_timed(socket)
                    .await
                    .map_err(|_| "KOOK Gateway 心跳发送失败")?,
                Some(Ok(Message::Close(_))) | None => return Ok(()),
                Some(Err(_)) => return Err("KOOK Gateway 连接中断".into()),
                _ => {}
            }
        }
    }
}

fn kmarkdown_text(
    content: &str,
    extra: &Value,
    bot_id: &str,
    wait_on_bare: bool,
) -> (String, bool, bool) {
    static TAG: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"\(met\)([A-Za-z0-9_-]+)\(met\)").unwrap());
    let names: HashMap<_, _> = extra["kmarkdown"]["mention_part"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|user| {
            let id = user["id"].as_str()?;
            let name = user["username"]
                .as_str()
                .filter(|name| !name.is_empty())
                .unwrap_or(id);
            Some((id, format!("@{name}")))
        })
        .collect();
    let mut broadcast = false;
    let tags = TAG.captures_iter(content).filter_map(|caps| {
        let tag = caps.get(0)?;
        let id = caps.get(1)?.as_str();
        broadcast |= matches!(id, "all" | "here");
        let label = match id {
            "all" => Some("@全体成员"),
            "here" => Some("@在线成员"),
            _ if id == bot_id => None,
            _ => Some(names.get(id).map(String::as_str).unwrap_or(tag.as_str())),
        };
        Some((tag.start(), tag.end(), label))
    });
    let (text, mentioned) = super::clean_mentions(content, tags, wait_on_bare);
    (text, mentioned, broadcast)
}

fn kook_attachment(
    kind: &str,
    url: Option<reqwest::Url>,
    name: Option<&str>,
    mime: Option<&str>,
) -> Option<ImPendingAttachment> {
    let (default_mime, default_name) = match kind {
        "image" => ("image/jpeg", "kook-image.jpg"),
        "video" => ("video/mp4", "kook-video.mp4"),
        "file" => ("application/octet-stream", "kook-attachment"),
        "audio" => ("audio/mpeg", "kook-audio.mp3"),
        _ => return None,
    };
    Some(ImPendingAttachment {
        file_name: name
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(default_name)
            .into(),
        mime_type: Some(
            mime.filter(|s| !s.trim().is_empty())
                .unwrap_or(default_mime)
                .into(),
        ),
        url_or_key: url.map(String::from).unwrap_or_default(),
        aes_key: None,
        kind: kind.into(),
        extra: Value::Null,
    })
}

fn card_content(
    event: &Value,
    bot_id: &str,
    wait_on_bare: bool,
    attachments: &mut Vec<ImPendingAttachment>,
) -> Option<(String, bool, bool)> {
    let cards: Value = serde_json::from_str(event["content"].as_str()?).ok()?;
    let extra = &event["extra"];
    let mut lines = Vec::new();
    let mut mentioned = false;
    let mut broadcast = false;
    for module in cards
        .as_array()?
        .iter()
        .filter_map(|card| card["modules"].as_array())
        .flatten()
    {
        let elements: &[Value] = match module["type"].as_str() {
            Some("header" | "section") => std::slice::from_ref(&module["text"]),
            Some("container" | "image-group" | "context") => module["elements"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or_default(),
            Some("file" | "audio" | "video") => std::slice::from_ref(module),
            Some("voice") => {
                let Some(id) = module["media_id"].as_u64() else {
                    continue;
                };
                let mut request = match event["channel_type"].as_str() {
                    Some("PERSON") => json!({"scene":"private", "chat_code":extra["code"]}),
                    Some("GROUP") => json!({"scene":"channel", "channel_id":event["target_id"]}),
                    _ => continue,
                };
                request["msg_id"] = event["msg_id"].clone();
                request["media_id"] = json!(id);
                attachments.push(ImPendingAttachment {
                    file_name: format!("kook-voice-{id}.mp3"),
                    mime_type: Some("audio/mpeg".into()),
                    url_or_key: id.to_string(),
                    aes_key: None,
                    kind: "voice".into(),
                    extra: request,
                });
                continue;
            }
            _ => continue,
        };
        for item in elements {
            let Some(kind) = item["type"].as_str() else {
                continue;
            };
            if matches!(kind, "kmarkdown" | "plain-text") {
                let Some(text) = item["content"].as_str() else {
                    continue;
                };
                let text = if kind == "kmarkdown" {
                    let (text, tagged, all) = kmarkdown_text(text, extra, bot_id, wait_on_bare);
                    mentioned |= tagged;
                    broadcast |= all;
                    text
                } else {
                    text.trim().to_owned()
                };
                if !text.is_empty() {
                    lines.push(text);
                }
            } else if let Some(url) = item["src"].as_str().and_then(kook_asset_url) {
                attachments.extend(kook_attachment(
                    kind,
                    Some(url),
                    item["title"].as_str(),
                    None,
                ));
            }
        }
    }
    Some((lines.join("\n"), mentioned, broadcast))
}

fn kook_media_kind(kind: u64) -> Option<&'static str> {
    match kind {
        2 => Some("image"),
        3 => Some("video"),
        4 => Some("file"),
        8 => Some("audio"),
        _ => None,
    }
}

fn inbound(signal: &Value, channel_id: &str, bot_id: &str) -> Option<ImInboundMessage> {
    if signal["s"].as_u64()? != 0 {
        return None;
    }
    let event = &signal["d"];
    let sender = event["author_id"].as_str()?;
    let extra = &event["extra"];
    let author = &extra["author"];
    if sender == bot_id || author["bot"].as_bool() == Some(true) {
        return None;
    }
    let is_group = match event["channel_type"].as_str()? {
        "GROUP" => true,
        "PERSON" => false,
        _ => return None,
    };
    let chat_id = if is_group {
        event["target_id"].as_str()?
    } else {
        sender
    };
    let content = event["content"].as_str().unwrap_or_default();
    let kind = event["type"].as_u64()?;
    let mut pending_attachments = Vec::new();
    if let Some(kind) = kook_media_kind(kind) {
        let file = &extra["attachments"];
        let url = file["url"]
            .as_str()
            .and_then(kook_asset_url)
            .or_else(|| kook_asset_url(content));
        pending_attachments.extend(kook_attachment(
            kind,
            url,
            file["name"].as_str(),
            file["file_type"].as_str(),
        ));
    } else if !matches!(kind, 1 | 9 | 10) {
        return None;
    }
    let quote = &extra["quote"];
    let (text, tagged, broadcast) = match kind {
        9 => kmarkdown_text(content, extra, bot_id, is_group && quote.is_null()),
        10 => card_content(
            event,
            bot_id,
            is_group && quote.is_null(),
            &mut pending_attachments,
        )?,
        1 => (content.trim().to_owned(), false, false),
        _ => (String::new(), false, false),
    };
    let mut quoted_files = Vec::new();
    let quoted_text = if quote["type"] == 10 {
        card_content(quote, bot_id, false, &mut quoted_files)
            .map(|(text, _, _)| text)
            .filter(|text| !text.is_empty())
    } else if let Some(kind) = quote["type"].as_u64().and_then(kook_media_kind) {
        // A media quote contains the platform URL, not user-facing text.
        let url = quote["content"].as_str().and_then(kook_asset_url);
        quoted_files.extend(kook_attachment(kind, url, None, None));
        None
    } else {
        quote["content"].as_str().map(str::to_owned)
    };
    for file in quoted_files {
        if !pending_attachments
            .iter()
            .any(|item| item.url_or_key == file.url_or_key)
        {
            pending_attachments.push(file);
        }
    }
    let mentioned_bot = !is_group
        || quote["author"]["id"].as_str() == Some(bot_id)
        || extra["mention"]
            .as_array()
            .filter(|ids| !ids.is_empty())
            .map_or(tagged, |ids| {
                ids.iter().any(|id| id.as_str() == Some(bot_id))
            });
    let is_at_all = extra["mention_all"] == true || extra["mention_here"] == true || broadcast;
    if text.is_empty() && pending_attachments.is_empty() && !(is_group && mentioned_bot) {
        return None;
    }
    Some(ImInboundMessage {
        channel_id: channel_id.into(),
        platform: ImPlatform::Kook,
        platform_message_id: event["msg_id"].as_str()?.into(),
        chat_id: chat_id.into(),
        thread_key: format!("{}:{chat_id}", if is_group { "group" } else { "dm" }),
        thread_id: None,
        is_group,
        mentioned_bot,
        is_at_all,
        quoted_text,
        quoted_sender: quote["author"]["username"].as_str().map(str::to_owned),
        sender_id: sender.into(),
        sender_name: author["username"].as_str().map(str::to_owned),
        text,
        attachments: Vec::new(),
        pending_attachments,
        reply_token: None,
        action_payload: None,
    })
}

fn kook_asset_url(raw: &str) -> Option<reqwest::Url> {
    let url = platform_https_url(raw)?;
    let host = url.host_str()?;
    ["kookapp.cn", "kookapp.com", "kaiheila.cn"]
        .iter()
        .any(|domain| {
            host == *domain
                || host
                    .strip_suffix(domain)
                    .is_some_and(|prefix| prefix.ends_with('.'))
        })
        .then_some(url)
}

impl ImOutboundClient for Kook {
    fn platform(&self) -> ImPlatform {
        ImPlatform::Kook
    }

    fn send_text<'a>(
        &'a self,
        target: &'a ImOutboundTarget,
        text: &'a str,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            for (i, chunk) in outbound_markdown_chunks(self.platform(), text)
                .into_iter()
                .enumerate()
            {
                let quote = if i == 0 {
                    target.reply_to_message_id.as_deref()
                } else {
                    None
                };
                self.send_message(target, 9, &chunk, quote).await?;
            }
            Ok(())
        })
    }

    fn send_reaction<'a>(
        &'a self,
        target: &'a ImOutboundTarget,
        emoji: &'a str,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            if let Some(id) = target
                .reply_to_message_id
                .as_ref()
                .filter(|_| target.is_group)
            {
                let request = self
                    .request(reqwest::Method::POST, "message/add-reaction")
                    .json(&json!({"msg_id": id, "emoji": emoji}));
                let _ = Self::data(request).await;
            }
        })
    }

    fn download_pending_attachment<'a>(
        &'a self,
        pending: &'a ImPendingAttachment,
        inbox_dir: &'a Path,
    ) -> BoxFuture<'a, Result<Option<ImInboundAttachment>, String>> {
        Box::pin(async move {
            let url = if pending.kind == "voice" {
                let token = Self::data(
                    self.request(reqwest::Method::POST, "asset/voice-token")
                        .json(&pending.extra),
                )
                .await?;
                token["url"].as_str().and_then(kook_asset_url)
            } else {
                kook_asset_url(&pending.url_or_key)
            }
            .ok_or("无效的 KOOK 附件地址")?;
            #[cfg(test)]
            let url = if self.api.starts_with("http://127.0.0.1:")
                && url.host_str() == Some("mock.kookapp.cn")
            {
                reqwest::Url::parse(&format!(
                    "{}{}",
                    self.api,
                    &url[url::Position::BeforePath..]
                ))
                .unwrap()
            } else {
                url
            };
            let response = self
                .unredirected_http
                .get(url)
                .timeout(IM_MEDIA_DOWNLOAD_TIMEOUT)
                .send()
                .await
                .map_err(|err| err.without_url().to_string())?;
            if !response.status().is_success() {
                return Err(format!("KOOK 附件下载失败 ({})", response.status()));
            }
            let bytes = read_response_bytes_limited(response, IM_MAX_ATTACHMENT_BYTES).await?;
            save_pending_attachment(pending, inbox_dir, &bytes).await
        })
    }

    fn send_media_file<'a>(
        &'a self,
        target: &'a ImOutboundTarget,
        file_path: &'a Path,
        caption: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let bytes = read_local_media(file_path, IM_MAX_ATTACHMENT_BYTES).await?;
            let mime = super::media_mime(file_path, &bytes);
            let kind = match mime.as_str() {
                "video/mp4" | "video/quicktime" => 3,
                _ if mime.starts_with("image/") => 2,
                _ => 4,
            };
            let mut name = std::path::PathBuf::from(
                file_path
                    .file_name()
                    .unwrap_or_else(|| "attachment".as_ref()),
            );
            if let Some(format) = image::ImageFormat::from_mime_type(&mime) {
                if image::ImageFormat::from_path(&name).ok() != Some(format) {
                    name.set_extension(format.extensions_str()[0]);
                }
            }
            let form = reqwest::multipart::Form::new().part(
                "file",
                reqwest::multipart::Part::bytes(bytes)
                    .file_name(name.to_string_lossy().into_owned())
                    .mime_str(&mime)
                    .map_err(|_| "无效的 KOOK 附件类型")?,
            );
            let asset = Self::data(
                self.request(reqwest::Method::POST, "asset/create")
                    .timeout(IM_MEDIA_UPLOAD_TIMEOUT)
                    .multipart(form),
            )
            .await?;
            let url = asset["url"]
                .as_str()
                .and_then(kook_asset_url)
                .ok_or("KOOK 未返回有效附件地址")?;
            self.send_message(
                target,
                kind,
                url.as_str(),
                target.reply_to_message_id.as_deref(),
            )
            .await?;
            if let Some(caption) = caption.filter(|text| !text.trim().is_empty()) {
                let follow_up = ImOutboundTarget {
                    reply_to_message_id: None,
                    ..target.clone()
                };
                // The asset has already been delivered, so a caption failure must not retry it.
                let _ = self.send_text(&follow_up, caption).await;
            }
            Ok(())
        })
    }
}

pub(super) fn spawn(
    ctx: ChannelRuntimeContext,
    events: mpsc::UnboundedSender<AdapterEvent>,
    cancel: CancellationToken,
) -> Arc<dyn ImOutboundClient> {
    let host = Arc::clone(&ctx.host);
    let client = Arc::new(Kook::new(
        ctx.http,
        host.unredirected_http_client(),
        &ctx.secrets,
    ));
    let runtime = Arc::clone(&client);
    let channel_id = ctx.config.id;
    host.runtime_handle().spawn(async move {
        reconnect_websocket(&events, cancel, || {
            runtime.connect(host.as_ref(), &channel_id, &events)
        })
        .await;
    });
    client
}

pub(super) async fn test_connection(
    http: &reqwest::Client,
    secrets: &ImChannelSecrets,
) -> ImTestResult {
    Kook::new(http.clone(), http.clone(), secrets)
        .check_connection()
        .await
}

#[cfg(test)]
mod tests {
    use axum::{
        extract::{Request, State},
        routing::{get, post},
        Json, Router,
    };

    use super::*;

    #[test]
    fn gateway_normalizes_dm_mentions_quotes_and_attachments() {
        let dm = json!({"s":0,"sn":1,"d":{
            "channel_type":"PERSON","type":9,"target_id":"BOT","author_id":"U1","msg_id":"M1",
            "content":"Hi","extra":{"author":{"username":"User"},"quote":{"content":"Before","author":{"username":"Other"}}}
        }});
        let msg = inbound(&dm, "kook", "BOT").unwrap();
        assert!(!msg.is_group && msg.mentioned_bot);
        assert_eq!(msg.chat_id, "U1");
        assert_eq!(msg.text, "Hi");
        assert_eq!(msg.quoted_text.as_deref(), Some("Before"));
        assert_eq!(msg.quoted_sender.as_deref(), Some("Other"));

        let mut group = json!({"s":0,"sn":2,"d":{
            "channel_type":"GROUP","type":9,"target_id":"C1","author_id":"U1","msg_id":"M2",
            "content":"(met)BOT(met) hello","extra":{"mention":["BOT"],"mention_all":true}
        }});
        let msg = inbound(&group, "kook", "BOT").unwrap();
        assert!(msg.is_group && msg.mentioned_bot && msg.is_at_all);
        assert_eq!(msg.chat_id, "C1");
        assert_eq!(msg.text, "hello");
        group["d"]["content"] = json!("(met)BOT(met)");
        assert!(inbound(&group, "kook", "BOT").unwrap().text.is_empty());
        group["d"]["extra"]["author"]["bot"] = json!(true);
        assert!(inbound(&group, "kook", "BOT").is_none());

        let voice = json!({"s":0,"d":{
            "channel_type":"PERSON","type":8,"author_id":"U1","msg_id":"M3",
            "content":"https://img.kaiheila.cn/voice.mp3",
            "extra":{"attachments":{"url":"https://img.kookapp.cn/actual.mp3","name":"voice.mp3","file_type":"audio/mpeg"}}
        }});
        let msg = inbound(&voice, "kook", "BOT").unwrap();
        assert!(msg.text.is_empty());
        assert_eq!(
            msg.pending_attachments[0].url_or_key,
            "https://img.kookapp.cn/actual.mp3"
        );
        assert_eq!(
            msg.pending_attachments[0].mime_type.as_deref(),
            Some("audio/mpeg")
        );
    }

    #[test]
    fn kook_native_cards_preserve_mentions_text_and_deferred_media() {
        let cards = json!([{"type":"card","modules":[
            {"type":"header","text":{"type":"plain-text","content":"回顾"}},
            {"type":"section","text":{"type":"kmarkdown","content":"(met)42(met) 请总结"}},
            {"type":"file","title":"报告.pdf","src":"https://img.kookapp.cn/report"},
            {"type":"image-group","elements":[
                {"type":"image","src":"https://img.kaiheila.cn/graph"},
                {"type":"image","src":"https://untrusted.invalid/picture"}
            ]},
            {"type":"audio","title":"录音.mp3","src":"https://img.kookapp.cn/voice"}
        ]}]);
        let frame = json!({"s":0,"d":{
            "channel_type":"GROUP","type":10,"author_id":"11","target_id":"room","msg_id":"id",
            "content":cards.to_string()
        }});
        let msg = inbound(&frame, "channel", "42").unwrap();
        assert!(msg.mentioned_bot);
        assert_eq!(msg.text, "回顾\n请总结");
        assert!(msg.attachments.is_empty());
        let [file, image, voice] = msg.pending_attachments.as_slice() else {
            panic!("expected one of each approved card attachment");
        };
        assert_eq!(file.file_name, "报告.pdf");
        assert_eq!(image.kind, "image");
        assert_eq!(voice.kind, "audio");
    }

    #[test]
    fn kook_media_quoted_cards_attach_files_without_waking_on_quoted_mentions() {
        let card = json!([{"type":"card","modules":[
            {"type":"section","text":{"type":"kmarkdown","content":"(met)42(met) 旧消息"}},
            {"type":"file","title":"说明.pdf","src":"https://img.kookapp.cn/doc?key=private"}
        ]}]);
        let frame = json!({"s":0,"d":{
            "channel_type":"GROUP","type":1,"author_id":"11","target_id":"room","msg_id":"new",
            "content":"请参考","extra":{"quote":{"type":10,"author":{"id":"33"},"content":card.to_string()}}
        }});
        let msg = inbound(&frame, "channel", "42").unwrap();
        assert!(!msg.mentioned_bot);
        assert_eq!(msg.quoted_text.as_deref(), Some("旧消息"));
        assert_eq!(msg.pending_attachments[0].file_name, "说明.pdf");
    }

    #[test]
    fn kook_card_broadcasts_only_count_in_kmarkdown_elements() {
        for (kind, tag, expected) in [
            ("kmarkdown", "all", true),
            ("kmarkdown", "here", true),
            ("plain-text", "all", false),
        ] {
            let cards = json!([{"type":"card","modules":[
                {"type":"header","text":{"type":"plain-text","content":"通知"}},
                {"type":"section","text":{"type":kind,"content":format!("(met){tag}(met) 开会")}},
                {"type":"section","text":{"type":"kmarkdown","content":"请准时参加"}}
            ]}]);
            let frame = json!({"s":0,"d":{
                "channel_type":"GROUP","type":10,"author_id":"11","target_id":"room","msg_id":"id",
                "content":cards.to_string()
            }});
            let msg = inbound(&frame, "channel", "42").unwrap();
            assert_eq!(msg.is_at_all, expected);
            assert!(!msg.mentioned_bot);
        }
    }

    #[tokio::test]
    async fn kook_voice_card_resolves_the_scoped_url_only_on_download() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let api = super::super::mock_http(Router::new().route(
            "/asset/voice-token",
            post(move |Json(body): Json<Value>| {
                tx.send(body).unwrap();
                async { Json(json!({"code":0,"data":{"url":"http://localhost/forbidden"}})) }
            }),
        ))
        .await;
        let mut client = Kook::new(
            reqwest::Client::builder().no_proxy().build().unwrap(),
            super::super::test_unredirected_http(),
            &ImChannelSecrets::default(),
        );
        client.api = api.as_str().trim_end_matches('/').into();
        let cards = json!([{"type":"card","modules":[{"type":"voice","media_id":17}]}]);
        let dir = tempfile::tempdir().unwrap();
        for (kind, expected) in [
            (
                "PERSON",
                json!({"scene":"private","msg_id":"m","media_id":17,"chat_code":"chat"}),
            ),
            (
                "GROUP",
                json!({"scene":"channel","msg_id":"m","media_id":17,"channel_id":"room"}),
            ),
        ] {
            let frame = json!({"s":0,"d":{"type":10,"author_id":"11","msg_id":"m",
                "channel_type":kind,"target_id":"room","extra":{"code":"chat"},"content":cards.to_string()}});
            let msg = inbound(&frame, "channel", "42").unwrap();
            assert!(rx.try_recv().is_err());
            let pending = &msg.pending_attachments[0];
            assert!(client
                .download_pending_attachment(pending, dir.path())
                .await
                .is_err());
            assert_eq!(rx.try_recv().unwrap(), expected);
        }
    }

    #[test]
    fn kook_kmarkdown_and_direct_replies_wake_even_without_a_mention_list() {
        let mut frame = json!({"s":0, "d":{
            "channel_type":"GROUP", "type":9, "author_id":"11", "target_id":"room", "msg_id":"id",
            "content":"(met)99(met) (met)42(met) 你好",
            "extra":{"kmarkdown":{"mention_part":[{"id":"99","username":"小张"},{"id":"42","username":"Bot"}]}}
        }});
        let msg = inbound(&frame, "channel", "42").unwrap();
        assert!(msg.mentioned_bot);
        assert_eq!(msg.text, "@小张 你好");
        frame["d"]["content"] = json!("(met)99(met) (met)42(met)");
        assert!(inbound(&frame, "channel", "42").unwrap().text.is_empty());
        frame["d"]["extra"] = json!({});
        frame["d"]["content"] = json!("(met)42(met)");
        assert!(inbound(&frame, "channel", "42").unwrap().text.is_empty());
        frame["d"]["type"] = json!(1);
        let plain = inbound(&frame, "channel", "42").unwrap();
        assert!(!plain.mentioned_bot);
        assert_eq!(plain.text, "(met)42(met)");
        frame["d"]["type"] = json!(9);
        frame["d"]["content"] = json!("(met)all(met) (met)420(met) 继续");
        let broadcast = inbound(&frame, "channel", "42").unwrap();
        assert!(broadcast.is_at_all && !broadcast.mentioned_bot);
        frame["d"]["content"] = json!("继续");
        frame["d"]["extra"]["quote"] = json!({"content":"之前","author":{"id":"42"}});
        let reply = inbound(&frame, "channel", "42").unwrap();
        assert!(reply.mentioned_bot);
        frame["d"]["extra"]["quote"]["author"]["id"] = json!("43");
        assert!(!inbound(&frame, "channel", "42").unwrap().mentioned_bot);
    }

    #[tokio::test(start_paused = true)]
    async fn gateway_heartbeats_report_sequence_and_reconnect_after_pong_timeout_or_signal() {
        use futures::SinkExt;
        use tokio_tungstenite::tungstenite::protocol::Role;

        for server_requests_reconnect in [false, true] {
            let (client, server) = tokio::io::duplex(4096);
            let mut server = WebSocketStream::from_raw_socket(server, Role::Server, None).await;
            let (send, mut events) = mpsc::unbounded_channel();
            let task = tokio::spawn(async move {
                let mut client = WebSocketStream::from_raw_socket(client, Role::Client, None).await;
                let identity = Identity {
                    id: "BOT".into(),
                    username: "KOOK Bot".into(),
                };
                run_gateway(&mut client, "kook", &identity, &send).await
            });
            tokio::time::timeout(Duration::from_secs(90), async {
                server.send(Message::text(r#"{"s":1,"d":{"code":0}}"#)).await.unwrap();
                assert!(matches!(events.recv().await, Some(AdapterEvent::Status {
                    status: super::super::super::types::ImChannelStatus::Connected, ..
                })));
                server.send(Message::text(r#"{"s":0,"sn":17,"d":{"channel_type":"PERSON","type":1,"author_id":"U1","msg_id":"M1","content":"hello"}}"#))
                    .await.unwrap();
                assert!(matches!(events.recv().await, Some(AdapterEvent::Inbound(msg)) if msg.text == "hello"));
                let ping = server.next().await.unwrap().unwrap().into_text().unwrap();
                assert_eq!(serde_json::from_str::<Value>(&ping).unwrap(), json!({"s":2,"sn":17}));
                if server_requests_reconnect {
                    server.send(Message::text(r#"{"s":3}"#)).await.unwrap();
                    let ping = server.next().await.unwrap().unwrap().into_text().unwrap();
                    assert_eq!(serde_json::from_str::<Value>(&ping).unwrap(), json!({"s":2,"sn":17}));
                    server.send(Message::text(r#"{"s":5}"#)).await.unwrap();
                    assert!(matches!(server.next().await, Some(Ok(Message::Close(_)))));
                    task.await.unwrap().unwrap();
                } else {
                    assert_eq!(task.await.unwrap().unwrap_err(), "KOOK Gateway 心跳超时");
                }
            }).await.unwrap();
        }
    }

    #[tokio::test]
    async fn kook_buffers_out_of_order_sn_and_builds_resume_url() {
        use futures::SinkExt;
        use tokio_tungstenite::tungstenite::protocol::Role;

        let resume_url = build_kook_ws_url(
            "wss://gateway.kookapp.cn/gateway?compress=0",
            Some(&KookResume {
                session_id: "sess-abc".into(),
                last_sn: 12,
            }),
        )
        .unwrap();
        assert!(resume_url.contains("resume=1"));
        assert!(resume_url.contains("sn=12"));
        assert!(resume_url.contains("session_id=sess-abc"));

        let (client, server) = tokio::io::duplex(4096);
        let mut server = WebSocketStream::from_raw_socket(server, Role::Server, None).await;
        let (send, mut events) = mpsc::unbounded_channel();
        let mut resume = None;
        let task = tokio::spawn(async move {
            let mut client = WebSocketStream::from_raw_socket(client, Role::Client, None).await;
            let identity = Identity {
                id: "BOT".into(),
                username: "KOOK Bot".into(),
            };
            let res =
                run_gateway_with_resume(&mut client, "kook", &identity, &send, &mut resume).await;
            (res, resume)
        });
        server
            .send(Message::text(
                r#"{"s":1,"d":{"code":0,"session_id":"sid-1"}}"#,
            ))
            .await
            .unwrap();
        let _ = events.recv().await;
        // Deliver sn 10, then out-of-order sn 12, then sn 11: must emit in order 10, 11, 12.
        for (sn, text) in [(10, "first"), (12, "third"), (11, "second")] {
            server
                .send(Message::text(
                    json!({"s":0,"sn":sn,"d":{"channel_type":"PERSON","type":1,"author_id":"U1","msg_id":format!("M{sn}"),"content":text}}).to_string(),
                ))
                .await
                .unwrap();
        }
        let mut received = Vec::new();
        for _ in 0..3 {
            if let Some(AdapterEvent::Inbound(msg)) = events.recv().await {
                received.push(msg.text);
            }
        }
        assert_eq!(received, ["first", "second", "third"]);
        server.close(None).await.unwrap();
        let (res, saved) = task.await.unwrap();
        res.unwrap();
        let saved = saved.unwrap();
        assert_eq!(saved.session_id, "sid-1");
        assert_eq!(saved.last_sn, 12);
    }

    #[tokio::test]
    async fn kook_media_gets_current_file_and_quoted_image_without_exposing_urls() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("input.png");
        image::RgbImage::from_pixel(2, 2, image::Rgb([4, 5, 6]))
            .save(&source)
            .unwrap();
        let image = std::fs::read(source).unwrap();
        let photo = image.clone();
        let api = super::super::mock_http(
            Router::new()
                .route(
                    "/photo",
                    get(move |request: Request| async move {
                        assert!(request.headers().get("authorization").is_none());
                        assert_eq!(request.uri().query(), Some("token=private"));
                        photo
                    }),
                )
                .route("/document", get(|| async { b"%PDF-1.4 report".as_slice() }))
                .route(
                    "/expired",
                    get(|| async { axum::response::Html("<html>Expired</html>") }),
                )
                .route(
                    "/redirect",
                    get(|| async { axum::response::Redirect::temporary("/document") }),
                ),
        )
        .await;
        let mut client = Kook::new(
            reqwest::Client::builder().no_proxy().build().unwrap(),
            super::super::test_unredirected_http(),
            &ImChannelSecrets::default(),
        );
        client.api = api.as_str().trim_end_matches('/').into();
        let frame = json!({"s":0,"d":{
            "channel_type":"GROUP","type":4,"author_id":"U1","msg_id":"M2","target_id":"room",
            "extra":{
                "attachments":{"type":"file","name":"说明.pdf","url":"https://mock.kookapp.cn/document","file_type":"application/pdf"},
                "quote":{"type":2,"author":{"id":"BOT"},"content":"https://mock.kookapp.cn/photo?token=private"}
            }
        }});
        let msg = inbound(&frame, "im", "BOT").unwrap();
        assert!(msg.mentioned_bot && msg.quoted_text.is_none());
        let [file, picture] = msg.pending_attachments.as_slice() else {
            panic!("missing file or quoted image")
        };
        for (pending, expected, mime) in [
            (file, b"%PDF-1.4 report".as_slice(), "application/pdf"),
            (picture, image.as_slice(), "image/png"),
        ] {
            let saved = client
                .download_pending_attachment(pending, dir.path())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(saved.mime_type.as_deref(), Some(mime));
            assert_eq!(std::fs::read(&saved.local_path).unwrap(), expected);
            if pending.kind == "image" {
                assert!(saved.file_name.ends_with(".png"));
            } else {
                assert_eq!(saved.file_name, "说明.pdf");
            }
        }
        for url in [
            "",
            "https://mock.kookapp.cn/expired",
            "https://mock.kookapp.cn/redirect",
            "https://untrusted.invalid/photo",
        ] {
            let frame = json!({"s":0,"d":{"channel_type":"PERSON","type":2,"author_id":"person","msg_id":"id","content":url}});
            let msg = inbound(&frame, "im", "BOT").unwrap();
            assert!(client
                .download_pending_attachment(&msg.pending_attachments[0], dir.path())
                .await
                .is_err());
        }
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 3);
    }

    #[tokio::test]
    async fn kook_media_needs_a_valid_asset_url_and_message_receipt() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("报告.pdf");
        std::fs::write(&path, b"%PDF-1.4").unwrap();
        let target = ImOutboundTarget {
            chat_id: "room".into(),
            is_group: true,
            thread_id: None,
            reply_to_message_id: Some("origin".into()),
            reply_token: None,
        };
        for (url, posts) in [("", 0), ("https://img.kookapp.cn/document", 1)] {
            let (sent, mut requests) = mpsc::unbounded_channel();
            let api = super::super::mock_http(
                Router::new()
                    .route(
                        "/asset/create",
                        post(move || async move { Json(json!({"code":0,"data":{"url":url}})) }),
                    )
                    .route(
                        "/message/create",
                        post(move |Json(body): Json<Value>| {
                            sent.send(body).unwrap();
                            async { Json(json!({"code":0,"data":{}})) }
                        }),
                    ),
            )
            .await;
            let mut client = Kook::new(
                reqwest::Client::builder().no_proxy().build().unwrap(),
                super::super::test_unredirected_http(),
                &ImChannelSecrets::default(),
            );
            client.api = api.as_str().trim_end_matches('/').into();
            assert!(client.send_media_file(&target, &path, None).await.is_err());
            assert_eq!(requests.len(), posts);
            if posts == 1 {
                assert_eq!(
                    requests.try_recv().unwrap(),
                    json!({
                        "type":4,"target_id":"room","quote":"origin","content":url
                    })
                );
            }
        }
    }

    #[tokio::test]
    async fn web_api_flattens_tables_and_uses_group_and_dm_routes() {
        type Record = (String, String, Value);
        async fn handle(
            State(records): State<mpsc::UnboundedSender<Record>>,
            request: Request,
        ) -> Json<Value> {
            let path = request.uri().path().to_owned();
            let auth = request.headers()["authorization"]
                .to_str()
                .unwrap()
                .to_owned();
            let payload = if request.method() == "POST" {
                let bytes = axum::body::to_bytes(request.into_body(), 32 * 1024)
                    .await
                    .unwrap();
                if path == "/asset/create" {
                    let body = bytes
                        .windows(4)
                        .position(|part| part == b"\r\n\r\n")
                        .unwrap()
                        + 4;
                    let end = bytes
                        .windows(4)
                        .rposition(|part| part == b"\r\n--")
                        .unwrap();
                    json!({"headers":String::from_utf8_lossy(&bytes[..body]),"bytes":&bytes[body..end]})
                } else {
                    serde_json::from_slice(&bytes).unwrap()
                }
            } else {
                Value::Null
            };
            let result = match path.as_str() {
                "/user/me" if auth == "Bot good" => {
                    json!({"code":0,"data":{"id":"BOT","username":"KOOK Bot"}})
                }
                "/user/me" => json!({"code":40100}),
                "/asset/create" => json!({"code":0,"data":{"url":"https://img.kookapp.cn/data"}}),
                _ => json!({"code":0,"data":{"msg_id":"posted"}}),
            };
            records.send((path, auth, payload)).unwrap();
            Json(result)
        }

        let (record, mut requests) = mpsc::unbounded_channel();
        let api = super::super::mock_http(
            Router::new()
                .route("/user/me", get(handle))
                .route("/asset/create", post(handle))
                .route("/message/create", post(handle))
                .route("/direct-message/create", post(handle))
                .route("/message/add-reaction", post(handle))
                .with_state(record),
        )
        .await;
        let mut client = Kook::new(
            reqwest::Client::builder().no_proxy().build().unwrap(),
            super::super::test_unredirected_http(),
            &ImChannelSecrets {
                bot_token: Some("good".into()),
                ..Default::default()
            },
        );
        client.api = api.as_str().trim_end_matches('/').into();
        let result = client.check_connection().await;
        assert!(result.ok);
        assert_eq!(result.bot_username.as_deref(), Some("KOOK Bot"));

        let group = ImOutboundTarget {
            chat_id: "C1".into(),
            thread_id: None,
            is_group: true,
            reply_to_message_id: Some("M1".into()),
            reply_token: None,
        };
        let dm = ImOutboundTarget {
            chat_id: "U1".into(),
            is_group: false,
            ..group.clone()
        };
        client
            .send_text(&group, "| Name | Color |\n| --- | --- |\n| Cat | White |")
            .await
            .unwrap();
        client.send_text(&dm, &"界".repeat(3801)).await.unwrap();
        client.send_reaction(&group, "👀").await;
        client.send_reaction(&dm, "👀").await;
        let dir = tempfile::tempdir().unwrap();
        let photo = dir.path().join("photo.bin");
        image::RgbImage::from_pixel(2, 2, image::Rgb([1, 2, 3]))
            .save_with_format(&photo, image::ImageFormat::Png)
            .unwrap();
        client.send_media_file(&group, &photo, None).await.unwrap();
        for name in ["archive.zip", "clip.mp4"] {
            let file = dir.path().join(name);
            tokio::fs::write(&file, b"content").await.unwrap();
            client.send_media_file(&dm, &file, None).await.unwrap();
        }
        client.bot_token = "bad".into();
        let result = client.check_connection().await;
        assert!(!result.ok);
        assert!(result.message.contains("40100"));

        let mut next = |path: &str, auth: &str| {
            let (actual_path, actual_auth, body) = requests.try_recv().unwrap();
            assert_eq!(actual_path, path);
            assert_eq!(actual_auth, auth);
            body
        };
        next("/user/me", "Bot good");
        let table = next("/message/create", "Bot good");
        assert_eq!(table["type"], 9);
        assert_eq!(table["target_id"], "C1");
        assert_eq!(table["quote"], "M1");
        let table = table["content"].as_str().unwrap();
        assert!(table.contains("Cat") && table.contains("White") && !table.contains('|'));
        assert_eq!(
            next("/direct-message/create", "Bot good"),
            json!({
                "type":9,"target_id":"U1","content":"界".repeat(3800),"quote":"M1"
            })
        );
        assert_eq!(
            next("/direct-message/create", "Bot good"),
            json!({"type":9,"target_id":"U1","content":"界"})
        );
        assert_eq!(
            next("/message/add-reaction", "Bot good"),
            json!({"msg_id":"M1","emoji":"👀"})
        );
        for (name, mime, kind, endpoint, recipient) in [
            ("photo.png", "image/png", 2, "/message/create", "C1"),
            (
                "archive.zip",
                "application/zip",
                4,
                "/direct-message/create",
                "U1",
            ),
            ("clip.mp4", "video/mp4", 3, "/direct-message/create", "U1"),
        ] {
            let form = next("/asset/create", "Bot good");
            let headers = form["headers"].as_str().unwrap();
            assert!(headers.contains(&format!("name=\"file\"; filename=\"{name}\"")));
            assert!(headers.contains(mime));
            let original = if kind == 2 {
                photo.clone()
            } else {
                dir.path().join(name)
            };
            assert_eq!(form["bytes"], json!(std::fs::read(original).unwrap()));
            assert_eq!(
                next(endpoint, "Bot good"),
                json!({
                    "type":kind,"target_id":recipient,"content":"https://img.kookapp.cn/data","quote":"M1"
                })
            );
        }
        next("/user/me", "Bot bad");
        assert!(requests.try_recv().is_err());
    }
}
