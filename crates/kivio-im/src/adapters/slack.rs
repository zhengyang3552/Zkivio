use std::collections::VecDeque;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use serde_json::{json, Value};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::mpsc;
use tokio::time::{Instant, MissedTickBehavior};
use tokio_tungstenite::{tungstenite::Message, WebSocketStream};
use tokio_util::sync::CancellationToken;

use super::super::{
    format::outbound_markdown_chunks,
    types::{
        ImApprovalAction, ImChannelSecrets, ImInboundAttachment, ImInboundMessage,
        ImOutboundTarget, ImPendingAttachment, ImPlatform, ImTestResult,
    },
};
use super::{
    connection_test_result, emit_connected, fatal_channel_error, platform_https_url,
    read_local_media, read_response_bytes_limited, reconnect_websocket, save_pending_attachment,
    send_with_rate_limit_retry, ws, AdapterEvent, BoxFuture, ChannelRuntimeContext,
    ImOutboundClient, StreamHandle, IM_MAX_ATTACHMENT_BYTES, IM_MEDIA_DOWNLOAD_TIMEOUT,
    IM_MEDIA_UPLOAD_TIMEOUT,
};
use crate::host::ImBotHost;

const API: &str = "https://slack.com/api";
const MAX_UPLOAD_BYTES: usize = 10 * 1024 * 1024;
const APPROVAL_ACTION_PREFIX: &str = "kivio_approval_";
const SOCKET_PING_INTERVAL: Duration = Duration::from_secs(30);
const SOCKET_LIVENESS_TIMEOUT: Duration = Duration::from_secs(90);
const MAX_FILE_REDIRECTS: usize = 3;
const SEEN_WITHOUT_FILES_CAP: usize = 64;

struct Slack {
    http: reqwest::Client,
    unredirected_http: reqwest::Client,
    api: String,
    bot_token: String,
    app_token: String,
}

struct Identity<'a> {
    user_id: &'a str,
    bot_id: Option<&'a str>,
    username: &'a str,
}

impl Slack {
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
                .into(),
            app_token: secrets
                .app_token
                .as_deref()
                .unwrap_or_default()
                .trim()
                .into(),
        }
    }

    async fn api(&self, method: &str, token: &str, body: Value) -> Result<Value, String> {
        let endpoint = format!("{}/{method}", self.api);
        let request = match method {
            "files.info" => {
                let mut url = reqwest::Url::parse(&endpoint).map_err(|_| "Slack API 地址无效")?;
                let id = body["file"].as_str().ok_or("缺少 Slack 附件 ID")?;
                url.query_pairs_mut().append_pair("file", id);
                self.http.get(url)
            }
            // Only the upload ticket needs form fields. Completion accepts JSON.
            "files.getUploadURLExternal" => self.http.post(endpoint).form(&body),
            _ => self.http.post(endpoint).json(&body),
        };
        let response =
            send_with_rate_limit_retry(request.bearer_auth(token).timeout(Duration::from_secs(20)))
                .await
                .and_then(reqwest::Response::error_for_status)
                .map_err(|err| format!("Slack {method}: {}", err.without_url()))?;
        let data: Value = response.json().await.map_err(|err| {
            if method == "files.completeUploadExternal" {
                super::uncertain_delivery("Slack 附件回执无效")
            } else {
                format!("Slack {method}: {}", err.without_url())
            }
        })?;
        if method == "files.completeUploadExternal" && !data["ok"].is_boolean() {
            return Err(super::uncertain_delivery("Slack 附件回执缺少 ok"));
        }
        if data["ok"].as_bool() != Some(true) {
            let error = data["error"]
                .as_str()
                .filter(|code| {
                    !code.is_empty() && code.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
                })
                .unwrap_or("invalid_response");
            return Err(format!("Slack {method}: {error}"));
        }
        Ok(data)
    }

    async fn auth(&self) -> Result<Value, String> {
        self.api("auth.test", &self.bot_token, json!({})).await
    }

    async fn socket_url(&self) -> Result<String, String> {
        let data = self
            .api("apps.connections.open", &self.app_token, json!({}))
            .await?;
        let url = data["url"]
            .as_str()
            .filter(|raw| {
                reqwest::Url::parse(raw).is_ok_and(|url| {
                    url.scheme() == "wss"
                        && url.host_str().is_some()
                        && url.username().is_empty()
                        && url.password().is_none()
                })
            })
            .ok_or("Slack 未返回有效的 Socket Mode 地址")?;
        Ok(url.to_owned())
    }

    async fn check_connection(&self) -> Result<String, String> {
        let auth = self.auth().await?;
        let identity = identity(&auth)?;
        self.socket_url().await?;
        Ok(identity.username.to_owned())
    }

    async fn connect(
        &self,
        host: &dyn ImBotHost,
        channel_id: &str,
        events: &mpsc::UnboundedSender<AdapterEvent>,
    ) -> Result<(), String> {
        let auth = self.auth().await.map_err(classify_slack_connect_error)?;
        let identity = identity(&auth)?;
        let url = self
            .socket_url()
            .await
            .map_err(classify_slack_connect_error)?;
        let mut socket = ws::connect_wss(host, &url).await?;
        run_socket(&mut socket, channel_id, &identity, events).await
    }

    async fn post_message(
        &self,
        target: &ImOutboundTarget,
        mut body: Value,
    ) -> Result<Value, String> {
        body["channel"] = json!(target.chat_id);
        if let Some(thread_ts) = &target.thread_id {
            body["thread_ts"] = json!(thread_ts);
        }
        self.api("chat.postMessage", &self.bot_token, body).await
    }

    async fn publish_upload(
        &self,
        target: &ImOutboundTarget,
        url: reqwest::Url,
        id: &str,
        name: &str,
        bytes: Vec<u8>,
        caption: Option<&str>,
    ) -> Result<(), String> {
        // The signed upload URL receives only the file. The Web API authenticates the share.
        let response = self
            .unredirected_http
            .post(url)
            .header(reqwest::header::CONTENT_TYPE, "application/octet-stream")
            .timeout(IM_MEDIA_UPLOAD_TIMEOUT)
            .body(bytes)
            .send()
            .await
            .map_err(|err| err.without_url().to_string())?;
        if !response.status().is_success() {
            return Err(format!("Slack 附件上传失败 ({})", response.status()));
        }
        let mut body = json!({"files":[{"id":id,"title":name}], "channel_id":target.chat_id});
        if let Some(thread_ts) = &target.thread_id {
            body["thread_ts"] = json!(thread_ts);
        }
        if let Some(caption) = caption.filter(|caption| !caption.trim().is_empty()) {
            body["initial_comment"] = json!(caption);
        }
        let shared = self
            .api("files.completeUploadExternal", &self.bot_token, body)
            .await?;
        if !shared["files"]
            .as_array()
            .is_some_and(|files| files.iter().any(|file| file["id"] == id))
        {
            return Err(super::uncertain_delivery("Slack 未确认附件已发送"));
        }
        Ok(())
    }

    async fn download_private_file(
        &self,
        mut url: reqwest::Url,
        pending: &ImPendingAttachment,
        inbox_dir: &Path,
    ) -> Result<Option<ImInboundAttachment>, String> {
        let mut redirects = 0usize;
        let response = loop {
            let response = send_with_rate_limit_retry(
                self.unredirected_http
                    .get(url.clone())
                    .bearer_auth(&self.bot_token)
                    .timeout(IM_MEDIA_DOWNLOAD_TIMEOUT),
            )
            .await
            .map_err(|err| err.without_url().to_string())?;
            if response.status().is_redirection() && redirects < MAX_FILE_REDIRECTS {
                let Some(location) = response
                    .headers()
                    .get(reqwest::header::LOCATION)
                    .and_then(|value| value.to_str().ok())
                else {
                    return Err(format!("Slack 附件下载失败 ({})", response.status()));
                };
                let Some(next) = slack_redirect_url(&url, location) else {
                    return Err("Slack 附件跳转至不受信任的地址".into());
                };
                url = next;
                redirects += 1;
                continue;
            }
            break response;
        };
        if !response.status().is_success() {
            return Err(format!("Slack 附件下载失败 ({})", response.status()));
        }
        let bytes = read_response_bytes_limited(response, IM_MAX_ATTACHMENT_BYTES).await?;
        save_pending_attachment(pending, inbox_dir, &bytes).await
    }

    async fn edit(
        &self,
        target: &ImOutboundTarget,
        handle: &StreamHandle,
        text: &str,
    ) -> Result<(), String> {
        self.api(
            "chat.update",
            &self.bot_token,
            json!({
                "channel": target.chat_id, "ts": handle.platform_id, "text": text,
            }),
        )
        .await?;
        Ok(())
    }
}

fn identity(auth: &Value) -> Result<Identity<'_>, String> {
    let user_id = auth["user_id"]
        .as_str()
        .filter(|id| !id.is_empty())
        .ok_or("Slack auth.test 未返回 Bot 用户 ID")?;
    Ok(Identity {
        user_id,
        bot_id: auth["bot_id"].as_str(),
        username: auth["user"].as_str().unwrap_or(user_id),
    })
}

fn classify_slack_connect_error(err: String) -> String {
    if [
        "invalid_auth",
        "token_revoked",
        "account_inactive",
        "not_authed",
    ]
    .iter()
    .any(|code| err.ends_with(code))
    {
        fatal_channel_error(err)
    } else {
        err
    }
}

fn slack_redirect_url(current: &reqwest::Url, location: &str) -> Option<reqwest::Url> {
    let next = current.join(location).ok()?;
    let url = platform_https_url(next.as_str())?;
    let host = url.host_str()?;
    (host.ends_with(".slack.com") || host.ends_with(".slack-edge.com")).then_some(url)
}

async fn run_socket<S: AsyncRead + AsyncWrite + Unpin>(
    socket: &mut WebSocketStream<S>,
    channel_id: &str,
    identity: &Identity<'_>,
    events: &mpsc::UnboundedSender<AdapterEvent>,
) -> Result<(), String> {
    let hello_deadline = tokio::time::sleep(Duration::from_secs(15));
    tokio::pin!(hello_deadline);
    let mut ping_interval = tokio::time::interval(SOCKET_PING_INTERVAL);
    ping_interval.set_missed_tick_behavior(MissedTickBehavior::Delay);
    ping_interval.tick().await;
    let mut connected = false;
    let mut last_activity = Instant::now();
    // 避免 app_mention 先到达（无 files）导致紧随其后的 message(file_share) 因同 ts 被去重丢附件。
    let mut seen_without_files: VecDeque<String> = VecDeque::with_capacity(SEEN_WITHOUT_FILES_CAP);

    loop {
        let liveness_deadline = last_activity + SOCKET_LIVENESS_TIMEOUT;
        let frame = tokio::select! {
            _ = &mut hello_deadline, if !connected => return Err("Slack Socket Mode 握手超时".into()),
            _ = tokio::time::sleep_until(liveness_deadline), if connected => {
                ws::close_timed(socket).await;
                return Err("Slack Socket Mode 心跳超时".into());
            }
            _ = ping_interval.tick(), if connected => {
                ws::send_timed(socket, Message::Ping(Vec::new().into()))
                    .await
                    .map_err(|_| "Slack Socket Mode 心跳发送失败")?;
                continue;
            }
            frame = socket.next() => frame,
        };
        match frame {
            Some(Ok(Message::Text(text))) => {
                last_activity = Instant::now();
                let Ok(envelope) = serde_json::from_str::<Value>(&text) else {
                    continue;
                };
                if let Some(id) = envelope["envelope_id"].as_str() {
                    ws::send_timed(
                        socket,
                        Message::text(json!({"envelope_id": id}).to_string()),
                    )
                    .await
                    .map_err(|_| "Slack Socket Mode 回执发送失败")?;
                }
                match envelope["type"].as_str() {
                    Some("hello") if !connected => {
                        connected = true;
                        last_activity = Instant::now();
                        emit_connected(events, identity.username);
                    }
                    Some("disconnect") => {
                        ws::close_timed(socket).await;
                        return Ok(());
                    }
                    _ => {
                        if let Some(mut msg) = inbound(&envelope, channel_id, identity) {
                            if msg.action_payload.is_none() {
                                if msg.pending_attachments.is_empty() {
                                    if !seen_without_files.contains(&msg.platform_message_id) {
                                        if seen_without_files.len() == SEEN_WITHOUT_FILES_CAP {
                                            seen_without_files.pop_front();
                                        }
                                        seen_without_files
                                            .push_back(msg.platform_message_id.clone());
                                    }
                                } else if let Some(pos) = seen_without_files
                                    .iter()
                                    .position(|id| id == &msg.platform_message_id)
                                {
                                    seen_without_files.remove(pos);
                                    msg.platform_message_id =
                                        format!("{}:files", msg.platform_message_id);
                                    msg.text.clear();
                                }
                            }
                            let _ = events.send(AdapterEvent::Inbound(msg));
                        }
                    }
                }
            }
            // Tungstenite queues the matching pong when it reads a ping.
            Some(Ok(Message::Ping(_))) => {
                last_activity = Instant::now();
                ws::flush_timed(socket)
                    .await
                    .map_err(|_| "Slack Socket Mode 心跳发送失败")?;
            }
            Some(Ok(Message::Pong(_))) => {
                last_activity = Instant::now();
            }
            Some(Ok(Message::Close(_))) | None => return Ok(()),
            Some(Err(_)) => return Err("Slack Socket Mode 连接中断".into()),
            _ => {
                last_activity = Instant::now();
            }
        }
    }
}

#[derive(Default)]
struct SlackText {
    body: String,
    direct: bool,
    broadcast: bool,
    literal_text: bool,
}

impl SlackText {
    fn only_user_tags(&self) -> bool {
        // Rich-text literals that resemble a user tag are still text.
        static USER_TAGS: std::sync::LazyLock<regex::Regex> =
            std::sync::LazyLock::new(|| regex::Regex::new(r"^(?:<@[A-Z0-9]+>\s*)+$").unwrap());
        self.direct && !self.literal_text && USER_TAGS.is_match(self.body.trim())
    }

    fn from_event(event: &Value, bot_id: &str) -> Self {
        if let Some(raw) = event["text"].as_str().filter(|s| !s.trim().is_empty()) {
            let mention = format!("<@{bot_id}>");
            return Self {
                body: raw.replace(&mention, ""),
                direct: raw.contains(&mention),
                broadcast: ["<!channel>", "<!here>", "<!everyone>"]
                    .iter()
                    .any(|tag| raw.contains(tag)),
                literal_text: false,
            };
        }
        // Slack can deliver rich_text alone. Only actual user elements count as mentions.
        let mut result = Self::default();
        for block in event["blocks"].as_array().into_iter().flatten() {
            if block["type"] == "rich_text" {
                result.append(block, bot_id);
            }
        }
        result
    }

    fn append(&mut self, element: &Value, bot_id: &str) {
        let kind = element["type"].as_str().unwrap_or_default();
        let value = |key: &str| element[key].as_str().unwrap_or_default();
        match kind {
            "rich_text"
            | "rich_text_list"
            | "rich_text_section"
            | "rich_text_preformatted"
            | "rich_text_quote" => {
                for child in element["elements"].as_array().into_iter().flatten() {
                    self.append(child, bot_id);
                }
                if !matches!(kind, "rich_text" | "rich_text_list") {
                    self.body.push('\n');
                }
            }
            "text" => {
                let text = value("text");
                self.literal_text |= !text.trim().is_empty();
                self.body.push_str(text);
            }
            "user" if value("user_id") == bot_id => self.direct = true,
            "user" => self.body.push_str(&format!("<@{}>", value("user_id"))),
            "channel" => self.body.push_str(&format!("<#{}>", value("channel_id"))),
            "broadcast" => {
                let range = value("range");
                self.broadcast |= matches!(range, "here" | "everyone" | "channel");
                self.body.push_str(&format!("<!{range}>"));
            }
            "emoji" => self.body.push_str(&format!(":{}:", value("name"))),
            "link" if !value("text").is_empty() => {
                self.body
                    .push_str(&format!("<{}|{}>", value("url"), value("text")))
            }
            "link" => self.body.push_str(value("url")),
            _ => {}
        }
    }
}

fn inbound(
    envelope: &Value,
    channel_id: &str,
    identity: &Identity<'_>,
) -> Option<ImInboundMessage> {
    let payload = &envelope["payload"];
    let (chat_id, sender_id, ts, parent, is_group, text, mentioned_bot, is_at_all, files, action) =
        match envelope["type"].as_str()? {
            "events_api" => {
                let event = &payload["event"];
                let kind = event["type"].as_str()?;
                let sender = event["user"].as_str()?;
                if !matches!(kind, "message" | "app_mention")
                    || !event["bot_id"].is_null()
                    || (!event["subtype"].is_null()
                        && event["subtype"].as_str() != Some("file_share"))
                    || sender == identity.user_id
                    || Some(sender) == identity.bot_id
                {
                    return None;
                }
                let chat = event["channel"].as_str()?;
                let is_group = event["channel_type"]
                    .as_str()
                    .map_or(!chat.starts_with('D'), |kind| kind != "im");
                let parsed = SlackText::from_event(event, identity.user_id);
                let mentioned = !is_group || kind == "app_mention" || parsed.direct;
                let files = event["files"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(slack_attachment)
                    .collect::<Vec<_>>();
                let text = if is_group
                    && files.is_empty()
                    && event["attachments"].as_array().is_none_or(Vec::is_empty)
                    && parsed.only_user_tags()
                {
                    String::new()
                } else {
                    parsed.body.trim().to_owned()
                };
                if text.is_empty() && files.is_empty() && !(is_group && mentioned) {
                    return None;
                }
                (
                    chat,
                    sender,
                    event["ts"]
                        .as_str()
                        .or_else(|| event["client_msg_id"].as_str())?,
                    event["thread_ts"].as_str(),
                    is_group,
                    text,
                    mentioned,
                    parsed.broadcast,
                    files,
                    None,
                )
            }
            "interactive" if payload["type"].as_str() == Some("block_actions") => {
                let chat = payload["channel"]["id"]
                    .as_str()
                    .or_else(|| payload["container"]["channel_id"].as_str())?;
                let user = payload["user"]["id"].as_str()?;
                let action = payload["actions"].as_array()?.iter().find(|action| {
                    action["action_id"]
                        .as_str()
                        .is_some_and(|id| id.starts_with(APPROVAL_ACTION_PREFIX))
                })?;
                let value = action["value"].as_str()?.to_owned();
                let ts = payload["container"]["message_ts"]
                    .as_str()
                    .or_else(|| payload["message"]["ts"].as_str())?;
                let parent = payload["message"]["thread_ts"]
                    .as_str()
                    .or_else(|| payload["container"]["thread_ts"].as_str());
                (
                    chat,
                    user,
                    ts,
                    parent,
                    !chat.starts_with('D'),
                    String::new(),
                    true,
                    false,
                    Vec::new(),
                    Some(value),
                )
            }
            _ => return None,
        };
    let thread_id = parent.or(is_group.then_some(ts));
    let thread_key = match thread_id {
        Some(thread) => format!("{chat_id}:{thread}"),
        None => chat_id.to_owned(),
    };
    // Both message and app_mention carry the same timestamp. Slack only guarantees
    // uniqueness within the conversation, so include the chat ID in the deduplication key.
    let message_id = if action.is_some() {
        format!("action:{}", envelope["envelope_id"].as_str()?)
    } else {
        format!("{chat_id}:{ts}")
    };
    Some(ImInboundMessage {
        channel_id: channel_id.to_owned(),
        platform: ImPlatform::Slack,
        platform_message_id: message_id,
        chat_id: chat_id.to_owned(),
        thread_key,
        thread_id: thread_id.map(str::to_owned),
        is_group,
        mentioned_bot,
        is_at_all,
        quoted_text: None,
        quoted_sender: None,
        sender_id: sender_id.to_owned(),
        sender_name: None,
        text,
        attachments: Vec::new(),
        pending_attachments: files,
        reply_token: Some(ts.to_owned()),
        action_payload: action,
    })
}

fn slack_attachment(file: &Value) -> Option<ImPendingAttachment> {
    let url = file["url_private_download"]
        .as_str()
        .and_then(slack_file_url)
        .or_else(|| file["url_private"].as_str().and_then(slack_file_url));
    let (url_or_key, extra) = if let Some(url) = url {
        (url.to_string(), Value::Null)
    } else if file["file_access"] == "check_file_info" {
        // Slack Connect may initially disclose only a file ID. Resolve it
        // after admission, with the same URL checks as a regular attachment.
        let id = file["id"]
            .as_str()
            .filter(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric()))?;
        (id.to_owned(), file["file_access"].clone())
    } else {
        return None;
    };
    Some(ImPendingAttachment {
        file_name: file["name"]
            .as_str()
            .filter(|name| !name.trim().is_empty())
            .or_else(|| {
                file["title"]
                    .as_str()
                    .filter(|title| !title.trim().is_empty())
            })
            .unwrap_or("slack-attachment")
            .to_owned(),
        mime_type: file["mimetype"].as_str().map(str::to_owned),
        url_or_key,
        aes_key: None,
        kind: "file".into(),
        extra,
    })
}

fn slack_file_url(raw: &str) -> Option<reqwest::Url> {
    let url = platform_https_url(raw)?;
    let host = url.host_str()?;
    host.ends_with(".slack.com").then_some(url)
}

impl ImOutboundClient for Slack {
    fn platform(&self) -> ImPlatform {
        ImPlatform::Slack
    }

    fn send_text<'a>(
        &'a self,
        target: &'a ImOutboundTarget,
        text: &'a str,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            for chunk in outbound_markdown_chunks(self.platform(), text) {
                self.post_message(target, json!({"text": chunk})).await?;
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
            let Some(first) = outbound_markdown_chunks(self.platform(), initial_text)
                .into_iter()
                .next()
            else {
                return Ok(None);
            };
            let response = self.post_message(target, json!({"text": first})).await?;
            let ts = response["ts"]
                .as_str()
                .ok_or("Slack chat.postMessage 未返回时间戳")?;
            Ok(Some(StreamHandle {
                platform_id: ts.to_owned(),
                draft_id: 0,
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
            if let Some(first) = outbound_markdown_chunks(self.platform(), full_text).first() {
                self.edit(target, handle, first).await?;
            }
            Ok(())
        })
    }

    fn finish_stream<'a>(
        &'a self,
        target: &'a ImOutboundTarget,
        handle: StreamHandle,
        final_text: &'a str,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let mut chunks = outbound_markdown_chunks(self.platform(), final_text).into_iter();
            if let Some(first) = chunks.next() {
                self.edit(target, &handle, &first).await?;
            }
            for chunk in chunks {
                self.post_message(target, json!({"text": chunk})).await?;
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
            if let Some(ts) = target
                .reply_token
                .as_ref()
                .or(target.reply_to_message_id.as_ref())
            {
                let _ = self
                    .api(
                        "reactions.add",
                        &self.bot_token,
                        json!({
                            "channel": target.chat_id, "timestamp": ts, "name": emoji,
                        }),
                    )
                    .await;
            }
        })
    }

    fn send_approval_prompt<'a>(
        &'a self,
        target: &'a ImOutboundTarget,
        text: &'a str,
        actions: &'a [ImApprovalAction],
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let mut chunks = super::super::format::split_markdown_chunks(text, 3000)
                .into_iter()
                .peekable();
            while let Some(chunk) = chunks.next() {
                let mut body = json!({"text": chunk});
                if chunks.peek().is_none() && !actions.is_empty() {
                    let buttons = actions
                        .iter()
                        .enumerate()
                        .map(|(i, action)| {
                            json!({
                                "type": "button",
                                "action_id": format!("{APPROVAL_ACTION_PREFIX}{i}"),
                                "text": {"type": "plain_text", "text": action.label},
                                "value": action.payload,
                            })
                        })
                        .collect::<Vec<_>>();
                    body["blocks"] = json!([
                        {"type": "section", "text": {"type": "mrkdwn", "text": chunk}},
                        {"type": "actions", "elements": buttons},
                    ]);
                }
                self.post_message(target, body).await?;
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
            let resolved;
            let pending = if pending.extra == "check_file_info" {
                let data = self
                    .api(
                        "files.info",
                        &self.bot_token,
                        json!({"file": pending.url_or_key}),
                    )
                    .await?;
                let file = &data["file"];
                if file["id"].as_str() != Some(pending.url_or_key.as_str()) {
                    return Err("Slack 返回的附件 ID 不匹配".into());
                }
                resolved = slack_attachment(file).ok_or("无效的 Slack 附件地址")?;
                &resolved
            } else {
                pending
            };
            let url = slack_file_url(&pending.url_or_key).ok_or("无效的 Slack 附件地址")?;
            self.download_private_file(url, pending, inbox_dir).await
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
            let name = file_path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("attachment");
            let upload = self
                .api(
                    "files.getUploadURLExternal",
                    &self.bot_token,
                    json!({"filename": name, "length": bytes.len()}),
                )
                .await?;
            let url = upload["upload_url"]
                .as_str()
                .and_then(slack_file_url)
                .ok_or("Slack 未返回有效的文件上传地址")?;
            let id = upload["file_id"]
                .as_str()
                .filter(|id| !id.trim().is_empty())
                .ok_or("Slack 未返回文件 ID")?;
            self.publish_upload(target, url, id, name, bytes, caption)
                .await
        })
    }
}

pub(super) fn spawn(
    ctx: ChannelRuntimeContext,
    events: mpsc::UnboundedSender<AdapterEvent>,
    cancel: CancellationToken,
) -> Arc<dyn ImOutboundClient> {
    let host = ctx.host;
    let client = Arc::new(Slack::new(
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
    connection_test_result(
        Slack::new(http.clone(), http.clone(), secrets)
            .check_connection()
            .await,
    )
}

#[cfg(test)]
mod tests {
    const PNG: &[u8] = include_bytes!("../../../../src-tauri/icons/32x32.png");

    use axum::{extract::State, http::HeaderMap, routing::post, Json, Router};
    use futures::SinkExt;

    use super::*;

    #[tokio::test]
    async fn slack_private_downloads_use_bearer_and_reject_the_login_page_and_redirect() {
        use axum::routing::get;
        let base = super::super::mock_http(
            Router::new()
                .route(
                    "/original",
                    get(|headers: HeaderMap| async move {
                        assert_eq!(headers["authorization"], "Bearer test-token");
                        PNG
                    }),
                )
                .route(
                    "/login",
                    get(|| async { "<!doctype html><body>Log in</body>" }),
                )
                .route(
                    "/redirect",
                    get(|| async { axum::response::Redirect::temporary("/original") }),
                ),
        )
        .await;
        let client = Slack::new(
            reqwest::Client::builder().no_proxy().build().unwrap(),
            super::super::test_unredirected_http(),
            &ImChannelSecrets {
                bot_token: Some("test-token".into()),
                ..Default::default()
            },
        );
        let dir = tempfile::tempdir().unwrap();
        let pending = slack_attachment(&json!({
            "title":"原图","mimetype":"image/png",
            "url_private_download":"https://files.slack.com/original",
            "url_private":"https://files.slack.com/login"
        }))
        .unwrap();
        let original = slack_file_url(&pending.url_or_key).unwrap();
        let saved = client
            .download_private_file(base.join(original.path()).unwrap(), &pending, dir.path())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(saved.file_name, "原图.png");
        assert_eq!(std::fs::read(saved.local_path).unwrap(), PNG);
        for path in ["login", "redirect"] {
            assert!(client
                .download_private_file(base.join(path).unwrap(), &pending, dir.path())
                .await
                .is_err());
        }
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[tokio::test]
    async fn slack_connect_files_wait_for_admission_then_fetch_trusted_metadata() {
        let identity = Identity {
            user_id: "UBOT",
            bot_id: None,
            username: "bot",
        };
        let envelope = json!({"type":"events_api","payload":{"event":{
            "type":"message","subtype":"file_share","ts":"2.01","user":"U1",
            "channel":"D1","channel_type":"im",
            "files":[{"id":"F123","mode":"file_access","file_access":"check_file_info"}]
        }}});
        let message = inbound(&envelope, "channel", &identity)
            .expect("file-only messages must reach admission");
        let [file] = message.pending_attachments.as_slice() else {
            panic!("missing Slack Connect file")
        };
        assert_eq!(file.url_or_key, "F123");
        let (tx, mut requests) = mpsc::unbounded_channel();
        let api = super::super::mock_http(Router::new().route(
            "/files.info",
            axum::routing::get(move |headers: HeaderMap, uri: axum::http::Uri| async move {
                tx.send((headers, uri)).unwrap();
                Json(json!({"ok":true,"file":{
                    "id":"F123","name":"report.pdf","mimetype":"application/pdf",
                    "url_private_download":"https://files.slack.com.evil.example/report.pdf"
                }}))
            }),
        ))
        .await;
        let mut client = Slack::new(
            reqwest::Client::builder().no_proxy().build().unwrap(),
            super::super::test_unredirected_http(),
            &ImChannelSecrets {
                bot_token: Some("test-token".into()),
                ..Default::default()
            },
        );
        client.api = api.as_str().trim_end_matches('/').into();
        let inbox = tempfile::tempdir().unwrap();
        assert!(client
            .download_pending_attachment(file, inbox.path())
            .await
            .is_err());
        let (headers, uri) = requests.try_recv().unwrap();
        assert_eq!(headers["authorization"], "Bearer test-token");
        assert_eq!(uri.query(), Some("file=F123"));
        assert!(requests.try_recv().is_err());
        assert!(inbox.path().read_dir().unwrap().next().is_none());
    }

    #[tokio::test]
    async fn slack_upload_ticket_uses_form_fields_and_preserves_the_server_error() {
        let (tx, mut requests) = mpsc::unbounded_channel();
        let api = super::super::mock_http(Router::new().route(
            "/files.getUploadURLExternal",
            post(move |headers: HeaderMap, body: String| async move {
                tx.send((headers, body)).unwrap();
                Json(json!({"ok":false, "error":"file_uploads_disabled"}))
            }),
        ))
        .await;
        let mut client = Slack::new(
            reqwest::Client::builder().no_proxy().build().unwrap(),
            super::super::test_unredirected_http(),
            &ImChannelSecrets {
                bot_token: Some("test-token".into()),
                ..Default::default()
            },
        );
        client.api = api.as_str().trim_end_matches('/').into();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("图 + &.png");
        std::fs::write(&path, b"12345").unwrap();
        let target = ImOutboundTarget {
            chat_id: "C1".into(),
            thread_id: Some("2.01".into()),
            is_group: true,
            reply_to_message_id: None,
            reply_token: None,
        };
        let err = client
            .send_media_file(&target, &path, None)
            .await
            .unwrap_err();
        assert!(err.contains("file_uploads_disabled"));
        let (headers, body) = requests.try_recv().unwrap();
        assert_eq!(headers["authorization"], "Bearer test-token");
        assert_eq!(headers["content-type"], "application/x-www-form-urlencoded");
        assert_eq!(body, "filename=%E5%9B%BE+%2B+%26.png&length=5");
        assert!(requests.try_recv().is_err());
    }

    #[tokio::test]
    async fn slack_upload_posts_bytes_then_shares_in_thread_and_checks_the_file_id() {
        let api = super::super::mock_http(
            Router::new()
                .route(
                    "/upload",
                    post(|headers: HeaderMap, bytes: axum::body::Bytes| async move {
                        assert!(!headers.contains_key("authorization"));
                        assert_eq!(headers["content-type"], "application/octet-stream");
                        assert_eq!(bytes.as_ref(), PNG);
                        format!("OK - {}", PNG.len())
                    }),
                )
                .route(
                    "/files.completeUploadExternal",
                    post(|headers: HeaderMap, Json(body): Json<Value>| async move {
                        assert_eq!(headers["authorization"], "Bearer test-token");
                        assert_eq!(body["channel_id"], "C1");
                        assert_eq!(body["thread_ts"], "2.01");
                        assert_eq!(body["initial_comment"], "caption");
                        assert_eq!(body["files"][0]["title"], "图 + &.png");
                        if body["files"][0]["id"] == "denied" {
                            return Json(json!({"ok":false, "error":"channel_not_found"}));
                        }
                        Json(json!({"ok":true,"files":[{"id":"F1"}]}))
                    }),
                ),
        )
        .await;
        let mut client = Slack::new(
            reqwest::Client::builder().no_proxy().build().unwrap(),
            super::super::test_unredirected_http(),
            &ImChannelSecrets {
                bot_token: Some("test-token".into()),
                ..Default::default()
            },
        );
        client.api = api.as_str().trim_end_matches('/').into();
        let target = ImOutboundTarget {
            chat_id: "C1".into(),
            thread_id: Some("2.01".into()),
            is_group: true,
            reply_to_message_id: Some("child".into()),
            reply_token: None,
        };
        for (id, expected) in [
            ("F1", None),
            ("other", Some("未确认")),
            ("denied", Some("channel_not_found")),
        ] {
            let result = client
                .publish_upload(
                    &target,
                    api.join("upload").unwrap(),
                    id,
                    "图 + &.png",
                    PNG.to_vec(),
                    Some("caption"),
                )
                .await;
            match expected {
                None => result.unwrap(),
                Some(reason) => {
                    let error = result.unwrap_err();
                    assert!(error.contains(reason));
                    assert_eq!(super::super::is_uncertain_delivery(&error), id == "other");
                }
            }
        }
    }

    #[test]
    fn slack_multiple_addresses_wait_only_without_content_or_file() {
        let identity = Identity {
            user_id: "UBOT",
            bot_id: None,
            username: "bot",
        };
        let mut envelope = json!({"type":"events_api","payload":{"event":{
            "type":"message","ts":"2.01","user":"U1","channel":"C1","text":"<@U2> <@UBOT>"
        }}});
        let parse = |event: &Value| inbound(event, "channel", &identity).unwrap();
        let empty = parse(&envelope);
        assert!(empty.mentioned_bot && empty.text.is_empty());
        envelope["payload"]["event"]["text"] = json!("<@UBOT> <@U2> 看看");
        assert_eq!(parse(&envelope).text, "<@U2> 看看");
        envelope["payload"]["event"]["text"] = json!("<@UBOT> <@U2>");
        envelope["payload"]["event"]["files"] =
            json!([{"url_private":"https://files.slack.com/report.pdf"}]);
        assert_eq!(parse(&envelope).text, "<@U2>");
        let event = &mut envelope["payload"]["event"];
        event["files"] = json!([]);
        event["text"] = Value::Null;
        event["blocks"] = json!([{"type":"rich_text","elements":[
            {"type":"user","user_id":"UBOT"},{"type":"user","user_id":"U2"}
        ]}]);
        assert!(parse(&envelope).text.is_empty());
        envelope["payload"]["event"]["blocks"][0]["elements"][1] =
            json!({"type":"text","text":"<@U2>"});
        assert_eq!(parse(&envelope).text, "<@U2>");
    }

    #[test]
    fn slack_rich_text_preserves_mentions_and_text_when_fallback_is_empty() {
        let identity = Identity {
            user_id: "UBOT",
            bot_id: None,
            username: "bot",
        };
        let mut event = json!({"type":"events_api", "payload":{"event":{
            "type":"message","ts":"123.1","channel":"C1","user":"U1","text":"",
            "blocks":[{"type":"rich_text","elements":[
                {"type":"rich_text_section","elements":[
                    {"type":"user","user_id":"U2"},
                    {"type":"text","text":" 和 "},
                    {"type":"user","user_id":"UBOT"},
                    {"type":"text","text":" 请看"}
                ]},
                {"type":"rich_text_section","elements":[{"type":"link","url":"https://example.org"}]}
            ]}]
        }}});
        let msg = inbound(&event, "channel", &identity).unwrap();
        assert!(msg.mentioned_bot);
        assert!(msg.text.contains("<@U2>") && msg.text.contains("请看"));
        assert!(msg.text.ends_with("https://example.org"));
        assert!(!msg.text.contains("UBOT"));
        event["payload"]["event"]["text"] = json!("<@UBOT> once");
        assert_eq!(inbound(&event, "channel", &identity).unwrap().text, "once");

        event["payload"]["event"]["text"] = Value::Null;
        event["payload"]["event"]["blocks"][0]["elements"] = json!([
            {"type":"rich_text_preformatted","elements":[{"type":"text","text":"<@UBOT> <!here>"}]}
        ]);
        let literal = inbound(&event, "channel", &identity).unwrap();
        assert!(!literal.mentioned_bot && !literal.is_at_all);
        assert_eq!(literal.text, "<@UBOT> <!here>");
    }

    #[tokio::test]
    async fn socket_acknowledges_all_envelopes_and_routes_messages_and_actions() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let mut socket = tokio_tungstenite::accept_async(tcp).await.unwrap();
            socket
                .send(Message::text(r#"{"type":"hello"}"#))
                .await
                .unwrap();
            let fixtures = [
                json!({"type": "unknown", "envelope_id": "unknown"}),
                json!({"type": "events_api", "envelope_id": "dm", "payload": {"event": {
                    "type": "message", "ts": "2.01", "user": "U1", "channel": "D1",
                    "channel_type": "im", "text": "hello"
                }}}),
                json!({"type": "events_api", "envelope_id": "mention", "payload": {"event": {
                    "type": "app_mention", "ts": "2.01", "user": "U1", "channel": "C1",
                    "text": "<@UBOT> <!channel> hi"
                }}}),
                json!({"type": "events_api", "envelope_id": "copy", "payload": {"event": {
                    "type": "message", "ts": "2.01", "client_msg_id": "unique-in-one-event", "user": "U1",
                    "channel": "C1", "channel_type": "channel", "text": "<@UBOT> <!channel> hi"
                }}}),
                json!({"type": "events_api", "envelope_id": "empty", "payload": {"event": {
                    "type": "message", "ts": "2.02", "thread_ts": "2.01", "user": "U1",
                    "channel": "C1", "channel_type": "channel", "text": " <@UBOT> "
                }}}),
                json!({"type": "events_api", "envelope_id": "bot", "payload": {"event": {
                    "type": "message", "ts": "2.03", "user": "U2", "bot_id": "B2",
                    "channel": "C1", "text": "ignore me"
                }}}),
                json!({"type": "events_api", "envelope_id": "file", "payload": {"event": {
                    "type": "message", "subtype": "file_share", "ts": "2.04", "user": "U1", "channel": "D1",
                    "files": [
                        {"name": "report.pdf", "mimetype": "application/pdf",
                         "url_private_download": "https://files.slack.com.evil.test/report.pdf",
                         "url_private": "https://files.slack.com/report.pdf"},
                        {"name": "foreign", "url_private": "https://example.test/x"}
                    ]
                }}}),
                json!({"type": "interactive", "envelope_id": "click", "payload": {
                    "type": "block_actions", "user": {"id": "U1"}, "channel": {"id": "C1"},
                    "container": {"message_ts": "2.05"}, "message": {"thread_ts": "2.01"},
                    "actions": [{"action_id": "kivio_approval_0", "value": "approve:test"}]
                }}),
                json!({"type": "disconnect", "envelope_id": "disconnect"}),
            ];
            for fixture in fixtures {
                socket
                    .send(Message::text(fixture.to_string()))
                    .await
                    .unwrap();
                let ack = socket.next().await.unwrap().unwrap().into_text().unwrap();
                assert_eq!(
                    serde_json::from_str::<Value>(&ack).unwrap(),
                    json!({"envelope_id": fixture["envelope_id"]})
                );
            }
            assert!(matches!(
                socket.next().await.unwrap().unwrap(),
                Message::Close(_)
            ));
        });

        let (events, mut rx) = mpsc::unbounded_channel();
        let (mut socket, _) = tokio_tungstenite::connect_async(url).await.unwrap();
        let identity = Identity {
            user_id: "UBOT",
            bot_id: Some("BBOT"),
            username: "kivio",
        };
        tokio::time::timeout(Duration::from_secs(5), async {
            run_socket(&mut socket, "channel", &identity, &events)
                .await
                .unwrap();
            server.await.unwrap();
        })
        .await
        .unwrap();
        let AdapterEvent::Status {
            status,
            bot_username,
            ..
        } = rx.try_recv().unwrap()
        else {
            panic!("expected connected status");
        };
        assert_eq!(
            status,
            super::super::super::types::ImChannelStatus::Connected
        );
        assert_eq!(bot_username.as_deref(), Some("kivio"));
        let mut next = || match rx.try_recv().unwrap() {
            AdapterEvent::Inbound(msg) => msg,
            other => panic!("expected inbound, got {other:?}"),
        };
        let dm = next();
        assert!(!dm.is_group && dm.mentioned_bot);
        assert_eq!(dm.text, "hello");
        assert_eq!(dm.thread_id, None);
        let group = next();
        assert!(group.is_group && group.mentioned_bot && group.is_at_all);
        assert_eq!(group.text, "<!channel> hi");
        assert_eq!(group.thread_id.as_deref(), Some("2.01"));
        assert_ne!(dm.platform_message_id, group.platform_message_id);
        assert_eq!(next().platform_message_id, group.platform_message_id);
        let empty = next();
        assert!(empty.is_group && empty.mentioned_bot && empty.text.is_empty());
        assert_eq!(empty.thread_key, group.thread_key);
        let file = next();
        assert_eq!(file.pending_attachments.len(), 1);
        assert_eq!(
            file.pending_attachments[0].url_or_key,
            "https://files.slack.com/report.pdf"
        );
        let click = next();
        assert_eq!(click.action_payload.as_deref(), Some("approve:test"));
        assert_eq!(click.thread_key, group.thread_key);
        assert_ne!(click.platform_message_id, "2.05");
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn web_api_uses_correct_tokens_and_stream_timestamp() {
        type Request = (String, String, Value);
        async fn handle(
            State(record): State<mpsc::UnboundedSender<Request>>,
            axum::extract::Path(method): axum::extract::Path<String>,
            headers: HeaderMap,
            Json(body): Json<Value>,
        ) -> Json<Value> {
            let token = headers["authorization"].to_str().unwrap().to_owned();
            let result = match method.as_str() {
                "auth.test" => json!({"ok":true,"user_id":"UBOT","bot_id":"BBOT","user":"kivio"}),
                "apps.connections.open" if token == "Bearer xapp-good" => {
                    json!({"ok":true,"url":"wss://wss-primary.slack.com/link"})
                }
                "apps.connections.open" => json!({"ok":false,"error":"invalid_auth"}),
                "chat.postMessage" => json!({"ok":true,"ts":"40.01"}),
                _ => json!({"ok":true}),
            };
            record.send((method, token, body)).unwrap();
            Json(result)
        }

        let (sent, mut requests) = mpsc::unbounded_channel();
        let api = super::super::mock_http(
            Router::new()
                .route("/{method}", post(handle))
                .with_state(sent),
        )
        .await;
        let mut client = Slack::new(
            reqwest::Client::builder().no_proxy().build().unwrap(),
            super::super::test_unredirected_http(),
            &ImChannelSecrets {
                bot_token: Some("xoxb-good".into()),
                app_token: Some("xapp-good".into()),
                ..Default::default()
            },
        );
        client.api = api.as_str().trim_end_matches('/').into();
        assert_eq!(client.check_connection().await.unwrap(), "kivio");
        client.app_token = "xapp-bad".into();
        assert!(client
            .check_connection()
            .await
            .unwrap_err()
            .contains("invalid_auth"));

        let target = ImOutboundTarget {
            chat_id: "C1".into(),
            thread_id: Some("20.02".into()),
            is_group: true,
            reply_to_message_id: Some("30.01".into()),
            reply_token: None,
        };
        client.send_text(&target, &"界".repeat(3801)).await.unwrap();
        let mut stream = client
            .start_stream(&target, "starting")
            .await
            .unwrap()
            .unwrap();
        client
            .update_stream(&target, &mut stream, "progress")
            .await
            .unwrap();
        client
            .finish_stream(&target, stream, &"终".repeat(3801))
            .await
            .unwrap();
        client.send_reaction(&target, "eyes").await;
        client
            .send_approval_prompt(
                &target,
                "allow?",
                &[ImApprovalAction {
                    label: "Approve".into(),
                    payload: "approve:abc".into(),
                }],
            )
            .await
            .unwrap();

        let mut next = |method: &str, token: &str| {
            let (path, auth, body) = requests.try_recv().unwrap();
            assert_eq!(path, method);
            assert_eq!(auth, format!("Bearer {token}"));
            body
        };
        for app_token in ["xapp-good", "xapp-bad"] {
            next("auth.test", "xoxb-good");
            next("apps.connections.open", app_token);
        }
        for text in ["界".repeat(3800), "界".into(), "starting".into()] {
            assert_eq!(
                next("chat.postMessage", "xoxb-good"),
                json!({"text":text,"channel":"C1","thread_ts":"20.02"})
            );
        }
        for text in ["progress".into(), "终".repeat(3800)] {
            assert_eq!(
                next("chat.update", "xoxb-good"),
                json!({"text":text,"channel":"C1","ts":"40.01"})
            );
        }
        assert_eq!(next("chat.postMessage", "xoxb-good")["text"], "终");
        assert_eq!(
            next("reactions.add", "xoxb-good"),
            json!({"channel":"C1","timestamp":"30.01","name":"eyes"})
        );
        let approval = next("chat.postMessage", "xoxb-good");
        assert_eq!(approval["thread_ts"], "20.02");
        assert_eq!(approval["blocks"][1]["elements"][0]["value"], "approve:abc");
        assert!(requests.try_recv().is_err());
    }

    #[test]
    fn slack_redirect_url_allows_only_trusted_https_slack_hosts() {
        let current = reqwest::Url::parse("https://files.slack.com/files-pri/T1/a.png").unwrap();
        assert_eq!(
            slack_redirect_url(
                &current,
                "https://files-origin.slack.com/files-pri/T1/a.png"
            )
            .unwrap()
            .as_str(),
            "https://files-origin.slack.com/files-pri/T1/a.png"
        );
        assert_eq!(
            slack_redirect_url(&current, "/files-pri/T1/b.png")
                .unwrap()
                .as_str(),
            "https://files.slack.com/files-pri/T1/b.png"
        );
        assert!(slack_redirect_url(&current, "https://files.slack-edge.com/x.png").is_some());
        assert!(slack_redirect_url(&current, "http://files-origin.slack.com/x.png").is_none());
        assert!(slack_redirect_url(&current, "https://evil.example/x.png").is_none());
    }

    #[tokio::test]
    async fn app_mention_followed_by_file_share_keeps_attachments_under_distinct_dedup_key() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let mut socket = tokio_tungstenite::accept_async(tcp).await.unwrap();
            socket
                .send(Message::text(r#"{"type":"hello"}"#))
                .await
                .unwrap();
            for fixture in [
                json!({"type": "events_api", "envelope_id": "e1", "payload": {"event": {
                    "type": "app_mention", "ts": "9.01", "user": "U1", "channel": "C1",
                    "text": "<@UBOT> 帮我看图"
                }}}),
                json!({"type": "events_api", "envelope_id": "e2", "payload": {"event": {
                    "type": "message", "subtype": "file_share", "ts": "9.01", "user": "U1",
                    "channel": "C1", "channel_type": "channel", "text": "<@UBOT> 帮我看图",
                    "files": [{"name": "chart.png", "mimetype": "image/png", "url_private_download": "https://files.slack.com/chart.png"}]
                }}}),
                json!({"type": "disconnect", "envelope_id": "e3"}),
            ] {
                socket
                    .send(Message::text(fixture.to_string()))
                    .await
                    .unwrap();
                let _ = socket.next().await;
            }
        });
        let (events, mut rx) = mpsc::unbounded_channel();
        let (mut socket, _) = tokio_tungstenite::connect_async(url).await.unwrap();
        let identity = Identity {
            user_id: "UBOT",
            bot_id: Some("BBOT"),
            username: "kivio",
        };
        run_socket(&mut socket, "channel", &identity, &events)
            .await
            .unwrap();
        server.await.unwrap();
        let _connected = rx.try_recv().unwrap();
        let AdapterEvent::Inbound(first) = rx.try_recv().unwrap() else {
            panic!("expected mention");
        };
        let AdapterEvent::Inbound(second) = rx.try_recv().unwrap() else {
            panic!("expected file_share companion");
        };
        assert_eq!(first.platform_message_id, "C1:9.01");
        assert_eq!(first.text, "帮我看图");
        assert_eq!(second.platform_message_id, "C1:9.01:files");
        assert!(second.text.is_empty());
        assert_eq!(second.pending_attachments.len(), 1);
    }
}
