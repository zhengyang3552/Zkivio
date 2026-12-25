//! Web search & URL fetch adapters. Pure HTTP/MCP provider implementations live in
//! `kivio-providers`; this module adapts `&AppState` + `Option<&AppHandle>`.

use std::time::Duration;

use kivio_providers::web_search::{McpCallFuture, McpToolOutput, WebSearchHost};

use crate::settings::{ChatMcpServer, LensWebSearchConfig};
use crate::state::AppState;

pub use kivio_providers::web_search::{
    format_web_context, format_web_fetch, provider_label, provider_supports_fetch,
    resolved_fetch_provider, WebFetchPage, WebSearchResult,
};

struct AppWebSearchHost<'a> {
    state: &'a AppState,
    app: Option<&'a crate::host::AppHandle>,
}

impl WebSearchHost for AppWebSearchHost<'_> {
    fn http(&self) -> reqwest::Client {
        self.state.http()
    }

    fn configured_mcp_servers(&self) -> Vec<ChatMcpServer> {
        self.state.settings_read().chat_tools.servers.clone()
    }

    fn call_mcp_once<'a>(
        &'a self,
        server: &'a ChatMcpServer,
        tool_name: &'a str,
        arguments: serde_json::Value,
        timeout: Duration,
    ) -> McpCallFuture<'a> {
        Box::pin(async move {
            let result = crate::mcp::conn::call_tool_once(
                server,
                &self.state.http(),
                tool_name,
                arguments,
                timeout,
            )
            .await?;
            Ok(McpToolOutput {
                content: result.content,
                structured_content: result.structured_content,
                is_error: result.is_error,
            })
        })
    }

    fn call_mcp_pooled<'a>(
        &'a self,
        server: &'a ChatMcpServer,
        tool_name: &'a str,
        arguments: serde_json::Value,
    ) -> McpCallFuture<'a> {
        Box::pin(async move {
            let result = self
                .state
                .mcp_call_tool(self.app, server, tool_name, arguments, None)
                .await?;
            Ok(McpToolOutput {
                content: result.content,
                structured_content: result.structured_content,
                is_error: result.is_error,
            })
        })
    }
}

pub async fn search_web(
    state: &AppState,
    config: &LensWebSearchConfig,
    query: &str,
    image: Option<&std::path::Path>,
    retry_attempts: usize,
    app: Option<&crate::host::AppHandle>,
) -> Result<Vec<WebSearchResult>, String> {
    let host = AppWebSearchHost { state, app };
    kivio_providers::web_search::search_web(&host, config, query, image, retry_attempts).await
}

pub async fn fetch_web(
    state: &AppState,
    config: &LensWebSearchConfig,
    url: &str,
    retry_attempts: usize,
    app: Option<&crate::host::AppHandle>,
) -> Result<WebFetchPage, String> {
    let host = AppWebSearchHost { state, app };
    kivio_providers::web_search::fetch_web(&host, config, url, retry_attempts).await
}
