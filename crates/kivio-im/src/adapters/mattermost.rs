//! Mattermost REST API v4 and outbound WebSocket connection.

use std::{path::Path, sync::Arc, time::Duration};

use futures::StreamExt;
use reqwest::{multipart, Method};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    sync::{mpsc, OnceCell},
    time::{interval_at, Instant, MissedTickBehavior},
};
use tokio_tungstenite::{tungstenite::Message, WebSocketStream};
use tokio_util::sync::CancellationToken;

use super::super::{
    format::outbound_markdown_chunks,
    types::{
        ImChannelSecrets, ImInboundAttachment, ImInboundMessage, ImOutboundTarget,
        ImPendingAttachment, ImPlatform, ImPlatformOptions, ImTestResult,
    },
};
use super::{
    connection_test_result, emit_connected, im_http_json, im_http_response, read_local_media,
    read_response_bytes_limited, reconnect_websocket, save_pending_attachment, ws, AdapterEvent,
    AuthenticatedServer, BoxFuture, ChannelRuntimeContext, ImOutboundClient,
    IM_MAX_ATTACHMENT_BYTES, IM_MAX_UPLOAD_BYTES, IM_MEDIA_DOWNLOAD_TIMEOUT,
    IM_MEDIA_UPLOAD_TIMEOUT,
};

const HEARTBEAT: Duration = Duration::from_secs(30);
const LIVENESS_TIMEOUT: Duration = Duration::from_secs(90);
const AUTH_TIMEOUT: Duration = Duration::from_secs(20);
const QUOTE_TIMEOUT: Duration = Duration::from_secs(3);

struct Mattermost {
    server: AuthenticatedServer,
    identity: OnceCell<User>,
}

#[derive(Deserialize)]
struct User {
    id: String,
    username: String,
}

#[derive(Deserialize)]
struct PostedData<'a> {
    post: &'a str,
    channel_type: &'a str,
    sender_name: Option<&'a str>,
}

#[derive(Deserialize)]
struct Post {
    id: String,
    channel_id: String,
    user_id: String,
    #[serde(default)]
    message: String,
    #[serde(default, rename = "type")]
    post_type: String,
    #[serde(default)]
    root_id: String,
    file_ids: Option<Vec<String>>,
}

#[derive(Deserialize)]
struct FileInfo {
    name: String,
    mime_type: Option<String>,
    size: Option<u64>,
}

async fn current_user(server: &AuthenticatedServer) -> Result<User, String> {
    let user: User =
        im_http_json(server.request(Method::GET, &["api", "v4", "users", "me"])).await?;
    if user.id.is_empty() || user.username.is_empty() {
        return Err("Mattermost 未返回机器人 ID 或用户名".into());
    }
    Ok(user)
}

pub async fn test_connection(
    http: &reqwest::Client,
    secrets: &ImChannelSecrets,
    options: &ImPlatformOptions,
) -> ImTestResult {
    let result = async {
        let server =
            AuthenticatedServer::new(http.clone(), options, secrets, ImPlatform::Mattermost)?;
        Ok(current_user(&server).await?.username)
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
        ImPlatform::Mattermost,
    )?;
    let client = Arc::new(Mattermost {
        server,
        identity: OnceCell::new(),
    });
    let inbound = Arc::clone(&client);
    let host = Arc::clone(&ctx.host);
    host.runtime_handle().spawn(async move {
        reconnect_websocket(&events, cancel, || {
            inbound.connect(host.as_ref(), &ctx.config.id, &events)
        })
        .await;
    });
    Ok(client)
}

impl Mattermost {
    async fn identity(&self) -> Result<&User, String> {
        self.identity
            .get_or_try_init(|| current_user(&self.server))
            .await
    }

    async fn connect(
        &self,
        host: &dyn crate::host::ImBotHost,
        channel_id: &str,
        events: &mpsc::UnboundedSender<AdapterEvent>,
    ) -> Result<(), String> {
        let user = self.identity().await?;
        let mut url = self.server.url(&["api", "v4", "websocket"]);
        let ws_scheme = if url.scheme() == "https" { "wss" } else { "ws" };
        url.set_scheme(ws_scheme)
            .map_err(|_| "无效的 Mattermost WebSocket 地址")?;
        let socket = ws::connect_ws(host, url.as_str()).await?;
        self.drive_socket(socket, user, channel_id, events).await
    }

    async fn drive_socket<S: AsyncRead + AsyncWrite + Unpin>(
        &self,
        mut socket: WebSocketStream<S>,
        user: &User,
        channel_id: &str,
        events: &mpsc::UnboundedSender<AdapterEvent>,
    ) -> Result<(), String> {
        ws::send_timed(
            &mut socket,
            Message::text(
                json!({
                    "seq": 1, "action": "authentication_challenge",
                    "data": { "token": self.server.token },
                })
                .to_string(),
            ),
        )
        .await?;
        let mut connected = false;
        let auth_deadline = tokio::time::sleep(AUTH_TIMEOUT);
        tokio::pin!(auth_deadline);
        let mut last_activity = Instant::now();
        let mut heartbeat = interval_at(last_activity + HEARTBEAT, HEARTBEAT);
        heartbeat.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut seq = 2;
        loop {
            let frame = tokio::select! {
                _ = &mut auth_deadline, if !connected => return Err("Mattermost WebSocket 认证超时".into()),
                _ = tokio::time::sleep_until(last_activity + LIVENESS_TIMEOUT), if connected => {
                    ws::close_timed(&mut socket).await;
                    return Err("Mattermost WebSocket 心跳响应超时".into());
                }
                _ = heartbeat.tick(), if connected => {
                    ws::send_timed(
                        &mut socket,
                        Message::text(json!({ "seq": seq, "action": "ping" }).to_string()),
                    )
                    .await?;
                    seq += 1;
                    continue;
                }
                frame = socket.next() => frame,
            };
            let frame = frame
                .ok_or("Mattermost WebSocket 已断开")?
                .map_err(|err| err.to_string())?;
            let raw = match frame {
                Message::Text(text) => {
                    last_activity = Instant::now();
                    text
                }
                Message::Ping(_) => {
                    last_activity = Instant::now();
                    ws::flush_timed(&mut socket).await?;
                    continue;
                }
                Message::Pong(_) => {
                    last_activity = Instant::now();
                    continue;
                }
                Message::Close(_) => return Err("Mattermost WebSocket 已断开".into()),
                _ => continue,
            };
            let Ok(event) = serde_json::from_str::<Value>(&raw) else {
                continue;
            };
            if !connected {
                if event["event"] == "hello" || event["status"] == "OK" {
                    emit_connected(events, &user.username);
                    connected = true;
                    last_activity = Instant::now();
                } else if event["status"] == "FAIL" {
                    return Err("Mattermost WebSocket 认证失败".into());
                }
                continue;
            }
            let Some(mut message) = parse_posted(&event, channel_id, user) else {
                continue;
            };
            if let Some(root_id) = message
                .thread_id
                .as_ref()
                .filter(|id| *id != &message.platform_message_id)
            {
                let quote: Result<Value, String> = im_http_json(
                    self.server
                        .request(Method::GET, &["api", "v4", "posts", root_id])
                        .timeout(QUOTE_TIMEOUT),
                )
                .await;
                message.quoted_text = quote.ok().and_then(|post| {
                    post["message"]
                        .as_str()
                        .filter(|text| !text.is_empty())
                        .map(str::to_owned)
                });
            }
            if events.send(AdapterEvent::Inbound(message)).is_err() {
                return Ok(());
            }
        }
    }

    async fn post(
        &self,
        target: &ImOutboundTarget,
        text: &str,
        file_id: Option<&str>,
    ) -> Result<(), String> {
        let mut body = json!({ "channel_id": target.chat_id, "message": text });
        if target.is_group {
            if let Some(root_id) = target
                .thread_id
                .as_ref()
                .or(target.reply_to_message_id.as_ref())
            {
                body["root_id"] = json!(root_id);
            }
        }
        if let Some(file_id) = file_id {
            body["file_ids"] = json!([file_id]);
        }
        let response = im_http_response(
            self.server
                .request(Method::POST, &["api", "v4", "posts"])
                .json(&body),
        )
        .await?;
        if let Some(file_id) = file_id {
            let post: Value = response
                .json()
                .await
                .map_err(|_| super::uncertain_delivery("Mattermost 附件回执无效"))?;
            if !post["id"].as_str().is_some_and(|id| !id.is_empty())
                || !post["file_ids"]
                    .as_array()
                    .is_some_and(|ids| ids.iter().any(|id| id == file_id))
            {
                return Err(super::uncertain_delivery("Mattermost 未确认附件已发送"));
            }
        }
        Ok(())
    }
}

fn extract_mentions(raw: &str, username: &str, wait_on_bare: bool) -> (String, bool, bool) {
    let username_char = |ch: char| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-');
    let mut mentions = Vec::new();
    let mut at_all = false;
    for (start, _) in raw.match_indices('@') {
        if raw[..start].chars().next_back().is_some_and(username_char) {
            continue;
        }
        let tail = &raw[start + 1..];
        let name = tail
            .split(|ch| !username_char(ch))
            .next()
            .unwrap_or_default()
            .trim_end_matches('.');
        if ["all", "channel", "here"]
            .iter()
            .any(|tag| name.eq_ignore_ascii_case(tag))
        {
            at_all = true;
        } else if !name.is_empty() {
            let end = start + 1 + name.len();
            let peer = (!name.eq_ignore_ascii_case(username)).then_some(&raw[start..end]);
            mentions.push((start, end, peer));
        }
    }
    let (text, direct) = super::clean_mentions(raw, mentions, wait_on_bare);
    (text, direct, at_all)
}

fn parse_posted(event: &Value, channel_id: &str, user: &User) -> Option<ImInboundMessage> {
    if event["event"] != "posted" {
        return None;
    }
    let data = PostedData::deserialize(event.get("data")?).ok()?;
    let post: Post = serde_json::from_str(data.post).ok()?;
    if post.user_id == user.id || !post.post_type.is_empty() {
        return None;
    }
    let is_group = data.channel_type != "D";
    let pending_attachments: Vec<_> = post
        .file_ids
        .unwrap_or_default()
        .into_iter()
        .filter(|id| !id.is_empty())
        .map(|id| ImPendingAttachment {
            file_name: id.clone(),
            mime_type: None,
            url_or_key: id,
            aes_key: None,
            kind: "file".into(),
            extra: Value::Null,
        })
        .collect();
    let (text, direct, is_at_all) = extract_mentions(
        &post.message,
        &user.username,
        is_group && pending_attachments.is_empty() && post.root_id.is_empty(),
    );
    let mentioned_bot = !is_group || direct;
    if text.is_empty() && pending_attachments.is_empty() && !(is_group && mentioned_bot) {
        return None;
    }
    // Only the first outgoing bubble has reply_to_message_id. Keep the root for the whole turn.
    let thread_id = if post.root_id.is_empty() {
        is_group.then(|| post.id.clone())
    } else {
        Some(post.root_id)
    };
    let thread_key = if is_group {
        let root = thread_id.as_deref().unwrap_or(&post.id);
        format!("{}:{root}", post.channel_id)
    } else {
        post.channel_id.clone()
    };
    Some(ImInboundMessage {
        channel_id: channel_id.to_owned(),
        platform: ImPlatform::Mattermost,
        platform_message_id: post.id,
        chat_id: post.channel_id,
        thread_key,
        thread_id,
        is_group,
        mentioned_bot,
        is_at_all,
        quoted_text: None,
        quoted_sender: None,
        sender_id: post.user_id,
        sender_name: data
            .sender_name
            .map(|s| s.trim_start_matches('@'))
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        text,
        attachments: Vec::new(),
        pending_attachments,
        reply_token: None,
        action_payload: None,
    })
}

impl ImOutboundClient for Mattermost {
    fn platform(&self) -> ImPlatform {
        ImPlatform::Mattermost
    }

    fn send_text<'a>(
        &'a self,
        target: &'a ImOutboundTarget,
        text: &'a str,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            for chunk in outbound_markdown_chunks(self.platform(), text) {
                self.post(target, &chunk, None).await?;
            }
            Ok(())
        })
    }

    fn send_typing<'a>(&'a self, target: &'a ImOutboundTarget) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let _ = im_http_response(
                self.server
                    .request(Method::POST, &["api", "v4", "users", "me", "typing"])
                    .json(&json!({ "channel_id": target.chat_id })),
            )
            .await;
        })
    }

    fn send_reaction<'a>(
        &'a self,
        target: &'a ImOutboundTarget,
        emoji: &'a str,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let (Some(post_id), Ok(user)) = (&target.reply_to_message_id, self.identity().await)
            else {
                return;
            };
            let _ = im_http_response(
                self.server
                    .request(Method::POST, &["api", "v4", "reactions"])
                    .json(&json!({ "user_id": user.id, "post_id": post_id, "emoji_name": emoji })),
            )
            .await;
        })
    }

    fn download_pending_attachment<'a>(
        &'a self,
        pending: &'a ImPendingAttachment,
        inbox_dir: &'a Path,
    ) -> BoxFuture<'a, Result<Option<ImInboundAttachment>, String>> {
        Box::pin(async move {
            let id = &pending.url_or_key;
            let info: FileInfo = im_http_json(
                self.server
                    .request(Method::GET, &["api", "v4", "files", id, "info"]),
            )
            .await?;
            if info
                .size
                .is_some_and(|size| size > IM_MAX_ATTACHMENT_BYTES as u64)
            {
                return Err(format!("附件超过 {IM_MAX_ATTACHMENT_BYTES} 字节上限"));
            }
            let response = im_http_response(self.server.request_with_timeout(
                Method::GET,
                &["api", "v4", "files", id],
                IM_MEDIA_DOWNLOAD_TIMEOUT,
            ))
            .await?;
            let bytes = read_response_bytes_limited(response, IM_MAX_ATTACHMENT_BYTES).await?;
            let pending = ImPendingAttachment {
                file_name: info.name,
                mime_type: info.mime_type,
                ..pending.clone()
            };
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
            let mime = super::media_mime(file_path, &bytes);
            let name = file_path.file_name().ok_or("Mattermost 附件缺少文件名")?;
            let part = multipart::Part::bytes(bytes)
                .file_name(name.to_string_lossy().into_owned())
                .mime_str(&mime)
                .map_err(|_| "Mattermost 附件类型无效")?;
            // Mattermost reads channel_id from the multipart fields before streaming the file.
            let form = multipart::Form::new()
                .text("channel_id", target.chat_id.clone())
                .part("files", part);
            let upload: Value = im_http_json(
                self.server
                    .request_with_timeout(
                        Method::POST,
                        &["api", "v4", "files"],
                        IM_MEDIA_UPLOAD_TIMEOUT,
                    )
                    .multipart(form),
            )
            .await?;
            let file_id = upload["file_infos"][0]["id"]
                .as_str()
                .filter(|id| !id.trim().is_empty())
                .ok_or("Mattermost 未返回上传的文件 ID")?;
            let chunks = outbound_markdown_chunks(self.platform(), caption.unwrap_or_default());
            let mut chunks = chunks.iter();
            self.post(
                target,
                chunks.next().map_or("", String::as_str),
                Some(file_id),
            )
            .await?;
            for chunk in chunks {
                self.post(target, chunk, None).await?;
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
        extract::{Request, State},
        http::StatusCode,
        response::IntoResponse,
        routing::get,
        Json, Router,
    };
    use futures::SinkExt;
    use tokio::time::timeout;
    use tokio_tungstenite::tungstenite::protocol::Role;

    use super::super::mock_http;
    use super::*;

    fn settings(url: &reqwest::Url) -> (ImPlatformOptions, ImChannelSecrets) {
        (
            ImPlatformOptions {
                server_url: Some(format!("{}//", url.as_str().trim_end_matches('/'))),
                ..Default::default()
            },
            ImChannelSecrets {
                bot_token: Some("test-token".into()),
                ..Default::default()
            },
        )
    }

    fn client(url: &reqwest::Url) -> Mattermost {
        let (options, secrets) = settings(url);
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        Mattermost {
            server: AuthenticatedServer::new(http, &options, &secrets, ImPlatform::Mattermost)
                .unwrap(),
            identity: OnceCell::new(),
        }
    }

    fn posted(channel_type: &str, sender: &str, post_type: &str, body: &str) -> Value {
        json!({
            "event": "posted",
            "data": {
                "channel_type": channel_type,
                "sender_name": "@alice",
                "post": json!({
                    "id": "post", "channel_id": "chat", "user_id": sender,
                    "type": post_type, "message": body, "root_id": "root", "file_ids": ["attachment"]
                }).to_string(),
            }
        })
    }

    #[test]
    fn mattermost_multiple_addresses_wait_only_without_content_or_file() {
        let user = User {
            id: "bot-id".into(),
            username: "bot".into(),
        };
        let parse = |body: &str, files: Value| {
            let mut post = posted("O", "alice-id", "", body);
            post["data"]["post"] = json!(json!({
                "id":"post","channel_id":"chat","user_id":"alice-id","message":body,"file_ids":files
            })
            .to_string());
            parse_posted(&post, "channel", &user).unwrap()
        };
        let empty = parse("@alice @bot", json!([]));
        assert!(empty.mentioned_bot && empty.text.is_empty());
        assert_eq!(parse("@bot @alice 看看", json!([])).text, "@alice 看看");
        assert_eq!(parse("@bot @alice", json!(["photo"])).text, "@alice");
        assert_eq!(parse("@bot @here", json!([])).text, "@here");
    }

    #[test]
    fn mattermost_mentions_match_whole_handles_and_preserve_peers() {
        let user = User {
            id: "bot-id".into(),
            username: "bot".into(),
        };
        for (raw, expected, mentioned, all) in [
            (
                "@bot-team @bot.2 @bot_3 hello@bot @allison",
                "@bot-team @bot.2 @bot_3 hello@bot @allison",
                false,
                false,
            ),
            ("@alice，@BoT 请查看", "@alice， 请查看", true, false),
            ("@CHANNEL @hereafter", "@CHANNEL @hereafter", false, true),
        ] {
            let message =
                parse_posted(&posted("O", "alice-id", "", raw), "channel", &user).unwrap();
            assert_eq!(
                (
                    message.text.as_str(),
                    message.mentioned_bot,
                    message.is_at_all
                ),
                (expected, mentioned, all)
            );
        }
    }

    #[test]
    fn mattermost_top_level_group_post_keeps_the_root_for_follow_ups() {
        let user = User {
            id: "bot-id".into(),
            username: "bot".into(),
        };
        let mut event = posted("O", "alice-id", "", "@bot hello");
        event["data"]["post"] = json!(json!({
            "id":"post", "channel_id":"chat", "user_id":"alice-id", "message":"@bot hello"
        })
        .to_string());
        let message = parse_posted(&event, "channel", &user).unwrap();
        assert_eq!(message.thread_key, "chat:post");
        assert_eq!(message.thread_id.as_deref(), Some("post"));
        event["data"]["channel_type"] = json!("D");
        assert_eq!(
            parse_posted(&event, "channel", &user).unwrap().thread_id,
            None
        );
    }

    #[test]
    fn posted_events_distinguish_dm_channel_mentions_and_system_posts() {
        let user = User {
            id: "bot-id".into(),
            username: "bot".into(),
        };
        for (kind, raw, group, mention, all, text) in [
            ("D", "hello", false, true, false, "hello"),
            ("O", "hello", true, false, false, "hello"),
            (
                "P",
                "@bot hello @channel",
                true,
                true,
                true,
                "hello @channel",
            ),
            ("G", "@bot @here", true, true, true, "@here"),
            ("G", "@all", true, false, true, "@all"),
        ] {
            let message =
                parse_posted(&posted(kind, "alice-id", "", raw), "channel", &user).unwrap();
            assert_eq!(
                (message.is_group, message.mentioned_bot, message.is_at_all),
                (group, mention, all)
            );
            assert_eq!(message.text, text);
            assert_eq!(message.sender_name.as_deref(), Some("alice"));
            assert_eq!(message.sender_id, "alice-id");
            assert_eq!(message.channel_id, "channel");
            assert_eq!(message.chat_id, "chat");
            assert_eq!(message.platform_message_id, "post");
            assert_eq!(message.thread_id.as_deref(), Some("root"));
            assert_eq!(message.pending_attachments[0].url_or_key, "attachment");
        }
        let mut empty = posted("O", "alice-id", "", "@bot");
        empty["data"]["post"] = json!(json!({
            "id": "post", "channel_id": "chat", "user_id": "alice-id", "message": "@bot",
        })
        .to_string());
        let mention = parse_posted(&empty, "channel", &user).unwrap();
        assert!(mention.mentioned_bot && mention.is_group && mention.text.is_empty());
        assert!(mention.pending_attachments.is_empty());
        assert!(parse_posted(&posted("D", "bot-id", "", "echo"), "channel", &user).is_none());
        assert!(parse_posted(
            &posted("O", "alice-id", "system_join_channel", "@bot"),
            "channel",
            &user
        )
        .is_none());
        empty["data"]["post"] = json!("malformed");
        assert!(parse_posted(&empty, "channel", &user).is_none());
    }

    #[tokio::test]
    async fn websocket_authenticates_and_fetches_thread_quote() {
        let url = mock_http(Router::new().route(
            "/api/v4/posts/root",
            get(|headers: axum::http::HeaderMap| async move {
                assert_eq!(headers["authorization"], "Bearer test-token");
                Json(json!({"message":"thread opener"}))
            }),
        ))
        .await;
        let client = client(&url);
        let user = User {
            id: "bot-id".into(),
            username: "bot".into(),
        };
        let (client_io, server_io) = tokio::io::duplex(4096);
        let socket = WebSocketStream::from_raw_socket(client_io, Role::Client, None).await;
        let mut server = WebSocketStream::from_raw_socket(server_io, Role::Server, None).await;
        let (events, mut rx) = mpsc::unbounded_channel();
        let verify = async {
            let auth = server.next().await.unwrap().unwrap().into_text().unwrap();
            assert_eq!(
                serde_json::from_str::<Value>(&auth).unwrap(),
                json!({
                    "seq":1, "action":"authentication_challenge", "data":{"token":"test-token"}
                })
            );
            server
                .send(Message::text(r#"{"event":"hello"}"#))
                .await
                .unwrap();
            assert!(matches!(rx.recv().await, Some(AdapterEvent::Status {
                status: super::super::super::types::ImChannelStatus::Connected, bot_username: Some(ref name), ..
            }) if name == "bot"));
            server
                .send(Message::text(
                    posted("G", "alice-id", "", "@bot reply").to_string(),
                ))
                .await
                .unwrap();
            let Some(AdapterEvent::Inbound(message)) = rx.recv().await else {
                panic!("missing posted event")
            };
            assert_eq!(message.quoted_text.as_deref(), Some("thread opener"));
            server.close(None).await.unwrap();
        };
        let (result, ()) = timeout(Duration::from_secs(5), async {
            tokio::join!(
                client.drive_socket(socket, &user, "channel", &events),
                verify
            )
        })
        .await
        .unwrap();
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn http_posts_text_chunks_typing_and_reactions_with_bearer_auth() {
        type RequestRecord = (String, Value);
        async fn handle(
            State(tx): State<mpsc::UnboundedSender<RequestRecord>>,
            request: Request,
        ) -> impl IntoResponse {
            let path = request.uri().path().to_owned();
            let method = request.method().clone();
            assert_eq!(request.headers()["authorization"], "Bearer test-token");
            let bytes = to_bytes(request.into_body(), 32 * 1024).await.unwrap();
            let value = if bytes.is_empty() {
                Value::Null
            } else {
                serde_json::from_slice(&bytes).unwrap()
            };
            tx.send((path.clone(), value)).unwrap();
            match path.as_str() {
                "/api/v4/users/me" if method == Method::GET => {
                    Json(json!({"id":"bot-id","username":"bot"}))
                }
                _ if method == Method::POST => Json(json!({})),
                _ => panic!("unexpected request"),
            }
        }
        let (tx, mut requests) = mpsc::unbounded_channel();
        let url = mock_http(Router::new().fallback(handle).with_state(tx)).await;
        let client = client(&url);
        let (options, secrets) = settings(&url);
        let result = test_connection(&client.server.http, &secrets, &options).await;
        assert!(result.ok);
        assert_eq!(result.bot_username.as_deref(), Some("bot"));

        let group = ImOutboundTarget {
            chat_id: "chat".into(),
            thread_id: Some("root".into()),
            is_group: true,
            reply_to_message_id: Some("post".into()),
            reply_token: None,
        };
        let dm = ImOutboundTarget {
            is_group: false,
            ..group.clone()
        };
        let top_level = ImOutboundTarget {
            thread_id: None,
            ..group.clone()
        };
        client.send_text(&group, &"界".repeat(3801)).await.unwrap();
        client
            .send_text(&top_level, "reply to top-level")
            .await
            .unwrap();
        client.send_text(&dm, "DM").await.unwrap();
        client.send_typing(&group).await;
        client.send_reaction(&group, "eyes").await;

        for (path, body) in [
            ("/api/v4/users/me", Value::Null),
            (
                "/api/v4/posts",
                json!({"channel_id":"chat","message":"界".repeat(3800),"root_id":"root"}),
            ),
            (
                "/api/v4/posts",
                json!({"channel_id":"chat","message":"界","root_id":"root"}),
            ),
            (
                "/api/v4/posts",
                json!({"channel_id":"chat","message":"reply to top-level","root_id":"post"}),
            ),
            ("/api/v4/posts", json!({"channel_id":"chat","message":"DM"})),
            ("/api/v4/users/me/typing", json!({"channel_id":"chat"})),
            ("/api/v4/users/me", Value::Null),
            (
                "/api/v4/reactions",
                json!({"user_id":"bot-id","post_id":"post","emoji_name":"eyes"}),
            ),
        ] {
            assert_eq!(requests.try_recv().unwrap(), (path.to_owned(), body));
        }
        assert!(requests.try_recv().is_err());
    }

    #[tokio::test]
    async fn mattermost_attachment_receipt_requires_the_uploaded_file() {
        let server = mock_http(
            Router::new()
                .route(
                    "/api/v4/files",
                    axum::routing::post(|| async {
                        Json(json!({"file_infos":[{"id":"uploaded"}]}))
                    }),
                )
                .route(
                    "/api/v4/posts",
                    axum::routing::post(|| async {
                        Json(json!({"id":"post","file_ids":["wrong"]}))
                    }),
                ),
        )
        .await;
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("notes.pdf");
        std::fs::write(&file, b"%PDF-1.4").unwrap();
        let target = ImOutboundTarget {
            chat_id: "chat".into(),
            thread_id: None,
            is_group: true,
            reply_to_message_id: None,
            reply_token: None,
        };
        let error = client(&server)
            .send_media_file(&target, &file, None)
            .await
            .unwrap_err();
        assert!(super::super::is_uncertain_delivery(&error));
    }

    #[tokio::test]
    async fn mattermost_failed_thread_post_after_upload_is_not_a_success() {
        let (tx, mut requests) = mpsc::unbounded_channel();
        let server = mock_http(
            Router::new()
                .route(
                    "/api/v4/files",
                    axum::routing::post(|| async {
                        Json(json!({"file_infos":[{"id":"file-42"}]}))
                    }),
                )
                .route(
                    "/api/v4/posts",
                    axum::routing::post(move |Json(body): Json<Value>| async move {
                        tx.send(body).unwrap();
                        StatusCode::FORBIDDEN
                    }),
                ),
        )
        .await;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("notes.pdf");
        std::fs::write(&path, b"file").unwrap();
        let target = ImOutboundTarget {
            chat_id: "chat".into(),
            thread_id: Some("root".into()),
            is_group: true,
            reply_to_message_id: Some("child".into()),
            reply_token: None,
        };
        let err = client(&server)
            .send_media_file(&target, &path, None)
            .await
            .unwrap_err();
        assert!(err.contains("403"));
        assert_eq!(
            requests.try_recv().unwrap(),
            json!({
                "channel_id":"chat", "root_id":"root", "message":"", "file_ids":["file-42"]
            })
        );
        assert!(requests.try_recv().is_err());
    }

    #[tokio::test]
    async fn attachments_use_file_metadata_and_multipart_uploads() {
        async fn handle(request: Request) -> axum::response::Response {
            assert_eq!(request.headers()["authorization"], "Bearer test-token");
            match (request.method(), request.uri().path()) {
                (&Method::GET, "/api/v4/files/attachment/info") => {
                    Json(json!({"name":"picture.png","mime_type":"image/png","size":PNG.len()}))
                        .into_response()
                }
                (&Method::GET, "/api/v4/files/attachment") => (StatusCode::OK, PNG).into_response(),
                (&Method::GET, "/api/v4/files/oversized/info") => {
                    Json(json!({"name":"large.bin","size":IM_MAX_ATTACHMENT_BYTES + 1}))
                        .into_response()
                }
                (&Method::POST, "/api/v4/files") => {
                    assert!(request.headers()["content-type"]
                        .to_str()
                        .unwrap()
                        .starts_with("multipart/form-data;"));
                    let body = to_bytes(request.into_body(), 4096).await.unwrap();
                    assert!(body.windows(PNG.len()).any(|window| window == PNG));
                    let body = String::from_utf8_lossy(&body);
                    let files = body
                        .find(r#"name="files"; filename="picture.png""#)
                        .unwrap();
                    assert!(body[..files].contains("name=\"channel_id\"\r\n\r\nchat\r\n"));
                    assert!(body.to_lowercase().contains("content-type: image/png"));
                    Json(json!({"file_infos":[{"id":"uploaded"}]})).into_response()
                }
                (&Method::POST, "/api/v4/posts") => {
                    let body = to_bytes(request.into_body(), 4096).await.unwrap();
                    assert_eq!(
                        serde_json::from_slice::<Value>(&body).unwrap(),
                        json!({
                            "channel_id":"chat","message":"caption","file_ids":["uploaded"]
                        })
                    );
                    Json(json!({"id":"post","file_ids":["uploaded"]})).into_response()
                }
                _ => StatusCode::NOT_FOUND.into_response(),
            }
        }
        let url = mock_http(Router::new().fallback(handle)).await;
        let client = client(&url);
        let inbox = tempfile::tempdir().unwrap();
        let user = User {
            id: "bot-id".into(),
            username: "bot".into(),
        };
        let message = parse_posted(&posted("D", "alice-id", "", ""), "channel", &user).unwrap();
        let mut pending = message.pending_attachments.into_iter().next().unwrap();
        let file = client
            .download_pending_attachment(&pending, inbox.path())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(file.file_name, "picture.png");
        assert_eq!(file.mime_type.as_deref(), Some("image/png"));
        assert_eq!(std::fs::read(&file.local_path).unwrap(), PNG);
        pending.url_or_key = "oversized".into();
        assert!(client
            .download_pending_attachment(&pending, inbox.path())
            .await
            .unwrap_err()
            .contains("字节上限"));
        let upload = inbox.path().join("picture.png");
        std::fs::write(&upload, PNG).unwrap();
        client
            .send_media_file(
                &ImOutboundTarget {
                    chat_id: "chat".into(),
                    thread_id: None,
                    is_group: false,
                    reply_to_message_id: None,
                    reply_token: None,
                },
                &upload,
                Some("caption"),
            )
            .await
            .unwrap();
    }
}
