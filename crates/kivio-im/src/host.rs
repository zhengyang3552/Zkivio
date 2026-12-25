//! Narrow host callback boundary isolating `kivio-im` from Tauri and host concrete services.

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;

use kivio_agent_sdk::model::types::ModelArtifact as ChatToolArtifact;
use kivio_host_core::settings::ModelProvider;
use tokio::net::TcpStream;
use tokio_tungstenite::{
    tungstenite::{
        handshake::client::Response as WsResponse, http::Request as WsRequest, Error as WsError,
    },
    MaybeTlsStream, WebSocketStream,
};
use tokio_util::sync::CancellationToken;

use crate::types::ImSnapshot;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;
pub type WsStream = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// Minimal Bot metadata needed by the IM Gateway.
#[derive(Debug, Clone)]
pub struct ImBotInfo {
    pub id: String,
    pub name: String,
    pub paused: bool,
    /// Bot's dedicated IM inbox directory (`<bot_home>/inbox/im`), if available.
    pub inbox_dir: Option<PathBuf>,
}

/// Outcome of delivering an IM user turn into the target Bot conversation.
#[derive(Debug)]
pub enum ImSendOutcome {
    Sent {
        reply_text: String,
        artifacts: Vec<ChatToolArtifact>,
    },
    Cancelled,
    Interrupted,
}

/// Request payload passed to [`ImBotHost::send_im_user_message_when_idle`].
#[derive(Debug, Clone)]
pub struct ImSendRequest {
    pub conversation_id: String,
    pub content: String,
    pub attachments: Vec<String>,
    pub isolated_thread: bool,
    pub cancelled: CancellationToken,
}

/// Opaque RAII lease returned by `on_acquired` inside [`ImBotHost::send_im_user_message_when_idle`].
/// Dropping this lease closes the IM protocol subscription before Chat releases its send reservation.
pub struct ImTurnLease {
    _guard: Box<dyn Send + 'static>,
}

impl ImTurnLease {
    pub fn new(guard: impl Send + 'static) -> Self {
        Self {
            _guard: Box::new(guard),
        }
    }
}

/// Host capabilities required by [`crate::ImGateway`] and platform adapters.
pub trait ImBotHost: Send + Sync + 'static {
    /// Product display name shown in platform permission prompts (e.g. macOS Messages automation).
    fn product_name(&self) -> &str {
        "Kivio Desktop"
    }

    /// Tokio runtime handle used to spawn adapter loops and background delivery tasks.
    fn runtime_handle(&self) -> tokio::runtime::Handle {
        tokio::runtime::Handle::current()
    }

    /// Shared outbound HTTP client following app-wide proxy policy.
    fn http_client(&self) -> reqwest::Client;

    /// `reqwest::ClientBuilder` pre-configured with app-wide proxy policy.
    fn http_client_builder(&self) -> reqwest::ClientBuilder {
        reqwest::Client::builder()
    }

    /// Outbound HTTP client following app-wide proxy policy with redirects disabled.
    fn unredirected_http_client(&self) -> reqwest::Client {
        self.http_client_builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("build IM unredirected HTTP client")
    }

    /// Outbound proxied WebSocket dialer (RFC-canonical headers + HTTP CONNECT / SOCKS5 proxy).
    fn connect_websocket(
        &self,
        request: WsRequest<()>,
    ) -> BoxFuture<'static, Result<(WsStream, WsResponse), WsError>> {
        Box::pin(tokio_tungstenite::connect_async(request))
    }

    /// Publish the updated IM snapshot (`im-changed`) to connected clients.
    fn emit_im_changed(&self, snapshot: &ImSnapshot);

    /// Look up a Bot by ID.
    fn get_bot(&self, bot_id: &str) -> Result<ImBotInfo, String>;

    /// Ensure the Bot's home conversation exists and return its ID.
    fn ensure_home_conversation<'a>(
        &'a self,
        bot_id: &'a str,
    ) -> BoxFuture<'a, Result<String, String>>;

    /// Create a new topic conversation under the Bot and return its ID.
    fn create_bot_topic_conversation<'a>(
        &'a self,
        bot_id: &'a str,
        title: Option<String>,
    ) -> BoxFuture<'a, Result<String, String>>;

    /// Verify that `conversation_id` still exists, is unarchived, belongs to `bot_id`,
    /// and is not the Bot's home conversation.
    fn is_valid_external_topic(&self, bot_id: &str, conversation_id: &str) -> bool;

    /// Resolve the conversation's persisted attachments directory, if available.
    fn conversation_attachments_dir(&self, conversation_id: &str) -> Option<PathBuf>;

    /// Enqueue and run an IM user turn once the target conversation is idle.
    fn send_im_user_message_when_idle<'a>(
        &'a self,
        request: ImSendRequest,
        on_acquired: Box<dyn FnOnce() -> Option<ImTurnLease> + Send + 'a>,
    ) -> BoxFuture<'a, Result<ImSendOutcome, String>>;

    /// Respond to a pending Chat tool approval interaction (and withdraw it from UI when accepted).
    fn respond_tool_approval(&self, interaction_id: &str, approved: bool, always: bool) -> bool;

    /// Return the active send reservation ID for `conversation_id`, if any.
    fn active_send_reservation(&self, conversation_id: &str) -> Option<String>;

    /// Cancel an active stream identified by `conversation_id` and `reservation_id`.
    fn cancel_reserved_stream<'a>(
        &'a self,
        conversation_id: &'a str,
        reservation_id: &'a str,
    ) -> BoxFuture<'a, Result<(), String>>;

    /// Snapshot configured model providers for best-effort STT transcription.
    fn stt_providers(&self) -> Vec<ModelProvider> {
        Vec::new()
    }

    /// Select an HTTP client honoring `provider`'s proxy and OAuth configuration.
    fn http_client_for_provider(&self, _provider: &ModelProvider) -> reqwest::Client {
        self.http_client()
    }

    /// Render a self-contained HTML card to PNG bytes via headless browser (T2I).
    fn render_html_card_png<'a>(
        &'a self,
        _html: &'a str,
        _width: u32,
    ) -> BoxFuture<'a, Result<Vec<u8>, String>> {
        Box::pin(async { Err("HTML 卡片渲染不可用".into()) })
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use std::collections::HashMap;
    use std::path::PathBuf;

    use kivio_host_core::settings::ModelProvider;
    use parking_lot::Mutex;

    use super::{BoxFuture, ImBotHost, ImBotInfo, ImSendOutcome, ImSendRequest, ImTurnLease};
    use crate::types::ImSnapshot;

    #[derive(Default)]
    pub(crate) struct MockImBotHost {
        pub bots: Mutex<HashMap<String, ImBotInfo>>,
        pub providers: Mutex<Vec<ModelProvider>>,
        pub emitted_snapshots: Mutex<Vec<ImSnapshot>>,
        pub approval_responses: Mutex<Vec<(String, bool, bool)>>,
        pub cancelled_streams: Mutex<Vec<(String, String)>>,
        pub active_reservations: Mutex<HashMap<String, String>>,
    }

    impl MockImBotHost {
        pub(crate) fn with_providers(providers: Vec<ModelProvider>) -> Self {
            Self {
                providers: Mutex::new(providers),
                ..Default::default()
            }
        }
    }

    impl ImBotHost for MockImBotHost {
        fn http_client(&self) -> reqwest::Client {
            reqwest::Client::builder()
                .no_proxy()
                .build()
                .expect("build mock HTTP client")
        }

        fn http_client_builder(&self) -> reqwest::ClientBuilder {
            reqwest::Client::builder().no_proxy()
        }

        fn emit_im_changed(&self, snapshot: &ImSnapshot) {
            self.emitted_snapshots.lock().push(snapshot.clone());
        }

        fn get_bot(&self, bot_id: &str) -> Result<ImBotInfo, String> {
            self.bots
                .lock()
                .get(bot_id)
                .cloned()
                .ok_or_else(|| format!("Bot 不存在: {bot_id}"))
        }

        fn ensure_home_conversation<'a>(
            &'a self,
            bot_id: &'a str,
        ) -> BoxFuture<'a, Result<String, String>> {
            Box::pin(async move { Ok(format!("home_{bot_id}")) })
        }

        fn create_bot_topic_conversation<'a>(
            &'a self,
            bot_id: &'a str,
            _title: Option<String>,
        ) -> BoxFuture<'a, Result<String, String>> {
            Box::pin(async move { Ok(format!("topic_{bot_id}")) })
        }

        fn is_valid_external_topic(&self, _bot_id: &str, _conversation_id: &str) -> bool {
            true
        }

        fn conversation_attachments_dir(&self, _conversation_id: &str) -> Option<PathBuf> {
            None
        }

        fn send_im_user_message_when_idle<'a>(
            &'a self,
            _request: ImSendRequest,
            on_acquired: Box<dyn FnOnce() -> Option<ImTurnLease> + Send + 'a>,
        ) -> BoxFuture<'a, Result<ImSendOutcome, String>> {
            Box::pin(async move {
                let Some(_lease) = on_acquired() else {
                    return Ok(ImSendOutcome::Cancelled);
                };
                Ok(ImSendOutcome::Sent {
                    reply_text: String::new(),
                    artifacts: Vec::new(),
                })
            })
        }

        fn respond_tool_approval(
            &self,
            interaction_id: &str,
            approved: bool,
            always: bool,
        ) -> bool {
            self.approval_responses
                .lock()
                .push((interaction_id.to_owned(), approved, always));
            true
        }

        fn active_send_reservation(&self, conversation_id: &str) -> Option<String> {
            self.active_reservations
                .lock()
                .get(conversation_id)
                .cloned()
        }

        fn cancel_reserved_stream<'a>(
            &'a self,
            conversation_id: &'a str,
            reservation_id: &'a str,
        ) -> BoxFuture<'a, Result<(), String>> {
            self.cancelled_streams
                .lock()
                .push((conversation_id.to_owned(), reservation_id.to_owned()));
            Box::pin(async { Ok(()) })
        }

        fn stt_providers(&self) -> Vec<ModelProvider> {
            self.providers.lock().clone()
        }
    }
}
