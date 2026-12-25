use crate::host::AppHandle;

pub(crate) use crate::chat::history_projection::DeferredToolResults;

#[cfg_attr(feature = "desktop", tauri::command)]
pub(crate) async fn chat_get_tool_result(
    app: AppHandle,
    conversation_id: String,
    message_id: String,
    tool_call_id: String,
    expected_hash: String,
) -> Result<String, String> {
    crate::chat::repository::repository(&app)
        .with_existing_conversation_storage(&app, &conversation_id, move |app, id| {
            crate::chat::history_projection::read(app, id, |view| {
                view.tool_result(&message_id, &tool_call_id, &expected_hash)
            })
        })
        .await
}

#[cfg(test)]
mod tests {
    use crate::chat::ChatMessage;
    use serde_json::{json, Value};

    #[test]
    fn ambiguous_tool_ids_and_special_results_remain_inline() {
        let output = "x".repeat(5000);
        let tool = json!({
            "id": "read-id", "name": "Read", "source": "external_cli", "status": "success",
            "arguments": r#"{"path":"data.csv"}"#, "result_preview": output
        });
        let make_message = |id: &str, tools: Vec<Value>| {
            json!({
                "id":id, "role":"assistant", "content":"answer", "timestamp":1, "tool_calls":tools
            })
        };

        let mut tools = vec![tool.clone(), tool.clone()];
        for (id, field, value) in [
            ("image", "arguments", json!(r#"{"path":"image.png"}"#)),
            (
                "draft",
                "arguments",
                json!(r#"{"command":"ls","_kivioToolDraft":true}"#),
            ),
            ("failed", "status", json!("error")),
            ("structured", "structured_content", json!({"type":"patch"})),
            ("sensitive", "sensitive", json!(true)),
        ] {
            let mut special = tool.clone();
            special["id"] = json!(id);
            special[field] = value;
            tools.push(special);
        }
        let mut row: ChatMessage = serde_json::from_value(make_message("visible", tools)).unwrap();
        assert!(crate::chat::history_projection::extract_results(&mut row).is_empty());
        assert!(row
            .tool_calls
            .iter()
            .all(|tool| tool.result_preview.as_deref() == Some(output.as_str())));
    }
}
