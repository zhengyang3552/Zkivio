//! Shared TLS WebSocket dialer and reconnect backoff for IM long connections.
//!
//! Delegates directly to [`crate::network_proxy::connect_websocket`] (`tokio-tungstenite`) so all
//! IM gateways share the app-wide proxy policy (system env/OS proxy, custom HTTP CONNECT / SOCKS5)
//! and emit RFC-canonical header casing (`Sec-WebSocket-Key`), which strict gateways such as WeCom
//! `Wwebsvr` require during HTTP/1.1 Upgrade.

use std::time::Duration;

use rand::Rng;
use reqwest::Url;
use tokio_tungstenite::tungstenite::{
    client::IntoClientRequest, handshake::client::Response as WsResponse,
    http::Request as WsRequest, Error as WsError,
};

use crate::network_proxy::{connect_websocket, ProxiedWsStream};

pub type WsStream = ProxiedWsStream;
pub const WS_WRITE_TIMEOUT: Duration = Duration::from_secs(10);

pub async fn send_timed<S, E>(
    sink: &mut S,
    msg: tokio_tungstenite::tungstenite::Message,
) -> Result<(), String>
where
    S: futures::Sink<tokio_tungstenite::tungstenite::Message, Error = E> + Unpin,
    E: std::fmt::Display,
{
    tokio::time::timeout(WS_WRITE_TIMEOUT, futures::SinkExt::send(sink, msg))
        .await
        .map_err(|_| "WebSocket 发送超时".to_string())?
        .map_err(|err| format!("WebSocket 发送失败: {err}"))
}

pub async fn flush_timed<S, E>(sink: &mut S) -> Result<(), String>
where
    S: futures::Sink<tokio_tungstenite::tungstenite::Message, Error = E> + Unpin,
    E: std::fmt::Display,
{
    tokio::time::timeout(WS_WRITE_TIMEOUT, futures::SinkExt::flush(sink))
        .await
        .map_err(|_| "WebSocket 刷新超时".to_string())?
        .map_err(|err| format!("WebSocket 刷新失败: {err}"))
}

pub async fn close_timed<S, E>(sink: &mut S)
where
    S: futures::Sink<tokio_tungstenite::tungstenite::Message, Error = E> + Unpin,
{
    let _ = tokio::time::timeout(Duration::from_secs(3), futures::SinkExt::close(sink)).await;
}

/// Connect a `wss://` endpoint through Kivio's shared proxied WebSocket dialer.
pub async fn connect_wss(raw_url: &str) -> Result<WsStream, String> {
    let url = Url::parse(raw_url).map_err(|_| "无效的 WebSocket 地址".to_string())?;
    if url.scheme() != "wss" {
        return Err("WebSocket 地址必须使用 wss://".into());
    }
    let request = url
        .as_str()
        .into_client_request()
        .map_err(|_| "无效的 WebSocket 地址".to_string())?;
    connect_ws_request(request).await
}

/// Connect either `ws://` or `wss://` through Kivio's shared proxied WebSocket dialer.
pub async fn connect_ws(raw_url: &str) -> Result<WsStream, String> {
    let url = Url::parse(raw_url).map_err(|_| "无效的 WebSocket 地址".to_string())?;
    if !matches!(url.scheme(), "ws" | "wss") {
        return Err("WebSocket 地址必须使用 ws:// 或 wss://".into());
    }
    let request = url
        .as_str()
        .into_client_request()
        .map_err(|_| "无效的 WebSocket 地址".to_string())?;
    connect_ws_request(request).await
}

/// Connect a pre-built WebSocket request (e.g., with custom Authorization header) via the shared proxy.
pub async fn connect_ws_request(request: WsRequest<()>) -> Result<WsStream, String> {
    let (stream, response) =
        tokio::time::timeout(Duration::from_secs(20), connect_websocket(request))
            .await
            .map_err(|_| "WebSocket 连接超时".to_string())?
            .map_err(format_ws_error)?;
    validate_handshake_response(&response)?;
    Ok(stream)
}

fn validate_handshake_response(response: &WsResponse) -> Result<(), String> {
    let headers = response.headers();
    let has_non_empty = |name: &str| {
        headers.get_all(name).iter().any(|value| {
            value
                .to_str()
                .map(|s| !s.trim().is_empty())
                .unwrap_or(!value.as_bytes().is_empty())
        })
    };
    if has_non_empty("sec-websocket-protocol") || has_non_empty("sec-websocket-extensions") {
        return Err(format!("WebSocket 握手响应无效 ({})", response.status()));
    }
    Ok(())
}

fn format_ws_error(err: WsError) -> String {
    match err {
        WsError::Http(resp) => format!("WebSocket 握手响应无效 ({})", resp.status()),
        WsError::Url(_) => "无效的 WebSocket 地址".to_string(),
        other => format!("WebSocket 连接失败: {other}"),
    }
}

#[cfg(test)]
async fn connect_ws_for_test(
    raw_url: &str,
    settings: &crate::network_proxy::NetworkProxySettings,
) -> Result<WsStream, String> {
    let request = raw_url
        .into_client_request()
        .map_err(|_| "无效的 WebSocket 地址".to_string())?;
    let (stream, response) =
        crate::network_proxy::connect_websocket_with_settings(request, settings)
            .await
            .map_err(format_ws_error)?;
    validate_handshake_response(&response)?;
    Ok(stream)
}

/// Exponential backoff with a 60-second base cap and ±20% jitter.
pub fn backoff_delay(attempt: u32) -> Duration {
    let shift = attempt.saturating_sub(1).min(6);
    let millis = (1u64 << shift).min(60) * 1_000;
    Duration::from_millis(rand::thread_rng().gen_range(millis * 8 / 10..=millis * 12 / 10))
}

#[cfg(test)]
mod tests {
    use futures::{SinkExt, StreamExt};
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::net::TcpListener;
    use tokio_tungstenite::{
        tungstenite::{handshake::derive_accept_key, protocol::Role, Message},
        WebSocketStream,
    };

    use super::*;
    use crate::network_proxy::{NetworkProxySettings, MODE_CUSTOM, MODE_NONE};

    fn direct_settings() -> NetworkProxySettings {
        NetworkProxySettings {
            mode: MODE_NONE.to_string(),
            url: String::new(),
            bypass: String::new(),
        }
    }

    #[tokio::test]
    async fn handshake_emits_exact_sec_websocket_key_casing_required_by_wecom() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut raw = Vec::new();
            let mut buf = [0u8; 1024];
            while !raw.ends_with(b"\r\n\r\n") {
                let n = sock.read(&mut buf).await.unwrap();
                assert!(n > 0);
                raw.extend_from_slice(&buf[..n]);
            }
            let text = String::from_utf8(raw).unwrap();
            // 模拟企业微信 Wwebsvr 严格大小写匹配：仅接受精确的 `Sec-WebSocket-Key:`，否则回 404。
            let key = text
                .lines()
                .find_map(|line| line.strip_prefix("Sec-WebSocket-Key: "))
                .map(str::trim);
            let Some(key) = key else {
                sock.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n")
                    .await
                    .unwrap();
                return;
            };
            let accept = derive_accept_key(key.as_bytes());
            let resp = format!(
                "HTTP/1.1 101 Switching Protocols\r\nConnection: upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
            );
            sock.write_all(resp.as_bytes()).await.unwrap();
            let mut ws = WebSocketStream::from_raw_socket(sock, Role::Server, None).await;
            assert_eq!(ws.next().await.unwrap().unwrap(), Message::text("ping"));
            ws.send(Message::text("pong")).await.unwrap();
        });

        let mut ws = connect_ws_for_test(&format!("ws://{addr}/"), &direct_settings())
            .await
            .unwrap();
        ws.send(Message::text("ping")).await.unwrap();
        assert_eq!(ws.next().await.unwrap().unwrap(), Message::text("pong"));
        let _ = ws.close(None).await;
        server.await.unwrap();
    }

    #[tokio::test]
    async fn http_404_handshake_response_formats_clear_error() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 1024];
            let _ = sock.read(&mut buf).await;
            sock.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n")
                .await
                .unwrap();
        });
        let err = connect_ws_for_test(&format!("ws://{addr}/"), &direct_settings())
            .await
            .unwrap_err();
        assert_eq!(err, "WebSocket 握手响应无效 (404 Not Found)");
        server.await.unwrap();
    }

    #[tokio::test]
    async fn secure_websocket_handshake_reaches_configured_http_connect_proxy() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let mut stream = BufReader::new(listener.accept().await.unwrap().0);
            let mut line = String::new();
            stream.read_line(&mut line).await.unwrap();
            assert_eq!(line, "CONNECT example.invalid:443 HTTP/1.1\r\n");
            loop {
                line.clear();
                if stream.read_line(&mut line).await.unwrap() == 0 || line == "\r\n" {
                    break;
                }
            }
            stream
                .get_mut()
                .write_all(
                    b"HTTP/1.1 407 Proxy Authentication Required\r\nContent-Length: 0\r\n\r\n",
                )
                .await
                .unwrap();
        });
        let settings = NetworkProxySettings {
            mode: MODE_CUSTOM.to_string(),
            url: format!("http://{proxy_addr}"),
            bypass: String::new(),
        };
        assert!(tokio::time::timeout(
            Duration::from_secs(3),
            connect_ws_for_test("wss://example.invalid/socket", &settings),
        )
        .await
        .unwrap()
        .is_err());
        tokio::time::timeout(Duration::from_secs(3), server)
            .await
            .unwrap()
            .unwrap();
    }

    #[test]
    fn handshake_validation_allows_empty_extension_header_and_rejects_non_empty() {
        let empty = tokio_tungstenite::tungstenite::http::Response::builder()
            .status(101)
            .header("sec-websocket-extensions", "   ")
            .body(None)
            .unwrap();
        assert!(validate_handshake_response(&empty).is_ok());

        let non_empty = tokio_tungstenite::tungstenite::http::Response::builder()
            .status(101)
            .header("sec-websocket-extensions", "permessage-deflate")
            .body(None)
            .unwrap();
        assert!(validate_handshake_response(&non_empty).is_err());
    }
}
