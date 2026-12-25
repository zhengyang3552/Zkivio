//! Thin tool-definition adapter over `kivio_chat_core::ask_user`.

pub use kivio_chat_core::ask_user::*;

use crate::mcp::ChatToolDefinition;

pub fn append_tool_definitions(tools: &mut Vec<ChatToolDefinition>) {
    let tool = ask_user_tool();
    if !tools
        .iter()
        .any(|existing| existing.openai_tool_name() == tool.openai_tool_name())
    {
        tools.push(tool);
    }
}

pub fn ask_user_tool() -> ChatToolDefinition {
    ChatToolDefinition {
        id: "native__ask_user".to_string(),
        name: ASK_USER_TOOL_NAME.to_string(),
        description:
            "Ask blocking clarification with concrete options; structured answers resume this run."
                .to_string(),
        source: "native".to_string(),
        server_id: None,
        server_name: Some("Kivio".to_string()),
        input_schema: input_schema(),
        sensitive: false,
        annotations: Some(serde_json::json!({
            "readOnlyHint": true,
            "destructiveHint": false,
            "openWorldHint": false
        })),
        output_schema: Some(output_schema()),
    }
}
