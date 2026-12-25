//! Thin host workspace-resolution & cache adapter over `kivio_external_agents::slash`.

pub use kivio_external_agents::slash::*;

use std::path::{Path, PathBuf};

use crate::external_agents::types::ExternalCliSlashCommand;
use crate::external_agents::workspace::resolve_detection_cwd;
use crate::host::{AppHandle, State};
use crate::state::AppState;

pub(super) fn picker_cwd(
    app: &AppHandle,
    conversation_id: Option<&str>,
    project_id: Option<&str>,
) -> Result<PathBuf, String> {
    if let Some(id) = conversation_id {
        let conversation = crate::chat::history_projection::get_metadata(app, id)?;
        let cwd = super::workspace::resolve_loaded_cwd(app, &conversation)?;
        if cwd.is_dir() {
            return Ok(cwd);
        }
        // An untouched conversation may not have a directory yet. Don't create
        // it just to open a picker; use the default probe workspace until it does.
        return resolve_detection_cwd(app, Some(id));
    }
    if let Some(id) = project_id {
        return super::workspace::project_cli_root_by_id(app, id);
    }
    resolve_detection_cwd(app, None)
}

pub(super) async fn list_external_cli_slash_commands(
    state: &State<'_, AppState>,
    agent_id: &str,
    conversation_id: Option<&str>,
    cwd: &Path,
) -> Result<(bool, Vec<ExternalCliSlashCommand>, Option<String>), String> {
    kivio_external_agents::slash::list_external_cli_slash_commands_with(
        state.external_discovery(),
        state.external_live_sessions(),
        agent_id,
        conversation_id,
        cwd,
    )
    .await
}
