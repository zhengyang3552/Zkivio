//! Explicit MCP clients and authorized adapters for the tool registry.
//!
//! A client owns one transport. Hosts supply credentials and decide when to create
//! a replacement. Call [`McpClient::close`] to await request and process cleanup.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    fmt,
    future::Future,
    path::PathBuf,
    sync::{Arc, Mutex as StdMutex},
    time::Duration,
};

use rmcp::{
    model::{
        CallToolRequest, CallToolRequestParams, ClientRequest, ListToolsRequest,
        PaginatedRequestParams, PingRequest, ServerResult,
    },
    service::{Peer, PeerRequestOptions, RoleClient},
};
use serde_json::Value;
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    sync::{Mutex, Notify},
};

mod conn;
mod registry;
mod resources;
mod result;
mod types;
pub use conn::{
    is_method_not_found, is_oauth_error, is_oauth_refreshable_error, HANDSHAKE_TIMEOUT,
    LIST_TOOLS_TIMEOUT, PING_TIMEOUT,
};
pub use registry::{
    compact_mcp_tool_id, mcp_tool_definition, sanitize_openai_tool_name, wire_mcp_tool_id,
};
pub use resources::{
    McpResource, McpResourceContents, McpResourceUpdate, McpResourceUpdateError, McpResourceUpdates,
};
pub use result::parse_tool_result;
pub use rmcp::model::Implementation as McpServerInfo;
pub use types::{McpTool, McpToolCallResult};

type ProgressSender = tokio::sync::broadcast::Sender<rmcp::model::ProgressNotificationParam>;

const CLEANUP_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone)]
pub enum McpTransport {
    Stdio {
        command: String,
        args: Vec<String>,
        cwd: Option<PathBuf>,
        env: HashMap<String, String>,
    },
    StreamableHttp {
        url: String,
        headers: HashMap<String, String>,
    },
}

impl fmt::Debug for McpTransport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Stdio { .. } => "Stdio { .. }",
            Self::StreamableHttp { .. } => "StreamableHttp { .. }",
        })
    }
}

#[derive(Clone, Debug)]
pub struct McpClientConfig {
    pub transport: McpTransport,
}

#[derive(Debug)]
pub struct McpCallFailure {
    pub message: String,
    /// Only a rejected local send is safe for the host to replay.
    pub replay_safe: bool,
}

#[derive(Default)]
struct Lifecycle {
    closed: bool,
    in_flight: usize,
}

struct ToolCache {
    revision: u64,
    tools: Vec<McpTool>,
}

pub struct McpClient {
    service: Mutex<Option<conn::McpService>>,
    peer: Peer<RoleClient>,
    lifecycle: Arc<StdMutex<Lifecycle>>,
    closing: Arc<Notify>,
    drained: Notify,
    revision: Arc<std::sync::atomic::AtomicU64>,
    cache: StdMutex<Option<ToolCache>>,
    refresh: Mutex<()>,
    child_pid: Option<u32>,
    stderr: Arc<Mutex<VecDeque<String>>>,
    stderr_task: StdMutex<Option<tokio::task::JoinHandle<()>>>,
    secrets: Vec<String>,
    progress: ProgressSender,
    resource_updates: resources::ResourceUpdateSender,
    resource_subscriptions: Mutex<HashMap<String, Option<tokio::task::JoinHandle<()>>>>,
    connection_id: u64,
}

impl fmt::Debug for McpClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("McpClient")
            .field("closed", &self.is_closed())
            .finish_non_exhaustive()
    }
}

impl McpClient {
    /// Connect, negotiate, and discover the initial tool catalog.
    pub async fn connect(config: McpClientConfig, http: reqwest::Client) -> Result<Self, String> {
        let secrets = configured_secrets(&config);
        let connected = conn::connect(&config, &http)
            .await
            .map_err(|e| redact(e, &secrets))?;
        let stderr = Arc::new(Mutex::new(VecDeque::new()));
        let stderr_task = connected.stderr.map(|pipe| {
            let tail = stderr.clone();
            let secrets = secrets.clone();
            tokio::spawn(async move {
                let mut lines = BufReader::new(pipe).lines();
                loop {
                    let line = match lines.next_line().await {
                        Ok(Some(line)) => line,
                        Ok(None) => break,
                        Err(e) if e.kind() == std::io::ErrorKind::InvalidData => continue,
                        Err(_) => break,
                    };
                    let mut tail = tail.lock().await;
                    if tail.len() == 20 {
                        tail.pop_front();
                    }
                    tail.push_back(redact(line, &secrets));
                }
            })
        });
        let client = Self {
            peer: connected.service.peer().clone(),
            service: Mutex::new(Some(connected.service)),
            lifecycle: Arc::new(StdMutex::new(Lifecycle::default())),
            closing: Arc::new(Notify::new()),
            drained: Notify::new(),
            revision: connected.tools_revision,
            cache: StdMutex::new(None),
            refresh: Mutex::new(()),
            child_pid: connected.child_pid,
            stderr,
            stderr_task: StdMutex::new(stderr_task),
            secrets,
            progress: connected.progress,
            resource_updates: connected.resource_updates,
            resource_subscriptions: Mutex::new(HashMap::new()),
            connection_id: resources::next_connection_id(),
        };
        if let Err(error) = client.list_tools().await {
            let _ = client.close().await;
            let detail = client.stderr_tail().await;
            return Err(if detail.is_empty() {
                error
            } else {
                format!("{error}\n{detail}")
            });
        }
        Ok(client)
    }

    pub fn is_closed(&self) -> bool {
        self.lifecycle
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .closed
            || self.peer.is_transport_closed()
    }

    /// True while at least one request is in flight or a resource subscription is active.
    /// Used by the idle reaper so long-running stdio calls/subscriptions are not evicted mid-flight.
    pub fn has_active_work(&self) -> bool {
        let in_flight = self
            .lifecycle
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .in_flight
            > 0;
        if in_flight {
            return true;
        }
        match self.resource_subscriptions.try_lock() {
            Ok(subs) => !subs.is_empty(),
            Err(_) => true,
        }
    }

    pub fn child_pid(&self) -> Option<u32> {
        self.child_pid
    }

    /// Server identity from the negotiated connection, without another request.
    pub fn server_info(&self) -> Option<McpServerInfo> {
        self.peer.peer_info()?.server_info.clone()
    }

    pub async fn stderr_tail(&self) -> String {
        self.stderr
            .lock()
            .await
            .iter()
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// A current catalog without I/O. Notifications immediately make it stale.
    pub fn cached_tools(&self) -> Option<Vec<McpTool>> {
        if self.is_closed() {
            return None;
        }
        let cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        cache
            .as_ref()
            .filter(|cache| cache.revision == self.tools_revision())
            .map(|cache| cache.tools.clone())
    }

    pub fn tools_revision(&self) -> u64 {
        self.revision.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Refresh once per revision. Failed refreshes keep the last successful catalog.
    pub async fn list_tools(&self) -> Result<Vec<McpTool>, String> {
        let _refresh = self.refresh.lock().await;
        if let Some(tools) = self.cached_tools() {
            return Ok(tools);
        }
        let revision = self.tools_revision();
        if self
            .peer
            .peer_info()
            .is_some_and(|info| info.capabilities.tools.is_none())
        {
            *self.cache.lock().unwrap_or_else(|e| e.into_inner()) = Some(ToolCache {
                revision,
                tools: Vec::new(),
            });
            return Ok(Vec::new());
        }
        let deadline = tokio::time::Instant::now() + LIST_TOOLS_TIMEOUT;
        let mut cursor = None;
        let mut cursors = HashSet::new();
        let mut tools = Vec::new();
        for _ in 0..100 {
            let request =
                ListToolsRequest::with_param(PaginatedRequestParams::default().with_cursor(cursor));
            let response = self
                .request(
                    ClientRequest::ListToolsRequest(request),
                    deadline.saturating_duration_since(tokio::time::Instant::now()),
                    std::future::pending(),
                )
                .await
                .map_err(|e| e.message)?;
            let ServerResult::ListToolsResult(page) = response else {
                return Err("MCP tools/list returned an unexpected result type".into());
            };
            for tool in page.tools {
                let value = serde_json::to_value(tool).map_err(|e| self.redact(e.to_string()))?;
                tools.push(
                    serde_json::from_value(value)
                        .map_err(|e| self.redact(format!("Invalid MCP tool: {e}")))?,
                );
            }
            cursor = page.next_cursor.filter(|value| !value.is_empty());
            if cursor.is_none() {
                *self.cache.lock().unwrap_or_else(|e| e.into_inner()) = Some(ToolCache {
                    revision,
                    tools: tools.clone(),
                });
                return Ok(tools);
            }
            if !cursors.insert(cursor.clone()) {
                return Err("MCP tools/list repeated a pagination cursor".into());
            }
        }
        Err("MCP tools/list exceeded 100 pages".into())
    }

    /// Poll to completion so timeout and cancellation can notify the server.
    /// Registry execution drains this future when its agent run stops.
    pub async fn call_tool(
        &self,
        name: &str,
        arguments: Value,
        timeout: Duration,
        cancelled: impl Future<Output = ()> + Send,
    ) -> Result<McpToolCallResult, McpCallFailure> {
        self.call_tool_with_progress(name, arguments, timeout, cancelled, None)
            .await
    }

    /// Reports intermediate display text for this call. Progress never extends the request timeout.
    pub async fn call_tool_with_progress(
        &self,
        name: &str,
        arguments: Value,
        timeout: Duration,
        cancelled: impl Future<Output = ()> + Send,
        on_progress: Option<&(dyn Fn(String) + Sync)>,
    ) -> Result<McpToolCallResult, McpCallFailure> {
        let mut params = CallToolRequestParams::new(name.to_owned());
        if let Value::Object(arguments) = arguments {
            params = params.with_arguments(arguments);
        }
        let result = self
            .request_with_progress(
                ClientRequest::CallToolRequest(CallToolRequest::new(params)),
                timeout,
                cancelled,
                on_progress,
            )
            .await?;
        let ServerResult::CallToolResult(result) = result else {
            return Err(McpCallFailure {
                message: "MCP tools/call returned an unexpected result type".into(),
                replay_safe: false,
            });
        };
        serde_json::to_value(result)
            .map(parse_tool_result)
            .map_err(|e| McpCallFailure {
                message: self.redact(e.to_string()),
                replay_safe: false,
            })
    }

    pub async fn ping(&self, timeout: Duration) -> Result<(), String> {
        self.request(
            ClientRequest::PingRequest(PingRequest::default()),
            timeout,
            std::future::pending(),
        )
        .await
        .map(|_| ())
        .map_err(|e| e.message)
    }

    async fn request(
        &self,
        request: ClientRequest,
        timeout: Duration,
        cancelled: impl Future<Output = ()> + Send,
    ) -> Result<ServerResult, McpCallFailure> {
        self.request_with_progress(request, timeout, cancelled, None)
            .await
    }

    async fn request_with_progress(
        &self,
        request: ClientRequest,
        timeout: Duration,
        cancelled: impl Future<Output = ()> + Send,
        on_progress: Option<&(dyn Fn(String) + Sync)>,
    ) -> Result<ServerResult, McpCallFailure> {
        let closing = self.closing.notified();
        tokio::pin!(closing);
        closing.as_mut().enable();
        {
            let mut lifecycle = self.lifecycle.lock().unwrap_or_else(|e| e.into_inner());
            if lifecycle.closed {
                return Err(McpCallFailure {
                    message: "MCP connection is closed".into(),
                    replay_safe: true,
                });
            }
            lifecycle.in_flight += 1;
        }
        let _flight = InFlight(self);
        let deadline = tokio::time::sleep(timeout);
        tokio::pin!(deadline, cancelled);
        // Subscribe before sending: the peer may notify before the send future returns its token.
        let mut updates = on_progress.map(|_| self.progress.subscribe());
        let mut handle = tokio::select! {
            biased;
            _ = &mut closing => return Err(McpCallFailure { message: "MCP connection is closed".into(), replay_safe: true }),
            _ = &mut cancelled => return Err(McpCallFailure { message: "MCP request cancelled before sending".into(), replay_safe: true }),
            _ = &mut deadline => return Err(McpCallFailure { message: "MCP request timed out before sending".into(), replay_safe: true }),
            result = self.peer.send_cancellable_request(request, PeerRequestOptions::no_options()) => result.map_err(|e| McpCallFailure { message: self.redact(conn::classify_error("request", &e)), replay_safe: true })?,
        };
        let reason = loop {
            let update = tokio::select! {
                biased;
                response = &mut handle.rx => {
                    return response.unwrap_or(Err(rmcp::ServiceError::TransportClosed))
                        .map_err(|e| {
                            let classified = conn::classify_error("request", &e);
                            // HTTP 401 AuthRequired happens inside `transport.send()` before the
                            // server invokes the tool, so refreshing OAuth and replaying is safe.
                            let replay_safe = matches!(&e, rmcp::ServiceError::TransportSend(_))
                                && conn::is_oauth_refreshable_error(&classified);
                            McpCallFailure {
                                message: self.redact(classified),
                                replay_safe,
                            }
                        });
                }
                _ = &mut closing => break "connection closed",
                _ = &mut cancelled => break "request cancelled",
                _ = &mut deadline => break "request timed out",
                update = async { updates.as_mut().unwrap().recv().await }, if updates.is_some() => update,
            };
            let Ok(update) = update else { continue }; // Slow observers skip superseded progress.
            if update.progress_token != handle.progress_token {
                continue;
            }
            let mut text = update.progress.to_string();
            if let Some(total) = update.total {
                text.push_str(&format!("/{total}"));
            }
            if let Some(message) = update.message.filter(|message| !message.is_empty()) {
                text.push_str(" · ");
                text.extend(self.redact(message).chars().take(1000));
            }
            if let Some(report) = on_progress {
                report(text);
            }
        };
        let cancellation =
            tokio::time::timeout(CLEANUP_TIMEOUT, handle.cancel(Some(reason.into()))).await;
        let mut message = format!("MCP {reason}; request outcome is unknown and was not retried");
        match cancellation {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                message.push_str(&format!("; cancellation notification failed: {error}"))
            }
            Err(_) => message.push_str("; cancellation notification timed out"),
        }
        Err(McpCallFailure {
            message: self.redact(message),
            replay_safe: false,
        })
    }

    /// Stop admission, cancel active requests, and await transport and process cleanup.
    /// Cloned `Arc<McpClient>` values do not delay cleanup.
    pub async fn close(&self) -> Result<(), String> {
        {
            self.lifecycle
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .closed = true;
            self.closing.notify_waiters();
        }
        let subscriptions = std::mem::take(&mut *self.resource_subscriptions.lock().await);
        for task in subscriptions.into_values().flatten() {
            task.abort();
            let _ = task.await;
        }
        let mut service = self.service.lock().await;
        loop {
            let drained = self.drained.notified();
            tokio::pin!(drained);
            drained.as_mut().enable();
            if self
                .lifecycle
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .in_flight
                == 0
            {
                break;
            }
            drained.await;
        }
        let result = match service.as_mut() {
            Some(service) => match service.close_with_timeout(CLEANUP_TIMEOUT).await {
                Ok(Some(_)) => Ok(()),
                Ok(None) => Err("MCP transport cleanup did not complete within 5 seconds".into()),
                Err(error) => Err(self.redact(format!("MCP close failed: {error}"))),
            },
            None => Ok(()),
        };
        service.take();
        let task = self
            .stderr_task
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(task) = task {
            task.abort();
            let _ = task.await;
        }
        result
    }

    fn redact(&self, message: String) -> String {
        redact(message, &self.secrets)
    }
}

impl Drop for McpClient {
    fn drop(&mut self) {
        for task in self.resource_subscriptions.get_mut().values().flatten() {
            task.abort();
        }
        if let Some(task) = self
            .stderr_task
            .get_mut()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            task.abort();
        }
    }
}

struct InFlight<'a>(&'a McpClient);
impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        let mut lifecycle = self.0.lifecycle.lock().unwrap_or_else(|e| e.into_inner());
        lifecycle.in_flight -= 1;
        if lifecycle.in_flight == 0 {
            self.0.drained.notify_waiters();
        }
    }
}

fn key_looks_sensitive(key: &str) -> bool {
    let lower = key.trim().to_ascii_lowercase();
    [
        "token",
        "secret",
        "key",
        "auth",
        "password",
        "passwd",
        "cookie",
        "credential",
        "bearer",
        "session",
        "jwt",
        "pat",
        "private",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

fn should_redact_value(key: &str, value: &str) -> bool {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return false;
    }
    if key_looks_sensitive(key) {
        trimmed.len() >= 3
    } else {
        trimmed.len() >= 8
    }
}

fn configured_secrets(config: &McpClientConfig) -> Vec<String> {
    let mut secrets: Vec<String> = Vec::new();
    match &config.transport {
        McpTransport::Stdio { env, .. } => {
            for (name, value) in env {
                if should_redact_value(name, value) {
                    secrets.push(value.trim().to_owned());
                }
            }
        }
        McpTransport::StreamableHttp { url, headers } => {
            for (name, value) in headers {
                if should_redact_value(name, value) {
                    secrets.push(value.trim().to_owned());
                }
                if name.trim().eq_ignore_ascii_case("authorization") {
                    if let Some((_, credential)) = value.trim().split_once(' ') {
                        let cred = credential.trim();
                        if cred.len() >= 3 {
                            secrets.push(cred.to_owned());
                        }
                    }
                }
            }
            if let Ok(parsed) = reqwest::Url::parse(url) {
                let has_url_secret = !parsed.username().is_empty()
                    || parsed.password().is_some_and(|p| !p.is_empty())
                    || parsed
                        .query_pairs()
                        .any(|(k, v)| should_redact_value(&k, &v));
                if has_url_secret {
                    if !url.trim().is_empty() {
                        secrets.push(url.trim().to_owned());
                    }
                    secrets.push(parsed.as_str().to_owned());
                }
                if parsed.username().len() >= 3 {
                    secrets.push(parsed.username().to_owned());
                }
                if let Some(password) = parsed.password().filter(|value| value.len() >= 3) {
                    secrets.push(password.to_owned());
                }
                for (key, value) in parsed.query_pairs() {
                    if should_redact_value(&key, &value) {
                        secrets.push(value.into_owned());
                    }
                }
                for pair in parsed
                    .query()
                    .into_iter()
                    .flat_map(|query| query.split('&'))
                {
                    if let Some((key, value)) = pair.split_once('=') {
                        if should_redact_value(key, value) {
                            secrets.push(value.to_owned());
                        }
                    }
                }
            }
        }
    }
    // Longer values first prevent a shorter credential from exposing its suffix.
    secrets.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
    secrets.dedup();
    secrets
}

/// Single-pass left-to-right redaction so replacement text `"[redacted]"` is never
/// re-matched by shorter secrets (preventing exponential expansion).
fn redact(message: String, secrets: &[String]) -> String {
    if secrets.is_empty() || message.is_empty() {
        return message;
    }
    let bytes = message.as_bytes();
    let mut out = String::with_capacity(message.len());
    let mut pos = 0;
    let mut last_copied = 0;
    while pos < bytes.len() {
        if let Some(matched) = secrets
            .iter()
            .find(|s| !s.is_empty() && bytes[pos..].starts_with(s.as_bytes()))
        {
            out.push_str(&message[last_copied..pos]);
            out.push_str("[redacted]");
            pos += matched.len();
            last_copied = pos;
        } else {
            // Advance by one UTF-8 character boundary.
            let ch_len = message[pos..].chars().next().map_or(1, char::len_utf8);
            pos += ch_len;
        }
    }
    if last_copied == 0 {
        return message;
    }
    out.push_str(&message[last_copied..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transport_debug_and_diagnostics_hide_http_credentials() {
        let config = McpClientConfig {
            transport: McpTransport::StreamableHttp {
                url: "https://username:password@example.test/mcp?api_key=query-secret&token=a%2Fb"
                    .into(),
                headers: HashMap::from([
                    (" Authorization ".into(), "  Bearer bearer-secret  ".into()),
                    ("X-Api-Key".into(), "  header-secret  ".into()),
                ]),
            },
        };
        let secrets = configured_secrets(&config);
        let diagnostic = redact(
            "Bearer bearer-secret bearer-secret header-secret username password query-secret a/b a%2Fb"
                .into(),
            &secrets,
        );
        for secret in [
            "bearer-secret",
            "header-secret",
            "username",
            "password",
            "query-secret",
            "a/b",
            "a%2Fb",
        ] {
            assert!(!diagnostic.contains(secret));
            assert!(!format!("{config:?}").contains(secret));
        }
    }

    #[test]
    fn environment_values_are_redacted_even_with_overlapping_credentials() {
        let config = McpClientConfig {
            transport: McpTransport::Stdio {
                command: "server".into(),
                args: Vec::new(),
                cwd: None,
                env: HashMap::from([
                    ("TOKEN".into(), "secret".into()),
                    ("LONG_TOKEN".into(), "secret-more".into()),
                ]),
            },
        };
        assert_eq!(
            redact("secret-more secret".into(), &configured_secrets(&config)),
            "[redacted] [redacted]"
        );
        assert!(!format!("{config:?}").contains("secret"));
    }

    #[test]
    fn redaction_ignores_short_non_secret_env_and_never_reexpands() {
        let config = McpClientConfig {
            transport: McpTransport::Stdio {
                command: "server".into(),
                args: Vec::new(),
                cwd: None,
                env: HashMap::from([
                    ("PYTHONUNBUFFERED".into(), "1".into()),
                    ("DEBUG".into(), "true".into()),
                    ("TOKEN_A".into(), "red".into()),
                    ("TOKEN_B".into(), "act".into()),
                ]),
            },
        };
        let secrets = configured_secrets(&config);
        let msg = redact("HTTP 401 -32601 red act".into(), &secrets);
        assert_eq!(msg, "HTTP 401 -32601 [redacted] [redacted]");
    }
}
