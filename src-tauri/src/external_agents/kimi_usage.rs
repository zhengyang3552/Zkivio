//! Thin host wrapper over `kivio_external_agents::kimi_usage` resolving the bound native session ID.

pub use kivio_external_agents::kimi_usage::*;

use std::collections::HashMap;
use std::path::PathBuf;

pub(super) async fn completed_turn(
    app: crate::host::AppHandle,
    conversation_id: String,
    cwd: PathBuf,
    offsets: HashMap<PathBuf, u64>,
    usage_since_ms: Option<i64>,
) -> Result<Option<super::types::UnifiedAgentEvent>, String> {
    let native_session_id = super::session::bound_native_session_id(&app, &conversation_id);
    kivio_external_agents::kimi_usage::completed_turn_for_session(
        native_session_id,
        cwd,
        offsets,
        usage_since_ms,
    )
    .await
}
