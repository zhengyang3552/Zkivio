//! Platform adapters isolated at the external-protocol Seam.
//!
//! Each adapter handles only its own transport protocol (WSS/HTTP Long-Polling, auth,
//! framing, media download/upload, streaming card/draft updates) and emits normalized
//! [`ImInboundMessage`] events back to [`super::router`].

mod dingtalk;
mod discord;
pub mod feishu;
pub mod imessage;
mod kook;
pub mod matrix;
pub mod mattermost;
mod onebot;
pub mod qq;
mod slack;
pub mod telegram;
pub mod wechat;
pub mod wecom;
pub mod ws;

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::types::{
    ImApprovalAction, ImChannelConfig, ImChannelSecrets, ImChannelStatus, ImInboundMessage,
    ImOutboundTarget, ImPendingAttachment, ImPlatform, ImTestResult,
};

pub const IM_MAX_ATTACHMENT_BYTES: usize = 25 * 1024 * 1024;
const IM_MAX_UPLOAD_BYTES: usize = 10 * 1024 * 1024;
pub(super) const IM_MEDIA_UPLOAD_TIMEOUT: Duration = Duration::from_secs(60);
pub(super) const IM_MEDIA_DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(45);

// A lost receipt is different from a definite rejection. Across the existing
// String error boundary only locally classified failures carry this prefix.
const UNCERTAIN_DELIVERY: &str = "消息送达未确认，已停止自动重发。";
const FATAL_CHANNEL_ERROR: &str = "\u{0000}fatal:";

pub(super) fn uncertain_delivery(reason: impl std::fmt::Display) -> String {
    format!("{UNCERTAIN_DELIVERY}{reason}")
}

pub(super) fn is_uncertain_delivery(error: &str) -> bool {
    error.starts_with(UNCERTAIN_DELIVERY)
}

pub(super) fn fatal_channel_error(reason: impl std::fmt::Display) -> String {
    format!("{FATAL_CHANNEL_ERROR}{reason}")
}

pub(super) fn strip_fatal_channel_error(error: &str) -> Option<&str> {
    error.strip_prefix(FATAL_CHANNEL_ERROR)
}

// A download can have a generic CDN name or an incorrect suffix. Chat and
// several upload APIs choose their attachment type from the saved file name.
fn detected_media_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"%PDF-") {
        return Some("application/pdf");
    }
    if bytes.starts_with(b"#!AMR\n") {
        return Some("audio/amr");
    }
    if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WAVE") {
        return Some("audio/wav");
    }
    let image = image::guess_format(bytes).ok()?;
    // "BM" alone also occurs at the beginning of plain text documents.
    if image == image::ImageFormat::Bmp && (bytes.len() < 26 || bytes[6..10] != [0; 4]) {
        return None;
    }
    Some(image.to_mime_type())
}

fn media_mime(path: &Path, bytes: &[u8]) -> String {
    detected_media_mime(bytes)
        .map(str::to_owned)
        .unwrap_or_else(|| {
            mime_guess::from_path(path)
                .first_or_octet_stream()
                .to_string()
        })
}

fn extension_for_media(mime: &str) -> Option<&'static str> {
    match mime {
        "image/jpeg" | "image/jpg" => Some("jpg"),
        "audio/mpeg" => Some("mp3"),
        "audio/mp4" => Some("m4a"),
        "audio/ogg" => Some("ogg"),
        "audio/wav" | "audio/x-wav" => Some("wav"),
        "audio/amr" => Some("amr"),
        "video/mp4" => Some("mp4"),
        "text/plain" => Some("txt"),
        "application/octet-stream" => None,
        _ if mime.starts_with("image/")
            || mime.starts_with("video/")
            || mime.starts_with("audio/")
            || matches!(
                mime,
                "application/pdf" | "application/zip" | "application/json" | "text/csv"
            )
            || mime.starts_with("application/vnd.openxmlformats-officedocument.") =>
        {
            mime_guess::get_mime_extensions_str(mime).and_then(|exts| exts.first().copied())
        }
        _ => None,
    }
}

pub(super) fn media_name_and_type(
    name: &str,
    declared: Option<&str>,
    bytes: &[u8],
) -> (String, Option<String>) {
    let base = name.rsplit(['/', '\\']).next().unwrap_or_default();
    let mut file_name = crate::chat::attachments::sanitize_attachment_name(base);
    let actual = detected_media_mime(bytes);
    let named = mime_guess::from_path(&file_name).first_raw();
    let declared = declared
        .and_then(|mime| mime.split(';').next())
        .map(|mime| mime.trim().to_ascii_lowercase())
        .filter(|mime| mime.contains('/') && mime != "application/octet-stream");
    let mime = actual.or(declared.as_deref()).or(named);
    let mut path = PathBuf::from(&file_name);
    let extension = path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default();
    let generic = extension.is_empty()
        || matches!(
            extension.to_ascii_lowercase().as_str(),
            "bin" | "dat" | "tmp"
        );
    if let Some(ext) = mime.and_then(extension_for_media) {
        if generic || (actual.is_some() && actual != named) {
            if !generic && named.is_none() {
                file_name.push('.');
                file_name.push_str(ext);
            } else {
                path.set_extension(ext);
                file_name = path.to_string_lossy().into_owned();
            }
        }
    }
    // Leave room for both the inbox key and Chat's later "att_<uuid>-" prefix.
    let (stem, extension) = file_name.rsplit_once('.').unwrap_or((&file_name, ""));
    let stem = &stem[..stem.floor_char_boundary(140.min(stem.len()))];
    let ext = &extension[..extension.floor_char_boundary(16.min(extension.len()))];
    let safe = if ext.is_empty() {
        stem.to_owned()
    } else {
        format!("{stem}.{ext}")
    };
    (safe, mime.map(str::to_owned))
}

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// In byte order, None marks the bot and Some(label) preserves a peer.
/// A bare group address waits for the sender's next message, unless it has media or a quote.
pub(super) fn clean_mentions<'a>(
    text: &str,
    mentions: impl IntoIterator<Item = (usize, usize, Option<&'a str>)>,
    wait_on_bare_mentions: bool,
) -> (String, bool) {
    let mut cleaned = String::new();
    let mut cursor = 0;
    let mut addressed = false;
    let mut bare = wait_on_bare_mentions;
    for (start, end, peer) in mentions {
        if start < cursor || start >= end || text.get(start..end).is_none() {
            continue;
        }
        let before = &text[cursor..start];
        bare &= before.trim().is_empty();
        cleaned.push_str(before);
        if let Some(label) = peer {
            cleaned.push_str(label);
        } else {
            addressed = true;
            if cleaned.ends_with(char::is_alphanumeric)
                && text[end..].starts_with(char::is_alphanumeric)
            {
                cleaned.push(' ');
            }
        }
        cursor = end;
        if peer.is_none() && cleaned.ends_with(' ') && text[end..].starts_with(' ') {
            cursor += 1;
        }
    }
    if addressed && bare && text[cursor..].trim().is_empty() {
        return (String::new(), true);
    }
    cleaned.push_str(&text[cursor..]);
    (cleaned.trim().to_owned(), addressed)
}

/// Runtime event pushed from an adapter back into `ImGateway`.
#[derive(Debug)]
pub enum AdapterEvent {
    Status {
        status: ImChannelStatus,
        error: Option<String>,
        bot_username: Option<String>,
        reconnect_attempt: u32,
    },
    Inbound(ImInboundMessage),
    CursorUpdate {
        key: String,
        value: String,
    },
}

/// Active streaming reply handle. A platform can decline streaming for an individual target.
#[derive(Default)]
pub struct StreamHandle {
    pub platform_id: String,
    pub draft_id: i64,
    pub used_fallback_message: bool,
    /// Original preview to exclude if the platform cannot edit a visible message.
    pub published_prefix: Option<String>,
}

/// Shared outbound and lifecycle contract across IM platforms.
pub trait ImOutboundClient: Send + Sync {
    fn platform(&self) -> ImPlatform;

    fn supports_markdown(&self) -> bool {
        true
    }

    /// Render the message for this platform. A follow-up can carry a reply token
    /// required by the transport even when it omits the quoted message ID.
    fn send_text<'a>(
        &'a self,
        target: &'a ImOutboundTarget,
        text: &'a str,
    ) -> BoxFuture<'a, Result<(), String>>;

    fn send_typing<'a>(&'a self, _target: &'a ImOutboundTarget) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }

    fn send_reaction<'a>(
        &'a self,
        _target: &'a ImOutboundTarget,
        _emoji: &'a str,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }

    fn stop_typing<'a>(&'a self, _target: &'a ImOutboundTarget) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }

    fn download_pending_attachment<'a>(
        &'a self,
        _pending: &'a ImPendingAttachment,
        _inbox_dir: &'a Path,
    ) -> BoxFuture<'a, Result<Option<super::types::ImInboundAttachment>, String>> {
        Box::pin(async { Ok(None) })
    }

    fn start_stream<'a>(
        &'a self,
        _target: &'a ImOutboundTarget,
        _initial_text: &'a str,
    ) -> BoxFuture<'a, Result<Option<StreamHandle>, String>> {
        Box::pin(async { Ok(None) })
    }

    fn update_stream<'a>(
        &'a self,
        _target: &'a ImOutboundTarget,
        _handle: &'a mut StreamHandle,
        _full_text: &'a str,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }

    fn finish_stream<'a>(
        &'a self,
        target: &'a ImOutboundTarget,
        _handle: StreamHandle,
        final_text: &'a str,
    ) -> BoxFuture<'a, Result<(), String>> {
        self.send_text(target, final_text)
    }

    fn send_approval_prompt<'a>(
        &'a self,
        target: &'a ImOutboundTarget,
        text: &'a str,
        _actions: &'a [ImApprovalAction],
    ) -> BoxFuture<'a, Result<(), String>> {
        self.send_text(target, text)
    }

    /// A successful result means the adapter delivered the file to the platform.
    fn send_media_file<'a>(
        &'a self,
        _target: &'a ImOutboundTarget,
        _file_path: &'a Path,
        _caption: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async { Err("此渠道暂不支持发送媒体文件".into()) })
    }
}

pub struct ChannelRuntimeContext {
    pub config: ImChannelConfig,
    pub secrets: ImChannelSecrets,
    pub http: reqwest::Client,
    pub inbox_dir: PathBuf,
    pub initial_cursor: Option<String>,
}

/// Spawn the platform's inbound transport loop and return its outbound client.
pub fn spawn_adapter(
    ctx: ChannelRuntimeContext,
    events_tx: mpsc::UnboundedSender<AdapterEvent>,
    cancel: CancellationToken,
) -> Result<Arc<dyn ImOutboundClient>, String> {
    #[cfg(not(target_os = "macos"))]
    if ctx.config.platform == ImPlatform::Imessage {
        return Ok(imessage::spawn(ctx, events_tx, cancel));
    }
    ctx.secrets.validate_for(ctx.config.platform)?;
    ctx.config
        .platform_options
        .validate_options_for(ctx.config.platform)?;
    match ctx.config.platform {
        ImPlatform::Telegram => Ok(telegram::spawn(ctx, events_tx, cancel)),
        ImPlatform::Feishu => Ok(feishu::spawn(ctx, events_tx, cancel)),
        ImPlatform::Wecom => Ok(wecom::spawn(ctx, events_tx, cancel)),
        ImPlatform::Wechat => Ok(wechat::spawn(ctx, events_tx, cancel)),
        ImPlatform::Qq => Ok(qq::spawn(ctx, events_tx, cancel)),
        ImPlatform::Dingtalk => Ok(dingtalk::spawn(ctx, events_tx, cancel)),
        ImPlatform::Discord => Ok(discord::spawn(ctx, events_tx, cancel)),
        ImPlatform::Slack => Ok(slack::spawn(ctx, events_tx, cancel)),
        ImPlatform::Onebot => onebot::spawn(ctx, events_tx, cancel),
        ImPlatform::Kook => Ok(kook::spawn(ctx, events_tx, cancel)),
        ImPlatform::Mattermost => mattermost::spawn(ctx, events_tx, cancel),
        ImPlatform::Matrix => matrix::spawn(ctx, events_tx, cancel),
        ImPlatform::Imessage => Ok(imessage::spawn(ctx, events_tx, cancel)),
    }
}

/// Active credential & connectivity test without persisting a running loop.
pub async fn test_connection(
    http: &reqwest::Client,
    platform: ImPlatform,
    secrets: &ImChannelSecrets,
    options: &super::types::ImPlatformOptions,
) -> ImTestResult {
    if let Err(error) = secrets
        .validate_for(platform)
        .and_then(|()| options.validate_options_for(platform))
    {
        return connection_test_result(Err(error));
    }
    match platform {
        ImPlatform::Telegram => telegram::test_connection(http, secrets).await,
        ImPlatform::Feishu => feishu::test_connection(http, secrets, options).await,
        ImPlatform::Wecom => wecom::test_connection(secrets).await,
        ImPlatform::Wechat => wechat::test_connection(http, secrets, options).await,
        ImPlatform::Qq => qq::test_connection(http, secrets, options).await,
        ImPlatform::Dingtalk => dingtalk::test_connection(http, secrets).await,
        ImPlatform::Discord => discord::test_connection(http, secrets).await,
        ImPlatform::Slack => slack::test_connection(http, secrets).await,
        ImPlatform::Onebot => onebot::test_connection(options, secrets).await,
        ImPlatform::Kook => kook::test_connection(http, secrets).await,
        ImPlatform::Mattermost => mattermost::test_connection(http, secrets, options).await,
        ImPlatform::Matrix => matrix::test_connection(http, secrets, options).await,
        ImPlatform::Imessage => imessage::test_connection(options).await,
    }
}

fn connection_test_result(result: Result<String, String>) -> ImTestResult {
    match result {
        Ok(name) => ImTestResult {
            ok: true,
            message: format!("连接成功：{name}"),
            bot_username: Some(name),
        },
        Err(message) => ImTestResult {
            ok: false,
            message,
            bot_username: None,
        },
    }
}

fn emit_connected(events: &mpsc::UnboundedSender<AdapterEvent>, bot_username: &str) {
    let _ = events.send(AdapterEvent::Status {
        status: ImChannelStatus::Connected,
        error: None,
        bot_username: Some(bot_username.to_owned()),
        reconnect_attempt: 0,
    });
}

/// The REST origin and Bearer credential shared by the self-hosted adapters.
struct AuthenticatedServer {
    http: reqwest::Client,
    base: reqwest::Url,
    token: String,
}

impl AuthenticatedServer {
    fn new(
        http: reqwest::Client,
        options: &super::types::ImPlatformOptions,
        secrets: &ImChannelSecrets,
        platform: ImPlatform,
    ) -> Result<Self, String> {
        options.validate_options_for(platform)?;
        secrets.validate_for(platform)?;
        let mut base = reqwest::Url::parse(options.server_url.as_deref().unwrap_or("").trim())
            .map_err(|_| "无效的服务器地址")?;
        base.set_path(&base.path().trim_end_matches('/').to_owned());
        base.set_query(None);
        let token = secrets.bot_token.as_deref().unwrap_or("").trim().to_owned();
        Ok(Self { http, base, token })
    }

    fn url(&self, segments: &[&str]) -> reqwest::Url {
        let mut url = self.base.clone();
        url.path_segments_mut()
            .expect("validated HTTP URL")
            .pop_if_empty()
            .extend(segments.iter().copied());
        url
    }

    fn request(&self, method: reqwest::Method, segments: &[&str]) -> reqwest::RequestBuilder {
        self.request_with_query(method, segments, &[])
    }

    fn request_with_timeout(
        &self,
        method: reqwest::Method,
        segments: &[&str],
        timeout: Duration,
    ) -> reqwest::RequestBuilder {
        self.request_with_query_and_timeout(method, segments, &[], timeout)
    }

    fn request_with_query(
        &self,
        method: reqwest::Method,
        segments: &[&str],
        query: &[(&str, &str)],
    ) -> reqwest::RequestBuilder {
        self.request_with_query_and_timeout(method, segments, query, Duration::from_secs(20))
    }

    fn request_with_query_and_timeout(
        &self,
        method: reqwest::Method,
        segments: &[&str],
        query: &[(&str, &str)],
        timeout: Duration,
    ) -> reqwest::RequestBuilder {
        let mut url = self.url(segments);
        if !query.is_empty() {
            url.query_pairs_mut().extend_pairs(query);
        }
        self.http
            .request(method, url)
            .bearer_auth(&self.token)
            .timeout(timeout)
    }
}

const RATE_LIMIT_MAX_RETRIES: u32 = 2;
const RATE_LIMIT_MIN_WAIT: Duration = Duration::from_millis(200);
const RATE_LIMIT_MAX_WAIT: Duration = Duration::from_secs(30);

pub(super) fn retry_after_delay(
    headers: &reqwest::header::HeaderMap,
    body: Option<&str>,
) -> Option<Duration> {
    let parse_secs = |raw: &str| {
        raw.trim()
            .parse::<f64>()
            .ok()
            .filter(|v| v.is_finite() && *v >= 0.0)
            .map(Duration::from_secs_f64)
    };
    for name in [
        "retry-after",
        "x-ratelimit-reset-after",
        "x-rate-limit-reset",
    ] {
        if let Some(delay) = headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .and_then(parse_secs)
        {
            return Some(delay);
        }
    }
    let parsed: serde_json::Value = body.and_then(|raw| serde_json::from_str(raw).ok())?;
    if let Some(ms) = parsed.get("retry_after_ms").and_then(|v| v.as_u64()) {
        return Some(Duration::from_millis(ms));
    }
    if let Some(secs) = parsed.get("retry_after").and_then(|v| v.as_f64()) {
        if secs.is_finite() && secs >= 0.0 {
            return Some(Duration::from_secs_f64(secs));
        }
    }
    if let Some(secs) = parsed
        .pointer("/parameters/retry_after")
        .and_then(|v| v.as_f64())
    {
        if secs.is_finite() && secs >= 0.0 {
            return Some(Duration::from_secs_f64(secs));
        }
    }
    None
}

/// Retry explicit HTTP 429 rate-limit rejections when the request is cloneable.
/// HTTP 429 guarantees the request was not executed, so retrying will not duplicate messages.
pub(super) async fn send_with_rate_limit_retry(
    mut request: reqwest::RequestBuilder,
) -> Result<reqwest::Response, reqwest::Error> {
    let mut attempt: u32 = 0;
    loop {
        let retry_copy = (attempt < RATE_LIMIT_MAX_RETRIES)
            .then(|| request.try_clone())
            .flatten();
        let response = request.send().await?;
        if response.status() != reqwest::StatusCode::TOO_MANY_REQUESTS {
            return Ok(response);
        }
        let Some(next_request) = retry_copy else {
            return Ok(response);
        };
        let headers = response.headers().clone();
        let body = response.text().await.ok();
        let wait = retry_after_delay(&headers, body.as_deref())
            .unwrap_or_else(|| Duration::from_secs((attempt + 1) as u64))
            .clamp(RATE_LIMIT_MIN_WAIT, RATE_LIMIT_MAX_WAIT);
        attempt += 1;
        tokio::time::sleep(wait).await;
        request = next_request;
    }
}

async fn im_http_response(request: reqwest::RequestBuilder) -> Result<reqwest::Response, String> {
    let response = send_with_rate_limit_retry(request)
        .await
        .map_err(im_http_error)?;
    if response.status().is_success() {
        Ok(response)
    } else {
        Err(format!("服务器请求失败 ({})", response.status()))
    }
}

async fn im_http_json<T: serde::de::DeserializeOwned>(
    request: reqwest::RequestBuilder,
) -> Result<T, String> {
    im_http_response(request)
        .await?
        .json()
        .await
        .map_err(im_http_error)
}

fn im_http_error(error: reqwest::Error) -> String {
    error.without_url().to_string()
}

async fn save_pending_attachment(
    pending: &ImPendingAttachment,
    inbox_dir: &Path,
    bytes: &[u8],
) -> Result<Option<super::types::ImInboundAttachment>, String> {
    save_inbound_file(
        inbox_dir,
        &pending.file_name,
        pending.mime_type.as_deref(),
        bytes,
    )
    .await
    .map(Some)
}

pub(super) async fn save_inbound_file(
    inbox_dir: &Path,
    name: &str,
    declared: Option<&str>,
    bytes: &[u8],
) -> Result<super::types::ImInboundAttachment, String> {
    if bytes.is_empty() || bytes.len() > IM_MAX_ATTACHMENT_BYTES {
        return Err("附件为空或超过接收上限".into());
    }
    let (file_name, mime_type) = media_name_and_type(name, declared, bytes);
    // Some download endpoints return a login page or JSON error with HTTP 200.
    // Do not reject real HTML, JSON or other text documents.
    let binary = |mime: &str| {
        mime.starts_with("image/") && mime != "image/svg+xml"
            || mime.starts_with("audio/")
            || mime.starts_with("video/")
            || mime == "application/pdf"
    };
    if mime_type.as_deref().is_some_and(binary)
        || mime_guess::from_path(&file_name)
            .first_raw()
            .is_some_and(binary)
    {
        let start = bytes
            .strip_prefix(b"\xef\xbb\xbf")
            .unwrap_or(bytes)
            .trim_ascii_start();
        if start.starts_with(b"{")
            || start.starts_with(b"[")
            || start
                .get(..5)
                .is_some_and(|s| s.eq_ignore_ascii_case(b"<html"))
            || start
                .get(..9)
                .is_some_and(|s| s.eq_ignore_ascii_case(b"<!doctype"))
        {
            return Err("下载地址未返回请求的媒体文件".into());
        }
    }
    tokio::fs::create_dir_all(inbox_dir)
        .await
        .map_err(|e| format!("创建收件箱失败: {e}"))?;
    let ts = chrono::Utc::now().timestamp_millis();
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let dest = inbox_dir.join(format!("{ts}_{}_{file_name}", &suffix[..12]));
    tokio::fs::write(&dest, bytes)
        .await
        .map_err(|e| format!("保存附件失败: {e}"))?;
    Ok(super::types::ImInboundAttachment {
        file_name,
        local_path: dest.to_string_lossy().into_owned(),
        mime_type,
    })
}

/// Platform-supplied download and webhook URLs must stay on their validated host.
static UNREDIRECTED_HTTP: crate::network_proxy::SharedHttp =
    crate::network_proxy::SharedHttp::live(|| {
        let builder = crate::network_proxy::client_builder();
        // Local HTTP fixtures must reach loopback even under a system proxy.
        #[cfg(test)]
        let builder = builder.no_proxy();
        builder
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("build IM HTTP client without redirects")
    });

fn platform_https_url(raw: &str) -> Option<reqwest::Url> {
    let url = reqwest::Url::parse(raw).ok()?;
    (url.scheme() == "https"
        && url.host_str().is_some()
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
        && url.fragment().is_none())
    .then_some(url)
}

async fn reconnect_websocket<F>(
    events: &mpsc::UnboundedSender<AdapterEvent>,
    cancel: CancellationToken,
    mut connect: impl FnMut() -> F,
) where
    F: Future<Output = Result<(), String>>,
{
    let mut attempt: u32 = 0;
    loop {
        let started = tokio::time::Instant::now();
        let result = tokio::select! {
            _ = cancel.cancelled() => return,
            _ = events.closed() => return,
            result = connect() => result,
        };
        if let Err(err) = &result {
            if let Some(fatal) = strip_fatal_channel_error(err) {
                let _ = events.send(AdapterEvent::Status {
                    status: ImChannelStatus::Error,
                    error: Some(fatal.to_owned()),
                    bot_username: None,
                    reconnect_attempt: 0,
                });
                return;
            }
        }
        if started.elapsed() >= Duration::from_secs(60) {
            attempt = 0;
        }
        attempt = attempt.saturating_add(1);
        if events
            .send(AdapterEvent::Status {
                status: ImChannelStatus::Reconnecting,
                error: result.err(),
                bot_username: None,
                reconnect_attempt: attempt,
            })
            .is_err()
        {
            return;
        }
        tokio::select! {
            _ = cancel.cancelled() => return,
            _ = events.closed() => return,
            _ = tokio::time::sleep(ws::backoff_delay(attempt)) => {}
        }
    }
}

pub(super) async fn read_local_media(path: &Path, limit: usize) -> Result<Vec<u8>, String> {
    use tokio::io::AsyncReadExt;

    let mut bytes = Vec::new();
    tokio::fs::File::open(path)
        .await
        .map_err(|err| format!("读取媒体文件失败: {err}"))?
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .await
        .map_err(|err| format!("读取媒体文件失败: {err}"))?;
    if bytes.is_empty() {
        return Err("附件内容为空".into());
    }
    if bytes.len() > limit {
        return Err(format!("附件超过 {limit} 字节上限"));
    }
    Ok(bytes)
}

/// Bound the decoded response body even when the server omits Content-Length.
pub async fn read_response_bytes_limited(
    mut resp: reqwest::Response,
    max_bytes: usize,
) -> Result<Vec<u8>, String> {
    if !resp.status().is_success() || resp.status() == reqwest::StatusCode::PARTIAL_CONTENT {
        return Err(format!("附件下载未完成 (HTTP {})", resp.status()));
    }
    let too_large = || format!("附件超过 {max_bytes} 字节上限");
    if resp
        .content_length()
        .is_some_and(|len| len > max_bytes as u64)
    {
        return Err(too_large());
    }

    let mut bytes = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|err| err.without_url().to_string())?
    {
        if chunk.len() > max_bytes - bytes.len() {
            return Err(too_large());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn incoming(name: &str, mime: Option<&str>) -> ImPendingAttachment {
        ImPendingAttachment {
            file_name: name.into(),
            mime_type: mime.map(str::to_owned),
            url_or_key: "id".into(),
            aes_key: None,
            kind: "file".into(),
            extra: serde_json::Value::Null,
        }
    }

    #[tokio::test]
    async fn downloaded_images_reach_chat_as_the_actual_format_including_unnamed_files() {
        use crate::chat::attachments::{inspect_attachment_sources, read_attachment_as_data_url};
        use base64::Engine;
        let inbox = tempfile::tempdir().unwrap();
        for (format, name, expected) in [
            (image::ImageFormat::Png, "../组图 1.bin", "组图 1.png"),
            (image::ImageFormat::Jpeg, "照片", "照片.jpg"),
            (image::ImageFormat::Gif, "示例.png", "示例.gif"),
            (image::ImageFormat::WebP, "截图.jpg", "截图.webp"),
            (image::ImageFormat::Bmp, "表格.bmp", "表格.bmp"),
        ] {
            let mut media = std::io::Cursor::new(Vec::new());
            image::DynamicImage::new_rgb8(4, 3)
                .write_to(&mut media, format)
                .unwrap();
            let bytes = media.into_inner();
            let pending = incoming(name, Some("application/octet-stream"));
            let saved = save_pending_attachment(&pending, inbox.path(), &bytes)
                .await
                .unwrap()
                .unwrap();
            let path = Path::new(&saved.local_path);
            assert_eq!(saved.file_name, expected);
            assert_eq!(saved.mime_type.as_deref(), Some(format.to_mime_type()));
            assert_eq!(path.parent(), Some(inbox.path()));
            assert!(saved.local_path.ends_with(expected));
            let inspected = inspect_attachment_sources([&saved.local_path]);
            assert_eq!(inspected[0].attachment_type, "image");
            assert_eq!(
                read_attachment_as_data_url(path).unwrap(),
                format!(
                    "data:{};base64,{}",
                    format.to_mime_type(),
                    base64::engine::general_purpose::STANDARD.encode(&bytes)
                )
            );
        }
    }

    #[tokio::test]
    async fn downloaded_documents_keep_readable_names_and_their_own_content() {
        let inbox = tempfile::tempdir().unwrap();
        let pending = incoming("季度报告", None);
        let mut saved_files = Vec::new();
        for bytes in [b"%PDF-1.4\nfirst".as_slice(), b"%PDF-1.4\nsecond"] {
            let file = save_pending_attachment(&pending, inbox.path(), bytes)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(file.file_name, "季度报告.pdf");
            assert_eq!(file.mime_type.as_deref(), Some("application/pdf"));
            assert!(file.local_path.ends_with("季度报告.pdf"));
            saved_files.push((file.local_path, bytes));
        }
        assert_ne!(saved_files[0].0, saved_files[1].0);
        for (path, expected) in saved_files {
            assert_eq!(tokio::fs::read(path).await.unwrap(), expected);
        }
        let name = format!("{}.xlsx", "文件".repeat(100));
        let file = save_pending_attachment(&incoming(&name, None), inbox.path(), b"workbook")
            .await
            .unwrap()
            .unwrap();
        let disk_name = Path::new(&file.local_path)
            .file_name()
            .unwrap()
            .to_str()
            .unwrap();
        assert!(
            disk_name.contains("文件") && disk_name.ends_with(".xlsx") && disk_name.len() < 200
        );
    }

    #[tokio::test]
    async fn office_archives_and_audio_retain_the_declared_format_and_original_bytes() {
        use std::io::Write;
        let inbox = tempfile::tempdir().unwrap();
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        zip.start_file(
            "word/document.xml",
            zip::write::SimpleFileOptions::default(),
        )
        .unwrap();
        zip.write_all(b"<document>test</document>").unwrap();
        let data = zip.finish().unwrap().into_inner();
        for (name, mime, expected, bytes) in [
            (
                "报告.bin",
                "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
                "报告.docx",
                data.as_slice(),
            ),
            ("压缩包", "application/zip", "压缩包.zip", data.as_slice()),
            ("录音", "audio/mp4", "录音.m4a", b"\0\0\0\x18ftypM4A "),
            ("片段", "video/mp4", "片段.mp4", b"\0\0\0\x18ftypmp42"),
            (
                "语音",
                "application/octet-stream",
                "语音.amr",
                b"#!AMR\n\x3c",
            ),
        ] {
            let item = save_pending_attachment(&incoming(name, Some(mime)), inbox.path(), bytes)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(item.file_name, expected);
            assert!(item.local_path.ends_with(expected));
            assert_eq!(tokio::fs::read(item.local_path).await.unwrap(), bytes);
        }
    }

    #[tokio::test]
    async fn empty_and_error_pages_are_not_successful_image_downloads() {
        let inbox = tempfile::tempdir().unwrap();
        let picture = incoming("photo.jpg", Some("image/jpeg"));
        for bytes in [
            b"".as_slice(),
            b" <!DOCTYPE html><html>login</html>",
            br#"{"error":"file unavailable"}"#,
        ] {
            assert!(save_pending_attachment(&picture, inbox.path(), bytes)
                .await
                .is_err());
        }
        assert_eq!(std::fs::read_dir(inbox.path()).unwrap().count(), 0);
        for (name, mime, data) in [
            ("data.json", "application/json", b"{\"ok\":true}".as_slice()),
            ("page.html", "text/html", b"<html></html>"),
        ] {
            let item = save_pending_attachment(&incoming(name, Some(mime)), inbox.path(), data)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(tokio::fs::read(item.local_path).await.unwrap(), data);
        }
    }

    #[tokio::test]
    async fn a_partial_http_response_cannot_be_saved_as_a_complete_picture() {
        use axum::{routing::get, Router};
        let url = mock_http(Router::new().route(
            "/",
            get(|| async {
                (
                    reqwest::StatusCode::PARTIAL_CONTENT,
                    [("content-range", "bytes 0-3/12")],
                    "data",
                )
            }),
        ))
        .await;
        let response = UNREDIRECTED_HTTP.get().get(url).send().await.unwrap();
        assert!(read_response_bytes_limited(response, 12).await.is_err());
    }

    #[tokio::test]
    async fn inbound_limits_also_apply_to_streams_with_no_content_length() {
        use axum::{body::Body, routing::get, Router};
        let url = mock_http(Router::new().route(
            "/",
            get(|| async {
                Body::from_stream(futures::stream::iter([
                    Ok::<_, std::io::Error>("1234"),
                    Ok("56"),
                ]))
            }),
        ))
        .await;
        for cap in [5, 6] {
            let response = UNREDIRECTED_HTTP
                .get()
                .get(url.clone())
                .send()
                .await
                .unwrap();
            assert!(response.content_length().is_none());
            let data = read_response_bytes_limited(response, cap).await;
            if cap == 5 {
                assert!(data.is_err());
            } else {
                assert_eq!(data.unwrap(), b"123456");
            }
        }
    }

    #[tokio::test]
    async fn save_inbound_file_caps_long_names_and_avoids_same_ms_collisions() {
        let dir = tempfile::tempdir().unwrap();
        let long_name = format!("{}.{}", "a".repeat(300), "x".repeat(40));
        let first = PathBuf::from(
            save_inbound_file(dir.path(), &long_name, None, b"one")
                .await
                .unwrap()
                .local_path,
        );
        let second = PathBuf::from(
            save_inbound_file(dir.path(), &long_name, None, b"two")
                .await
                .unwrap()
                .local_path,
        );
        assert_ne!(first, second);
        for (path, expected) in [(&first, b"one".as_slice()), (&second, b"two".as_slice())] {
            let name = path.file_name().unwrap().to_str().unwrap();
            assert!(name.len() < 200, "filename too long: {name}");
            assert!(name.ends_with(&format!(".{}", "x".repeat(16))));
            assert_eq!(tokio::fs::read(path).await.unwrap(), expected);
        }
    }

    #[tokio::test]
    async fn rate_limit_retry_recovers_from_http_429_and_parses_retry_after() {
        use axum::{routing::get, Router};
        use std::sync::atomic::{AtomicUsize, Ordering};

        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert("retry-after", "1.5".parse().unwrap());
        assert_eq!(
            retry_after_delay(&headers, None),
            Some(Duration::from_millis(1500))
        );
        let empty = reqwest::header::HeaderMap::new();
        assert_eq!(
            retry_after_delay(&empty, Some(r#"{"retry_after_ms": 450}"#)),
            Some(Duration::from_millis(450))
        );
        assert_eq!(
            retry_after_delay(&empty, Some(r#"{"parameters":{"retry_after":3}}"#)),
            Some(Duration::from_secs(3))
        );

        let hits = Arc::new(AtomicUsize::new(0));
        let hits_for_route = Arc::clone(&hits);
        let url = mock_http(Router::new().route(
            "/limited",
            get(move || {
                let hits = Arc::clone(&hits_for_route);
                async move {
                    if hits.fetch_add(1, Ordering::SeqCst) == 0 {
                        (
                            reqwest::StatusCode::TOO_MANY_REQUESTS,
                            [("retry-after", "0")],
                            r#"{"retry_after":0}"#,
                        )
                    } else {
                        (
                            reqwest::StatusCode::OK,
                            [("retry-after", "0")],
                            r#"{"ok":true}"#,
                        )
                    }
                }
            }),
        ))
        .await;
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let resp = send_with_rate_limit_retry(client.get(url.join("/limited").unwrap()))
            .await
            .unwrap();
        assert_eq!(resp.status(), reqwest::StatusCode::OK);
        assert_eq!(hits.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn reconnect_websocket_stops_with_error_on_fatal_channel_error() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let cancel = CancellationToken::new();
        let mut calls = 0usize;
        reconnect_websocket(&tx, cancel, || {
            calls += 1;
            async { Err(fatal_channel_error("无效令牌或缺少权限")) }
        })
        .await;
        assert_eq!(calls, 1);
        match rx.recv().await {
            Some(AdapterEvent::Status {
                status: ImChannelStatus::Error,
                error,
                ..
            }) => assert_eq!(error.as_deref(), Some("无效令牌或缺少权限")),
            other => panic!("unexpected event: {other:?}"),
        }
    }
}

#[cfg(test)]
pub(super) async fn mock_http(app: axum::Router) -> reqwest::Url {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    reqwest::Url::parse(&url).unwrap()
}

#[cfg(test)]
fn test_runtime_context(
    platform: ImPlatform,
    platform_options: super::types::ImPlatformOptions,
    secrets: ImChannelSecrets,
    inbox_dir: PathBuf,
) -> ChannelRuntimeContext {
    ChannelRuntimeContext {
        config: ImChannelConfig {
            id: "channel".into(),
            platform,
            bot_id: "bot".into(),
            display_name: "Test channel".into(),
            enabled: true,
            credential_ref: "channel".into(),
            identity_fingerprint: None,
            session_routing: Default::default(),
            group_policy: Default::default(),
            allowed_senders: Vec::new(),
            require_pairing: true,
            stream_reply: false,
            proactive_push: false,
            proactive_chat_id: None,
            platform_options,
            created_at: 0,
            updated_at: 0,
        },
        secrets,
        http: reqwest::Client::builder().no_proxy().build().unwrap(),
        inbox_dir,
        initial_cursor: None,
    }
}
