//! Token usage ledger, cost estimation, and CLI usage scanners.
//! Core implementation lives in `kivio-providers`; this module keeps thin `AppState` /
//! `AppHandle` / `#[tauri::command]` adapters.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::host::{AppHandle, Manager};
use crate::state::AppState;

pub use kivio_providers::usage::{
    chat_usage_source_for_label, error_kind_from_message, estimate_model_cost,
    failure_status_from_message, model_usage_from_anthropic_value, model_usage_from_openai_value,
    native, operation_from_label, pricing, reasoning_effort_for_request, store, today_usage,
    BotRoutineRun, BotUsageBucket, BotUsageReport, TodayUsage, TurnUsageSummary, UsageGroupStats,
    UsageLedger, UsageRecord, UsageRecordInput, UsageStatsQuery, UsageStatsResponse, UsageSummary,
    UsageTrendPoint, UsageTrendSource,
};

pub fn usage_dir(app: &AppHandle) -> Result<PathBuf, String> {
    let app_data = app
        .path()
        .app_data_dir()
        .map_err(|e| format!("app_data_dir unavailable: {e}"))?;
    kivio_providers::usage::usage_dir_from_app_data(&app_data)
}

pub(crate) fn summarize_conversation_turn(
    state: &AppState,
    conversation_id: &str,
    message_id: Option<&str>,
    since_ts: i64,
) -> Option<TurnUsageSummary> {
    kivio_providers::usage::summarize_conversation_turn(
        &state.usage_dir,
        conversation_id,
        message_id,
        since_ts,
    )
}

pub fn record_model_call(state: &AppState, input: UsageRecordInput<'_>) {
    kivio_providers::usage::record_model_call(&state.usage_dir, &state.usage_ledger, input);
}

pub(crate) fn summarize_bot_usage(
    dir: &Path,
    bot_id: String,
    days: u32,
    since: i64,
    conversation_ids: &HashSet<String>,
    runs: &[kivio_work::scheduled_tasks::types::TaskRun],
) -> Result<BotUsageReport, String> {
    use kivio_work::scheduled_tasks::types::{RunStatus, TaskSkipKind};

    let projected: Vec<BotRoutineRun> = runs
        .iter()
        .map(|run| {
            let is_silent = matches!(
                run.skip_kind,
                Some(TaskSkipKind::Precheck | TaskSkipKind::Filter | TaskSkipKind::NoChange)
            ) || (run.status == RunStatus::Succeeded && {
                let output = run.output_snapshot.as_deref().unwrap_or_default().trim();
                kivio_work::bots::connector::should_suppress_outbound_reply(output)
            });
            BotRoutineRun {
                conversation_id: run.conversation_id.clone(),
                assistant_message_id: run.assistant_message_id.clone(),
                started_at: run.started_at,
                finished_at: run.finished_at,
                listed_at: run.listed_at(),
                occurrence_count: run.occurrence_count,
                has_usage_or_failure: run.usage.is_some()
                    || matches!(run.status, RunStatus::Failed | RunStatus::Interrupted),
                is_failed: run.status == RunStatus::Failed,
                is_silent,
            }
        })
        .collect();
    kivio_providers::usage::summarize_bot_usage(
        dir,
        bot_id,
        days,
        since,
        conversation_ids,
        &projected,
    )
}

pub(crate) fn start_price_refresh(app: AppHandle) {
    let state = app.state::<AppState>();
    let dir = state.usage_dir.clone();
    let app_for_read = app.clone();
    kivio_providers::usage::start_price_refresh(dir, &state.usage_ledger, move || {
        app_for_read
            .state::<AppState>()
            .settings_read()
            .providers
            .clone()
    });
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn usage_get_stats(
    app: AppHandle,
    query: Option<UsageStatsQuery>,
) -> Result<UsageStatsResponse, String> {
    crate::host::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        state
            .usage_ledger
            .stats(&state.usage_dir, query.unwrap_or_default())
    })
    .await
    .map_err(|error| format!("usage_get_stats failed: {error}"))?
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn usage_sync_cli(
    app: AppHandle,
    force_prices: Option<bool>,
) -> Result<native::ScanReport, String> {
    let dir = app.state::<AppState>().usage_dir.clone();
    let dir_for_finish = dir.clone();
    kivio_providers::usage::sync_cli_usage(
        dir,
        force_prices.unwrap_or(false),
        move |report, account, prices| {
            let state = app.state::<AppState>();
            let providers = state.settings_read().providers.clone();
            kivio_providers::usage::finish_sync_cli_usage(
                &dir_for_finish,
                &state.usage_ledger,
                &providers,
                report,
                account,
                prices,
            )
        },
    )
    .await
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn usage_clear(app: AppHandle) -> Result<(), String> {
    crate::host::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        state.usage_ledger.clear(&state.usage_dir)
    })
    .await
    .map_err(|error| format!("usage_clear failed: {error}"))?
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Regression test: desktop `setup` runs synchronously on the OS main thread without
    /// entering a Tokio runtime. `start_price_refresh` and `ToolsHost::spawn_task` must
    /// route through `crate::host::async_runtime::spawn` rather than bare `tokio::spawn`.
    #[test]
    fn host_spawn_tasks_work_from_non_tokio_os_thread() {
        let handle = std::thread::spawn(|| {
            assert!(
                tokio::runtime::Handle::try_current().is_err(),
                "test thread must not be inside a Tokio runtime"
            );
            crate::host_wiring::install_all_hosts();

            let dir = tempfile::tempdir().expect("tempdir");
            let ledger = UsageLedger::default();
            kivio_providers::usage::start_price_refresh(
                dir.path().to_path_buf(),
                &ledger,
                Vec::new,
            );

            let (tx, rx) = std::sync::mpsc::channel();
            kivio_providers::host::host().spawn_task(Box::pin(async move {
                let _ = tx.send("providers-ok");
            }));
            assert_eq!(
                rx.recv_timeout(std::time::Duration::from_secs(2))
                    .expect("ProvidersHost::spawn_task ran on host async runtime"),
                "providers-ok"
            );

            let (tx2, rx2) = std::sync::mpsc::channel();
            kivio_tools::host::host().spawn_task(Box::pin(async move {
                let _ = tx2.send("tools-ok");
            }));
            assert_eq!(
                rx2.recv_timeout(std::time::Duration::from_secs(2))
                    .expect("ToolsHost::spawn_task ran on host async runtime"),
                "tools-ok"
            );
        });
        handle
            .join()
            .expect("sync startup thread must not panic with missing Tokio reactor");
    }
}
