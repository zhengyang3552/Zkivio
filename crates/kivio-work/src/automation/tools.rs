//! Host-independent tool constants, argument parsers, and output formatters for Automation tools.

use serde_json::{json, Value};

use super::storage;
use super::types::{Automation, AutomationRun, NodeOutput, ValidationIssue, SCHEMA_VERSION};

pub const TOOL_NAME: &str = "automation";
pub const RUN_DEFAULT_TIMEOUT_SECS: u64 = 600;
pub const RUN_MAX_TIMEOUT_SECS: u64 = 1_800;
pub const RUN_TIMEOUT_BUFFER_MS: u64 = 5_000;
pub const POLL_MS: u64 = 300;
pub const TOOL_OUTPUT_MAX_BYTES: usize = 50 * 1024;

#[derive(Debug, Clone)]
pub struct ToolCallOutcome {
    pub content: String,
    pub is_error: bool,
    pub raw: Value,
    pub structured_content: Option<Value>,
}

pub fn is_read_only_action(arguments: &Value) -> bool {
    matches!(
        arguments.get("action").and_then(Value::as_str),
        Some("list" | "get" | "runs")
    )
}

pub fn run_timeout_ms(arguments: &Value) -> u64 {
    parse_timeout_secs(arguments)
        .saturating_mul(1000)
        .saturating_add(RUN_TIMEOUT_BUFFER_MS)
}

pub fn parse_upsert_automation(arguments: &Value) -> Result<Automation, String> {
    let value = arguments
        .get("automation")
        .cloned()
        .ok_or_else(|| "automation object is required".to_string())?;
    let mut automation: Automation =
        serde_json::from_value(value).map_err(|err| format!("invalid automation graph: {err}"))?;
    automation.schema_version = SCHEMA_VERSION;
    Ok(automation)
}

pub fn parse_run_input(value: Option<&Value>) -> Option<NodeOutput> {
    let value = value?;
    if value.is_null() {
        return None;
    }
    if let Some(text) = value.as_str() {
        let text = text.trim();
        if text.is_empty() {
            return None;
        }
        return Some(NodeOutput::from_text(text));
    }
    if let Some(obj) = value.as_object() {
        let text = obj
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let json = obj.get("json").cloned().unwrap_or(Value::Null);
        if text.trim().is_empty() && json.is_null() {
            return None;
        }
        let text = if text.trim().is_empty() {
            json.to_string()
        } else {
            text
        };
        let json = if json.is_null() {
            json!({ "text": text })
        } else {
            json
        };
        return Some(NodeOutput::with_json(text, json));
    }
    None
}

pub fn parse_timeout_secs(arguments: &Value) -> u64 {
    arguments
        .get("timeout_seconds")
        .and_then(|v| {
            v.as_u64()
                .or_else(|| v.as_i64().and_then(|n| u64::try_from(n).ok()))
        })
        .unwrap_or(RUN_DEFAULT_TIMEOUT_SECS)
        .clamp(5, RUN_MAX_TIMEOUT_SECS)
}

pub fn required_id(arguments: &Value) -> Result<String, String> {
    let id = arguments
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "id is required".to_string())?;
    storage::validate_id(id)?;
    Ok(id.to_string())
}

pub fn clip_run(run: &AutomationRun) -> Value {
    json!({
        "id": run.id,
        "automationId": run.automation_id,
        "origin": run.origin,
        "status": run.status,
        "startedAt": run.started_at,
        "finishedAt": run.finished_at,
        "error": run.error,
        "nodes": run.nodes.iter().map(|node| json!({
            "nodeId": node.node_id,
            "nodeType": node.node_type,
            "status": node.status,
            "output": node.output.as_deref().map(|text| clip(text, 2000)),
            "error": node.error,
            "handoff": node.handoff.as_ref().map(|handoff| json!({
                "requestId": handoff.request_id,
                "phase": handoff.status.as_ref().map(|status| &status.phase),
                "detail": handoff.status.as_ref().and_then(|status| status.detail.as_deref()).map(|text| clip(text, 2000)),
            })),
        })).collect::<Vec<_>>(),
    })
}

pub fn last_output(run: &AutomationRun) -> Option<String> {
    run.nodes.iter().rev().find_map(|node| node.output.clone())
}

pub fn run_tool_result(name: &str, run: &AutomationRun) -> ToolCallOutcome {
    let output = last_output(run).map(|text| clip(&text, TOOL_OUTPUT_MAX_BYTES));
    let body = json!({
        "status": run.status,
        "runId": run.id,
        "automationId": run.automation_id,
        "name": name,
        "origin": run.origin,
        "error": run.error,
        "output": output,
        "nodes": run.nodes.iter().map(|node| json!({
            "nodeId": node.node_id,
            "nodeType": node.node_type,
            "status": node.status,
            "output": node.output.as_deref().map(|text| clip(text, 400)),
            "error": node.error,
        })).collect::<Vec<_>>(),
    });
    let structured = json!({
        "type": "automation_run",
        "automationId": run.automation_id,
        "runId": run.id,
        "name": name,
        "status": run.status,
        "nodes": body["nodes"],
    });
    let is_error = run.status == "error";
    ToolCallOutcome {
        content: stringify(&body),
        is_error,
        raw: body,
        structured_content: Some(structured),
    }
}

pub fn validation_error(
    issues: &[ValidationIssue],
    automation: Option<&Automation>,
) -> ToolCallOutcome {
    let schema_hint = super::types::upsert_schema_hint();
    let body = json!({
        "ok": false,
        "issues": issues,
        "automation": automation,
        "allowedNodeTypes": super::types::ALLOWED_NODE_TYPES,
        "schemaHint": schema_hint,
        "message": "Fix every error issue and submit the COMPLETE graph with automation action=upsert. Do not probe types with dry_run. Warnings can be ignored.",
    });
    error_json(
        "validation",
        json!({
            "type": "automation_validation",
            "issues": issues,
        }),
        &stringify(&body),
    )
}

pub fn ok_json(value: Value) -> Result<ToolCallOutcome, String> {
    Ok(ToolCallOutcome {
        content: stringify(&value),
        is_error: false,
        raw: value.clone(),
        structured_content: Some(value),
    })
}

pub fn error_json(kind: &str, structured: Value, content: &str) -> ToolCallOutcome {
    let _ = kind;
    ToolCallOutcome {
        content: content.to_string(),
        is_error: true,
        raw: structured.clone(),
        structured_content: Some(structured),
    }
}

pub fn stringify(value: &Value) -> String {
    clip(
        &serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string()),
        TOOL_OUTPUT_MAX_BYTES,
    )
}

pub fn clip(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_string();
    }
    let ellipsis = "…";
    let budget = max.saturating_sub(ellipsis.len());
    let mut end = budget;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{ellipsis}", &text[..end])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::automation::types::{Automation, FlowNode, Vec2, Viewport, SCHEMA_VERSION};
    use crate::automation::validate::{has_errors, prepare_for_upsert, validate};

    #[test]
    fn parse_run_input_accepts_text_or_object() {
        assert!(parse_run_input(None).is_none());
        let text = parse_run_input(Some(&json!("  hi  "))).unwrap();
        assert_eq!(text.text, "hi");
        let obj = parse_run_input(Some(&json!({ "text": "q", "json": { "n": 1 } }))).unwrap();
        assert_eq!(obj.text, "q");
        assert_eq!(obj.json["n"], 1);
    }

    #[test]
    fn run_timeout_clamps_and_adds_buffer() {
        assert_eq!(
            run_timeout_ms(&json!({})),
            RUN_DEFAULT_TIMEOUT_SECS * 1000 + RUN_TIMEOUT_BUFFER_MS
        );
        assert_eq!(
            run_timeout_ms(&json!({ "timeout_seconds": 1 })),
            5 * 1000 + RUN_TIMEOUT_BUFFER_MS
        );
        assert_eq!(
            run_timeout_ms(&json!({ "timeout_seconds": 99_999 })),
            RUN_MAX_TIMEOUT_SECS * 1000 + RUN_TIMEOUT_BUFFER_MS
        );
    }

    #[test]
    fn upsert_parse_then_validate_rejects_bad_graphs() {
        let mut automation: Automation = serde_json::from_value(json!({
            "schemaVersion": SCHEMA_VERSION,
            "id": "",
            "name": "demo",
            "enabled": false,
            "nodes": [{ "id": "t", "type": "action.notify", "data": { "notify": { "body": "x" } } }],
            "edges": [],
            "createdAt": "",
            "updatedAt": "",
        }))
        .unwrap();
        prepare_for_upsert(&mut automation);
        assert!(has_errors(&validate(&automation)));
    }

    #[test]
    fn upsert_parse_accepts_omitted_positions() {
        let automation: Automation = serde_json::from_value(json!({
            "schemaVersion": SCHEMA_VERSION,
            "id": "",
            "name": "demo",
            "nodes": [
                { "id": "t", "type": "trigger.manual" },
                { "id": "n", "type": "action.notify", "data": { "notify": { "body": "{{output}}" } } }
            ],
            "edges": [{ "id": "e", "source": "t", "target": "n" }],
            "createdAt": "",
            "updatedAt": "",
        }))
        .unwrap();
        assert_eq!(automation.nodes[0].position.x, 0.0);
        let mut automation = automation;
        prepare_for_upsert(&mut automation);
        assert!(!has_errors(&validate(&automation)));
        assert!(automation.nodes[1].position.x > 0.0);
    }

    #[test]
    fn published_upsert_example_validates() {
        let mut automation: Automation =
            serde_json::from_str(crate::automation::types::UPSERT_MINIMAL_EXAMPLE).unwrap();
        prepare_for_upsert(&mut automation);
        assert!(
            !has_errors(&validate(&automation)),
            "{:?}",
            validate(&automation)
        );
    }

    #[test]
    fn validation_error_returns_schema_hint() {
        let issues = validate(&Automation {
            schema_version: SCHEMA_VERSION,
            id: String::new(),
            name: "x".into(),
            enabled: false,
            nodes: vec![FlowNode {
                id: "n".into(),
                node_type: "action.teleport".into(),
                position: Vec2 { x: 0.0, y: 0.0 },
                data: serde_json::json!({}),
            }],
            edges: vec![],
            viewport: Viewport::default(),
            created_at: String::new(),
            updated_at: String::new(),
        });
        let result = validation_error(&issues, None);
        assert!(result.is_error);
        assert!(result.content.contains("schemaHint"), "{}", result.content);
        assert!(
            result.content.contains("trigger.schedule"),
            "{}",
            result.content
        );
        assert!(
            result.content.contains("allowedNodeTypes"),
            "{}",
            result.content
        );
    }

    #[test]
    fn last_output_prefers_the_final_success_node() {
        let run = AutomationRun {
            id: "r".into(),
            automation_id: "a".into(),
            origin: "agent".into(),
            status: "success".into(),
            started_at: "t0".into(),
            finished_at: Some("t1".into()),
            error: None,
            nodes: vec![
                crate::automation::types::AutomationRunNode {
                    node_id: "t".into(),
                    input: None,
                    result: None,
                    node_type: "trigger.manual".into(),
                    status: "success".into(),
                    output: Some("agent".into()),
                    handoff: None,
                    error: None,
                },
                crate::automation::types::AutomationRunNode {
                    node_id: "n".into(),
                    input: None,
                    result: None,
                    node_type: "action.notify".into(),
                    status: "success".into(),
                    output: Some("done".into()),
                    handoff: None,
                    error: None,
                },
            ],
        };
        assert_eq!(last_output(&run).as_deref(), Some("done"));
        let result = run_tool_result("demo", &run);
        assert!(!result.is_error);
        assert_eq!(
            result.structured_content.as_ref().unwrap()["type"],
            "automation_run"
        );
    }

    #[test]
    fn missing_positions_deserialize_on_flow_node() {
        let node: FlowNode = serde_json::from_value(json!({
            "id": "t",
            "type": "trigger.manual"
        }))
        .unwrap();
        assert_eq!(node.position, Vec2 { x: 0.0, y: 0.0 });
        let _ = Viewport::default();
    }
}
