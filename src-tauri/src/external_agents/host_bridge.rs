//! Type-erased `Kivio-server` MCP credential wrapper for `kivio-external-agents` drivers.

use kivio_external_agents::McpCredentialHandle;

/// Wraps a host `app_mcp::McpCredential` into a type-erased [`McpCredentialHandle`] so
/// `kivio-external-agents` drivers can inject and revoke credentials on drop without depending
/// on `crate::app_mcp`.
pub(crate) fn wrap_mcp_credential(
    credential: crate::app_mcp::McpCredential,
) -> McpCredentialHandle {
    let url = credential.url.clone();
    let authorization = credential.authorization.clone();
    let tool_names = credential.tool_names();
    let listed_tool_names: Vec<String> = credential
        .listed_tool_names()
        .into_iter()
        .map(str::to_owned)
        .collect();
    McpCredentialHandle::new(
        url,
        authorization,
        tool_names,
        listed_tool_names,
        credential,
    )
}
