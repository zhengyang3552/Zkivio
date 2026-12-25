use super::*;

pub(super) fn has_non_empty_value(value: Option<&str>) -> bool {
    value.is_some_and(|value| !value.trim().is_empty())
}

fn legacy_folder_is_project(app: &dyn ChatDataRoot, folder: Option<&str>) -> Result<bool, String> {
    let Some(folder) = folder.map(str::trim).filter(|folder| !folder.is_empty()) else {
        return Ok(false);
    };
    Ok(find_project_by_name(app, folder)?.is_some())
}

pub(super) fn conversation_has_project_binding(
    app: &dyn ChatDataRoot,
    conversation: &Conversation,
) -> Result<bool, String> {
    if has_non_empty_value(conversation.project_id.as_deref()) {
        return Ok(true);
    }
    legacy_folder_is_project(app, conversation.folder.as_deref())
}

pub(super) fn conversation_list_item_has_project_binding(
    app: &dyn ChatDataRoot,
    item: &ConversationListItem,
) -> Result<bool, String> {
    if has_non_empty_value(item.project_id.as_deref()) {
        return Ok(true);
    }
    legacy_folder_is_project(app, item.folder.as_deref())
}

fn strip_prefix_platform<'a>(path: &'a Path, prefix: &Path) -> Option<PathBuf> {
    let norm_path = crate::util::strip_windows_verbatim_prefix(path.to_path_buf());
    let norm_prefix = crate::util::strip_windows_verbatim_prefix(prefix.to_path_buf());
    #[cfg(windows)]
    {
        let mut path_components = norm_path.components();
        for prefix_component in norm_prefix.components() {
            let candidate = path_components.next()?;
            if !candidate
                .as_os_str()
                .to_string_lossy()
                .eq_ignore_ascii_case(&prefix_component.as_os_str().to_string_lossy())
            {
                return None;
            }
        }
        Some(path_components.as_path().to_path_buf())
    }
    #[cfg(not(windows))]
    {
        norm_path
            .strip_prefix(&norm_prefix)
            .ok()
            .map(Path::to_path_buf)
    }
}

pub fn rewrite_conversation_artifact_paths(
    conversation: &mut Conversation,
    mappings: &[(PathBuf, PathBuf)],
) -> Result<bool, String> {
    map_conversation_resource_paths(conversation, |raw| {
        for (source, target) in mappings {
            if let Some(relative) = strip_prefix_platform(Path::new(raw), source) {
                return Some(
                    crate::util::strip_windows_verbatim_prefix(target.join(relative))
                        .to_string_lossy()
                        .into_owned(),
                );
            }
        }
        None
    })
}

pub(super) fn map_conversation_resource_paths(
    conversation: &mut Conversation,
    mut transform: impl FnMut(&str) -> Option<String>,
) -> Result<bool, String> {
    fn model_paths(
        message: &mut kivio_agent_sdk::model::types::ModelMessage,
        transform: &mut impl FnMut(&mut String),
    ) {
        for part in &mut message.content {
            match part {
                kivio_agent_sdk::model::types::MessagePart::Image {
                    path: Some(path), ..
                }
                | kivio_agent_sdk::model::types::MessagePart::GeminiNativePart {
                    path: Some(path),
                    ..
                }
                | kivio_agent_sdk::model::types::MessagePart::Video {
                    path: Some(path), ..
                }
                | kivio_agent_sdk::model::types::MessagePart::ImageUrl { url: path, .. } => {
                    transform(path)
                }
                kivio_agent_sdk::model::types::MessagePart::ToolResult { artifacts, .. } => {
                    for artifact in artifacts {
                        if let Some(path) = &mut artifact.path {
                            transform(path);
                        }
                    }
                }
                _ => {}
            }
        }
    }
    fn wire_paths(value: &mut serde_json::Value, transform: &mut impl FnMut(&mut String)) {
        match value {
            serde_json::Value::Array(values) => {
                values.iter_mut().for_each(|v| wire_paths(v, transform))
            }
            serde_json::Value::Object(values) => {
                for (key, value) in values {
                    if matches!(key.as_str(), "path" | "file_path" | "url") {
                        if let Some(raw) = value.as_str() {
                            let mut path = raw.to_owned();
                            transform(&mut path);
                            *value = serde_json::Value::String(path);
                        }
                    } else {
                        wire_paths(value, transform);
                    }
                }
            }
            _ => {}
        }
    }
    let mut changed = false;
    let mut rewrite = |raw: &mut String| {
        if let Some(next) = transform(raw) {
            if *raw != next {
                *raw = next;
                changed = true;
            }
        }
    };
    if let Some(state) = &mut conversation.builtin_history {
        crate::session_history::map_runtime_messages(state, |runtime| {
            if let Some(model) = runtime.model_message_mut() {
                model_paths(model, &mut rewrite);
            }
        })?;
    }
    let archived = conversation.builtin_history.iter_mut().flat_map(|state| {
        state
            .archived_branches
            .iter_mut()
            .flat_map(|branch| &mut branch.messages)
    });
    for message in conversation.messages.iter_mut().chain(archived) {
        for attachment in &mut message.attachments {
            rewrite(&mut attachment.path);
        }
        for artifact in message.artifacts.iter_mut().chain(
            message
                .tool_calls
                .iter_mut()
                .flat_map(|call| &mut call.artifacts),
        ) {
            if let Some(path) = &mut artifact.path {
                rewrite(path);
            }
        }
        for model in &mut message.model_messages {
            model_paths(model, &mut rewrite);
        }
        for wire in &mut message.api_messages {
            wire_paths(wire, &mut rewrite);
        }
    }
    let archived_contexts = conversation.builtin_history.iter_mut().flat_map(|state| {
        state
            .archived_branches
            .iter_mut()
            .map(|branch| &mut branch.context_state)
    });
    for context in std::iter::once(&mut conversation.context_state).chain(archived_contexts) {
        if let Some(replay) = context.summary.as_mut().and_then(|s| s.replay.as_mut()) {
            for message in &mut replay.messages {
                wire_paths(message, &mut rewrite);
            }
        }
    }
    Ok(changed)
}

pub async fn migrate_ordinary_conversation_workspaces_with_repo<
    H: crate::repository::ConversationHost,
>(
    repo: &crate::repository::ConversationRepository,
    host: &H,
    old_root: &str,
    new_root: &str,
) -> Result<(), String> {
    if old_root.trim() == new_root.trim() {
        return Ok(());
    }

    struct WorkspaceMigration {
        conversation_index: usize,
        old_dir: PathBuf,
        legacy_dir: PathBuf,
        new_dir: PathBuf,
    }

    repo.bulk_mutate_loaded(host, |conversations| {
        let core_host = crate::host::host();
        let mut migrations = Vec::new();
        for (conversation_index, conversation) in conversations.iter().enumerate() {
            if conversation_has_project_binding(host, conversation)? {
                continue;
            }
            migrations.push(WorkspaceMigration {
                conversation_index,
                old_dir: core_host.conversation_workspace_directory(old_root, &conversation.id)?,
                legacy_dir: core_host.legacy_outputs_dir(&conversation.id)?,
                new_dir: core_host.conversation_workspace_directory(new_root, &conversation.id)?,
            });
        }

        for migration in &migrations {
            if migration.old_dir.exists() {
                kivio_host_core::storage::preflight_directory_merge(
                    &migration.old_dir,
                    &migration.new_dir,
                )?;
            }
            if migration.legacy_dir.exists() {
                kivio_host_core::storage::preflight_directory_merge(
                    &migration.legacy_dir,
                    &migration.new_dir,
                )?;
                if migration.old_dir.exists() {
                    kivio_host_core::storage::preflight_directory_merge(
                        &migration.legacy_dir,
                        &migration.old_dir,
                    )?;
                }
            }
        }

        let mut changed = Vec::new();
        for migration in migrations {
            let mut mappings = Vec::new();
            if migration.old_dir.exists() {
                kivio_host_core::storage::merge_directory_without_overwrite(
                    &migration.old_dir,
                    &migration.new_dir,
                )?;
                mappings.push((migration.old_dir, migration.new_dir.clone()));
            }
            if migration.legacy_dir.exists() {
                kivio_host_core::storage::merge_directory_without_overwrite(
                    &migration.legacy_dir,
                    &migration.new_dir,
                )?;
                mappings.push((migration.legacy_dir, migration.new_dir.clone()));
            }
            let conversation = &mut conversations[migration.conversation_index];
            if !mappings.is_empty() && rewrite_conversation_artifact_paths(conversation, &mappings)?
            {
                changed.push(conversation.id.clone());
            }
        }
        Ok(changed)
    })
    .await
    .map(|_| ())
    .map_err(crate::repository::repository_error)
}

pub fn resolve_conversation_working_directory(
    app: &dyn ChatDataRoot,
    conversation: &Conversation,
    ordinary_working_root: &str,
) -> Result<PathBuf, String> {
    if let Some(worktree) = conversation.worktree.as_ref() {
        return Ok(PathBuf::from(&worktree.path));
    }
    if let Some(bot_id) = conversation
        .bot_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
    {
        if let Ok(Some(home)) = app.resolve_bot_home(bot_id) {
            return Ok(home);
        }
    }
    if let Some(project) = resolve_conversation_project(app, conversation)? {
        let root = project
            .root_path
            .as_deref()
            .map(str::trim)
            .filter(|path| !path.is_empty())
            .ok_or_else(|| {
                format!(
                    "Project {} has no working directory configured",
                    project.name
                )
            })?;
        return Ok(PathBuf::from(root));
    }
    if let Some(cwd) = conversation
        .external_cwd
        .as_deref()
        .map(str::trim)
        .filter(|path| !path.is_empty())
    {
        return Ok(PathBuf::from(cwd));
    }
    crate::host::host()
        .ordinary_workspace_directory(ordinary_working_root, &conversation.id)
        .map(crate::util::strip_windows_verbatim_prefix)
}

pub fn resolve_conversation_project(
    app: &dyn ChatDataRoot,
    conversation: &Conversation,
) -> Result<Option<ChatProject>, String> {
    if let Some(project_id) = conversation
        .project_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
    {
        return find_project_by_id(app, project_id).map(Some);
    }
    if let Some(folder) = conversation
        .folder
        .as_deref()
        .map(str::trim)
        .filter(|folder| !folder.is_empty())
    {
        return find_project_by_name(app, folder);
    }
    Ok(None)
}
