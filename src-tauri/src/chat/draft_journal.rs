//! Thin repository & `AppHandle` adapter over `kivio_chat_core::draft_journal`.

pub use kivio_chat_core::draft_journal::{
    append_draft_at_path, append_session_draft, cleanup_recovered_journals, interrupted_snapshot,
    latest_drafts_for, latest_drafts_per_message, merge_pending, remove_committed_draft,
    scan_pending_journals, stop_fence_path, stop_fences_user_turn, RecoveryFailures,
};

use std::path::{Path, PathBuf};

use crate::host::{AppHandle, Manager};

pub(crate) async fn clear_draft(app: &AppHandle, conversation_id: &str, message_id: &str) {
    let message_id = message_id.to_owned();
    let result = super::repository::repository(app)
        .with_existing_conversation_storage(app, conversation_id, move |app, id| {
            remove_committed_draft(&super::storage::draft_journal_path(app, id)?, &message_id)
        })
        .await;
    if let Err(error) = result {
        eprintln!("clean committed draft for {conversation_id}: {error}");
    }
}

pub(crate) fn ensure_run_can_start(app: &AppHandle, conversation_id: &str) -> Result<(), String> {
    if let Some(failures) = app.try_state::<RecoveryFailures>() {
        failures.check_can_start(conversation_id)?;
    }
    Ok(())
}

pub(crate) async fn recover_orphan_drafts(app: &AppHandle) -> Result<RecoveryFailures, String> {
    let journals = scan_pending_journals(app)?;
    let mut failures = RecoveryFailures::default();
    for (conversation_id, (draft, streams)) in journals {
        if let Err(error) = recover_one(app, &conversation_id, draft.as_deref(), &streams).await {
            eprintln!("recover drafts for {conversation_id}: {error}");
            failures.0.insert(conversation_id, error);
        }
    }
    Ok(failures)
}

async fn recover_one(
    app: &AppHandle,
    conversation_id: &str,
    draft: Option<&Path>,
    streams: &[PathBuf],
) -> Result<(), String> {
    let conversation_file = super::storage::conversation_file_path(app, conversation_id)?;
    if conversation_file
        .try_exists()
        .map_err(|error| error.to_string())?
    {
        let result = crate::chat::repository::repository(app)
            .mutate_if(app, conversation_id, None, |conversation| {
                merge_pending(conversation, draft, streams)
            })
            .await;
        if let Err(error) = result {
            crate::chat::repository::recover_committed(app, error).await?;
        }
    }
    cleanup_recovered_journals(draft, streams);
    Ok(())
}
