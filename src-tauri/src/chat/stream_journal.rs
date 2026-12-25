//! Thin runtime-generic `AppHandle<R>` adapter over `kivio_chat_core::stream_journal`.

pub use kivio_chat_core::stream_journal::{CompactionCheckpoint, StreamJournal};

use crate::host::{AppHandle, Manager, Runtime};

pub(super) fn new_for_app<R: Runtime>(
    app: &AppHandle<R>,
    conversation: &super::Conversation,
    snapshot: super::protocol::ChatRunSnapshot,
    on_failure: impl FnOnce(String) + Send + 'static,
) -> Result<StreamJournal, String> {
    let root = app
        .path()
        .app_data_dir()
        .map_err(|error| error.to_string())?;
    StreamJournal::new(&root, conversation, snapshot, on_failure)
}

pub(crate) fn clear<R: Runtime>(app: &AppHandle<R>, conversation_id: &str, message_id: &str) {
    if let Ok(root) = app.path().app_data_dir() {
        kivio_chat_core::stream_journal::clear(&root, conversation_id, message_id);
    }
}
