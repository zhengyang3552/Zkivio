//! Thin host command adapter over `kivio_external_agents::installer`.

pub use kivio_external_agents::installer::*;

use crate::host::{AppHandle, Emitter, State};
use crate::state::AppState;

pub async fn chat_external_cli_install_info(
    state: State<'_, AppState>,
    agent_id: String,
) -> Result<InstallInfo, String> {
    kivio_external_agents::installer::install_info(&state.http(), agent_id).await
}

pub async fn chat_external_cli_install(
    app: AppHandle,
    state: State<'_, AppState>,
    agent_id: String,
    plan_id: String,
) -> Result<InstallOutcome, String> {
    let ran = std::sync::atomic::AtomicBool::new(false);
    let result = kivio_external_agents::installer::install_with_events(
        &state.http(),
        state.external_live_sessions(),
        agent_id.clone(),
        plan_id,
        &|event| {
            if matches!(event.progress, InstallProgress::Running) {
                ran.store(true, std::sync::atomic::Ordering::Release);
            }
            let _ = app.emit("external-cli-install", event);
        },
    )
    .await;
    // 只要实际进入过执行阶段（成功、失败或中途取消），就精准重探该 CLI 并推送最新状态；
    // 仅在排队阶段取消不会触碰磁盘，跳过重探。
    if ran.load(std::sync::atomic::Ordering::Acquire) {
        let _ = super::commands::refresh_single_availability(&app, &state, &agent_id).await;
    }
    result
}
