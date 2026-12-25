use std::fs;
use std::path::{Path, PathBuf};

use crate::bots::peer::{automation_handoff_origin, automation_handoff_status};
use crate::bots::store::BotStore;

use super::storage::{automations_dir_in, validate_id};
use super::types::{AutomationHandoff, AutomationRun, AutomationRunSummary};

const MAX_RUNS_PER_AUTOMATION: usize = 50;

pub fn delete_all_in(app_data_dir: &Path, automation_id: &str) -> Result<(), String> {
    validate_id(automation_id)?;
    let dir = automations_dir_in(app_data_dir)?
        .join("runs")
        .join(automation_id);
    if dir.exists() {
        fs::remove_dir_all(&dir).map_err(|err| format!("delete run history failed: {err}"))?;
    }
    Ok(())
}

fn runs_dir(app_data_dir: &Path, automation_id: &str) -> Result<PathBuf, String> {
    validate_id(automation_id)?;
    let dir = automations_dir_in(app_data_dir)?
        .join("runs")
        .join(automation_id);
    fs::create_dir_all(&dir).map_err(|err| format!("create runs dir failed: {err}"))?;
    Ok(dir)
}

fn run_path(app_data_dir: &Path, automation_id: &str, run_id: &str) -> Result<PathBuf, String> {
    validate_id(run_id)?;
    Ok(runs_dir(app_data_dir, automation_id)?.join(format!("{run_id}.json")))
}

pub fn write_run_to(app_data_dir: &Path, run: &AutomationRun) -> Result<(), String> {
    write_run_in(&runs_dir(app_data_dir, &run.automation_id)?, run)
}

pub fn write_run_in(dir: &Path, run: &AutomationRun) -> Result<(), String> {
    validate_id(&run.id)?;
    let path = dir.join(format!("{}.json", run.id));
    let new_run = !path.exists();
    let json = serde_json::to_string_pretty(run).map_err(|err| err.to_string())?;
    kivio_host_core::storage::atomic_write_file(&path, json.as_bytes(), "automation run")
        .map_err(|err| format!("commit run failed: {err}"))?;
    if new_run {
        prune(dir)?;
    }
    Ok(())
}

fn prune(dir: &Path) -> Result<(), String> {
    for summary in list_runs_in_dir(dir)?
        .into_iter()
        .skip(MAX_RUNS_PER_AUTOMATION)
    {
        validate_id(&summary.id)?;
        let path = dir.join(format!("{}.json", summary.id));
        let _ = fs::remove_file(path);
    }
    Ok(())
}

pub fn list_in(
    app_data_dir: &Path,
    automation_id: &str,
) -> Result<Vec<AutomationRunSummary>, String> {
    let dir = runs_dir(app_data_dir, automation_id)?;
    list_runs_in_dir(&dir)
}

pub fn latest_summary_in(app_data_dir: &Path, automation_id: &str) -> Option<AutomationRunSummary> {
    if validate_id(automation_id).is_err() {
        return None;
    }
    let dir = automations_dir_in(app_data_dir)
        .ok()?
        .join("runs")
        .join(automation_id);
    if !dir.is_dir() {
        return None;
    }
    list_runs_in_dir(&dir).ok()?.into_iter().next()
}

pub fn list_runs_in_dir(dir: &Path) -> Result<Vec<AutomationRunSummary>, String> {
    let mut items = Vec::new();
    let entries = fs::read_dir(dir).map_err(|err| format!("list runs failed: {err}"))?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
            continue;
        }
        match read_run_file(&path) {
            Ok(run) => items.push(AutomationRunSummary {
                id: run.id,
                origin: run.origin,
                status: run.status,
                started_at: run.started_at,
                finished_at: run.finished_at,
                error: run.error,
            }),
            Err(err) => eprintln!("skip automation run {}: {err}", path.display()),
        }
    }
    items.sort_by_cached_key(|run| {
        let parse = |s: &str| chrono::DateTime::parse_from_rfc3339(s).ok();
        std::cmp::Reverse((
            parse(&run.started_at),
            run.status == "running",
            run.finished_at.as_deref().and_then(parse),
            run.started_at.clone(),
            run.id.clone(),
        ))
    });
    Ok(items)
}

pub fn get_in(
    app_data_dir: &Path,
    automation_id: &str,
    run_id: &str,
) -> Result<AutomationRun, String> {
    read_run_file(&run_path(app_data_dir, automation_id, run_id)?)
}

pub fn handoff_from_output(
    status: &str,
    node_type: &str,
    output: &serde_json::Value,
) -> Option<AutomationHandoff> {
    if status == "success"
        && node_type == "action.bot"
        && output["receiptKind"] == "work_request"
        && output["purpose"] == "handoff"
    {
        Some(AutomationHandoff {
            request_id: output["messageId"].as_str()?.to_owned(),
            status: None,
        })
    } else {
        None
    }
}

pub fn get_details_in(
    app_data_dir: &Path,
    bots_store: Option<&BotStore>,
    automation_id: &str,
    run_id: &str,
) -> Result<AutomationRun, String> {
    let mut run = get_in(app_data_dir, automation_id, run_id)?;
    attach_handoffs(bots_store, &mut run)?;
    Ok(run)
}

pub fn attach_handoffs(store: Option<&BotStore>, run: &mut AutomationRun) -> Result<(), String> {
    let origin = automation_handoff_origin(&run.automation_id, &run.id);
    for node in &mut run.nodes {
        if node.status == "skipped" {
            node.handoff = None;
            continue;
        }
        if node.handoff.is_none() {
            node.handoff = node.result.as_ref().and_then(|result| {
                handoff_from_output(&node.status, &node.node_type, &result.json)
            });
        }
        if let (Some(store), Some(handoff)) = (store, &mut node.handoff) {
            handoff.status = automation_handoff_status(store, &origin, &handoff.request_id)?;
        }
    }
    Ok(())
}

pub fn read_run_file(path: &Path) -> Result<AutomationRun, String> {
    let raw = fs::read_to_string(path).map_err(|err| format!("read run failed: {err}"))?;
    serde_json::from_str(&raw).map_err(|err| format!("parse run failed: {err}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn skipped_bot_does_not_claim_an_upstream_handoff_in_new_or_legacy_runs() {
        use super::super::{runner::success_node_record, types::NodeOutput};
        let output = NodeOutput {
            text: "handoff submitted".into(),
            json: serde_json::json!({"receiptKind":"work_request","purpose":"handoff","messageId":"upstream"}),
            sources: Default::default(),
        };
        let mut sender =
            success_node_record("sender", "action.bot", false, &output, &mut output.clone());
        let skipped =
            success_node_record("disabled", "action.bot", true, &output, &mut output.clone());
        assert!(skipped.handoff.is_none());
        let mut legacy_skipped = skipped.clone();
        legacy_skipped.handoff = sender.handoff.take();
        assert!(legacy_skipped.handoff.is_some());
        let mut run = AutomationRun {
            id: "run".into(),
            automation_id: "auto".into(),
            origin: "manual".into(),
            status: "success".into(),
            started_at: String::new(),
            finished_at: None,
            error: None,
            nodes: vec![sender, skipped, legacy_skipped],
        };
        attach_handoffs(None, &mut run).unwrap();
        assert_eq!(
            run.nodes[0].handoff.as_ref().unwrap().request_id,
            "upstream"
        );
        assert!(run.nodes[1..].iter().all(|node| node.handoff.is_none()));
    }

    #[test]
    fn rapid_restart_is_visible_with_legacy_and_tied_timestamps() {
        let dir = tempfile::tempdir().unwrap();
        let mut run = AutomationRun {
            id: "z-cancelled".into(),
            automation_id: "auto".into(),
            origin: "manual".into(),
            status: "cancelled".into(),
            started_at: "2026-01-01T00:00:00Z".into(),
            finished_at: Some("2026-01-01T00:00:00Z".into()),
            error: None,
            nodes: vec![],
        };
        write_run_in(dir.path(), &run).unwrap();
        run.id = "a-next".into();
        run.status = "running".into();
        run.finished_at = None;
        for start in [
            "2026-01-01T00:00:00Z",
            "2026-01-01T00:00:00.000Z",
            "2026-01-01T00:00:00.001Z",
        ] {
            run.started_at = start.into();
            write_run_in(dir.path(), &run).unwrap();
            assert_eq!(list_runs_in_dir(dir.path()).unwrap()[0].id, run.id);
        }
        run.status = "success".into();
        run.finished_at = Some("2026-01-01T00:00:00.002Z".into());
        write_run_in(dir.path(), &run).unwrap();
        assert_eq!(list_runs_in_dir(dir.path()).unwrap()[0].id, run.id);
        run.started_at = "2026-01-01T00:00:00.000Z".into();
        write_run_in(dir.path(), &run).unwrap();
        assert_eq!(list_runs_in_dir(dir.path()).unwrap()[0].id, run.id);
    }

    #[test]
    fn checkpoints_do_not_prune_and_new_runs_keep_the_retention_limit() {
        let dir = tempfile::tempdir().unwrap();
        let mut records = Vec::new();
        for i in 0..=MAX_RUNS_PER_AUTOMATION {
            let run = AutomationRun {
                id: uuid::Uuid::new_v4().to_string(),
                automation_id: uuid::Uuid::new_v4().to_string(),
                origin: "manual".into(),
                status: "success".into(),
                started_at: format!("{i:04}"),
                finished_at: None,
                error: None,
                nodes: vec![],
            };
            fs::write(
                dir.path().join(format!("{}.json", run.id)),
                serde_json::to_vec(&run).unwrap(),
            )
            .unwrap();
            records.push(run);
        }
        let current = records.last().unwrap();
        write_run_in(dir.path(), current).unwrap();
        assert_eq!(
            list_runs_in_dir(dir.path()).unwrap().len(),
            MAX_RUNS_PER_AUTOMATION + 1,
            "a node checkpoint must not scan and prune unrelated run history"
        );
        let mut next = current.clone();
        next.id = uuid::Uuid::new_v4().to_string();
        next.started_at = "9999".into();
        write_run_in(dir.path(), &next).unwrap();
        let retained = list_runs_in_dir(dir.path()).unwrap();
        assert_eq!(retained.len(), MAX_RUNS_PER_AUTOMATION);
        assert_eq!(retained[0].id, next.id);
        assert!(!dir.path().join(format!("{}.json", records[0].id)).exists());
        assert_eq!(
            read_run_file(&dir.path().join(format!("{}.json", current.id)))
                .unwrap()
                .id,
            current.id
        );
    }
}
