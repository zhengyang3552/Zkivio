//! Telegram Bot API adapter (HTTP Long Polling + `sendMessageDraft` native streaming +
//! inline approval buttons + inbound/outbound media, reusing Kivio's outbound proxy).

use std::path::Path;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use reqwest::{RequestBuilder, StatusCode};
use serde_json::{json, Value};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::{
    read_local_media, read_response_bytes_limited, save_pending_attachment, ws::backoff_delay,
    AdapterEvent, BoxFuture, ChannelRuntimeContext, ImOutboundClient, StreamHandle,
    IM_MAX_ATTACHMENT_BYTES, IM_MAX_UPLOAD_BYTES,
};
use crate::format::{flatten_markdown_tables, markdown_to_telegram_html, split_markdown_chunks};
use crate::types::{
    ImApprovalAction, ImChannelSecrets, ImChannelStatus, ImInboundAttachment, ImInboundMessage,
    ImOutboundTarget, ImPendingAttachment, ImPlatform, ImTestResult,
};

const TG_API_BASE: &str = "https://api.telegram.org";
const OFFSET_KEY: &str = "tg_offset";
static NEXT_DRAFT_ID: AtomicI64 = AtomicI64::new(1);

struct TelegramError {
    status: Option<StatusCode>,
    code: Option<i64>,
    description: String,
    retry_after: Option<u64>,
}

impl TelegramError {
    fn from_response(status: StatusCode, data: &Value) -> Self {
        Self {
            status: Some(status),
            code: data["error_code"].as_i64(),
            description: data["description"]
                .as_str()
                .unwrap_or("unknown error")
                .into(),
            retry_after: data["parameters"]["retry_after"].as_u64(),
        }
    }

    fn is_bad_request(&self) -> bool {
        self.status
            .is_some_and(|status| status == StatusCode::BAD_REQUEST || status.is_success())
            && self.code.unwrap_or(400) == 400
    }

    fn rejects_html(&self) -> bool {
        self.is_bad_request()
            && self
                .description
                .to_ascii_lowercase()
                .contains("parse entities")
    }

    fn draft_unsupported(&self) -> bool {
        let desc = self.description.to_ascii_lowercase();
        self.code == Some(404)
            || (self.is_bad_request()
                && [
                    "method not found",
                    "not supported",
                    "not available",
                    "not allowed",
                    "private chat",
                ]
                .iter()
                .any(|reason| desc.contains(reason)))
    }

    fn retry_delay(&self) -> Option<Duration> {
        if self.status == Some(StatusCode::TOO_MANY_REQUESTS) || self.code == Some(429) {
            return self
                .retry_after
                .map(|seconds| Duration::from_secs(seconds.min(60)));
        }
        None
    }
}

impl std::fmt::Display for TelegramError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Some(status) = self.status {
            write!(f, "{status}: ")?;
        }
        f.write_str(&self.description)
    }
}

struct TelegramOutbound {
    http: reqwest::Client,
    unredirected_http: reqwest::Client,
    api_base: String,
    token: String,
}

impl TelegramOutbound {
    fn endpoint(&self, method: &str) -> String {
        format!("{}/bot{}/{method}", self.api_base, self.token)
    }

    async fn call(&self, request: impl Fn() -> RequestBuilder) -> Result<Value, TelegramError> {
        let mut retries = 0u32;
        loop {
            let resp = request().send().await.map_err(|err| TelegramError {
                status: None,
                code: None,
                description: err.without_url().to_string(),
                retry_after: None,
            })?;
            let status = resp.status();
            let data: Value = resp.json().await.map_err(|err| TelegramError {
                status: Some(status),
                code: None,
                description: format!("解析响应失败: {}", err.without_url()),
                retry_after: None,
            })?;
            if status.is_success() && data["ok"].as_bool() == Some(true) {
                return Ok(data["result"].clone());
            }
            let err = TelegramError::from_response(status, &data);
            if retries < 2 {
                if let Some(delay) = err.retry_delay() {
                    retries += 1;
                    tokio::time::sleep(delay).await;
                    continue;
                }
            }
            return Err(err);
        }
    }

    async fn call_api(&self, method: &str, body: &Value) -> Result<Value, TelegramError> {
        self.call(|| {
            self.http
                .post(self.endpoint(method))
                .timeout(Duration::from_secs(30))
                .json(body)
        })
        .await
    }

    async fn call_json(&self, method: &str, body: &Value) -> Result<Value, String> {
        self.call_api(method, body)
            .await
            .map_err(|err| format!("Telegram {method} 失败: {err}"))
    }

    async fn call_text(
        &self,
        method: &str,
        mut payload: Value,
        text: &str,
    ) -> Result<Value, TelegramError> {
        payload["text"] = json!(markdown_to_telegram_html(text));
        payload["parse_mode"] = json!("HTML");
        match self.call_api(method, &payload).await {
            Err(err) if prepare_plain_text_retry(&err, &mut payload, text) => {
                self.call_api(method, &payload).await
            }
            result => result,
        }
    }

    async fn send_single_chunk(
        &self,
        target: &ImOutboundTarget,
        chunk: &str,
        reply_markup: Option<Value>,
    ) -> Result<String, String> {
        let payload = send_message_payload(target, reply_markup);
        let res = self
            .call_text("sendMessage", payload, chunk)
            .await
            .map_err(|err| format!("Telegram sendMessage 失败: {err}"))?;
        res["message_id"]
            .as_i64()
            .map(|id| id.to_string())
            .ok_or_else(|| "Telegram sendMessage 响应缺少 message_id".into())
    }

    async fn send_draft(
        &self,
        target: &ImOutboundTarget,
        draft_id: i64,
        text: &str,
    ) -> Result<(), TelegramError> {
        let mut payload = json!({ "chat_id": target.chat_id, "draft_id": draft_id });
        add_thread_id(&mut payload, target);
        self.call_text("sendMessageDraft", payload, text)
            .await
            .map(|_| ())
    }

    async fn edit_message(
        &self,
        target: &ImOutboundTarget,
        message_id: &str,
        text: &str,
    ) -> Result<(), String> {
        let message_id = message_id.parse::<i64>().map_err(|err| err.to_string())?;
        let payload = json!({
            "chat_id": target.chat_id,
            "message_id": message_id,
            "disable_web_page_preview": true,
        });
        match self.call_text("editMessageText", payload, text).await {
            Ok(_) => Ok(()),
            Err(err)
                if err.is_bad_request() && err.description.contains("message is not modified") =>
            {
                Ok(())
            }
            Err(err) => Err(format!("Telegram editMessageText 失败: {err}")),
        }
    }
}

fn prepare_plain_text_retry(err: &TelegramError, payload: &mut Value, text: &str) -> bool {
    if !err.rejects_html() {
        return false;
    }
    payload["text"] = json!(text);
    payload.as_object_mut().unwrap().remove("parse_mode");
    true
}

fn telegram_markdown_chunks(text: &str) -> impl Iterator<Item = String> {
    split_markdown_chunks(
        &flatten_markdown_tables(text),
        ImPlatform::Telegram.max_text_chars(),
    )
    .into_iter()
}

fn telegram_preview(text: &str) -> String {
    flatten_markdown_tables(text).chars().take(3800).collect()
}

fn target_thread_id(target: &ImOutboundTarget) -> Option<i64> {
    target
        .thread_id
        .as_deref()
        .and_then(|id| id.parse().ok())
        .or_else(|| {
            // The router forwards reply_token, including for commands and pairing replies.
            let (_, topic) = target
                .reply_token
                .as_deref()?
                .strip_prefix("tg:")?
                .split_once(':')?;
            topic.parse().ok()
        })
}

fn add_thread_id(payload: &mut Value, target: &ImOutboundTarget) {
    if let Some(thread_id) = target_thread_id(target) {
        payload["message_thread_id"] = json!(thread_id);
    }
}

fn send_message_payload(target: &ImOutboundTarget, reply_markup: Option<Value>) -> Value {
    let mut payload = json!({
        "chat_id": target.chat_id,
        "disable_web_page_preview": true,
    });
    add_thread_id(&mut payload, target);
    if let Some(reply_id) = target
        .reply_to_message_id
        .as_deref()
        .and_then(|id| id.parse::<i64>().ok())
    {
        payload["reply_parameters"] = json!({
            "message_id": reply_id,
            "allow_sending_without_reply": true,
        });
    }
    if let Some(markup) = reply_markup {
        payload["reply_markup"] = markup;
    }
    payload
}

impl ImOutboundClient for TelegramOutbound {
    fn platform(&self) -> ImPlatform {
        ImPlatform::Telegram
    }

    fn send_text<'a>(
        &'a self,
        target: &'a ImOutboundTarget,
        text: &'a str,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            for chunk in telegram_markdown_chunks(text) {
                self.send_single_chunk(target, &chunk, None).await?;
            }
            Ok(())
        })
    }

    fn send_typing<'a>(&'a self, target: &'a ImOutboundTarget) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let mut payload = json!({ "chat_id": target.chat_id, "action": "typing" });
            add_thread_id(&mut payload, target);
            let _ = self.call_json("sendChatAction", &payload).await;
        })
    }

    fn send_reaction<'a>(
        &'a self,
        target: &'a ImOutboundTarget,
        emoji: &'a str,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let Some(message_id) = target
                .reply_to_message_id
                .as_deref()
                .and_then(|id| id.parse::<i64>().ok())
            else {
                return;
            };
            let _ = self
                .http
                .post(self.endpoint("setMessageReaction"))
                .timeout(Duration::from_secs(5))
                .json(&json!({
                    "chat_id": target.chat_id,
                    "message_id": message_id,
                    "reaction": [{"type": "emoji", "emoji": emoji}],
                }))
                .send()
                .await;
        })
    }

    fn download_pending_attachment<'a>(
        &'a self,
        pending: &'a ImPendingAttachment,
        inbox_dir: &'a Path,
    ) -> BoxFuture<'a, Result<Option<ImInboundAttachment>, String>> {
        Box::pin(async move {
            let info = self
                .call_json("getFile", &json!({ "file_id": pending.url_or_key }))
                .await?;
            if info["file_size"]
                .as_u64()
                .is_some_and(|size| size > IM_MAX_ATTACHMENT_BYTES as u64)
            {
                return Err(format!("附件超过 {IM_MAX_ATTACHMENT_BYTES} 字节上限"));
            }
            let file_path = info["file_path"]
                .as_str()
                .filter(|path| !path.split('/').any(|part| matches!(part, "" | "." | "..")))
                .ok_or("Telegram 响应缺少有效的 file_path")?;
            let mut url = reqwest::Url::parse(&format!("{}/file/bot{}", self.api_base, self.token))
                .map_err(|_| "Telegram 附件地址无效")?;
            url.path_segments_mut()
                .map_err(|_| "Telegram 附件地址无效")?
                .extend(file_path.split('/'));
            let resp = self
                .unredirected_http
                .get(url)
                .timeout(Duration::from_secs(30))
                .send()
                .await
                .map_err(|err| format!("Telegram 下载附件失败: {}", err.without_url()))?;
            if !resp.status().is_success() {
                return Err(format!("Telegram 下载附件失败 ({})", resp.status()));
            }
            let bytes = read_response_bytes_limited(resp, IM_MAX_ATTACHMENT_BYTES)
                .await
                .map_err(|err| err.replace(&self.token, "[redacted]"))?;
            if info["file_size"]
                .as_u64()
                .is_some_and(|size| size != bytes.len() as u64)
            {
                return Err("Telegram 附件大小与原件不符".into());
            }
            save_pending_attachment(pending, inbox_dir, &bytes).await
        })
    }

    fn start_stream<'a>(
        &'a self,
        target: &'a ImOutboundTarget,
        initial_text: &'a str,
    ) -> BoxFuture<'a, Result<Option<StreamHandle>, String>> {
        Box::pin(async move {
            let preview = telegram_preview(initial_text);
            if preview.trim().is_empty() {
                return Ok(None);
            }
            let draft_id = NEXT_DRAFT_ID.fetch_add(1, Ordering::Relaxed);
            // Telegram supports drafts in private chats.
            if !target.is_group {
                match self.send_draft(target, draft_id, &preview).await {
                    Ok(()) => {
                        return Ok(Some(StreamHandle {
                            platform_id: String::new(),
                            draft_id,
                            ..Default::default()
                        }))
                    }
                    Err(err) if err.draft_unsupported() => {}
                    Err(err) => return Err(format!("Telegram sendMessageDraft 失败: {err}")),
                }
            }
            let msg_id = self.send_single_chunk(target, &preview, None).await?;
            Ok(Some(StreamHandle {
                platform_id: msg_id,
                draft_id,
                used_fallback_message: true,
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
            let preview = telegram_preview(full_text);
            if preview.trim().is_empty() {
                return Ok(());
            }
            if handle.used_fallback_message {
                return self
                    .edit_message(target, &handle.platform_id, &preview)
                    .await;
            }
            match self.send_draft(target, handle.draft_id, &preview).await {
                Ok(()) => Ok(()),
                Err(err) if err.draft_unsupported() => {
                    handle.platform_id = self.send_single_chunk(target, &preview, None).await?;
                    handle.used_fallback_message = true;
                    Ok(())
                }
                Err(err) => Err(format!("Telegram sendMessageDraft 失败: {err}")),
            }
        })
    }

    fn finish_stream<'a>(
        &'a self,
        target: &'a ImOutboundTarget,
        handle: StreamHandle,
        final_text: &'a str,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let mut chunks = telegram_markdown_chunks(final_text);
            // Drafts are ephemeral, so send all final chunks as messages for native drafts.
            if handle.used_fallback_message {
                if let Some(first) = chunks.next() {
                    self.edit_message(target, &handle.platform_id, &first)
                        .await?;
                }
            }
            for chunk in chunks {
                self.send_single_chunk(target, &chunk, None).await?;
            }
            Ok(())
        })
    }

    fn send_approval_prompt<'a>(
        &'a self,
        target: &'a ImOutboundTarget,
        text: &'a str,
        actions: &'a [ImApprovalAction],
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let buttons: Vec<Value> = actions
                .iter()
                .map(|a| {
                    json!({
                        "text": a.label,
                        "callback_data": a.payload,
                    })
                })
                .collect();
            let mut markup = Some(json!({
                "inline_keyboard": [buttons],
            }));
            let mut chunks = telegram_markdown_chunks(text).peekable();
            while let Some(chunk) = chunks.next() {
                let reply_markup = if chunks.peek().is_none() {
                    markup.take()
                } else {
                    None
                };
                self.send_single_chunk(target, &chunk, reply_markup).await?;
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
            let file_name = file_path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("attachment.bin")
                .to_string();
            let bytes = read_local_media(file_path, IM_MAX_ATTACHMENT_BYTES).await?;
            let mime = super::media_mime(file_path, &bytes);
            let (mut method, mut field) = telegram_media_method(&mime, bytes.len());
            let caption = caption
                .map(str::trim)
                .filter(|cap| !cap.is_empty())
                .map(|cap| cap.chars().take(900).collect::<String>());
            let thread_id = target_thread_id(target).map(|id| id.to_string());
            let payload = send_message_payload(target, None);
            loop {
                let result = self
                    .call(|| {
                        let part = reqwest::multipart::Part::bytes(bytes.clone())
                            .file_name(file_name.clone())
                            .mime_str(&mime)
                            .expect("validated media MIME");
                        let mut form = reqwest::multipart::Form::new()
                            .text("chat_id", target.chat_id.clone())
                            .part(field, part);
                        if let Some(id) = &thread_id {
                            form = form.text("message_thread_id", id.clone());
                        }
                        if let Some(reply) = payload.get("reply_parameters") {
                            form = form.text("reply_parameters", reply.to_string());
                        }
                        if let Some(cap) = &caption {
                            form = form.text("caption", cap.clone());
                        }
                        self.http
                            .post(self.endpoint(method))
                            .timeout(Duration::from_secs(45))
                            .multipart(form)
                    })
                    .await;
                match result {
                    Ok(message) if message["message_id"].is_i64() => break,
                    Ok(_) => {
                        return Err(super::uncertain_delivery(
                            "Telegram 附件回执缺少 message_id",
                        ))
                    }
                    // A rejected media format is safe to retry as the original
                    // document. A timeout or lost acknowledgement is not.
                    Err(err)
                        if method != "sendDocument"
                            && err.is_bad_request()
                            && [
                                "photo_invalid_dimensions",
                                "image_process_failed",
                                "photo_ext_invalid",
                                "video_content_type_invalid",
                                "wrong file type",
                                "failed to process",
                            ]
                            .iter()
                            .any(|reason| {
                                err.description.to_ascii_lowercase().contains(reason)
                            }) =>
                    {
                        (method, field) = ("sendDocument", "document");
                    }
                    Err(err)
                        if err.status.is_some_and(|status| status.is_success())
                            && err.code.is_none() =>
                    {
                        return Err(super::uncertain_delivery("Telegram 附件回执无效"))
                    }
                    Err(err) => return Err(format!("Telegram {method} 发送失败: {err}")),
                }
            }
            Ok(())
        })
    }
}

fn telegram_media_method(mime: &str, size: usize) -> (&'static str, &'static str) {
    match mime {
        "image/png" | "image/jpeg" | "image/webp" if size <= IM_MAX_UPLOAD_BYTES => {
            ("sendPhoto", "photo")
        }
        "image/gif" => ("sendAnimation", "animation"),
        "audio/mpeg" | "audio/mp4" | "audio/x-m4a" => ("sendAudio", "audio"),
        "video/mp4" => ("sendVideo", "video"),
        _ => ("sendDocument", "document"),
    }
}

pub async fn test_connection(http: &reqwest::Client, secrets: &ImChannelSecrets) -> ImTestResult {
    let token = secrets
        .bot_token
        .as_deref()
        .unwrap_or("")
        .trim()
        .to_string();
    let client = TelegramOutbound {
        http: http.clone(),
        unredirected_http: http.clone(),
        api_base: TG_API_BASE.into(),
        token,
    };
    match client.call_json("getMe", &json!({})).await {
        Ok(res) => {
            let username = res
                .get("username")
                .and_then(Value::as_str)
                .map(|u| format!("@{u}"));
            let first = res
                .get("first_name")
                .and_then(Value::as_str)
                .unwrap_or("Bot");
            ImTestResult {
                ok: true,
                message: format!(
                    "连接成功：{first} {}",
                    username.as_deref().unwrap_or_default()
                ),
                bot_username: username,
            }
        }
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
    let token = ctx
        .secrets
        .bot_token
        .as_deref()
        .unwrap_or("")
        .trim()
        .to_string();
    let runtime = ctx.host.runtime_handle();
    let outbound = Arc::new(TelegramOutbound {
        http: ctx.http.clone(),
        unredirected_http: ctx.host.unredirected_http_client(),
        api_base: TG_API_BASE.into(),
        token: token.clone(),
    });
    let channel_id = ctx.config.id.clone();
    let runner_out = Arc::clone(&outbound);

    runtime.spawn(async move {
        let mut attempt = 0u32;
        let mut offset = initial_offset(ctx.initial_cursor.as_deref());
        // Keep both the numeric identity and the public username for group mentions.
        let mut bot;
        let mut bot_username;
        loop {
            if cancel.is_cancelled() {
                return;
            }
            let _ = events_tx.send(AdapterEvent::Status {
                status: if attempt == 0 {
                    ImChannelStatus::Connecting
                } else {
                    ImChannelStatus::Reconnecting
                },
                error: None,
                bot_username: None,
                reconnect_attempt: attempt,
            });
            let Some(me_result) = cancel
                .run_until_cancelled(runner_out.call_json("getMe", &json!({})))
                .await
            else {
                return;
            };
            match me_result {
                Ok(me) => {
                    bot = me;
                    bot_username = bot["username"].as_str().map(|u| format!("@{u}"));
                    // Drain stale webhook if previously configured, so long-polling works reliably.
                    let Some(del_result) =
                        cancel
                            .run_until_cancelled(runner_out.call_json(
                                "deleteWebhook",
                                &json!({ "drop_pending_updates": false }),
                            ))
                            .await
                    else {
                        return;
                    };
                    if let Err(err) = del_result {
                        attempt = attempt.saturating_add(1);
                        let _ = events_tx.send(AdapterEvent::Status {
                            status: ImChannelStatus::Reconnecting,
                            error: Some(err),
                            bot_username: bot_username.clone(),
                            reconnect_attempt: attempt,
                        });
                        tokio::select! {
                            _ = cancel.cancelled() => return,
                            _ = tokio::time::sleep(backoff_delay(attempt)) => {}
                        }
                        continue;
                    }
                    attempt = 0;
                    let _ = events_tx.send(AdapterEvent::Status {
                        status: ImChannelStatus::Connected,
                        error: None,
                        bot_username: bot_username.clone(),
                        reconnect_attempt: 0,
                    });
                    break;
                }
                Err(err) => {
                    attempt = attempt.saturating_add(1);
                    let _ = events_tx.send(AdapterEvent::Status {
                        status: ImChannelStatus::Reconnecting,
                        error: Some(err),
                        bot_username: None,
                        reconnect_attempt: attempt,
                    });
                    tokio::select! {
                        _ = cancel.cancelled() => return,
                        _ = tokio::time::sleep(backoff_delay(attempt)) => {}
                    }
                }
            }
        }

        let mut waiting_album = None;
        // Long-polling loop.
        loop {
            if cancel.is_cancelled() {
                break;
            }
            let body = json!({
                "offset": offset,
                "timeout": 25,
                "allowed_updates": ["message", "callback_query"],
            });
            let poll_fut = runner_out
                .http
                .post(runner_out.endpoint("getUpdates"))
                .timeout(Duration::from_secs(35))
                .json(&body)
                .send();
            let resp = tokio::select! {
                _ = cancel.cancelled() => break,
                res = poll_fut => res,
            };
            match resp {
                Ok(r) => match r.json::<Value>().await {
                    Ok(data) if data.get("ok").and_then(Value::as_bool).unwrap_or(false) => {
                        if attempt > 0 {
                            attempt = 0;
                            let _ = events_tx.send(AdapterEvent::Status {
                                status: ImChannelStatus::Connected,
                                error: None,
                                bot_username: bot_username.clone(),
                                reconnect_attempt: 0,
                            });
                        }
                        if let Some(updates) = data.get("result").and_then(Value::as_array) {
                            let updates = ready_updates(updates, &mut waiting_album);
                            let previous_offset = offset;
                            for upd in updates {
                                if let Some(uid) = upd["update_id"].as_i64() {
                                    offset = offset.max(uid.saturating_add(1));
                                }
                                if let Some(callback_id) = upd["callback_query"]["id"].as_str() {
                                    let client = Arc::clone(&runner_out);
                                    let cancel = cancel.clone();
                                    let body = json!({ "callback_query_id": callback_id, "text": "已收到操作" });
                                    tokio::spawn(async move {
                                        let _ = cancel
                                            .run_until_cancelled(
                                                client.call_json("answerCallbackQuery", &body),
                                            )
                                            .await;
                                    });
                                }
                            }
                            for inbound in telegram_inbounds(&channel_id, updates, &bot) {
                                let _ = events_tx.send(AdapterEvent::Inbound(inbound));
                            }
                            if offset > previous_offset {
                                let _ = events_tx.send(AdapterEvent::CursorUpdate {
                                    key: OFFSET_KEY.into(),
                                    value: offset.to_string(),
                                });
                            }
                            if waiting_album.is_some() {
                                tokio::select! {
                                    _ = cancel.cancelled() => break,
                                    _ = tokio::time::sleep(Duration::from_millis(500)) => {}
                                }
                            }
                        }
                    }
                    Ok(data) => {
                        let error_code = data.get("error_code").and_then(Value::as_i64);
                        let desc = data
                            .get("description")
                            .and_then(Value::as_str)
                            .unwrap_or("Telegram getUpdates 返回错误")
                            .to_string();
                        if error_code == Some(409) {
                            // 若期间被外部重新设置了 Webhook，尝试清理一次再继续轮询。
                            if cancel
                                .run_until_cancelled(runner_out.call_json(
                                    "deleteWebhook",
                                    &json!({ "drop_pending_updates": false }),
                                ))
                                .await
                                .is_none()
                            {
                                break;
                            }
                        }
                        attempt = attempt.saturating_add(1);
                        let _ = events_tx.send(AdapterEvent::Status {
                            status: ImChannelStatus::Reconnecting,
                            error: Some(desc),
                            bot_username: bot_username.clone(),
                            reconnect_attempt: attempt,
                        });
                        let wait = if error_code == Some(429) {
                            data.pointer("/parameters/retry_after")
                                .and_then(Value::as_u64)
                                .map(|secs| Duration::from_secs(secs.clamp(1, 60)))
                                .unwrap_or_else(|| backoff_delay(attempt))
                        } else {
                            backoff_delay(attempt)
                        };
                        tokio::select! {
                            _ = cancel.cancelled() => break,
                            _ = tokio::time::sleep(wait) => {}
                        }
                    }
                    Err(e) => {
                        attempt = attempt.saturating_add(1);
                        let _ = events_tx.send(AdapterEvent::Status {
                            status: ImChannelStatus::Reconnecting,
                            error: Some(format!("解析 Telegram 更新失败: {}", e.without_url())),
                            bot_username: bot_username.clone(),
                            reconnect_attempt: attempt,
                        });
                        tokio::select! {
                            _ = cancel.cancelled() => break,
                            _ = tokio::time::sleep(backoff_delay(attempt)) => {}
                        }
                    }
                },
                Err(e) => {
                    attempt = attempt.saturating_add(1);
                    let _ = events_tx.send(AdapterEvent::Status {
                        status: ImChannelStatus::Reconnecting,
                        error: Some(format!("Telegram 长轮询网络异常: {}", e.without_url())),
                        bot_username: bot_username.clone(),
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
            bot_username,
            reconnect_attempt: 0,
        });
    });

    outbound
}

fn initial_offset(cursor: Option<&str>) -> i64 {
    cursor
        .and_then(|value| value.trim().parse().ok())
        .unwrap_or(0)
}

fn telegram_thread(chat_id: &str, msg: &Value) -> (String, Option<String>, Option<String>) {
    // Ordinary replies also carry message_thread_id. Only an actual topic is a
    // separate session, and the forum's General topic uses the default route.
    let topic = msg["message_thread_id"].as_i64().filter(|id| {
        *id > 0 && msg["is_topic_message"] == true && !(*id == 1 && msg["chat"]["is_forum"] == true)
    });
    let message_id = msg["message_id"].as_i64();
    match topic {
        Some(id) => (
            format!("tg:{chat_id}:{id}"),
            Some(id.to_string()),
            message_id.map(|mid| format!("tg:{mid}:{id}")),
        ),
        None => (
            format!("tg:{chat_id}"),
            None,
            message_id.map(|id| id.to_string()),
        ),
    }
}

// getUpdates acknowledges everything before offset. Keep a growing album
// unacknowledged until its last update is stable for one short poll. Telegram
// allows ten items per album. Count intervening updates too to bound the delay.
fn ready_updates<'a>(updates: &'a [Value], waiting: &mut Option<i64>) -> &'a [Value] {
    let previous = waiting.take();
    let Some(last) = updates.last() else {
        return updates;
    };
    let message = &last["message"];
    let Some(group) = message["media_group_id"]
        .as_str()
        .filter(|id| !id.is_empty())
    else {
        return updates;
    };
    let Some(start) = updates.iter().position(|update| {
        update["message"]["media_group_id"] == group
            && update["message"]["chat"]["id"] == message["chat"]["id"]
    }) else {
        return updates;
    };
    let Some(id) = last["update_id"].as_i64() else {
        return updates;
    };
    if previous == Some(id) || updates.len() - start >= 10 {
        return updates;
    }
    *waiting = Some(id);
    &updates[..start]
}

// Admission (mentions, rate limits and pairing) must run once per album. The
// first message remains the target for reactions, replies and replay detection.
fn telegram_inbounds(channel_id: &str, updates: &[Value], bot: &Value) -> Vec<ImInboundMessage> {
    let mut messages: Vec<ImInboundMessage> = Vec::new();
    let mut albums = std::collections::HashMap::new();
    let mut seen = std::collections::HashSet::new();
    for update in updates {
        let Some(mut msg) = parse_telegram_update(channel_id, update, bot) else {
            continue;
        };
        if let Some(group) = update["message"]["media_group_id"]
            .as_str()
            .filter(|id| !id.is_empty())
        {
            if !seen.insert((msg.chat_id.clone(), msg.platform_message_id.clone())) {
                continue;
            }
            let key = (group, msg.thread_key.clone(), msg.sender_id.clone());
            let index = *albums.entry(key).or_insert(messages.len());
            if let Some(album) = messages.get_mut(index) {
                album.mentioned_bot |= msg.mentioned_bot;
                album
                    .pending_attachments
                    .append(&mut msg.pending_attachments);
                if !msg.text.is_empty() {
                    if !album.text.is_empty() {
                        album.text.push('\n');
                    }
                    album.text.push_str(&msg.text);
                }
                if album.quoted_text.is_none() {
                    album.quoted_text = msg.quoted_text;
                    album.quoted_sender = msg.quoted_sender;
                }
                continue;
            }
        }
        messages.push(msg);
    }
    messages
}

fn parse_telegram_update(channel_id: &str, upd: &Value, bot: &Value) -> Option<ImInboundMessage> {
    // 1. Inline keyboard button callback (used for tool approval buttons).
    if let Some(cb) = upd.get("callback_query") {
        let cb_id = cb.get("id").and_then(Value::as_str)?;
        let from = cb.get("from")?;
        let sender_id = from.get("id").and_then(Value::as_i64)?.to_string();
        let sender_name = format_tg_user_name(from);
        let msg = cb.get("message")?;
        let chat = msg.get("chat")?;
        let chat_id = chat.get("id").and_then(Value::as_i64)?.to_string();
        let chat_type = chat
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("private");
        let is_group = chat_type != "private";
        let data = cb.get("data").and_then(Value::as_str)?.to_string();
        let (thread_key, thread_id, reply_token) = telegram_thread(&chat_id, msg);
        return Some(ImInboundMessage {
            pending_attachments: Vec::new(),
            channel_id: channel_id.to_string(),
            platform: ImPlatform::Telegram,
            platform_message_id: format!("cb_{cb_id}"),
            chat_id,
            thread_key,
            thread_id,
            is_group,
            mentioned_bot: true,
            is_at_all: false,
            quoted_text: None,
            quoted_sender: None,
            sender_id,
            sender_name,
            text: String::new(),
            attachments: Vec::new(),
            reply_token,
            action_payload: Some(data),
        });
    }

    // 2. Regular incoming message.
    let msg = upd.get("message")?;
    let from = msg.get("from")?;
    if from.get("is_bot").and_then(Value::as_bool).unwrap_or(false) {
        return None;
    }
    let sender_id = from.get("id").and_then(Value::as_i64)?.to_string();
    let sender_name = format_tg_user_name(from);
    let chat = msg.get("chat")?;
    let chat_id = chat.get("id").and_then(Value::as_i64)?.to_string();
    let chat_type = chat
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("private");
    let is_group = chat_type != "private";
    let msg_id = msg.get("message_id").and_then(Value::as_i64)?.to_string();
    let (thread_key, thread_id, reply_token) = telegram_thread(&chat_id, msg);

    let mut reply = &msg["reply_to_message"];
    if msg["is_topic_message"] == true
        && msg["message_thread_id"].is_number()
        && msg["message_thread_id"] == reply["message_id"]
        && msg["quote"].is_null()
    {
        // Telegram supplies the topic creation event as an implicit parent.
        reply = &Value::Null;
    }
    let quoted_text = telegram_quote(reply, &msg["quote"]);
    let quoted_sender = format_tg_user_name(&reply["from"])
        .or_else(|| reply["from"]["id"].as_i64().map(|id| id.to_string()));
    let mut pending_attachments = telegram_attachments(msg, &msg_id);
    // A reply can ask about the original media. An explicit text selection
    // or a new upload already identifies the content the user chose.
    if pending_attachments.is_empty() && msg["text"].is_string() && msg["quote"].is_null() {
        if let Some(id) = reply["message_id"].as_i64() {
            pending_attachments = telegram_attachments(reply, &id.to_string());
        }
    }

    let (mut cleaned_text, direct_mention) = telegram_message_text(
        msg,
        bot,
        is_group && pending_attachments.is_empty() && quoted_text.is_none(),
    );
    if cleaned_text.is_empty() && pending_attachments.is_empty() {
        cleaned_text = msg["sticker"]["emoji"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
    }
    // A valid command addressed to us has already lost its suffix. Never route
    // a command for another bot, including when our name also occurs in the body.
    if cleaned_text
        .split_whitespace()
        .next()
        .and_then(|word| word.strip_prefix('/'))
        .and_then(|word| word.split_once('@'))
        .is_some_and(|(command, name)| telegram_identifier(command) && telegram_identifier(name))
    {
        return None;
    }
    let mentioned_bot = !is_group || direct_mention || telegram_sender_is_bot(&reply["from"], bot);
    if cleaned_text.is_empty() && pending_attachments.is_empty() && !(is_group && direct_mention) {
        return None;
    }

    Some(ImInboundMessage {
        pending_attachments,
        channel_id: channel_id.to_string(),
        platform: ImPlatform::Telegram,
        platform_message_id: msg_id,
        chat_id,
        thread_key,
        thread_id,
        is_group,
        mentioned_bot,
        is_at_all: false,
        quoted_text,
        quoted_sender,
        sender_id,
        sender_name,
        text: cleaned_text,
        attachments: Vec::new(),
        reply_token,
        action_payload: None,
    })
}

fn telegram_attachments(msg: &Value, msg_id: &str) -> Vec<ImPendingAttachment> {
    let photos = msg["photo"]
        .as_array()
        .or_else(|| msg["live_photo"]["photo"].as_array())
        .and_then(|photos| {
            photos
                .iter()
                .filter(|photo| photo["file_id"].as_str().is_some_and(|id| !id.is_empty()))
                .max_by_key(|photo| {
                    let area = photo["width"]
                        .as_u64()
                        .unwrap_or(0)
                        .saturating_mul(photo["height"].as_u64().unwrap_or(0));
                    (area, photo["file_size"].as_u64().unwrap_or(0))
                })
        });
    let sticker = msg.get("sticker");
    let preview = sticker.is_some_and(|s| s["is_animated"] == true || s["is_video"] == true);
    [
        (
            "photo",
            photos,
            format!("tg_photo_{msg_id}.jpg"),
            Some("image/jpeg"),
        ),
        // A live photo also exposes its still image as message.photo.
        (
            "live_photo",
            msg.get("live_photo"),
            format!("tg_live_{msg_id}.mp4"),
            Some("video/mp4"),
        ),
        // Animations also arrive as document for backwards compatibility.
        (
            "document",
            msg.get("document").filter(|_| msg["animation"].is_null()),
            "document.bin".into(),
            None,
        ),
        (
            "video",
            msg.get("video"),
            format!("tg_video_{msg_id}.mp4"),
            Some("video/mp4"),
        ),
        (
            "video_note",
            msg.get("video_note"),
            format!("tg_note_{msg_id}.mp4"),
            Some("video/mp4"),
        ),
        (
            "animation",
            msg.get("animation"),
            format!("tg_animation_{msg_id}.mp4"),
            Some("video/mp4"),
        ),
        if preview {
            (
                "sticker",
                sticker.and_then(|s| s.get("thumbnail")),
                format!("tg_sticker_{msg_id}.jpg"),
                Some("image/jpeg"),
            )
        } else {
            (
                "sticker",
                sticker,
                format!("tg_sticker_{msg_id}.webp"),
                Some("image/webp"),
            )
        },
        (
            "voice",
            msg.get("voice"),
            format!("tg_voice_{msg_id}.ogg"),
            Some("audio/ogg"),
        ),
        (
            "audio",
            msg.get("audio"),
            format!("tg_audio_{msg_id}.mp3"),
            None,
        ),
    ]
    .into_iter()
    .filter_map(|(kind, file, default_name, default_mime)| {
        let file = file?;
        let file_id = file["file_id"].as_str().filter(|id| !id.is_empty())?;
        Some(ImPendingAttachment {
            url_or_key: file_id.into(),
            file_name: file["file_name"]
                .as_str()
                .filter(|name| !name.trim().is_empty())
                .map(str::to_owned)
                .unwrap_or(default_name),
            mime_type: file["mime_type"]
                .as_str()
                .or(default_mime)
                .map(str::to_owned),
            kind: kind.into(),
            aes_key: None,
            extra: Value::Null,
        })
    })
    .collect()
}

fn telegram_sender_is_bot(user: &Value, bot: &Value) -> bool {
    if let (Some(sender), Some(id)) = (user["id"].as_i64(), bot["id"].as_i64()) {
        return sender == id;
    }
    user["username"]
        .as_str()
        .zip(bot["username"].as_str())
        .is_some_and(|(sender, name)| !name.is_empty() && sender.eq_ignore_ascii_case(name))
}

fn telegram_content(msg: &Value) -> (&str, &Value) {
    match msg["text"].as_str().filter(|s| !s.trim().is_empty()) {
        Some(text) => (text, &msg["entities"]),
        None => (
            msg["caption"].as_str().unwrap_or_default(),
            &msg["caption_entities"],
        ),
    }
}

// Telegram counts UTF-16 code units. The middle of a surrogate pair is not a boundary.
fn telegram_offsets(text: &str) -> Vec<Option<usize>> {
    let mut offsets = Vec::with_capacity(text.len() + 1);
    for (index, ch) in text.char_indices() {
        offsets.push(Some(index));
        if ch.len_utf16() == 2 {
            offsets.push(None);
        }
    }
    offsets.push(Some(text.len()));
    offsets
}

fn telegram_quote(reply: &Value, quote: &Value) -> Option<String> {
    let (source, entities) = telegram_content(reply);
    let (text, start) =
        if let Some(excerpt) = quote["text"].as_str().filter(|s| !s.trim().is_empty()) {
            // Only reuse source links when the selected excerpt still matches at its given position.
            let start = quote["position"]
                .as_u64()
                .and_then(|pos| usize::try_from(pos).ok())
                .filter(|&pos| {
                    telegram_offsets(source)
                        .get(pos)
                        .copied()
                        .flatten()
                        .is_some_and(|i| source[i..].starts_with(excerpt))
                });
            let Some(start) = start else {
                return Some(excerpt.trim().chars().take(1200).collect());
            };
            (excerpt, start)
        } else {
            (source, 0)
        };
    if text.trim().is_empty() {
        return None;
    }
    let (rendered, _) = render_telegram_text(text, entities, start, None, false);
    Some(rendered.chars().take(1200).collect())
}

fn telegram_message_text(msg: &Value, bot: &Value, wait_on_bare_mentions: bool) -> (String, bool) {
    let (text, entities) = telegram_content(msg);
    render_telegram_text(text, entities, 0, Some(bot), wait_on_bare_mentions)
}

fn telegram_identifier(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn render_telegram_text(
    text: &str,
    entities: &Value,
    selection_start: usize,
    bot: Option<&Value>,
    mut wait: bool,
) -> (String, bool) {
    let is_own_name = |name: &str| {
        bot.and_then(|bot| bot["username"].as_str())
            .is_some_and(|bot| !bot.is_empty() && name.eq_ignore_ascii_case(bot))
    };
    let mut spans = Vec::new();
    if let Some(entities) = entities.as_array().filter(|list| !list.is_empty()) {
        let offsets = telegram_offsets(text);
        let byte_at = |unit: usize| offsets.get(unit).copied().flatten();
        for entity in entities {
            let unit = |key: &str| usize::try_from(entity[key].as_u64()?).ok();
            let (Some(offset), Some(length)) = (unit("offset"), unit("length")) else {
                continue;
            };
            let Some(end) = offset.checked_add(length) else {
                continue;
            };
            let start = offset.saturating_sub(selection_start);
            let mut end = end.saturating_sub(selection_start);
            let kind = entity["type"].as_str();
            if bot.is_none() && kind == Some("text_link") {
                end = end.min(offsets.len() - 1);
            }
            let (Some(start), Some(end)) = (byte_at(start), byte_at(end)) else {
                continue;
            };
            if start >= end {
                continue;
            }
            let span = &text[start..end];
            if kind == Some("text_link") {
                if let Some(url) = entity["url"].as_str().filter(|url| {
                    (url.starts_with("https://") || url.starts_with("http://"))
                        && !url.contains(char::is_whitespace)
                        && !url.contains(char::is_control)
                        && *url != span
                }) {
                    spans.push((start, end, Some(format!("{span} ({url})"))));
                    wait = false;
                }
                continue;
            }
            let Some(bot) = bot else { continue };
            let (start, own) = match kind {
                Some("mention") if span.starts_with('@') => (start, is_own_name(&span[1..])),
                Some("text_mention") => (start, telegram_sender_is_bot(&entity["user"], bot)),
                Some("bot_command") => {
                    let Some((cmd, name)) = span.split_once('@') else {
                        continue;
                    };
                    (start + cmd.len(), is_own_name(name))
                }
                _ => continue,
            };
            spans.push((start, end, (!own).then(|| text[start..end].to_owned())));
        }
        spans.sort_by_key(|span| span.0);
    } else if bot.is_some() {
        for (start, _) in text.match_indices('@') {
            // Without entities, distinguish /cmd@bot and @alice@bot from an
            // email address or an @-scoped package in a path.
            let prefix = &text[..start];
            if prefix.ends_with(|ch: char| {
                ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.' | '-' | '/')
            }) && !spans.last().is_some_and(|(_, end, _)| *end == start)
                && !prefix
                    .rsplit(char::is_whitespace)
                    .next()
                    .and_then(|word| word.strip_prefix('/'))
                    .is_some_and(telegram_identifier)
            {
                continue;
            }
            let name = text[start + 1..]
                .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                .next()
                .unwrap_or_default();
            if !name.is_empty() {
                spans.push((
                    start,
                    start + name.len() + 1,
                    (!is_own_name(name)).then(|| format!("@{name}")),
                ));
            }
        }
    }
    super::clean_mentions(
        text,
        spans
            .iter()
            .map(|(start, end, label)| (*start, *end, label.as_deref())),
        wait,
    )
}

fn format_tg_user_name(from: &Value) -> Option<String> {
    let first = from.get("first_name").and_then(Value::as_str).unwrap_or("");
    let last = from.get("last_name").and_then(Value::as_str).unwrap_or("");
    let full = format!("{first} {last}").trim().to_string();
    if !full.is_empty() {
        return Some(full);
    }
    from.get("username")
        .and_then(Value::as_str)
        .map(|u| format!("@{u}"))
}

#[cfg(test)]
mod tests {
    const PNG: &[u8] = include_bytes!("../../../../src-tauri/icons/32x32.png");

    use super::*;

    #[test]
    fn outbound_html_uses_table_rows_that_fit_within_the_chunk_limit() {
        let long_divider = "-".repeat(ImPlatform::Telegram.max_text_chars());
        let table = format!(
            "| Name | Status | Owner | ETA |\n| {long_divider} | --- | --- | --- |\n| **Build** | Green | Lin | Today |"
        );
        let html: Vec<_> = telegram_markdown_chunks(&table)
            .map(|chunk| markdown_to_telegram_html(&chunk))
            .collect();
        assert_eq!(
            html,
            ["• <b>Build</b>\n  Status: Green\n  Owner: Lin\n  ETA: Today"]
        );
    }

    #[test]
    fn restart_resumes_the_saved_update_offset() {
        for (stored, expected) in [
            (None, 0),
            (Some(""), 0),
            (Some("invalid"), 0),
            (Some("  598001\n"), 598001),
        ] {
            assert_eq!(initial_offset(stored), expected);
        }
    }

    fn forum_message() -> Value {
        json!({
            "message_id": 23,
            "message_thread_id": 42,
            "is_topic_message": true,
            "chat": { "id": -100555, "type": "supergroup", "is_forum":true },
            "from": { "id": 7 },
            "text": "Hello",
        })
    }

    fn routed_target(message: ImInboundMessage) -> ImOutboundTarget {
        ImOutboundTarget {
            chat_id: message.chat_id,
            thread_id: None,
            is_group: message.is_group,
            reply_to_message_id: Some(message.platform_message_id),
            reply_token: message.reply_token,
        }
    }

    #[tokio::test]
    async fn telegram_get_file_downloads_original_bytes_and_rejects_incomplete_metadata() {
        use axum::{
            routing::{get, post},
            Json, Router,
        };

        let (tx, mut sent) = mpsc::unbounded_channel();
        let metadata = post(|Json(body): Json<Value>| async move {
            let result = match body["file_id"].as_str().unwrap() {
                "original" => json!({"file_path":"photos/image.png","file_size":PNG.len()}),
                "big" => {
                    json!({"file_path":"photos/image.png","file_size":IM_MAX_ATTACHMENT_BYTES+1})
                }
                "empty" => json!({"file_path":""}),
                "invalid" => json!({"file_path":"../image.png"}),
                "short" => json!({"file_path":"photos/short","file_size":PNG.len()}),
                "redirect" => json!({"file_path":"photos/redirect"}),
                _ => panic!("unexpected Telegram file id"),
            };
            Json(json!({"ok":true,"result":result}))
        });
        let base = super::super::mock_http(
            Router::new()
                .route("/botmock/getFile", metadata)
                .route(
                    "/file/botmock/photos/image.png",
                    get(move || async move {
                        tx.send(()).unwrap();
                        PNG
                    }),
                )
                .route("/file/botmock/photos/short", get(|| async { &PNG[..8] }))
                .route(
                    "/file/botmock/photos/redirect",
                    get(|| async {
                        axum::response::Redirect::temporary("/file/botmock/photos/image.png")
                    }),
                ),
        )
        .await;
        let client = TelegramOutbound {
            http: reqwest::Client::builder().no_proxy().build().unwrap(),
            unredirected_http: super::super::test_unredirected_http(),
            api_base: base.as_str().trim_end_matches('/').into(),
            token: "mock".into(),
        };
        let dir = tempfile::tempdir().unwrap();
        let mut msg = forum_message();
        msg["document"] = json!({"file_id":"original","file_name":"原图.bin","mime_type":"application/octet-stream"});
        let mut pending = parse_telegram_update("c", &json!({"message":msg}), &Value::Null)
            .unwrap()
            .pending_attachments
            .pop()
            .unwrap();
        let file = client
            .download_pending_attachment(&pending, dir.path())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(std::fs::read(&file.local_path).unwrap(), PNG);
        assert_eq!(file.mime_type.as_deref(), Some("image/png"));
        assert_eq!(file.file_name, "原图.png");
        for id in ["big", "empty", "invalid", "short", "redirect"] {
            pending.url_or_key = id.into();
            let err = client
                .download_pending_attachment(&pending, dir.path())
                .await
                .unwrap_err();
            assert!(!err.contains("botmock"));
        }
        assert!(sent.try_recv().is_ok() && sent.try_recv().is_err());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[tokio::test]
    async fn telegram_attachment_receipt_requires_a_message_and_never_reposts_on_ambiguity() {
        use axum::{routing::post, Json, Router};
        let (tx, mut attempts) = mpsc::unbounded_channel();
        let base = super::super::mock_http(Router::new().fallback(post(
            move |uri: axum::http::Uri| async move {
                tx.send(uri).unwrap();
                Json(json!({"ok":true,"result":{}}))
            },
        )))
        .await;
        let client = TelegramOutbound {
            http: reqwest::Client::builder().no_proxy().build().unwrap(),
            unredirected_http: super::super::test_unredirected_http(),
            api_base: base.as_str().trim_end_matches('/').into(),
            token: "mock".into(),
        };
        let update = json!({"message":forum_message()});
        let target =
            routed_target(parse_telegram_update("telegram", &update, &Value::Null).unwrap());
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("image");
        std::fs::write(&path, PNG).unwrap();
        let error = client
            .send_media_file(&target, &path, None)
            .await
            .unwrap_err();
        assert!(super::super::is_uncertain_delivery(&error));
        assert_eq!(attempts.try_recv().unwrap().path(), "/botmock/sendPhoto");
        assert!(attempts.try_recv().is_err());
    }

    #[tokio::test]
    async fn media_preserves_forum_replies_mime_and_caption_when_sent_or_rejected() {
        use axum::{body::Bytes, http::Uri, routing::post, Json, Router};
        assert_eq!(
            telegram_media_method("image/jpeg", IM_MAX_UPLOAD_BYTES + 1),
            ("sendDocument", "document")
        );
        let (tx, mut received) = mpsc::unbounded_channel();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client = TelegramOutbound {
            http: reqwest::Client::builder().no_proxy().build().unwrap(),
            unredirected_http: super::super::test_unredirected_http(),
            api_base: format!("http://{}", listener.local_addr().unwrap()),
            token: "mock".into(),
        };
        let app = Router::new().fallback(post(move |uri: Uri, bytes: Bytes| {
            let body = String::from_utf8_lossy(&bytes).to_string();
            let rejected = body.contains("panorama.png") && uri.path().ends_with("/sendPhoto");
            let denied = body.contains("denied.png");
            tx.send((uri.path().to_string(), body)).unwrap();
            async move {
                if rejected || denied {
                    let description = if denied {
                        "not enough rights"
                    } else {
                        "PHOTO_INVALID_DIMENSIONS"
                    };
                    (
                        StatusCode::BAD_REQUEST,
                        Json(json!({"ok":false,"error_code":400,"description":description})),
                    )
                } else {
                    (
                        StatusCode::OK,
                        Json(json!({"ok":true,"result":{"message_id":24}})),
                    )
                }
            }
        }));
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let update = json!({"message": forum_message()});
        let target =
            routed_target(parse_telegram_update("telegram", &update, &Value::Null).unwrap());
        let tmp = tempfile::tempdir().unwrap();
        for (name, data, method, field, mime) in [
            ("photo.bin", PNG, "sendPhoto", "photo", "image/png"),
            (
                "report.pdf",
                b"%PDF-1.4",
                "sendDocument",
                "document",
                "application/pdf",
            ),
            ("clip.mp4", b"movie", "sendVideo", "video", "video/mp4"),
            ("song.mp3", b"ID3", "sendAudio", "audio", "audio/mpeg"),
            (
                "hello.gif",
                b"GIF89a",
                "sendAnimation",
                "animation",
                "image/gif",
            ),
            (
                "panorama.png",
                b"wide",
                "sendDocument",
                "document",
                "image/png",
            ),
        ] {
            let path = tmp.path().join(name);
            std::fs::write(&path, data).unwrap();
            client
                .send_media_file(&target, &path, Some("说明"))
                .await
                .unwrap();
            if name == "panorama.png" {
                assert_eq!(received.try_recv().unwrap().0, "/botmock/sendPhoto");
            }
            let (uri, body) = received.try_recv().unwrap();
            assert_eq!(uri, format!("/botmock/{method}"));
            assert!(body.contains(&format!("name=\"{field}\"; filename=\"{name}\"")));
            assert!(body.contains(&format!("Content-Type: {mime}")));
            assert!(body.contains("name=\"message_thread_id\"\r\n\r\n42"));
            assert!(body.contains("name=\"caption\"\r\n\r\n说明"));
            assert!(
                body.contains("name=\"reply_parameters\"") && body.contains("\"message_id\":23")
            );
        }
        let path = tmp.path().join("denied.png");
        std::fs::write(&path, b"test").unwrap();
        assert!(client.send_media_file(&target, &path, None).await.is_err());
        assert_eq!(received.try_recv().unwrap().0, "/botmock/sendPhoto");
        assert!(received.try_recv().is_err());
        server.abort();
    }

    #[test]
    fn each_bot_matches_only_its_own_mentions_in_the_same_update() {
        let mut msg = forum_message();
        msg["text"] = json!("@alpha_bot @bravo_bot 请分别介绍自己");
        msg["entities"] = json!([
            {"type":"mention","offset":0,"length":10},
            {"type":"mention","offset":11,"length":10}
        ]);
        let update = json!({"message":msg});
        for (bot, peer) in [("alpha_bot", "@bravo_bot"), ("bravo_bot", "@alpha_bot")] {
            let inbound =
                parse_telegram_update("telegram", &update, &json!({"username":bot})).unwrap();
            assert!(inbound.mentioned_bot);
            assert_eq!(inbound.text, format!("{peer} 请分别介绍自己"));
        }
        let other =
            parse_telegram_update("telegram", &update, &json!({"username":"other_bot"})).unwrap();
        assert!(!other.mentioned_bot);
        assert_eq!(other.text, msg["text"].as_str().unwrap());
    }

    #[test]
    fn mentions_respect_entity_boundaries_identity_and_commands() {
        let bot = json!({"id":42,"username":"kivio_bot"});
        let mut msg = forum_message();
        msg["text"] = json!("📷 @kivio_bot @alice");
        msg["entities"] = json!([
            {"type":"mention","offset":1,"length":11},
            {"type":"mention","offset":3,"length":99999},
            {"type":"code","offset":3,"length":10},
            {"type":"mention","offset":14,"length":6}
        ]);
        assert_eq!(
            telegram_message_text(&msg, &bot, true),
            ("📷 @kivio_bot @alice".into(), false)
        );
        msg["text"] = json!("/help@kivio_bot @alice");
        msg["entities"] = json!([
            {"type":"bot_command","offset":0,"length":15},
            {"type":"mention","offset":16,"length":6}
        ]);
        assert_eq!(
            telegram_message_text(&msg, &bot, true),
            ("/help @alice".into(), true)
        );
        msg["text"] = json!("小助手 @alice 你好");
        msg["entities"] = json!([
            {"type":"text_mention","offset":0,"length":3,"user":{"id":99,"username":"kivio_bot"}},
            {"type":"mention","offset":4,"length":6}
        ]);
        assert!(!telegram_message_text(&msg, &bot, true).1);
        msg["entities"][0]["user"] = json!({"id":42});
        assert_eq!(
            telegram_message_text(&msg, &bot, true),
            ("@alice 你好".into(), true)
        );
        msg["reply_to_message"] = json!({"from":{"id":42},"text":"上一条"});
        msg["text"] = json!("@alice @bravo 帮我确认一下");
        msg.as_object_mut().unwrap().remove("entities");
        let reply = parse_telegram_update("telegram", &json!({"message":msg}), &bot).unwrap();
        assert!(reply.mentioned_bot);
        assert_eq!(reply.text, msg["text"].as_str().unwrap());
    }

    #[test]
    fn group_prompt_keeps_the_bot_as_an_addressee_alongside_other_mentions() {
        use crate::{format::format_fenced_inbound_prompt, types::ImChannelConfig};
        let channel: ImChannelConfig = serde_json::from_value(json!({
            "id":"telegram", "botId":"bot", "platform":"telegram", "displayName":"Group",
            "credentialRef":"key", "createdAt":0, "updatedAt":0
        }))
        .unwrap();
        for (text, bot_offset, peer_offset) in [
            ("@Kivio_Bot @alice 一起看看？", 0, 11),
            ("@alice @Kivio_Bot 一起看看？", 7, 0),
        ] {
            let mut msg = forum_message();
            msg["text"] = json!(text);
            msg["entities"] = json!([
                {"type":"mention","offset":bot_offset,"length":10},
                {"type":"mention","offset":peer_offset,"length":6}
            ]);
            let mut inbound = parse_telegram_update(
                "telegram",
                &json!({"message":msg}),
                &json!({"id":42,"username":"kivio_bot"}),
            )
            .unwrap();
            assert!(inbound.mentioned_bot);
            assert_eq!(inbound.text, "@alice 一起看看？");
            assert!(!inbound.text.contains("@Kivio_Bot"));
            let prompt = format_fenced_inbound_prompt(&channel, &inbound, true, None, &[]);
            let (header, body) = prompt.split_once("<external_message platform=").unwrap();
            assert!(header.contains("本条消息已唤醒你"), "{header}");
            assert!(body.contains("@alice") && body.contains("一起看看？"));
            inbound.mentioned_bot = false;
            let passive = format_fenced_inbound_prompt(&channel, &inbound, true, None, &[]);
            assert!(!passive.contains("本条消息已唤醒你"));
        }
    }

    #[test]
    fn multiple_mentions_only_leave_the_group_waiting_for_the_question() {
        let mut msg = forum_message();
        msg["text"] = json!("@alice @kivio_bot");
        msg["entities"] = json!([
            {"type":"mention","offset":0,"length":6},
            {"type":"mention","offset":7,"length":10}
        ]);
        let inbound = parse_telegram_update(
            "telegram",
            &json!({"message":msg}),
            &json!({"id":42,"username":"kivio_bot"}),
        )
        .unwrap();
        assert!(inbound.mentioned_bot && inbound.text.is_empty());
        let bot = json!({"username":"kivio_bot"});
        msg["photo"] = json!([{"file_id":"photo"}]);
        msg["caption"] = msg["text"].take();
        msg["caption_entities"] = msg["entities"].take();
        let photo = parse_telegram_update("telegram", &json!({"message":msg}), &bot).unwrap();
        assert!(photo.mentioned_bot);
        assert_eq!(photo.text, "@alice");
        assert_eq!(photo.pending_attachments.len(), 1);
    }

    #[test]
    fn caption_recognizes_a_named_bot_mention_after_emoji_and_another_member() {
        let mut msg = forum_message();
        msg.as_object_mut().unwrap().remove("text");
        msg["photo"] = json!([{"file_id":"photo"}]);
        msg["caption"] = json!("📷 @alice 小助手 看看图");
        msg["caption_entities"] = json!([
            {"type":"mention","offset":3,"length":6},
            {"type":"text_mention","offset":10,"length":3,"user":{"id":42,"username":"Kivio_Bot"}}
        ]);
        let inbound = parse_telegram_update(
            "telegram",
            &json!({"message":msg}),
            &json!({"id":42,"username":"kivio_bot"}),
        )
        .unwrap();
        assert!(inbound.mentioned_bot);
        assert_eq!(inbound.text, "📷 @alice 看看图");
        assert_eq!(inbound.pending_attachments.len(), 1);
    }

    #[test]
    fn extracts_inline_replies_and_delivers_empty_bot_mentions() {
        let mut update = json!({"message": forum_message()});
        update["message"]["text"] = json!("  @KiViO_Bot ");
        update["message"]["reply_to_message"] = json!({
            "text": "上次的决定",
            "from": {"id": 99, "first_name": "小王", "username": "wang"}
        });
        let message = parse_telegram_update(
            "telegram",
            &update,
            &json!({"id":42,"username":"kivio_bot"}),
        )
        .unwrap();
        assert!(message.is_group && message.mentioned_bot);
        assert!(message.text.is_empty());
        assert_eq!(message.quoted_text.as_deref(), Some("上次的决定"));
        assert_eq!(message.quoted_sender.as_deref(), Some("小王"));

        update["message"]["text"] = json!("@kivio_bot_help 继续");
        update["message"]["reply_to_message"] = json!({
            "caption": "图".repeat(1201), "from": {"username": "wang"},
        });
        let message = parse_telegram_update(
            "telegram",
            &update,
            &json!({"id":42,"username":"kivio_bot"}),
        )
        .unwrap();
        assert!(!message.mentioned_bot);
        assert_eq!(message.text, "@kivio_bot_help 继续");
        assert_eq!(message.quoted_text.unwrap(), "图".repeat(1200));
        assert_eq!(message.quoted_sender.as_deref(), Some("@wang"));
    }

    #[tokio::test]
    async fn sends_reaction_to_the_inbound_message_id() {
        use axum::{routing::post, Json, Router};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let api_base = format!("http://{}", listener.local_addr().unwrap());
        let (requests, mut received) = tokio::sync::mpsc::unbounded_channel();
        let app = Router::new().route(
            "/botmock-token/setMessageReaction",
            post(move |Json(body): Json<Value>| async move {
                requests.send(body).unwrap();
                axum::http::StatusCode::BAD_REQUEST
            }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = TelegramOutbound {
            http: reqwest::Client::builder().no_proxy().build().unwrap(),
            unredirected_http: super::super::test_unredirected_http(),
            api_base,
            token: "mock-token".into(),
        };
        let update = json!({"message": forum_message()});
        let mut target =
            routed_target(parse_telegram_update("telegram", &update, &Value::Null).unwrap());
        client.send_reaction(&target, "👍").await;
        assert_eq!(
            received.try_recv().unwrap(),
            json!({"chat_id": "-100555", "message_id": 23, "reaction": [{"type": "emoji", "emoji": "👍"}]})
        );
        target.reply_to_message_id = Some("invalid".into());
        client.send_reaction(&target, "👍").await;
        assert!(received.try_recv().is_err());
        server.abort();
    }

    #[test]
    fn entity_error_retries_plain_text_with_topic_reply_and_keyboard_intact() {
        let update = json!({ "message": forum_message() });
        let inbound = parse_telegram_update("channel", &update, &Value::Null).unwrap();
        assert_eq!(inbound.thread_key, "tg:-100555:42");
        let markup =
            json!({ "inline_keyboard": [[{ "text": "Approve", "callback_data": "approve:1" }]] });
        let mut payload = send_message_payload(&routed_target(inbound), Some(markup.clone()));
        payload["text"] = json!("<b>reply</b>");
        payload["parse_mode"] = json!("HTML");
        let original = payload.clone();

        for (status, code) in [
            (StatusCode::TOO_MANY_REQUESTS, 429),
            (StatusCode::FORBIDDEN, 403),
        ] {
            let err = TelegramError::from_response(
                status,
                &json!({
                    "error_code": code, "description": "can't parse entities",
                }),
            );
            assert!(!prepare_plain_text_retry(&err, &mut payload, "**reply**"));
            assert_eq!(payload, original);
        }
        let timeout = TelegramError {
            status: None,
            code: None,
            description: "timeout".into(),
            retry_after: None,
        };
        assert!(!prepare_plain_text_retry(
            &timeout,
            &mut payload,
            "**reply**"
        ));
        let invalid_topic = TelegramError::from_response(
            StatusCode::BAD_REQUEST,
            &json!({
                "error_code": 400, "description": "Bad Request: message thread not found",
            }),
        );
        assert!(!prepare_plain_text_retry(
            &invalid_topic,
            &mut payload,
            "**reply**"
        ));

        let entity_error = TelegramError::from_response(
            StatusCode::BAD_REQUEST,
            &json!({
                "error_code": 400, "description": "Bad Request: can't parse entities: unsupported tag",
            }),
        );
        assert!(prepare_plain_text_retry(
            &entity_error,
            &mut payload,
            "**reply**"
        ));
        assert_eq!(
            payload,
            json!({
                "chat_id": "-100555",
                "message_thread_id": 42,
                "reply_parameters": { "message_id": 23, "allow_sending_without_reply": true },
                "reply_markup": markup,
                "disable_web_page_preview": true,
                "text": "**reply**",
            })
        );
    }

    #[tokio::test]
    async fn rate_limited_requests_retry_once() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let body = r#"{"ok":false,"error_code":429,"description":"Too Many Requests","parameters":{"retry_after":0}}"#;
            let response = format!(
                "HTTP/1.1 429 Too Many Requests\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len(),
            );
            for _ in 0..3 {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut buffer = [0; 4096];
                assert!(socket.read(&mut buffer).await.unwrap() > 0);
                socket.write_all(response.as_bytes()).await.unwrap();
            }
        });
        let client = TelegramOutbound {
            http: reqwest::Client::builder().no_proxy().build().unwrap(),
            unredirected_http: super::super::test_unredirected_http(),
            api_base: TG_API_BASE.into(),
            token: String::new(),
        };
        let err = tokio::time::timeout(
            Duration::from_secs(3),
            client.call(|| client.http.get(&url)),
        )
        .await
        .unwrap()
        .unwrap_err();
        assert_eq!(err.code, Some(429));
        tokio::time::timeout(Duration::from_secs(3), server)
            .await
            .unwrap()
            .unwrap();

        let err = TelegramError::from_response(
            StatusCode::TOO_MANY_REQUESTS,
            &json!({ "parameters": { "retry_after": 45 } }),
        );
        assert_eq!(err.retry_delay(), Some(Duration::from_secs(45)));
        let capped = TelegramError::from_response(
            StatusCode::TOO_MANY_REQUESTS,
            &json!({ "parameters": { "retry_after": 120 } }),
        );
        assert_eq!(capped.retry_delay(), Some(Duration::from_secs(60)));
    }

    #[test]
    fn ordinary_replies_and_general_topic_do_not_fork_the_chat_or_set_a_reply_thread() {
        for (id, forum, topic) in [(904, false, false), (1, true, true)] {
            let mut msg = forum_message();
            msg["message_thread_id"] = json!(id);
            msg["chat"]["is_forum"] = json!(forum);
            msg["is_topic_message"] = json!(topic);
            let inbound =
                parse_telegram_update("channel", &json!({"message":msg}), &Value::Null).unwrap();
            assert_eq!(inbound.thread_key, "tg:-100555");
            assert!(inbound.thread_id.is_none());
            assert_eq!(target_thread_id(&routed_target(inbound)), None);
        }
    }

    #[test]
    fn selected_quote_preserves_only_the_selected_excerpt_and_its_link() {
        let mut msg = forum_message();
        msg["text"] = json!("📌 @Kivio_Bot 看这里");
        msg["entities"] = json!([
            {"type":"mention","offset":3,"length":10},
            {"type":"text_link","offset":15,"length":2,"url":"https://example.org/new"}
        ]);
        msg["reply_to_message"] = json!({
            "message_id": 41, "from":{"id":99}, "text":"😺 说明 其他段落",
            "entities":[{"type":"text_link","offset":3,"length":2,"url":"https://example.org/docs"}]
        });
        msg["quote"] = json!({"text":"说明", "position":3});
        let inbound = parse_telegram_update(
            "channel",
            &json!({"message":msg}),
            &json!({"username":"kivio_bot"}),
        )
        .unwrap();
        assert_eq!(
            inbound.quoted_text.as_deref(),
            Some("说明 (https://example.org/docs)")
        );
        assert_eq!(inbound.text, "📌 看这里 (https://example.org/new)");
        msg["quote"]["position"] = json!(0);
        let inbound =
            parse_telegram_update("channel", &json!({"message":msg}), &Value::Null).unwrap();
        assert_eq!(inbound.quoted_text.as_deref(), Some("说明"));
    }

    #[test]
    fn fallback_mentions_ignore_email_addresses_and_keep_paths_with_at_signs() {
        let bot = json!({"id":42,"username":"kivio_bot"});
        let mut msg = forum_message();
        msg["text"] = json!("联系 alice@kivio_bot.example 处理");
        let email = parse_telegram_update("channel", &json!({"message":msg}), &bot).unwrap();
        assert!(!email.mentioned_bot);
        assert_eq!(email.text, "联系 alice@kivio_bot.example 处理");
        msg["text"] = json!("/src/@scope/pkg @alice @kivio_bot 看看这个目录");
        let path = parse_telegram_update("channel", &json!({"message":msg}), &bot).unwrap();
        assert!(path.mentioned_bot);
        assert_eq!(path.text, "/src/@scope/pkg @alice 看看这个目录");
    }

    #[test]
    fn commands_for_another_telegram_bot_do_not_reach_this_bots_command_handler() {
        let mut msg = forum_message();
        let bot = json!({"id":42,"username":"Kivio_Bot"});
        for text in [
            "/stop@Other_Bot",
            "/approve@other_bot 12 @kivio_bot",
            "@Kivio_bot /new@Other_Bot",
        ] {
            msg["text"] = json!(text);
            assert!(
                parse_telegram_update("channel", &json!({"message":msg}), &bot).is_none(),
                "{text}"
            );
        }
        msg["text"] = json!("/stop@KIVIO_BOT");
        let inbound = parse_telegram_update("channel", &json!({"message":msg}), &bot).unwrap();
        assert!(inbound.mentioned_bot);
        assert_eq!(inbound.text, "/stop");
    }

    #[test]
    fn telegram_attachment_quote_uses_the_largest_photo_only_when_needed() {
        let mut msg = forum_message();
        msg["text"] = json!("请识别原图");
        msg["reply_to_message"] = json!({
            "message_id":21, "from":{"id":9},
            "photo":[
                {"file_id":"original","width":1200,"height":800},
                {"file_id":"small","width":100,"height":100}
            ]
        });
        let parse =
            |m: &Value| parse_telegram_update("c", &json!({"message":m}), &Value::Null).unwrap();
        let inbound = parse(&msg);
        assert_eq!(inbound.pending_attachments.len(), 1);
        assert_eq!(inbound.pending_attachments[0].url_or_key, "original");
        assert_eq!(inbound.pending_attachments[0].file_name, "tg_photo_21.jpg");
        msg["document"] = json!({"file_id":"own","file_name":"报告.pdf"});
        let own = parse(&msg);
        assert_eq!(own.pending_attachments.len(), 1);
        assert_eq!(own.pending_attachments[0].url_or_key, "own");
    }

    #[test]
    fn telegram_video_notes_animations_and_stickers_keep_the_media() {
        for (field, data, key) in [
            ("video", json!({"file_id":"video1"}), "video1"),
            ("video_note", json!({"file_id":"note"}), "note"),
            ("animation", json!({"file_id":"animation1"}), "animation1"),
            ("sticker", json!({"file_id":"still","emoji":"🐱"}), "still"),
            (
                "sticker",
                json!({"file_id":"motion","is_video":true,"thumbnail":{"file_id":"preview"}}),
                "preview",
            ),
        ] {
            let mut msg = forum_message();
            msg.as_object_mut().unwrap().remove("text");
            msg[field] = data;
            if field == "animation" {
                msg["document"] = json!({"file_id":"same-file"});
            }
            let inbound = parse_telegram_update("channel", &json!({"message":msg}), &Value::Null)
                .expect(field);
            assert_eq!(inbound.pending_attachments.len(), 1);
            assert_eq!(inbound.pending_attachments[0].url_or_key, key);
        }
    }

    #[test]
    fn album_at_a_poll_boundary_is_re_read_once_before_advancing_the_offset() {
        let mut waiting = None;
        let updates = [
            json!({"update_id":10,"message":{"text":"hello"}}),
            json!({"update_id":11,"message":{"media_group_id":"one","chat":{"id":1}}}),
            json!({"update_id":12,"message":{"media_group_id":"one","chat":{"id":1}}}),
            json!({"update_id":13,"message":{"media_group_id":"one","chat":{"id":2}}}),
        ];
        assert_eq!(ready_updates(&updates[..2], &mut waiting), &updates[..1]);
        assert_eq!(waiting, Some(11));
        assert!(ready_updates(&updates[1..3], &mut waiting).is_empty());
        assert_eq!(waiting, Some(12));
        assert_eq!(ready_updates(&updates[1..3], &mut waiting), &updates[1..3]);
        assert!(waiting.is_none());
        assert_eq!(ready_updates(&updates, &mut waiting), &updates[..3]);
        assert_eq!(waiting, Some(13));
        assert_eq!(ready_updates(&updates[3..], &mut waiting), &updates[3..]);
        assert!(waiting.is_none());
    }

    #[test]
    fn a_growing_album_keeps_its_late_mention_and_files_until_the_batch_settles() {
        let mut waiting = None;
        let photo = |id: i64, caption: &str| {
            json!({
                "update_id":id, "message":{
                    "message_id":id, "media_group_id":"album", "from":{"id":1},
                    "chat":{"id":-123,"type":"supergroup"},
                    "caption":caption, "photo":[{"file_id":id.to_string()}]
                }
            })
        };
        let updates = [
            photo(11, ""),
            photo(12, ""),
            photo(13, "@alice @bot 看这些图"),
        ];
        for size in 1..=3 {
            assert!(ready_updates(&updates[..size], &mut waiting).is_empty());
        }
        let ready = ready_updates(&updates, &mut waiting);
        let messages = telegram_inbounds("channel", ready, &json!({"username":"bot"}));
        assert_eq!(messages.len(), 1);
        assert!(messages[0].mentioned_bot);
        assert_eq!(messages[0].text, "@alice 看这些图");
        assert_eq!(messages[0].pending_attachments.len(), 3);
        assert!(waiting.is_none());
        let full = (1..=10).map(|id| photo(id, "")).collect::<Vec<_>>();
        assert_eq!(ready_updates(&full, &mut waiting).len(), 10);
        assert!(waiting.is_none());
    }

    #[test]
    fn live_photo_keeps_the_motion_file_and_one_copy_of_the_still_image() {
        let update = json!({"message":{
            "chat":{"id":1,"type":"private"},"from":{"id":42},"message_id":1,
            "photo":[{"file_id":"still"}],
            "live_photo":{"file_id":"motion","photo":[{"file_id":"still"}]}
        }});
        let msg = parse_telegram_update("id", &update, &Value::Null).unwrap();
        let files = msg
            .pending_attachments
            .iter()
            .map(|file| file.url_or_key.as_str())
            .collect::<Vec<_>>();
        assert_eq!(files, ["still", "motion"]);
    }

    #[test]
    fn albums_are_admitted_once_with_all_files_and_the_right_sender_and_topic() {
        let photo = |id: i64, topic: i64, user: i64, caption: &str| {
            json!({"message":{
                "message_id":id, "media_group_id":"group", "from":{"id":user},
                "chat":{"id":-123,"type":"supergroup","is_forum":true},
                "message_thread_id":topic,"is_topic_message":true,
                "caption":caption, "photo":[{"file_id":id.to_string()}]
            }})
        };
        let messages = telegram_inbounds(
            "channel",
            &[
                photo(10, 42, 1, ""),
                photo(11, 42, 1, "@Kivio_Bot @alice 这几张图如何？"),
                photo(11, 42, 1, "@Kivio_Bot @alice 这几张图如何？"),
                photo(12, 42, 2, "other"),
                photo(13, 43, 1, "topic"),
                json!({"message":forum_message()}),
            ],
            &json!({"username":"kivio_bot"}),
        );
        assert_eq!(messages.len(), 4);
        let album = &messages[0];
        assert_eq!(album.platform_message_id, "10");
        assert_eq!(album.reply_token.as_deref(), Some("tg:10:42"));
        assert!(album.mentioned_bot);
        assert_eq!(album.text, "@alice 这几张图如何？");
        assert_eq!(
            album
                .pending_attachments
                .iter()
                .map(|a| a.url_or_key.as_str())
                .collect::<Vec<_>>(),
            ["10", "11"]
        );
        assert!(!messages[1].mentioned_bot && !messages[2].mentioned_bot);
        assert_eq!(messages[3].text, "Hello");
    }

    #[test]
    fn a_topic_creation_event_is_not_an_explicit_reply_to_the_bot() {
        let mut msg = forum_message();
        msg["reply_to_message"] = json!({"message_id":42, "from":{"id":99},"text":"topic"});
        let inbound =
            parse_telegram_update("channel", &json!({"message":msg}), &json!({"id":99})).unwrap();
        assert!(!inbound.mentioned_bot);
        assert!(inbound.quoted_text.is_none() && inbound.quoted_sender.is_none());
    }

    #[test]
    fn callback_replies_preserve_the_forum_topic() {
        let update = json!({ "callback_query": {
            "id": "callback",
            "data": "approve:decision",
            "from": { "id": 7 },
            "message": forum_message(),
        } });
        let inbound = parse_telegram_update("channel", &update, &Value::Null).unwrap();
        assert_eq!(inbound.thread_key, "tg:-100555:42");
        let mut target = routed_target(inbound);
        assert_eq!(target_thread_id(&target), Some(42));
        target.thread_id = Some("94".into());
        assert_eq!(target_thread_id(&target), Some(94));
    }

    #[test]
    fn attachment_only_updates_preserve_photo_document_voice_and_audio_descriptors() {
        let cases = [
            (
                "photo",
                json!([{ "file_id": "small" }, { "file_id": "original" }]),
                "original",
                "tg_photo_23.jpg",
                Some("image/jpeg"),
            ),
            (
                "document",
                json!({ "file_id": "document-key", "file_name": "report.pdf", "mime_type": "application/pdf" }),
                "document-key",
                "report.pdf",
                Some("application/pdf"),
            ),
            (
                "voice",
                json!({ "file_id": "voice-key" }),
                "voice-key",
                "tg_voice_23.ogg",
                Some("audio/ogg"),
            ),
            (
                "audio",
                json!({ "file_id": "audio-key", "file_name": "track.m4a", "mime_type": "audio/mp4" }),
                "audio-key",
                "track.m4a",
                Some("audio/mp4"),
            ),
        ];
        for (kind, media, id, name, mime) in cases {
            let mut message = forum_message();
            message.as_object_mut().unwrap().remove("text");
            message[kind] = media;
            let inbound =
                parse_telegram_update("channel", &json!({ "message": message }), &Value::Null)
                    .unwrap();
            assert!(inbound.attachments.is_empty());
            assert!(inbound.text.is_empty());
            let [attachment] = inbound.pending_attachments.as_slice() else {
                panic!("expected one attachment for {kind}")
            };
            assert_eq!(attachment.kind, kind);
            assert_eq!(attachment.url_or_key, id);
            assert_eq!(attachment.file_name, name);
            assert_eq!(attachment.mime_type.as_deref(), mime);
        }
    }
}
