//! Thin host adapter over `kivio_external_agents::dsh_plugins` for opening DSH settings files.

pub use kivio_external_agents::dsh_plugins::*;

use crate::host::AppHandle;

pub fn chat_dsh_open_settings_file(app: AppHandle) -> Result<(), String> {
    kivio_external_agents::dsh_plugins::chat_dsh_open_settings_file_with(|path| {
        app.open_local_path(path)
    })
}
