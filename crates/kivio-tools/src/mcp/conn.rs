//! Application settings adapters for the shared MCP client.

use kivio_agent_sdk::mcp::{McpClient, McpClientConfig, McpTransport};
use kivio_host_core::settings::ChatMcpServer;
use std::time::Duration;

pub use kivio_agent_sdk::mcp::{
    is_method_not_found, is_oauth_error, is_oauth_refreshable_error, HANDSHAKE_TIMEOUT,
    LIST_TOOLS_TIMEOUT, PING_TIMEOUT,
};

pub fn client_config(server: &ChatMcpServer) -> McpClientConfig {
    McpClientConfig {
        transport: if server.transport == "streamable_http" {
            McpTransport::StreamableHttp {
                url: server.url.clone(),
                headers: server.headers.clone(),
            }
        } else {
            McpTransport::Stdio {
                command: server.command.clone(),
                args: server.args.clone(),
                cwd: server.cwd.as_ref().map(Into::into),
                env: server.env.clone(),
            }
        },
    }
}

pub async fn inspect_server_once(
    server: &ChatMcpServer,
    _http: &reqwest::Client,
) -> Result<
    (
        Vec<super::types::McpTool>,
        Option<kivio_agent_sdk::mcp::McpServerInfo>,
    ),
    String,
> {
    let client = McpClient::connect(
        client_config(server),
        kivio_providers::api::shared_mcp_http_client(),
    )
    .await?;
    let result = client
        .list_tools()
        .await
        .map(|tools| (tools, client.server_info()));
    if let Err(close_err) = client.close().await {
        eprintln!(
            "Failed to close one-shot MCP inspect client for {}: {close_err}",
            server.name
        );
    }
    result
}

pub async fn call_tool_once(
    server: &ChatMcpServer,
    _http: &reqwest::Client,
    name: &str,
    arguments: serde_json::Value,
    timeout: Duration,
) -> Result<super::types::McpToolCallResult, String> {
    #[cfg(all(debug_assertions, target_os = "windows"))]
    crate::host::host().probe_log_stack("MCP tool connecting");
    let client = McpClient::connect(
        client_config(server),
        kivio_providers::api::shared_mcp_http_client(),
    )
    .await?;
    let result = client
        .call_tool(name, arguments, timeout, std::future::pending())
        .await;
    if let Err(close_err) = client.close().await {
        eprintln!(
            "Failed to close one-shot MCP tool client for {}: {close_err}",
            server.name
        );
    }
    match result {
        Ok(result) => Ok(result.into()),
        Err(error) => Err(error.message),
    }
}
