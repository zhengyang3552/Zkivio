use crate::host::{AppHandle, Manager};

use super::history;
use super::mutations;
use super::runner;
use super::storage;
use super::types::{
    Automation, AutomationMeta, AutomationRun, AutomationRunStarted, AutomationRunSummary,
    RunOrigin,
};

#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn automation_list(app: AppHandle) -> Result<Vec<AutomationMeta>, String> {
    crate::host::async_runtime::spawn_blocking(move || storage::list(&app))
        .await
        .map_err(|error| format!("automation_list failed: {error}"))?
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn automation_get(app: AppHandle, id: String) -> Result<Automation, String> {
    crate::host::async_runtime::spawn_blocking(move || storage::get(&app, &id))
        .await
        .map_err(|error| format!("automation_get failed: {error}"))?
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn chat_workflow_runs(
    app: AppHandle,
    conversation_id: String,
) -> Result<serde_json::Value, String> {
    let revision = crate::chat::repository::repository(&app)
        .revision(&app, &conversation_id)
        .await
        .map_err(|error| error.to_string())?;
    if revision.is_none() {
        return Err("Conversation no longer exists".into());
    }
    crate::host::async_runtime::spawn_blocking(move || {
        super::workflow::dispatch(&app, &conversation_id, serde_json::json!({"action":"list"}))
    })
    .await
    .map_err(|error| format!("Could not list conversation workflows: {error}"))?
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub fn automation_save(app: AppHandle, automation: Automation) -> Result<Automation, String> {
    mutations::save(&app, automation)
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub fn automation_delete(app: AppHandle, id: String) -> Result<(), String> {
    mutations::delete(&app, &id)
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub fn automation_set_enabled(
    app: AppHandle,
    id: String,
    enabled: bool,
) -> Result<Automation, String> {
    mutations::set_enabled(&app, &id, enabled)
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub fn automation_run(
    app: AppHandle,
    id: String,
    until_node_id: Option<String>,
) -> Result<AutomationRunStarted, String> {
    runner::enqueue(app, id, RunOrigin::Manual, until_node_id, None)
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub fn automation_test_node(
    app: AppHandle,
    id: String,
    node_id: String,
    input: super::types::NodeOutput,
) -> Result<AutomationRunStarted, String> {
    runner::test_node(app, id, node_id, input)
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub fn automation_validate(automation: Automation) -> Vec<super::types::ValidationIssue> {
    super::validate::validate(&automation)
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub fn automation_cancel(app: AppHandle, id: String) -> Result<(), String> {
    runner::cancel(&app, &id)
}

pub(crate) fn automation_cancel_run(
    app: AppHandle,
    id: String,
    expected_run_id: String,
) -> Result<(), String> {
    runner::cancel_matching(&app, &id, Some(&expected_run_id))
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn automation_active_run(
    app: AppHandle,
    id: String,
) -> Result<Option<AutomationRun>, String> {
    crate::host::async_runtime::spawn_blocking(move || {
        let run_id = app
            .state::<crate::state::AppState>()
            .automation_runs
            .active_run(&id);
        run_id
            .map(|run_id| history::get(&app, &id, &run_id))
            .transpose()
    })
    .await
    .map_err(|error| format!("automation_active_run failed: {error}"))?
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub fn automation_export(app: AppHandle, id: String, path: String) -> Result<(), String> {
    storage::export_to_file(&app, &id, &path)
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub fn automation_import(app: AppHandle, path: String) -> Result<Automation, String> {
    // 导入产物必然 enabled=false，无需刷新热键。
    storage::import_from_file(&app, &path)
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn automation_runs_list(
    app: AppHandle,
    id: String,
) -> Result<Vec<AutomationRunSummary>, String> {
    crate::host::async_runtime::spawn_blocking(move || history::list(&app, &id))
        .await
        .map_err(|error| format!("automation_runs_list failed: {error}"))?
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn automation_run_get(
    app: AppHandle,
    id: String,
    run_id: String,
) -> Result<AutomationRun, String> {
    crate::host::async_runtime::spawn_blocking(move || history::get_details(&app, &id, &run_id))
        .await
        .map_err(|error| format!("automation_run_get failed: {error}"))?
}
