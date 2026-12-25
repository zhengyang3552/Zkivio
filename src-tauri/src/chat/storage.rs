//! Thin `ChatDataRoot` implementation & re-exports for `kivio_chat_core::storage`.

use std::path::PathBuf;

use crate::chat::repository::CONVERSATIONS_CHANGED_EVENT;
use crate::host::{AppHandle, Emitter, Manager};
pub use kivio_chat_core::storage::*;

impl ChatDataRoot for AppHandle {
    fn chat_data_root(&self) -> Result<PathBuf, String> {
        self.path()
            .app_data_dir()
            .map_err(|e| format!("app_data_dir unavailable: {e}"))
    }

    fn notify_shell_project_upserted(&self, project: &crate::chat::ChatProject) {
        crate::remote_web::record_shell_project_upserted(self, project);
        let _ = self.emit(CONVERSATIONS_CHANGED_EVENT, ());
    }

    fn notify_shell_project_deleted(&self, project_id: &str) {
        crate::remote_web::record_shell_project_deleted(self, project_id);
        let _ = self.emit(CONVERSATIONS_CHANGED_EVENT, ());
    }

    fn notify_shell_projects_upserted(&self, projects: &[crate::chat::ChatProject]) {
        crate::remote_web::record_shell_projects_upserted(self, projects);
        let _ = self.emit(CONVERSATIONS_CHANGED_EVENT, ());
    }

    fn notify_shell_set_upserted(&self, set: &crate::chat::ChatSet) {
        crate::remote_web::record_shell_set_upserted(self, set);
        let _ = self.emit(CONVERSATIONS_CHANGED_EVENT, ());
    }

    fn notify_shell_set_deleted(&self, set_id: &str) {
        crate::remote_web::record_shell_set_deleted(self, set_id);
        let _ = self.emit(CONVERSATIONS_CHANGED_EVENT, ());
    }

    fn notify_shell_sets_upserted(&self, sets: &[crate::chat::ChatSet]) {
        crate::remote_web::record_shell_sets_upserted(self, sets);
        let _ = self.emit(CONVERSATIONS_CHANGED_EVENT, ());
    }

    fn notify_shell_conversation_pins_changed(&self, changed: &[(String, bool)]) {
        crate::remote_web::record_shell_conversation_pins_changed(self, changed);
        if !changed.is_empty() {
            let _ = self.emit(CONVERSATIONS_CHANGED_EVENT, ());
        }
    }

    fn resolve_bot_home(&self, bot_id: &str) -> Result<Option<PathBuf>, String> {
        match crate::bots::resolve_bot_home(self, bot_id) {
            Ok(path) => Ok(Some(path)),
            Err(_) => Ok(None),
        }
    }

    fn configured_working_directory(&self) -> String {
        self.try_state::<crate::state::AppState>()
            .map(|state| {
                state
                    .settings_read()
                    .chat_tools
                    .native_tools
                    .working_directory
                    .clone()
            })
            .unwrap_or_default()
    }
}

#[allow(clippy::too_many_arguments)]
pub async fn update_project(
    app: &AppHandle,
    project_id: &str,
    name: Option<String>,
    description: Option<String>,
    description_set: bool,
    color: Option<String>,
    color_set: bool,
    root_path: Option<String>,
    root_path_set: bool,
) -> Result<crate::chat::ChatProject, String> {
    let repo = crate::chat::repository::repository(app);
    kivio_chat_core::storage::update_project_with_repo(
        &repo,
        app,
        project_id,
        name,
        description,
        description_set,
        color,
        color_set,
        root_path,
        root_path_set,
    )
    .await
}

pub async fn delete_project(app: &AppHandle, project_id: &str) -> Result<(), String> {
    let repo = crate::chat::repository::repository(app);
    kivio_chat_core::storage::delete_project_with_repo(&repo, app, project_id).await
}

pub async fn delete_set(app: &AppHandle, set_id: &str) -> Result<(), String> {
    let repo = crate::chat::repository::repository(app);
    kivio_chat_core::storage::delete_set_with_repo(&repo, app, set_id).await
}

pub async fn migrate_ordinary_conversation_workspaces(
    app: &AppHandle,
    old_root: &str,
    new_root: &str,
) -> Result<(), String> {
    let repo = crate::chat::repository::repository(app);
    kivio_chat_core::storage::migrate_ordinary_conversation_workspaces_with_repo(
        &repo, app, old_root, new_root,
    )
    .await
}
