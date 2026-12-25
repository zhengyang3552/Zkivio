//! MCP 工具结果 → Kivio 内部结构的映射。
//!
//! 这里的逻辑与 wire 实现无关：输入是 MCP `tools/call` 结果的 JSON（wire 形状），
//! 输出是 `McpToolCallResult`。rmcp 的 `CallToolResult` 序列化出来就是同一个形状
//! （`isError` / `structuredContent` / `content[].type|text|data|mimeType`），
//! 所以换 SDK 时这一层一行都不用改 —— 调用方传 `serde_json::to_value(result)` 进来即可。

use serde_json::Value;

use super::McpToolCallResult;
use crate::model::ModelArtifact as ChatToolArtifact;

/// Upper bound on raw MCP image base64 payload accepted into an artifact (32 MiB encoded).
const MAX_IMAGE_BASE64_LEN: usize = 32 * 1024 * 1024;

pub fn parse_tool_result(value: Value) -> McpToolCallResult {
    let is_error = value
        .get("isError")
        .and_then(|value| value.as_bool())
        .unwrap_or(false);
    let structured_content = value.get("structuredContent").cloned();

    let mut artifacts: Vec<ChatToolArtifact> = Vec::new();
    let content = value
        .get("content")
        .and_then(|content| content.as_array())
        .map(|items| {
            items
                .iter()
                .filter_map(|item| content_block_text(item, &mut artifacts))
                .collect::<Vec<_>>()
                .join("\n")
        })
        .filter(|text| !text.trim().is_empty())
        .unwrap_or_else(|| {
            if artifacts.is_empty() {
                compact_json(&value, 4000)
            } else {
                String::new()
            }
        });

    McpToolCallResult {
        content,
        is_error,
        raw: value,
        artifacts,
        structured_content,
    }
}

/// Maps a single MCP content block to its model-facing text. Image blocks are
/// pushed onto `artifacts` and represented in text by a `[image: <mime>]`
/// placeholder so the model knows an image was produced without inlining bytes.
fn content_block_text(item: &Value, artifacts: &mut Vec<ChatToolArtifact>) -> Option<String> {
    let block_type = item.get("type").and_then(|value| value.as_str());
    if block_type == Some("image") {
        if let Some(artifact) = image_block_to_artifact(item, artifacts.len()) {
            let placeholder = format!("[image: {}]", artifact.mime_type);
            artifacts.push(artifact);
            return Some(placeholder);
        }
        return None;
    }
    if block_type == Some("audio") {
        let mime = item
            .get("mimeType")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .unwrap_or("audio/unknown");
        let approx = item
            .get("data")
            .and_then(Value::as_str)
            .and_then(estimate_base64_decoded_len);
        return Some(match approx {
            Some(bytes) => format!("[audio: {mime}, ~{bytes} bytes]"),
            None => format!("[audio: {mime}]"),
        });
    }
    if block_type == Some("resource_link") {
        let uri = item.get("uri")?.as_str()?;
        let title = item["title"].as_str().or_else(|| item["name"].as_str());
        return Some(match title {
            Some(title) => format!("[Resource {uri}: {title}]"),
            None => format!("[Resource {uri}]"),
        });
    }
    if let Some(text) = item.get("text").and_then(Value::as_str) {
        return Some(text.to_string());
    }
    if let Some(resource) = item.get("resource") {
        if let Some(text) = resource.get("text").and_then(Value::as_str) {
            return Some(text.to_string());
        }
        if let Some(blob) = resource.get("blob").and_then(Value::as_str) {
            let uri = resource
                .get("uri")
                .and_then(Value::as_str)
                .unwrap_or("resource");
            let mime = resource
                .get("mimeType")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .unwrap_or("application/octet-stream");
            let approx = estimate_base64_decoded_len(blob);
            return Some(match approx {
                Some(bytes) => format!("[Binary resource {uri} ({mime}, ~{bytes} bytes)]"),
                None => format!("[Binary resource {uri} ({mime})]"),
            });
        }
        return Some(compact_json(resource, 4000));
    }
    None
}

fn normalized_raster_image_mime(raw: Option<&str>) -> Option<(&'static str, &'static str)> {
    let media_type = raw
        .map(|value| value.split(';').next().unwrap_or("").trim())
        .filter(|value| !value.is_empty())
        .unwrap_or("image/png");
    match media_type.to_ascii_lowercase().as_str() {
        "image/png" => Some(("image/png", "png")),
        "image/jpeg" => Some(("image/jpeg", "jpeg")),
        "image/jpg" => Some(("image/jpeg", "jpg")),
        "image/webp" => Some(("image/webp", "webp")),
        "image/gif" => Some(("image/gif", "gif")),
        "image/bmp" => Some(("image/bmp", "bmp")),
        "image/tiff" => Some(("image/tiff", "tiff")),
        _ => None,
    }
}

/// Estimates decoded byte count from base64 length without allocating a decoded buffer.
fn estimate_base64_decoded_len(encoded: &str) -> Option<u64> {
    let mut non_ws = 0usize;
    let mut last_two = [0u8; 2];
    for b in encoded.bytes() {
        if b.is_ascii_whitespace() {
            continue;
        }
        non_ws += 1;
        last_two[0] = last_two[1];
        last_two[1] = b;
    }
    if non_ws == 0 {
        return None;
    }
    let padding = usize::from(last_two[1] == b'=') + usize::from(last_two[0] == b'=');
    let bytes = (non_ws / 4)
        .saturating_mul(3)
        .saturating_add(match non_ws % 4 {
            2 => 1,
            3 => 2,
            _ => 0,
        })
        .saturating_sub(padding);
    Some(bytes as u64)
}

/// Builds a `ChatToolArtifact` from an MCP `image` content block
/// (`{ "type": "image", "data": "<base64>", "mimeType": "image/png" }`).
fn image_block_to_artifact(item: &Value, index: usize) -> Option<ChatToolArtifact> {
    let raw_data = item.get("data").and_then(|value| value.as_str())?;
    let trimmed = raw_data.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_IMAGE_BASE64_LEN {
        return None;
    }
    let (mime_type, extension) =
        normalized_raster_image_mime(item.get("mimeType").and_then(|value| value.as_str()))?;
    let size_bytes = estimate_base64_decoded_len(trimmed);
    let clean_data: std::borrow::Cow<'_, str> = if trimmed.bytes().any(|b| b.is_ascii_whitespace())
    {
        std::borrow::Cow::Owned(
            trimmed
                .chars()
                .filter(|ch| !ch.is_ascii_whitespace())
                .collect(),
        )
    } else {
        std::borrow::Cow::Borrowed(trimmed)
    };
    // 文件名必须全局唯一：同一消息里多次 MCP 截图若都叫 mcp-image-1.png，
    // 重载后按 basename 解析会互相覆盖，且外置缩略图只显示 256px 小图。
    let unique = uuid::Uuid::new_v4().to_string();
    let short = unique.get(..8).unwrap_or(unique.as_str());
    Some(ChatToolArtifact {
        id: None,
        name: format!("mcp-image-{}-{}.{}", index + 1, short, extension),
        mime_type: mime_type.to_string(),
        data_url: format!("data:{};base64,{}", mime_type, clean_data),
        size_bytes,
        path: None,
    })
}

pub(crate) fn compact_json(value: &Value, max_chars: usize) -> String {
    let raw = serde_json::to_string(value).unwrap_or_else(|_| String::new());
    raw.chars().take(max_chars).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_tool_result_preserves_structured_content() {
        let result = parse_tool_result(serde_json::json!({
            "content": [{ "type": "text", "text": "summary" }],
            "structuredContent": {
                "items": [{ "title": "A" }]
            },
            "isError": false
        }));

        assert_eq!(result.content, "summary");
        assert_eq!(
            result.structured_content.as_ref(),
            Some(&serde_json::json!({ "items": [{ "title": "A" }] }))
        );
        assert!(!result.is_error);
    }

    #[test]
    fn parse_tool_result_maps_image_to_artifact() {
        // "hello" base64 → aGVsbG8=
        let result = parse_tool_result(serde_json::json!({
            "content": [
                { "type": "text", "text": "here is a chart" },
                { "type": "image", "data": "aGVsbG8=", "mimeType": "image/png" }
            ],
            "isError": false
        }));

        assert_eq!(result.artifacts.len(), 1);
        let artifact = &result.artifacts[0];
        assert_eq!(artifact.mime_type, "image/png");
        assert_eq!(artifact.data_url, "data:image/png;base64,aGVsbG8=");
        assert_eq!(artifact.size_bytes, Some(5));
        assert!(artifact.name.ends_with(".png"));
        // Text content keeps the prose and inserts a placeholder for the image.
        assert_eq!(result.content, "here is a chart\n[image: image/png]");
        assert!(!result.is_error);
    }

    #[test]
    fn parse_tool_result_image_only_has_empty_content() {
        let result = parse_tool_result(serde_json::json!({
            "content": [
                { "type": "image", "data": "aGVsbG8=", "mimeType": "image/jpeg" }
            ]
        }));

        assert_eq!(result.artifacts.len(), 1);
        assert_eq!(result.artifacts[0].mime_type, "image/jpeg");
        assert!(result.artifacts[0].name.ends_with(".jpeg"));
        assert_eq!(result.content, "[image: image/jpeg]");
    }

    #[test]
    fn parse_tool_result_rejects_non_raster_image_mime_and_summarizes_audio_and_blobs() {
        let result = parse_tool_result(serde_json::json!({
            "content": [
                { "type": "image", "data": "PHN2Zz4=", "mimeType": "image/svg+xml" },
                { "type": "audio", "data": "aGVsbG8=", "mimeType": "audio/wav" },
                { "type": "resource", "resource": { "uri": "file:///a.bin", "mimeType": "application/octet-stream", "blob": "aGVsbG8=" } }
            ]
        }));
        assert!(result.artifacts.is_empty());
        assert!(result.content.contains("[audio: audio/wav, ~5 bytes]"));
        assert!(result
            .content
            .contains("[Binary resource file:///a.bin (application/octet-stream, ~5 bytes)]"));
        assert!(!result.content.contains("aGVsbG8="));
    }

    // ---------------------------------------------------------------------
    // rmcp 形状契约：以下测试用真的 rmcp 类型构造，序列化后喂进上面的解析器。
    // rmcp 若改了 serde 命名（比如 isError → is_error），这几个测试会红，
    // 而不是让工具结果在运行时静默退化成一坨 JSON。
    // ---------------------------------------------------------------------

    #[test]
    fn rmcp_call_tool_result_text_matches_wire_shape() {
        let result =
            rmcp::model::CallToolResult::success(vec![rmcp::model::ContentBlock::text("summary")]);
        let parsed = parse_tool_result(serde_json::to_value(&result).expect("serialize"));

        assert_eq!(parsed.content, "summary");
        assert!(!parsed.is_error);
    }

    #[test]
    fn rmcp_call_tool_result_error_flag_survives() {
        let result =
            rmcp::model::CallToolResult::error(vec![rmcp::model::ContentBlock::text("boom")]);
        let parsed = parse_tool_result(serde_json::to_value(&result).expect("serialize"));

        assert_eq!(parsed.content, "boom");
        assert!(parsed.is_error, "isError 必须是 camelCase 才认得出来");
    }

    #[test]
    fn rmcp_call_tool_result_image_becomes_artifact() {
        let result = rmcp::model::CallToolResult::success(vec![rmcp::model::ContentBlock::image(
            "aGVsbG8=",
            "image/png",
        )]);
        let parsed = parse_tool_result(serde_json::to_value(&result).expect("serialize"));

        assert_eq!(parsed.artifacts.len(), 1, "mimeType 必须是 camelCase");
        assert_eq!(
            parsed.artifacts[0].data_url,
            "data:image/png;base64,aGVsbG8="
        );
        assert_eq!(parsed.content, "[image: image/png]");
    }

    #[test]
    fn rmcp_call_tool_result_structured_content_survives() {
        let result = rmcp::model::CallToolResult::structured(serde_json::json!({ "count": 2 }));
        let parsed = parse_tool_result(serde_json::to_value(&result).expect("serialize"));

        assert_eq!(
            parsed.structured_content.as_ref(),
            Some(&serde_json::json!({ "count": 2 })),
            "structuredContent 必须是 camelCase"
        );
    }

    #[test]
    fn rmcp_tool_converts_into_mcp_tool() {
        // 工具 schema 也走同一个「序列化再反序列化」的路子，所以 inputSchema /
        // outputSchema 的命名同样是契约。
        let tool = rmcp::model::Tool::new(
            "echo",
            "Echo text back",
            std::sync::Arc::new(
                serde_json::json!({ "type": "object", "properties": { "text": { "type": "string" } } })
                    .as_object()
                    .cloned()
                    .expect("object"),
            ),
        );
        let ours: super::super::McpTool =
            serde_json::from_value(serde_json::to_value(&tool).expect("serialize"))
                .expect("rmcp Tool 必须能直接读成 McpTool");

        assert_eq!(ours.name, "echo");
        assert_eq!(ours.description, "Echo text back");
        assert_eq!(ours.input_schema["properties"]["text"]["type"], "string");
        assert_eq!(ours.meta, None);
    }

    #[test]
    fn mcp_tool_and_resource_contents_preserve_sep1865_meta_and_client_capabilities() {
        use rmcp::ClientHandler as _;
        let tool: super::super::McpTool = serde_json::from_value(serde_json::json!({
            "name": "forecast",
            "description": "Weather widget",
            "inputSchema": { "type": "object" },
            "_meta": {
                "ui": {
                    "resourceUri": "ui://weather/dashboard",
                    "visibility": ["model", "app"]
                }
            }
        }))
        .expect("deserialize McpTool with _meta");
        assert_eq!(
            tool.meta.as_ref().unwrap()["ui"]["resourceUri"],
            "ui://weather/dashboard"
        );

        let contents: super::super::McpResourceContents =
            serde_json::from_value(serde_json::json!({
                "uri": "ui://weather/dashboard",
                "mimeType": "text/html;profile=mcp-app",
                "text": "<h1>Weather</h1>",
                "_meta": {
                    "ui": {
                        "prefersBorder": true,
                        "csp": { "connectDomains": ["https://api.weather.example"] }
                    }
                }
            }))
            .expect("deserialize McpResourceContents with _meta");
        match contents {
            super::super::McpResourceContents::Text { meta, .. } => {
                assert_eq!(meta.unwrap()["ui"]["prefersBorder"], true);
            }
            _ => panic!("expected Text resource contents"),
        }

        let handler = super::super::conn::KivioClientHandler::default();
        let info = handler.get_info();
        let extensions = info
            .capabilities
            .extensions
            .expect("client must advertise MCP extensions");
        let ui = extensions
            .get("io.modelcontextprotocol/ui")
            .expect("client must advertise io.modelcontextprotocol/ui");
        assert_eq!(
            ui.get("mimeTypes"),
            Some(&serde_json::json!(["text/html;profile=mcp-app"]))
        );
    }
}
