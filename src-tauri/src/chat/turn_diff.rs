//! Thin Tauri command & repository adapter over `kivio_chat_core::turn_diff`.

pub use kivio_chat_core::turn_diff::{
    capture_turn_diff, is_valid_turn_diff_id, new_turn_diff_id, observe_protocol,
    read_turn_diff_patch_in, spawn_baseline, write_turn_diff_patch_in, TurnDiffBaseline,
    TurnDiffCapture, TurnDiffFile, TurnDiffSummary, TurnMutationScope,
};

use crate::host::AppHandle;

pub(crate) async fn finish_turn_diff(
    app: &AppHandle,
    conversation_id: &str,
    baseline_task: Option<crate::host::async_runtime::JoinHandle<Option<TurnDiffBaseline>>>,
    tool_calls: &[crate::chat::ToolCallRecord],
) -> Option<TurnDiffSummary> {
    let capture = capture_turn_diff(conversation_id, baseline_task, tool_calls).await?;
    let mut summary = capture.summary;
    if let Some(patch) = capture.patch.filter(|p| !p.trim().is_empty()) {
        let diff_id = new_turn_diff_id();
        let saved_id = diff_id.clone();
        if crate::chat::repository::repository(app)
            .with_existing_conversation_storage(app, conversation_id, move |app, id| {
                let attachments_dir = crate::chat::storage::conversation_attachments_path(app, id)?;
                write_turn_diff_patch_in(&attachments_dir, &saved_id, &patch)
            })
            .await
            .is_ok()
        {
            summary.diff_id = Some(diff_id);
        }
    }
    Some(summary)
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub(crate) async fn chat_get_turn_diff(
    app: AppHandle,
    conversation_id: String,
    diff_id: String,
) -> Result<String, String> {
    if !is_valid_turn_diff_id(&diff_id) {
        return Err("无效的差异附件标识".to_string());
    }
    crate::chat::repository::repository(&app)
        .with_existing_conversation_storage(&app, &conversation_id, move |app, id| {
            let attachments_dir = crate::chat::storage::conversation_attachments_path(app, id)?;
            read_turn_diff_patch_in(&attachments_dir, &diff_id)
        })
        .await
}
