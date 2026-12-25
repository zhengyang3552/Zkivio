use std::fs;
use std::path::{Path, PathBuf};

use chrono::{SecondsFormat, Utc};
use uuid::Uuid;

use super::types::{is_allowed_node_type, Automation, AutomationMeta, SCHEMA_VERSION};

pub fn automations_dir_in(app_data_dir: &Path) -> Result<PathBuf, String> {
    let dir = app_data_dir.join("automations");
    fs::create_dir_all(&dir).map_err(|err| format!("create automations dir failed: {err}"))?;
    Ok(dir)
}

pub fn validate_id(id: &str) -> Result<(), String> {
    if id.is_empty()
        || id == "."
        || id == ".."
        || id.contains('/')
        || id.contains('\\')
        || id.contains("..")
        || id.contains(':')
        || id.chars().any(|c| c.is_control())
    {
        return Err("invalid automation id".to_string());
    }
    Ok(())
}

fn now_iso() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true)
}

fn file_path(app_data_dir: &Path, id: &str) -> Result<PathBuf, String> {
    validate_id(id)?;
    Ok(automations_dir_in(app_data_dir)?.join(format!("{id}.json")))
}

fn read_one(path: &Path) -> Result<Automation, String> {
    let raw = fs::read_to_string(path).map_err(|err| format!("read automation failed: {err}"))?;
    let automation: Automation =
        serde_json::from_str(&raw).map_err(|err| format!("parse automation failed: {err}"))?;
    if automation.schema_version != SCHEMA_VERSION {
        return Err(format!(
            "unsupported automation schemaVersion {}",
            automation.schema_version
        ));
    }
    Ok(automation)
}

pub fn validate_graph(automation: &Automation) -> Result<(), String> {
    for node in &automation.nodes {
        validate_id(&node.id)?;
        if !is_allowed_node_type(&node.node_type) {
            return Err(format!("unknown node type: {}", node.node_type));
        }
    }
    for edge in &automation.edges {
        validate_id(&edge.id)?;
        validate_id(&edge.source)?;
        validate_id(&edge.target)?;
    }
    if automation.enabled {
        super::validate::ensure_runnable(automation)?;
    }
    Ok(())
}

fn write_atomic(path: &Path, automation: &Automation) -> Result<(), String> {
    let json = serde_json::to_string_pretty(automation).map_err(|err| err.to_string())?;
    kivio_host_core::storage::write_private_bytes(path, json.as_bytes(), "automation")
        .map_err(|err| format!("commit automation failed: {err}"))
}

/// 单次目录遍历读全量图。调度器用它避免「list 拿 meta、再逐条 get」的双倍读盘。
pub fn list_full_in(app_data_dir: &Path) -> Result<Vec<Automation>, String> {
    let dir = automations_dir_in(app_data_dir)?;
    let mut automations = Vec::new();
    let entries = fs::read_dir(&dir).map_err(|err| format!("list automations failed: {err}"))?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
            continue;
        }
        match read_one(&path) {
            Ok(automation) => automations.push(automation),
            Err(err) => {
                eprintln!("skip automation {}: {err}", path.display());
            }
        }
    }
    Ok(automations)
}

pub fn list_in(app_data_dir: &Path) -> Result<Vec<AutomationMeta>, String> {
    let mut metas: Vec<AutomationMeta> = list_full_in(app_data_dir)?
        .into_iter()
        .map(|automation| {
            let mut meta = automation.meta();
            if let Some(latest) = super::history::latest_summary_in(app_data_dir, &automation.id) {
                meta.last_run_status = Some(latest.status);
                meta.last_run_at = Some(latest.started_at);
            }
            meta
        })
        .collect();
    metas.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    Ok(metas)
}

pub fn get_in(app_data_dir: &Path, id: &str) -> Result<Automation, String> {
    read_one(&file_path(app_data_dir, id)?)
}

pub fn save_in(
    app_data_dir: &Path,
    mut automation: Automation,
    on_changed: impl FnOnce(&str, &str, Option<String>),
) -> Result<Automation, String> {
    if automation.id.trim().is_empty() {
        automation.id = Uuid::new_v4().to_string();
    }
    validate_id(&automation.id)?;
    automation.schema_version = SCHEMA_VERSION;
    if automation.created_at.trim().is_empty() {
        automation.created_at = now_iso();
    }
    automation.updated_at = now_iso();
    validate_graph(&automation)?;
    write_atomic(&file_path(app_data_dir, &automation.id)?, &automation)?;
    on_changed("saved", &automation.id, Some(automation.updated_at.clone()));
    super::schedule::poke();
    Ok(automation)
}

pub fn delete_in(
    app_data_dir: &Path,
    id: &str,
    on_changed: impl FnOnce(&str, &str, Option<String>),
) -> Result<(), String> {
    let path = file_path(app_data_dir, id)?;
    if path.exists() {
        fs::remove_file(&path).map_err(|err| format!("delete automation failed: {err}"))?;
    }
    let _ = super::history::delete_all_in(app_data_dir, id);
    super::schedule::forget_in(app_data_dir, id);
    on_changed("deleted", id, None);
    super::schedule::poke();
    Ok(())
}

pub fn set_enabled_in(
    app_data_dir: &Path,
    id: &str,
    enabled: bool,
    on_changed: impl FnOnce(&str, &str, Option<String>),
) -> Result<Automation, String> {
    let mut automation = get_in(app_data_dir, id)?;
    automation.enabled = enabled;
    save_in(app_data_dir, automation, on_changed)
}

pub fn export_to_file_in(app_data_dir: &Path, id: &str, dest: &str) -> Result<(), String> {
    let automation = get_in(app_data_dir, id)?;
    let json = serde_json::to_string_pretty(&automation).map_err(|err| err.to_string())?;
    fs::write(dest, json).map_err(|err| format!("write export failed: {err}"))?;
    Ok(())
}

pub fn import_from_file_in(
    app_data_dir: &Path,
    src: &str,
    on_changed: impl FnOnce(&str, &str, Option<String>),
) -> Result<Automation, String> {
    let raw = fs::read_to_string(src).map_err(|err| format!("read import failed: {err}"))?;
    let mut automation: Automation =
        serde_json::from_str(&raw).map_err(|err| format!("parse import failed: {err}"))?;
    if automation.schema_version != SCHEMA_VERSION {
        return Err(format!(
            "unsupported automation schemaVersion {}",
            automation.schema_version
        ));
    }
    automation.id = Uuid::new_v4().to_string();
    automation.enabled = false;
    automation.created_at = String::new();
    save_in(app_data_dir, automation, on_changed)
}

#[cfg(test)]
mod tests {
    use super::{validate_graph, validate_id};

    #[test]
    fn incomplete_drafts_can_be_saved_but_cannot_be_enabled() {
        let mut automation: super::Automation = serde_json::from_value(serde_json::json!({
            "id": "draft", "name": "Draft", "nodes": [
                {"id": "t", "type": "trigger.manual", "data": {}},
                {"id": "http", "type": "action.http", "data": {"http": {"url": ""}}}
            ], "edges": [{"id": "e", "source": "t", "target": "http"}]
        }))
        .unwrap();
        assert!(validate_graph(&automation).is_ok());
        automation.enabled = true;
        assert!(validate_graph(&automation).is_err());
        automation.nodes[1].data =
            serde_json::json!({"http": {"url": "https://example.com", "method": "GET"}});
        assert!(validate_graph(&automation).is_ok());
    }

    #[test]
    fn rejects_path_ids() {
        assert!(validate_id("ok").is_ok());
        assert!(validate_id("../x").is_err());
        assert!(validate_id("a/b").is_err());
        assert!(validate_id("").is_err());
    }
}
