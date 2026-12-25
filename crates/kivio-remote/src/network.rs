//! Outbound HTTP/WebSocket transport hook so `kivio-remote` honors the host's
//! app-wide `network_proxy` configuration without coupling to `src-tauri`.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, OnceLock};

use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::{
    handshake::client::Response as WsResponse, http::Request as WsRequest, Error as WsError,
};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

pub type ProxiedWsStream = WebSocketStream<MaybeTlsStream<TcpStream>>;
pub type BoxWsConnectFuture =
    Pin<Box<dyn Future<Output = Result<(ProxiedWsStream, WsResponse), WsError>> + Send>>;

pub trait OutboundNetwork: Send + Sync + 'static {
    fn http_client_builder(&self) -> reqwest::ClientBuilder;
    fn connect_websocket(&self, request: WsRequest<()>) -> BoxWsConnectFuture;
}

/// Direct unproxied [`OutboundNetwork`] test double for standalone tests.
pub struct StandaloneOutboundNetwork;

impl OutboundNetwork for StandaloneOutboundNetwork {
    fn http_client_builder(&self) -> reqwest::ClientBuilder {
        reqwest::Client::builder()
    }

    fn connect_websocket(&self, request: WsRequest<()>) -> BoxWsConnectFuture {
        Box::pin(tokio_tungstenite::connect_async(request))
    }
}

static OUTBOUND: OnceLock<Arc<dyn OutboundNetwork>> = OnceLock::new();
#[cfg(test)]
static FALLBACK_OUTBOUND: StandaloneOutboundNetwork = StandaloneOutboundNetwork;

/// Installs the process-wide outbound network hook (first writer wins).
pub fn install_outbound_network(network: Arc<dyn OutboundNetwork>) {
    let _ = OUTBOUND.set(network);
}

fn outbound() -> &'static dyn OutboundNetwork {
    if let Some(network) = OUTBOUND.get() {
        network.as_ref()
    } else {
        #[cfg(test)]
        {
            &FALLBACK_OUTBOUND
        }
        #[cfg(not(test))]
        {
            panic!(
                "kivio-remote OutboundNetwork is not installed; call host_wiring::install_all_hosts() at process startup"
            );
        }
    }
}

pub fn http_client_builder() -> reqwest::ClientBuilder {
    outbound().http_client_builder()
}

pub async fn connect_websocket(
    request: WsRequest<()>,
) -> Result<(ProxiedWsStream, WsResponse), WsError> {
    outbound().connect_websocket(request).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standalone_outbound_network_builds_http_client() {
        let _client = StandaloneOutboundNetwork
            .http_client_builder()
            .build()
            .expect("standalone http client");
        let _fallback_client = http_client_builder().build().expect("fallback http client");
    }
}
