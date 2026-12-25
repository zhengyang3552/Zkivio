//! Matrix Client-Server API and outbound /sync long polling.

use std::{
    collections::{HashMap, HashSet},
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

use reqwest::{header, Method, StatusCode};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::{mpsc, OnceCell};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::super::{
    format::outbound_markdown_chunks,
    types::{
        ImChannelSecrets, ImChannelStatus, ImInboundAttachment, ImInboundMessage, ImOutboundTarget,
        ImPendingAttachment, ImPlatform, ImPlatformOptions, ImTestResult,
    },
};
use super::{
    connection_test_result, emit_connected, im_http_error, im_http_json, im_http_response,
    read_local_media, read_response_bytes_limited, save_pending_attachment,
    send_with_rate_limit_retry, ws, AdapterEvent, AuthenticatedServer, BoxFuture,
    ChannelRuntimeContext, ImOutboundClient, IM_MAX_ATTACHMENT_BYTES, IM_MAX_UPLOAD_BYTES,
    IM_MEDIA_DOWNLOAD_TIMEOUT, IM_MEDIA_UPLOAD_TIMEOUT,
};

const CURSOR_KEY: &str = "matrix_since";
const QUOTE_TIMEOUT: Duration = Duration::from_secs(3);
const MEMBERS_TIMEOUT: Duration = Duration::from_secs(8);
const MEMBERS_FAILURE_COOLDOWN: Duration = Duration::from_secs(300);
const SYNC_TIMEOUT: Duration = Duration::from_secs(45);

struct Matrix {
    server: AuthenticatedServer,
    identity: OnceCell<User>,
}

#[derive(Deserialize)]
struct User {
    user_id: String,
}

impl User {
    fn local_mention(&self) -> &str {
        self.user_id
            .split_once(':')
            .map_or(&self.user_id, |(local, _)| local)
    }
}

#[derive(Deserialize)]
struct SyncResponse {
    next_batch: String,
    #[serde(default)]
    account_data: AccountData,
    #[serde(default)]
    rooms: Rooms,
}

#[derive(Default, Deserialize)]
struct AccountData {
    #[serde(default)]
    events: Vec<Value>,
}

fn update_direct_rooms(account_data: &AccountData, direct_rooms: &mut HashSet<String>) {
    for event in &account_data.events {
        if event["type"] != "m.direct" {
            continue;
        }
        let Some(map) = event["content"].as_object() else {
            continue;
        };
        direct_rooms.clear();
        for rooms in map.values() {
            if let Some(list) = rooms.as_array() {
                for room_id in list.iter().filter_map(Value::as_str) {
                    direct_rooms.insert(room_id.to_owned());
                }
            }
        }
    }
}

#[derive(Default, Deserialize)]
struct Rooms {
    #[serde(default)]
    join: HashMap<String, JoinedRoom>,
}

#[derive(Deserialize)]
struct JoinedRoom {
    #[serde(default)]
    summary: MemberCounts,
    #[serde(default)]
    timeline: Timeline,
}

#[derive(Default, Deserialize)]
struct Timeline {
    #[serde(default)]
    events: Vec<Value>,
}

#[derive(Default, Deserialize)]
struct MemberCounts {
    #[serde(rename = "m.joined_member_count")]
    joined: Option<u64>,
    #[serde(rename = "m.invited_member_count")]
    invited: Option<u64>,
}

impl MemberCounts {
    fn update(&mut self, summary: Self) {
        self.joined = summary.joined.or(self.joined);
        self.invited = summary.invited.or(self.invited);
    }

    fn is_group(&self) -> bool {
        match (self.joined, self.invited) {
            (None, None) => true,
            (joined, invited) => {
                joined
                    .unwrap_or_default()
                    .saturating_add(invited.unwrap_or_default())
                    > 2
            }
        }
    }
}

async fn current_user(server: &AuthenticatedServer) -> Result<User, String> {
    let user: User = im_http_json(server.request(
        Method::GET,
        &["_matrix", "client", "v3", "account", "whoami"],
    ))
    .await?;
    if user.user_id.split_once(':').is_none_or(|(local, server)| {
        !local.starts_with('@') || local.len() < 2 || server.is_empty()
    }) {
        return Err("Matrix 未返回有效的用户 ID".into());
    }
    Ok(user)
}

pub async fn test_connection(
    http: &reqwest::Client,
    secrets: &ImChannelSecrets,
    options: &ImPlatformOptions,
) -> ImTestResult {
    let result = async {
        let server = AuthenticatedServer::new(http.clone(), options, secrets, ImPlatform::Matrix)?;
        Ok(current_user(&server).await?.user_id)
    }
    .await;
    connection_test_result(result)
}

pub fn spawn(
    ctx: ChannelRuntimeContext,
    events: mpsc::UnboundedSender<AdapterEvent>,
    cancel: CancellationToken,
) -> Result<Arc<dyn ImOutboundClient>, String> {
    let server = AuthenticatedServer::new(
        ctx.http,
        &ctx.config.platform_options,
        &ctx.secrets,
        ImPlatform::Matrix,
    )?;
    let client = Arc::new(Matrix {
        server,
        identity: OnceCell::new(),
    });
    let inbound = Arc::clone(&client);
    ctx.host.runtime_handle().spawn(async move {
        tokio::select! {
            _ = cancel.cancelled() => {}
            _ = events.closed() => {}
            _ = inbound.run(&ctx.config.id, ctx.initial_cursor, &events) => {}
        }
    });
    Ok(client)
}

impl Matrix {
    async fn identity(&self) -> Result<&User, String> {
        self.identity
            .get_or_try_init(|| current_user(&self.server))
            .await
    }

    async fn sync(&self, since: Option<&str>) -> Result<SyncResponse, String> {
        let filter;
        let query: Vec<(&str, &str)> = match since {
            Some(since) => {
                // 增量同步同样屏蔽 presence/ephemeral/typing，避免大服务器高频无效唤醒与 429。
                filter = json!({
                    "presence": { "types": [] },
                    "account_data": { "types": ["m.direct"] },
                    "room": {
                        "ephemeral": { "types": [] },
                        "account_data": { "types": [] },
                        "state": { "lazy_load_members": true }
                    }
                })
                .to_string();
                vec![("since", since), ("timeout", "30000"), ("filter", &filter)]
            }
            None => {
                filter = json!({
                    "presence": { "types": [] },
                    "account_data": { "types": ["m.direct"] },
                    "room": {
                        "ephemeral": { "types": [] },
                        "account_data": { "types": [] },
                        "timeline": { "limit": 0 },
                        "state": { "types": [] }
                    }
                })
                .to_string();
                vec![("timeout", "0"), ("filter", &filter)]
            }
        };
        let request = self
            .server
            .request_with_query(Method::GET, &["_matrix", "client", "v3", "sync"], &query)
            .timeout(SYNC_TIMEOUT);
        let sync: SyncResponse = im_http_json(request).await?;
        if sync.next_batch.is_empty() {
            return Err("Matrix 未返回同步游标".into());
        }
        Ok(sync)
    }

    async fn run(
        &self,
        channel_id: &str,
        mut since: Option<String>,
        events: &mpsc::UnboundedSender<AdapterEvent>,
    ) {
        let mut counts = HashMap::<String, MemberCounts>::new();
        let mut direct_rooms = HashSet::<String>::new();
        let mut member_lookup_cooldown = HashMap::<String, Instant>::new();
        let mut connected = false;
        let mut attempt = 0u32;
        loop {
            let result = async {
                let user = self.identity().await?;
                let initial_sync = since.is_none();
                if !initial_sync && !connected && attempt == 0 {
                    emit_connected(events, &user.user_id);
                    connected = true;
                }
                let sync = self.sync(since.as_deref()).await?;
                update_direct_rooms(&sync.account_data, &mut direct_rooms);
                if !initial_sync && !connected {
                    emit_connected(events, &user.user_id);
                    connected = true;
                }
                for (room_id, room) in sync.rooms.join {
                    let members = counts.entry(room_id.clone()).or_default();
                    members.update(room.summary);
                    if initial_sync {
                        continue;
                    }
                    let lookup_cooled_down = member_lookup_cooldown
                        .get(&room_id)
                        .is_some_and(|until| Instant::now() < *until);
                    if members.joined.is_none()
                        && members.invited.is_none()
                        && !lookup_cooled_down
                        && room.timeline.events.iter().any(|event| {
                            event["type"] == "m.room.message" && event["sender"] != user.user_id
                        })
                    {
                        // An incremental sync may omit unchanged counts after an app restart.
                        match self.room_members(&room_id, &sync.next_batch).await {
                            Ok(snapshot) => {
                                member_lookup_cooldown.remove(&room_id);
                                members.update(snapshot);
                            }
                            Err(_) => {
                                member_lookup_cooldown.insert(
                                    room_id.clone(),
                                    Instant::now() + MEMBERS_FAILURE_COOLDOWN,
                                );
                            }
                        }
                    }
                    let is_group = if members.joined.is_some() || members.invited.is_some() {
                        members.is_group()
                    } else {
                        !direct_rooms.contains(&room_id)
                    };
                    for event in &room.timeline.events {
                        if let Some((mut message, reply_id)) =
                            parse_message(event, channel_id, &room_id, is_group, user)
                        {
                            if let Some(reply_id) = reply_id {
                                let legacy_bot = (!event["content"]["m.mentions"].is_object())
                                    .then_some(user.user_id.as_str());
                                self.load_quote(&mut message, reply_id, legacy_bot).await;
                            }
                            if events.send(AdapterEvent::Inbound(message)).is_err() {
                                return Ok(());
                            }
                        }
                    }
                }
                events
                    .send(AdapterEvent::CursorUpdate {
                        key: CURSOR_KEY.into(),
                        value: sync.next_batch.clone(),
                    })
                    .map_err(|_| "Matrix 渠道已关闭".to_owned())?;
                since = Some(sync.next_batch);
                if !connected {
                    emit_connected(events, &user.user_id);
                    connected = true;
                }
                Ok::<(), String>(())
            }
            .await;

            if let Err(error) = result {
                connected = false;
                attempt = attempt.saturating_add(1);
                if events
                    .send(AdapterEvent::Status {
                        status: ImChannelStatus::Reconnecting,
                        error: Some(error),
                        bot_username: None,
                        reconnect_attempt: attempt,
                    })
                    .is_err()
                {
                    return;
                }
                tokio::time::sleep(ws::backoff_delay(attempt)).await;
            } else {
                attempt = 0;
            }
        }
    }

    async fn room_members(&self, room_id: &str, at: &str) -> Result<MemberCounts, String> {
        #[derive(Deserialize)]
        struct Members {
            chunk: Vec<Value>,
        }
        let response: Members = im_http_json(
            self.server
                .request_with_query(
                    Method::GET,
                    &["_matrix", "client", "v3", "rooms", room_id, "members"],
                    &[("at", at), ("membership", "join")],
                )
                .timeout(MEMBERS_TIMEOUT),
        )
        .await?;
        let mut joined = 0;
        let mut invited = 0;
        for member in response.chunk {
            match member["content"]["membership"].as_str() {
                Some("join") => joined += 1,
                Some("invite") => invited += 1,
                _ => {}
            }
        }
        Ok(MemberCounts {
            joined: Some(joined),
            invited: Some(invited),
        })
    }

    async fn load_quote(
        &self,
        message: &mut ImInboundMessage,
        reply_id: &str,
        legacy_bot: Option<&str>,
    ) {
        // Never wake solely from user-controlled fallback quote text. Verify
        // the parent if it claims the bot as sender on a pre-m.mentions client.
        let include_media =
            message.pending_attachments.is_empty() && !message.text.trim().is_empty();
        if !include_media
            && message.quoted_text.is_some()
            && message.quoted_sender.is_some()
            && message.quoted_sender.as_deref() != legacy_bot
        {
            return;
        }
        let quoted: Result<Value, String> = im_http_json(
            self.server
                .request(
                    Method::GET,
                    &[
                        "_matrix",
                        "client",
                        "v3",
                        "rooms",
                        &message.chat_id,
                        "event",
                        reply_id,
                    ],
                )
                .timeout(QUOTE_TIMEOUT),
        )
        .await;
        if let Ok(quoted) = quoted {
            if include_media && quoted["type"] == "m.room.message" && quoted["event_id"] == reply_id
            {
                message
                    .pending_attachments
                    .extend(matrix_attachment(&quoted["content"]));
            }
            if let Some(body) = quoted["content"]["body"].as_str() {
                let (body, _, _) = strip_reply_fallback(body);
                message.quoted_text = Some(body.to_owned());
            }
            if let Some(sender) = quoted["sender"].as_str() {
                message.mentioned_bot |= legacy_bot == Some(sender);
                message.quoted_sender = Some(sender.to_owned());
            }
        }
    }

    async fn send_event(
        &self,
        target: &ImOutboundTarget,
        mut content: Value,
    ) -> Result<(), String> {
        if let Some(root) = &target.thread_id {
            content["m.relates_to"] = json!({"rel_type":"m.thread","event_id":root});
        }
        if target.is_group || target.thread_id.is_some() {
            if let Some(reply_id) = &target.reply_to_message_id {
                content["m.relates_to"]["m.in_reply_to"] = json!({ "event_id": reply_id });
            }
        }
        let txn_id = Uuid::new_v4().simple().to_string();
        let response = im_http_response(
            self.server
                .request(
                    Method::PUT,
                    &[
                        "_matrix",
                        "client",
                        "v3",
                        "rooms",
                        &target.chat_id,
                        "send",
                        "m.room.message",
                        &txn_id,
                    ],
                )
                .json(&content),
        )
        .await?;
        if content["url"].is_string() {
            let event: Value = response
                .json()
                .await
                .map_err(|_| super::uncertain_delivery("Matrix 附件回执无效"))?;
            if !event["event_id"].as_str().is_some_and(|id| !id.is_empty()) {
                return Err(super::uncertain_delivery("Matrix 附件回执缺少 event_id"));
            }
        }
        Ok(())
    }

    async fn typing(&self, target: &ImOutboundTarget, typing: bool) -> Result<(), String> {
        let user = self.identity().await?;
        let content = if typing {
            json!({ "typing": true, "timeout": 10000 })
        } else {
            json!({ "typing": false })
        };
        im_http_response(
            self.server
                .request(
                    Method::PUT,
                    &[
                        "_matrix",
                        "client",
                        "v3",
                        "rooms",
                        &target.chat_id,
                        "typing",
                        &user.user_id,
                    ],
                )
                .json(&content),
        )
        .await?;
        Ok(())
    }
}

fn strip_reply_fallback(body: &str) -> (&str, Option<String>, Option<String>) {
    let mut lines = body.split_inclusive('\n');
    let Some(first) = lines.next() else {
        return (body, None, None);
    };
    let mut consumed = first.len();
    let first = first.trim_end_matches(['\r', '\n']);
    let Some((sender, first_line)) = first
        .strip_prefix("> <")
        .and_then(|line| line.split_once("> "))
    else {
        return (body, None, None);
    };
    if !sender.starts_with('@') || !sender.contains(':') {
        return (body, None, None);
    }
    let mut quote = first_line.to_owned();
    for line in lines {
        consumed += line.len();
        let line = line.trim_end_matches(['\r', '\n']);
        if line.is_empty() {
            return (&body[consumed..], Some(quote), Some(sender.to_owned()));
        }
        let Some(line) = line.strip_prefix("> ") else {
            break;
        };
        quote.push('\n');
        quote.push_str(line);
    }
    (body, None, None)
}

fn mxc_parts(uri: &str) -> Option<(&str, &str)> {
    let (server, media_id) = uri.strip_prefix("mxc://")?.split_once('/')?;
    let safe_segment = |value: &str| {
        !value.is_empty() && value != "." && value != ".." && !value.contains(['/', '?', '#'])
    };
    (safe_segment(server) && safe_segment(media_id)).then_some((server, media_id))
}

fn matrix_attachment(content: &Value) -> Option<ImPendingAttachment> {
    let msgtype = content["msgtype"].as_str()?;
    if !matches!(msgtype, "m.image" | "m.audio" | "m.file" | "m.video") {
        return None;
    }
    let uri = content["url"].as_str()?;
    let (_, id) = mxc_parts(uri)?;
    Some(ImPendingAttachment {
        file_name: content["filename"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| content["body"].as_str().filter(|s| !s.trim().is_empty()))
            .unwrap_or(id)
            .to_owned(),
        mime_type: content["info"]["mimetype"].as_str().map(str::to_owned),
        url_or_key: uri.to_owned(),
        aes_key: None,
        kind: msgtype.trim_start_matches("m.").to_owned(),
        extra: Value::Null,
    })
}

// Legacy events without m.mentions may use either @localpart or the full Matrix ID.
fn legacy_mention(body: &str, handle: &str) -> bool {
    let id_char = |ch: char| {
        ch.is_ascii_alphanumeric() || matches!(ch, '+' | '_' | '-' | '.' | '=' | ':' | '/')
    };
    body.match_indices(handle).any(|(start, matched)| {
        let after = &body[start + matched.len()..];
        !body[..start].chars().next_back().is_some_and(id_char)
            && !after
                .trim_start_matches(['.', ':'])
                .chars()
                .next()
                .is_some_and(id_char)
    })
}

fn parse_message<'a>(
    event: &'a Value,
    channel_id: &str,
    room_id: &str,
    is_group: bool,
    user: &User,
) -> Option<(ImInboundMessage, Option<&'a str>)> {
    let sender = event["sender"].as_str()?;
    if event["type"] != "m.room.message" || sender == user.user_id {
        return None;
    }
    let event_id = event["event_id"].as_str()?;
    let content = &event["content"];
    // Edits replace a previous event. Never auto-reply to m.notice (typically sent by bots).
    let relation = &content["m.relates_to"];
    if relation["rel_type"] == "m.replace" {
        return None;
    }
    let msgtype = content["msgtype"].as_str()?;
    let raw = content["body"].as_str().unwrap_or_default();
    let pending_attachments = match msgtype {
        "m.text" | "m.emote" => Vec::new(),
        "m.image" | "m.audio" | "m.file" | "m.video" => {
            matrix_attachment(content).into_iter().collect()
        }
        _ => return None,
    };
    let thread_id = relation["event_id"]
        .as_str()
        .filter(|root| relation["rel_type"] == "m.thread" && !root.is_empty());
    let mut reply_id = relation["m.in_reply_to"]["event_id"]
        .as_str()
        .filter(|id| !id.is_empty());
    let (body, quoted_text, quoted_sender) =
        if thread_id.is_some() && relation["is_falling_back"] == true {
            // A fallback for clients without threads is not a user-selected quote.
            reply_id = None;
            (strip_reply_fallback(raw).0, None, None)
        } else if reply_id.is_some() {
            strip_reply_fallback(raw)
        } else {
            (raw, None, None)
        };
    let mentions = &content["m.mentions"];
    let (direct_mention, is_at_all) = if mentions.is_object() {
        (
            mentions["user_ids"]
                .as_array()
                .is_some_and(|ids| ids.iter().any(|id| id == &user.user_id)),
            mentions["room"].as_bool().unwrap_or(false),
        )
    } else {
        (
            legacy_mention(body, &user.user_id) || legacy_mention(body, user.local_mention()),
            legacy_mention(body, "@room"),
        )
    };
    let body = body.trim();
    let body = if is_group && direct_mention && msgtype == "m.text" {
        // Only a leading, complete MXID is unambiguous. A display name or
        // attachment filename may also appear in the plain-text fallback.
        body.strip_prefix(&user.user_id)
            .map(|tail| tail.strip_prefix(':').unwrap_or(tail))
            .filter(|tail| tail.is_empty() || tail.starts_with(char::is_whitespace))
            .map(str::trim_start)
            .unwrap_or(body)
    } else {
        body
    };
    if body.is_empty() && pending_attachments.is_empty() && !(is_group && direct_mention) {
        return None;
    }
    Some((
        ImInboundMessage {
            channel_id: channel_id.to_owned(),
            platform: ImPlatform::Matrix,
            platform_message_id: event_id.to_owned(),
            chat_id: room_id.to_owned(),
            thread_key: thread_id
                .map_or_else(|| room_id.to_owned(), |root| format!("{room_id}:{root}")),
            thread_id: thread_id.map(str::to_owned),
            is_group,
            mentioned_bot: !is_group || direct_mention,
            is_at_all,
            quoted_text,
            quoted_sender,
            sender_id: sender.to_owned(),
            sender_name: None,
            text: body.to_owned(),
            attachments: Vec::new(),
            pending_attachments,
            reply_token: None,
            action_payload: None,
        },
        reply_id,
    ))
}

impl ImOutboundClient for Matrix {
    fn platform(&self) -> ImPlatform {
        ImPlatform::Matrix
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
            for chunk in outbound_markdown_chunks(self.platform(), text) {
                self.send_event(target, json!({ "msgtype": "m.notice", "body": chunk }))
                    .await?;
            }
            Ok(())
        })
    }

    fn send_typing<'a>(&'a self, target: &'a ImOutboundTarget) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let _ = self.typing(target, true).await;
        })
    }

    fn stop_typing<'a>(&'a self, target: &'a ImOutboundTarget) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let _ = self.typing(target, false).await;
        })
    }

    fn download_pending_attachment<'a>(
        &'a self,
        pending: &'a ImPendingAttachment,
        inbox_dir: &'a Path,
    ) -> BoxFuture<'a, Result<Option<ImInboundAttachment>, String>> {
        Box::pin(async move {
            let (server, media_id) =
                mxc_parts(&pending.url_or_key).ok_or("无效的 Matrix 媒体地址")?;
            let response = send_with_rate_limit_retry(self.server.request_with_timeout(
                Method::GET,
                &[
                    "_matrix", "client", "v1", "media", "download", server, media_id,
                ],
                IM_MEDIA_DOWNLOAD_TIMEOUT,
            ))
            .await
            .map_err(im_http_error)?;
            let response = match response.status() {
                StatusCode::NOT_FOUND
                | StatusCode::METHOD_NOT_ALLOWED
                | StatusCode::NOT_IMPLEMENTED => {
                    im_http_response(self.server.request_with_timeout(
                        Method::GET,
                        &["_matrix", "media", "v3", "download", server, media_id],
                        IM_MEDIA_DOWNLOAD_TIMEOUT,
                    ))
                    .await?
                }
                status if status.is_success() => response,
                status => return Err(format!("Matrix 媒体下载失败 ({status})")),
            };
            let mut pending = pending.clone();
            if pending.mime_type.is_none() {
                pending.mime_type = response
                    .headers()
                    .get(header::CONTENT_TYPE)
                    .and_then(|value| value.to_str().ok())
                    .map(str::to_owned);
            }
            let bytes = read_response_bytes_limited(response, IM_MAX_ATTACHMENT_BYTES).await?;
            save_pending_attachment(&pending, inbox_dir, &bytes).await
        })
    }

    fn send_media_file<'a>(
        &'a self,
        target: &'a ImOutboundTarget,
        file_path: &'a Path,
        caption: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let bytes = read_local_media(file_path, IM_MAX_UPLOAD_BYTES).await?;
            let name = file_path
                .file_name()
                .ok_or("Matrix 附件缺少文件名")?
                .to_string_lossy();
            let mime = super::media_mime(file_path, &bytes);
            let upload: Value = im_http_json(
                self.server
                    .request_with_query_and_timeout(
                        Method::POST,
                        &["_matrix", "media", "v3", "upload"],
                        &[("filename", &name)],
                        IM_MEDIA_UPLOAD_TIMEOUT,
                    )
                    .header(header::CONTENT_TYPE, mime.as_str())
                    .body(bytes),
            )
            .await?;
            let uri = upload["content_uri"]
                .as_str()
                .filter(|uri| mxc_parts(uri).is_some())
                .ok_or("Matrix 未返回有效的媒体地址")?;
            let msgtype = match mime.split_once('/') {
                Some(("image", _)) => "m.image",
                Some(("audio", _)) => "m.audio",
                Some(("video", _)) => "m.video",
                _ => "m.file",
            };
            let chunks = outbound_markdown_chunks(self.platform(), caption.unwrap_or_default());
            let mut chunks = chunks.iter();
            self.send_event(
                target,
                json!({
                    "msgtype": msgtype,
                    "body": chunks.next().map_or(name.as_ref(), String::as_str),
                    "filename": name,
                    "url": uri,
                    "info": { "mimetype": mime },
                }),
            )
            .await?;
            for chunk in chunks {
                self.send_event(target, json!({ "msgtype": "m.notice", "body": chunk }))
                    .await?;
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    const PNG: &[u8] = include_bytes!("../../../../src-tauri/icons/32x32.png");

    use axum::{
        body::to_bytes,
        extract::{Query, Request, State},
        http::HeaderMap,
        response::{IntoResponse, Response},
        routing::get,
        Json, Router,
    };

    use super::super::{mock_http, spawn_adapter, test_runtime_context};
    use super::*;

    const BOT: &str = "@bot:example.org";

    fn settings(url: &reqwest::Url) -> (ImPlatformOptions, ImChannelSecrets) {
        (
            ImPlatformOptions {
                server_url: Some(url.to_string()),
                ..Default::default()
            },
            ImChannelSecrets {
                bot_token: Some("test-token".into()),
                ..Default::default()
            },
        )
    }

    fn client(url: &reqwest::Url) -> Matrix {
        let (options, secrets) = settings(url);
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        Matrix {
            server: AuthenticatedServer::new(http, &options, &secrets, ImPlatform::Matrix).unwrap(),
            identity: OnceCell::new(),
        }
    }

    fn target(is_group: bool) -> ImOutboundTarget {
        ImOutboundTarget {
            chat_id: "!room/segment:example.org".into(),
            thread_id: None,
            is_group,
            reply_to_message_id: Some("$quoted".into()),
            reply_token: None,
        }
    }

    fn message(id: &str, sender: &str, content: Value) -> Value {
        json!({"type":"m.room.message","event_id":id,"sender":sender,"content":content})
    }

    async fn whoami(headers: HeaderMap) -> Response {
        match headers
            .get("authorization")
            .and_then(|value| value.to_str().ok())
        {
            Some("Bearer test-token") => Json(json!({ "user_id": BOT })).into_response(),
            _ => StatusCode::UNAUTHORIZED.into_response(),
        }
    }

    async fn next(events: &mut mpsc::UnboundedReceiver<AdapterEvent>) -> AdapterEvent {
        tokio::time::timeout(Duration::from_secs(5), events.recv())
            .await
            .unwrap()
            .unwrap()
    }

    #[test]
    fn matrix_addresses_respect_explicit_mentions_and_server_boundaries() {
        let user = User {
            user_id: BOT.into(),
        };
        for (body, direct) in [
            (
                "@bot2 @bot-more @bot:example.org.uk @bot:elsewhere @roommate mail@bot",
                false,
            ),
            ("@alice, @bot:example.org hello", true),
            ("hello @bot", true),
        ] {
            let event = message(
                "$msg",
                "@alice:example.org",
                json!({"msgtype":"m.text","body":body}),
            );
            let (msg, _) = parse_message(&event, "channel", "room", true, &user).unwrap();
            assert_eq!(
                (msg.mentioned_bot, msg.is_at_all),
                (direct, false),
                "{body}"
            );
        }
        let event = message(
            "$msg",
            "@alice:example.org",
            json!({
                "msgtype":"m.text", "body":"@bot @room", "m.mentions":{"user_ids":["@bot:elsewhere"]}
            }),
        );
        let (msg, _) = parse_message(&event, "channel", "room", true, &user).unwrap();
        assert!(!msg.mentioned_bot && !msg.is_at_all);
    }

    #[test]
    fn matrix_leading_bot_address_keeps_commands_and_bare_mentions_usable() {
        let user = User {
            user_id: BOT.into(),
        };
        for (body, expected) in [
            ("@bot:example.org: /help", "/help"),
            ("@bot:example.org", ""),
            (
                "@bot:example.org @alice:example.org 看一下",
                "@alice:example.org 看一下",
            ),
            ("@bot:example.org.uk /help", "@bot:example.org.uk /help"),
        ] {
            let event = message(
                "$id",
                "@alice:example.org",
                json!({
                    "msgtype":"m.text","body":body,"m.mentions":{"user_ids":[BOT]}
                }),
            );
            let (msg, _) = parse_message(&event, "channel", "room", true, &user).unwrap();
            assert!(msg.mentioned_bot);
            assert_eq!(msg.text, expected);
        }
        let file = message(
            "$file",
            "@alice:example.org",
            json!({
                "msgtype":"m.file","body":BOT,"m.mentions":{"user_ids":[BOT]},"url":"mxc://example.org/file"
            }),
        );
        let (msg, _) = parse_message(&file, "channel", "room", true, &user).unwrap();
        assert_eq!(msg.text, BOT);
        assert_eq!(msg.pending_attachments.len(), 1);
    }

    #[test]
    fn matrix_automated_notices_cannot_start_a_reply_loop() {
        let user = User {
            user_id: BOT.into(),
        };
        let event = message(
            "$notice",
            "@auto:example.org",
            json!({
                "msgtype":"m.notice", "body":"hello", "m.mentions":{"user_ids":[BOT]}
            }),
        );
        for group in [true, false] {
            assert!(parse_message(&event, "channel", "room", group, &user).is_none());
        }
    }

    #[test]
    fn matrix_edits_do_not_replay_a_turn() {
        let user = User {
            user_id: BOT.into(),
        };
        let event = message(
            "$edit",
            "@alice:example.org",
            json!({
                "msgtype":"m.text", "body":"* @bot hi", "m.relates_to":{"rel_type":"m.replace","event_id":"$first"},
                "m.new_content":{"msgtype":"m.text","body":"@bot hi"}
            }),
        );
        assert!(parse_message(&event, "channel", "room", true, &user).is_none());
    }

    #[tokio::test]
    async fn sync_skips_history_and_routes_live_messages_using_cached_counts_and_mentions() {
        let app = Router::new()
            .route("/_matrix/client/v3/account/whoami", get(whoami))
            .route("/_matrix/client/v3/sync", get(|headers: HeaderMap, Query(query): Query<HashMap<String, String>>| async move {
                assert_eq!(headers["authorization"], "Bearer test-token");
                match query.get("since").map(String::as_str) {
                    None => {
                        assert_eq!(query["timeout"], "0");
                        assert_eq!(serde_json::from_str::<Value>(&query["filter"]).unwrap()["room"]["timeline"]["limit"], 0);
                        Json(json!({"next_batch":"s+1","rooms":{"join":{
                            "!dm:example.org": {
                                "summary": {"m.joined_member_count":2,"m.invited_member_count":0},
                                "timeline": {"events": [message("$old", "@alice:example.org", json!({"msgtype":"m.text","body":"old"}))]}
                            },
                            "!group:example.org": {"summary":{"m.joined_member_count":2,"m.invited_member_count":1}}
                        }}}))
                    }
                    Some("s+1") => {
                        assert_eq!(query["timeout"], "30000");
                        let inc_filter = serde_json::from_str::<Value>(&query["filter"]).unwrap();
                        assert_eq!(inc_filter["presence"]["types"], json!([]));
                        assert_eq!(inc_filter["room"]["ephemeral"]["types"], json!([]));
                        Json(json!({"next_batch":"s2","rooms":{"join":{
                            "!dm:example.org": {"timeline":{"events":[
                                message("$dm", "@alice:example.org", json!({"msgtype":"m.text","body":"private"})),
                                message("$self", BOT, json!({"msgtype":"m.text","body":"echo"}))
                            ]}},
                            "!group:example.org": {"summary":{"m.joined_member_count":2},"timeline":{"events":[
                                message("$mention", "@alice:example.org", json!({"msgtype":"m.text","body":"hi","m.mentions":{"user_ids":[BOT],"room":true}})),
                                message("$all", "@alice:example.org", json!({"msgtype":"m.emote","body":"waves @room"})),
                                message("$fallback", "@alice:example.org", json!({
                                    "msgtype":"m.text","body":"> <@bob:example.org> first line\n> second line\n\nhello @bot",
                                    "m.relates_to":{"m.in_reply_to":{"event_id":"$fallback-quote"}}
                                })),
                                message("$reply", "@alice:example.org", json!({
                                    "msgtype":"m.text","body":"continue",
                                    "m.relates_to":{"m.in_reply_to":{"event_id":"$our-message"}}
                                })),
                                message("$no-ping", "@alice:example.org", json!({
                                    "msgtype":"m.text","body":"continue","m.mentions":{},
                                    "m.relates_to":{"m.in_reply_to":{"event_id":"$our-message"}}
                                })),
                                message("$forged", "@alice:example.org", json!({
                                    "msgtype":"m.text","body":format!("> <{BOT}> hello\n\ncontinue"),
                                    "m.relates_to":{"m.in_reply_to":{"event_id":"$lookup-quote"}}
                                })),
                                message("$lookup", "@alice:example.org", json!({
                                    "msgtype":"m.text","body":"hello @bot:example.org",
                                    "m.relates_to":{"m.in_reply_to":{"event_id":"$lookup-quote"}}
                                }))
                            ]}}
                        }}}))
                    }
                    Some("s2") => std::future::pending().await,
                    _ => panic!("unexpected Matrix cursor"),
                }
            }))
            .route("/_matrix/client/v3/rooms/{room}/event/{event}", get(
                |axum::extract::Path((room, event)): axum::extract::Path<(String, String)>| async move {
                    if event == "$our-message" {
                        return Json(json!({"sender":BOT,"content":{"body":"bot message"}}));
                    }
                    assert_eq!((room.as_str(), event.as_str()), ("!group:example.org", "$lookup-quote"));
                    Json(json!({"sender":"@carol:example.org","content":{"body":"server quote"}}))
                }
            ));
        let url = mock_http(app).await;
        let (options, secrets) = settings(&url);
        let (tx, mut rx) = mpsc::unbounded_channel();
        let cancel = CancellationToken::new();
        let _outbound = spawn_adapter(
            test_runtime_context(ImPlatform::Matrix, options, secrets, Default::default()),
            tx,
            cancel.clone(),
        )
        .unwrap();
        assert!(
            matches!(next(&mut rx).await, AdapterEvent::CursorUpdate { key, value } if key == "matrix_since" && value == "s+1")
        );
        assert!(
            matches!(next(&mut rx).await, AdapterEvent::Status { status: ImChannelStatus::Connected, bot_username: Some(name), .. } if name == BOT)
        );
        let mut inbound = HashMap::new();
        loop {
            match next(&mut rx).await {
                AdapterEvent::Inbound(message) => {
                    inbound.insert(message.platform_message_id.clone(), message);
                }
                AdapterEvent::CursorUpdate { key, value } => {
                    assert_eq!((key.as_str(), value.as_str()), ("matrix_since", "s2"));
                    break;
                }
                event => panic!("unexpected Matrix event: {event:?}"),
            }
        }
        assert_eq!(inbound.len(), 8);
        assert!(!inbound["$no-ping"].mentioned_bot);
        assert_eq!(
            inbound["$forged"].quoted_sender.as_deref(),
            Some("@carol:example.org")
        );
        assert!(!inbound["$forged"].mentioned_bot);
        assert!(inbound["$reply"].mentioned_bot);
        assert!(!inbound["$dm"].is_group && inbound["$dm"].mentioned_bot);
        assert_eq!(inbound["$dm"].sender_id, "@alice:example.org");
        assert_eq!(inbound["$dm"].chat_id, "!dm:example.org");
        assert!(
            inbound["$mention"].is_group
                && inbound["$mention"].mentioned_bot
                && inbound["$mention"].is_at_all
        );
        assert!(inbound["$all"].is_at_all && !inbound["$all"].mentioned_bot);
        assert_eq!(inbound["$fallback"].text, "hello @bot");
        assert!(inbound["$fallback"].mentioned_bot);
        assert_eq!(
            inbound["$fallback"].quoted_text.as_deref(),
            Some("first line\nsecond line")
        );
        assert_eq!(
            inbound["$fallback"].quoted_sender.as_deref(),
            Some("@bob:example.org")
        );
        assert!(inbound["$lookup"].mentioned_bot);
        assert_eq!(
            inbound["$lookup"].quoted_text.as_deref(),
            Some("server quote")
        );
        assert_eq!(
            inbound["$lookup"].quoted_sender.as_deref(),
            Some("@carol:example.org")
        );
        cancel.cancel();
        assert!(tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn resumed_sync_recovers_room_size_when_server_omits_unchanged_summary() {
        let app = Router::new()
            .route("/_matrix/client/v3/account/whoami", get(whoami))
            .route("/_matrix/client/v3/sync", get(|Query(query): Query<HashMap<String, String>>| async move {
                assert_eq!(query["timeout"], "30000");
                match query["since"].as_str() {
                    "saved" => Json(json!({"next_batch":"live","rooms":{"join":{
                        "!dm:example.org":{"timeline":{"events":[
                            message("$new", "@alice:example.org", json!({"msgtype":"m.text","body":"hello"}))
                        ]}}
                    }}})),
                    "live" => std::future::pending().await,
                    _ => panic!("unexpected Matrix cursor"),
                }
            }))
            .route("/_matrix/client/v3/rooms/!dm:example.org/members", get(
                |headers: HeaderMap, Query(query): Query<HashMap<String, String>>| async move {
                    assert_eq!(headers["authorization"], "Bearer test-token");
                    assert_eq!(query["at"], "live");
                    assert_eq!(query["membership"], "join");
                    Json(json!({"chunk":[
                        {"state_key":BOT,"content":{"membership":"join"}},
                        {"state_key":"@alice:example.org","content":{"membership":"join"}},
                        {"state_key":"@bob:example.org","content":{"membership":"leave"}}
                    ]}))
                }
            ));
        let url = mock_http(app).await;
        let (options, secrets) = settings(&url);
        let mut ctx =
            test_runtime_context(ImPlatform::Matrix, options, secrets, Default::default());
        ctx.initial_cursor = Some("saved".into());
        let (tx, mut rx) = mpsc::unbounded_channel();
        let cancel = CancellationToken::new();
        let _outbound = spawn_adapter(ctx, tx, cancel.clone()).unwrap();
        assert!(matches!(
            next(&mut rx).await,
            AdapterEvent::Status {
                status: ImChannelStatus::Connected,
                ..
            }
        ));
        assert!(
            matches!(next(&mut rx).await, AdapterEvent::Inbound(message) if !message.is_group && message.platform_message_id == "$new")
        );
        assert!(
            matches!(next(&mut rx).await, AdapterEvent::CursorUpdate { value, .. } if value == "live")
        );
        cancel.cancel();
    }

    #[tokio::test]
    async fn http_whoami_text_and_typing_send_encoded_rooms_and_unique_transactions() {
        async fn put(
            State(tx): State<mpsc::UnboundedSender<(String, Value)>>,
            request: Request,
        ) -> StatusCode {
            assert_eq!(request.method(), Method::PUT);
            assert_eq!(request.headers()["authorization"], "Bearer test-token");
            let path = request.uri().path().to_owned();
            let body = to_bytes(request.into_body(), 32 * 1024).await.unwrap();
            tx.send((path, serde_json::from_slice(&body).unwrap()))
                .unwrap();
            StatusCode::OK
        }
        let (tx, mut requests) = mpsc::unbounded_channel();
        let mut url = mock_http(
            Router::new()
                .route("/relay/_matrix/client/v3/account/whoami", get(whoami))
                .fallback(put)
                .with_state(tx),
        )
        .await;
        url.set_path("/relay///");
        let client = client(&url);
        let (options, mut secrets) = settings(&url);
        let result = test_connection(&client.server.http, &secrets, &options).await;
        assert!(result.ok);
        assert_eq!(result.bot_username.as_deref(), Some(BOT));
        secrets.bot_token = Some("denied".into());
        let result = test_connection(&client.server.http, &secrets, &options).await;
        assert!(!result.ok && result.message.contains("401"));

        client
            .send_text(&target(true), &"界".repeat(3801))
            .await
            .unwrap();
        client.send_text(&target(false), "DM").await.unwrap();
        client.send_typing(&target(true)).await;
        client.stop_typing(&target(true)).await;
        let mut transactions = std::collections::HashSet::new();
        for (raw, group) in [
            ("界".repeat(3800), true),
            ("界".into(), true),
            ("DM".into(), false),
        ] {
            let (path, body) = requests.try_recv().unwrap();
            let (room, transaction) = path
                .strip_prefix("/relay/_matrix/client/v3/rooms/")
                .unwrap()
                .split_once("/send/m.room.message/")
                .unwrap();
            assert!(room.contains("%2F") && !room.contains('/'));
            assert!(Uuid::parse_str(transaction).is_ok());
            assert!(transactions.insert(transaction.to_owned()));
            let mut expected = json!({"msgtype":"m.notice","body":raw});
            if group {
                expected["m.relates_to"] = json!({"m.in_reply_to":{"event_id":"$quoted"}});
            }
            assert_eq!(body, expected);
        }
        for expected in [
            json!({"typing":true,"timeout":10000}),
            json!({"typing":false}),
        ] {
            let (path, body) = requests.try_recv().unwrap();
            assert!(path.starts_with("/relay/_matrix/client/v3/rooms/"));
            assert!(path.ends_with("/typing/@bot:example.org"));
            assert_eq!(body, expected);
        }
        assert!(requests.try_recv().is_err());
    }

    #[tokio::test]
    async fn matrix_thread_root_survives_quoted_reply_and_follow_up() {
        let user = User {
            user_id: BOT.into(),
        };
        let event = message(
            "$post",
            "@alice:example.org",
            json!({
                "msgtype":"m.text","body":"@bot hi",
                "m.relates_to":{
                    "rel_type":"m.thread","event_id":"$root","is_falling_back":true,
                    "m.in_reply_to":{"event_id":"$previous"}
                }
            }),
        );
        let (msg, quote) = parse_message(&event, "channel", "!room", true, &user).unwrap();
        assert_eq!(msg.thread_key, "!room:$root");
        assert_eq!(msg.thread_id.as_deref(), Some("$root"));
        assert_eq!(quote, None);
        let (tx, mut requests) = mpsc::unbounded_channel();
        let url = mock_http(
            Router::new().fallback(move |Json(body): Json<Value>| async move {
                tx.send(body).unwrap();
                StatusCode::OK
            }),
        )
        .await;
        let client = client(&url);
        let mut destination = ImOutboundTarget {
            chat_id: msg.chat_id,
            thread_id: msg.thread_id,
            reply_to_message_id: Some(msg.platform_message_id),
            ..target(true)
        };
        client.send_text(&destination, "one").await.unwrap();
        destination.reply_to_message_id = None;
        client.send_text(&destination, "two").await.unwrap();
        assert_eq!(
            requests.try_recv().unwrap()["m.relates_to"],
            json!({
                "rel_type":"m.thread", "event_id":"$root", "m.in_reply_to":{"event_id":"$post"}
            })
        );
        assert_eq!(
            requests.try_recv().unwrap()["m.relates_to"],
            json!({
                "rel_type":"m.thread", "event_id":"$root"
            })
        );
    }

    #[tokio::test]
    async fn matrix_attachment_quote_fetches_original_and_caption_after_legacy_fallback() {
        let server = mock_http(Router::new().fallback(||async{
            Json(json!({"event_id":"$media","sender":"@bob:example.org","type":"m.room.message","content":{
                "msgtype":"m.file","url":"mxc://example.org/file","filename":"报告.pdf",
                "body":"这是报告","info":{"mimetype":"application/pdf"}
            }}))
        })).await;
        let event = message(
            "$id",
            "@alice:example.org",
            json!({
                "msgtype":"m.text","body":"> <@bob:example.org> 报告\n\n请总结",
                "m.relates_to":{"m.in_reply_to":{"event_id":"$media"}}
            }),
        );
        let user = User {
            user_id: BOT.into(),
        };
        let (mut msg, reply_id) = parse_message(&event, "c", "room", true, &user).unwrap();
        client(&server)
            .load_quote(&mut msg, reply_id.unwrap(), None)
            .await;
        assert_eq!(msg.text, "请总结");
        assert_eq!(msg.quoted_text.as_deref(), Some("这是报告"));
        assert_eq!(msg.pending_attachments.len(), 1);
        assert_eq!(msg.pending_attachments[0].file_name, "报告.pdf");
    }

    #[tokio::test]
    async fn matrix_attachment_receipt_requires_an_event_id() {
        let server = mock_http(Router::new().fallback(|request: Request| async move {
            if request.method() == Method::POST {
                Json(json!({"content_uri":"mxc://example.org/media"}))
            } else {
                Json(json!({"errcode":"M_FORBIDDEN"}))
            }
        }))
        .await;
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("archive.zip");
        std::fs::write(&file, b"PK\x03\x04").unwrap();
        let error = client(&server)
            .send_media_file(&target(true), &file, None)
            .await
            .unwrap_err();
        assert!(super::super::is_uncertain_delivery(&error));
    }

    #[tokio::test]
    async fn matrix_uploads_audio_and_video_as_playable_events_in_the_original_thread() {
        let (tx, mut requests) = mpsc::unbounded_channel();
        let url = mock_http(Router::new().fallback(move |request: Request| {
            let tx = tx.clone();
            async move {
                let method = request.method().clone();
                let mime = request.headers()["content-type"]
                    .to_str()
                    .unwrap()
                    .to_owned();
                let bytes = to_bytes(request.into_body(), 4096).await.unwrap();
                tx.send((mime, bytes)).unwrap();
                if method == Method::POST {
                    Json(json!({"content_uri":"mxc://example.org/file"}))
                } else {
                    Json(json!({"event_id":"$sent"}))
                }
            }
        }))
        .await;
        let client = client(&url);
        let mut target = target(true);
        target.thread_id = Some("$root".into());
        let dir = tempfile::tempdir().unwrap();
        for (name, mime, kind) in [
            ("one.mp3", "audio/mpeg", "m.audio"),
            ("two.MP4", "video/mp4", "m.video"),
            ("报告.pdf", "application/pdf", "m.file"),
        ] {
            let path = dir.path().join(name);
            std::fs::write(&path, b"payload").unwrap();
            client.send_media_file(&target, &path, None).await.unwrap();
            let (content_type, bytes) = requests.try_recv().unwrap();
            assert_eq!(content_type, mime);
            assert_eq!(bytes.as_ref(), b"payload");
            let (_, body) = requests.try_recv().unwrap();
            let content: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(content["msgtype"], kind);
            assert_eq!(content["info"]["mimetype"], mime);
            assert_eq!(content["filename"], name);
            assert_eq!(content["url"], "mxc://example.org/file");
            assert_eq!(content["m.relates_to"]["event_id"], "$root");
        }
    }

    #[tokio::test]
    async fn media_uses_authenticated_download_fallback_and_uploads_images() {
        async fn handle(request: Request) -> Response {
            assert_eq!(request.headers()["authorization"], "Bearer test-token");
            match (request.method(), request.uri().path()) {
                (&Method::GET, "/_matrix/client/v1/media/download/media.example.org/png1") => {
                    StatusCode::NOT_FOUND.into_response()
                }
                (&Method::GET, "/_matrix/media/v3/download/media.example.org/png1") => {
                    ([(header::CONTENT_TYPE, "image/png")], PNG).into_response()
                }
                (&Method::POST, "/_matrix/media/v3/upload") => {
                    let query = request.uri().query().unwrap();
                    assert_eq!(query, "filename=picture+1.png");
                    assert_eq!(request.headers()["content-type"], "image/png");
                    assert_eq!(
                        to_bytes(request.into_body(), 4096).await.unwrap().as_ref(),
                        PNG
                    );
                    Json(json!({"content_uri":"mxc://example.org/upload1"})).into_response()
                }
                (&Method::PUT, path) if path.contains("/send/m.room.message/") => {
                    let body = to_bytes(request.into_body(), 4096).await.unwrap();
                    assert_eq!(
                        serde_json::from_slice::<Value>(&body).unwrap(),
                        json!({
                            "msgtype":"m.image","body":"caption","filename":"picture 1.png",
                            "url":"mxc://example.org/upload1","info":{"mimetype":"image/png"},
                        })
                    );
                    Json(json!({"event_id":"$sent"})).into_response()
                }
                _ => StatusCode::BAD_REQUEST.into_response(),
            }
        }
        let url = mock_http(Router::new().fallback(handle)).await;
        let client = client(&url);
        let inbound = message(
            "$image",
            "@alice:example.org",
            json!({
                "msgtype":"m.image","body":"picture 1.png","url":"mxc://media.example.org/png1"
            }),
        );
        let user = User {
            user_id: BOT.into(),
        };
        let (message, _) =
            parse_message(&inbound, "channel", "!room:example.org", true, &user).unwrap();
        let pending = &message.pending_attachments[0];
        assert_eq!(pending.kind, "image");
        let inbox = tempfile::tempdir().unwrap();
        let downloaded = client
            .download_pending_attachment(pending, inbox.path())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(downloaded.file_name, "picture 1.png");
        assert_eq!(downloaded.mime_type.as_deref(), Some("image/png"));
        assert_eq!(std::fs::read(downloaded.local_path).unwrap(), PNG);
        let upload = inbox.path().join("picture 1.png");
        std::fs::write(&upload, PNG).unwrap();
        client
            .send_media_file(&target(false), &upload, Some("caption"))
            .await
            .unwrap();
    }
}
