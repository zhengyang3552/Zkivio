//! A chat merge publishes new snapshots only. A shared conversation keeps its
//! local timeline, and any incoming history it does not contain gets its own ID.

use super::{error, fs, Path};
use crate::chat::{
    storage::{conversation_file_ids_in_dir, conversation_path_in_dir, validate_conversation_id},
    types::{ChatMessage, Conversation, ExternalHistoryMethod, ExternalHistoryTransition},
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::HashMap;

pub(super) const MODE: &str = "kivio-chat-merge";

pub(super) fn includes(path: &Path) -> bool {
    let Ok(path) = path.strip_prefix("conversations") else {
        return false;
    };
    let Some(first) = path
        .components()
        .next()
        .and_then(|part| part.as_os_str().to_str())
    else {
        return false;
    };
    if path.components().count() == 1 {
        if let Some(id) = first.strip_suffix(".json") {
            return validate_conversation_id(id).is_ok();
        }
    }
    first
        .strip_suffix("_attachments")
        .is_some_and(|id| validate_conversation_id(id).is_ok())
}

fn directory_exists(path: &Path) -> Result<bool, String> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => Ok(true),
        Ok(_) => Err(format!("聊天目标必须是本机目录：{}", path.display())),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(error(err)),
    }
}

fn read_chat(path: &Path, id: &str) -> Result<Conversation, String> {
    if !fs::symlink_metadata(path).map_err(error)?.is_file() {
        return Err(format!("无效的聊天文件：{id}"));
    }
    let chat = crate::chat::storage::read_conversation_file(path, id)?;
    if chat.id != id {
        return Err(format!("聊天 ID 与文件名不一致：{id}"));
    }
    Ok(chat)
}

type MessageKey = [u8; 32];

#[derive(serde::Serialize)]
struct History {
    messages: Vec<MessageKey>,
    archived: Vec<Vec<MessageKey>>,
}

impl History {
    fn read(chat: &Conversation) -> Result<Self, String> {
        let archived = chat
            .builtin_history
            .iter()
            .flat_map(|history| &history.archived_branches)
            .map(|branch| message_keys(&branch.messages))
            .collect::<Result<_, _>>()?;
        Ok(Self {
            messages: message_keys(&chat.messages)?,
            archived,
        })
    }

    fn includes(&self, incoming: &Self) -> bool {
        self.messages.starts_with(&incoming.messages)
            && incoming
                .archived
                .iter()
                .all(|branch| self.archived.contains(branch))
    }
}

fn normalize_history_paths(value: &mut Value) {
    match value {
        Value::Array(items) => {
            for item in items {
                normalize_history_paths(item);
            }
        }
        Value::Object(items) => {
            for (key, item) in items {
                if matches!(key.as_str(), "path" | "file_path") {
                    if let Some(raw) = item.as_str() {
                        if raw.contains('\\') {
                            *item = Value::String(raw.replace('\\', "/"));
                        }
                    }
                } else {
                    normalize_history_paths(item);
                }
            }
        }
        _ => {}
    }
}

/// Use the display history, so a storage migration or a different model
/// transcript encoding does not make an otherwise identical chat new again.
fn message_keys(messages: &[ChatMessage]) -> Result<Vec<MessageKey>, String> {
    messages
        .iter()
        .map(|message| {
            let mut visible = serde_json::to_value(&(
                &message.id,
                &message.role,
                &message.content,
                &message.reasoning,
                &message.attachments,
                &message.artifacts,
                &message.tool_calls,
                &message.segments,
                &message.group_id,
                &message.stream_outcome,
            ))
            .map_err(error)?;
            normalize_history_paths(&mut visible);
            let encoded = serde_json::to_vec(&visible).map_err(error)?;
            Ok(Sha256::digest(encoded).into())
        })
        .collect()
}

fn copy_id(id: &str, history: &History) -> Result<String, String> {
    let mut hash = Sha256::new();
    hash.update(id.as_bytes());
    hash.update([0]);
    hash.update(serde_json::to_vec(history).map_err(error)?);
    Ok(format!("conv_import_{:x}", hash.finalize()))
}

fn rewrite_paths(value: &mut Value, from: &str, to: &str) {
    match value {
        Value::String(text) if from != to && text.contains(from) => {
            *text = text.replace(from, to);
        }
        Value::Array(items) => {
            for item in items {
                rewrite_paths(item, from, to);
            }
        }
        Value::Object(items) => {
            for item in items.values_mut() {
                rewrite_paths(item, from, to);
            }
        }
        _ => {}
    }
}

fn portable_file_url(dir: &str) -> Option<String> {
    let path = dir.replace('\\', "/");
    let mut url = url::Url::parse("file:///").ok()?;
    url.set_path(&format!("{}/", path.trim_end_matches('/')));
    Some(url.into())
}

fn rewrite_directory(value: &mut Value, from: &str, to: &Path) {
    let to_str = to.to_string_lossy();
    if let (Some(source), Some(target)) = (portable_file_url(from), portable_file_url(&to_str)) {
        rewrite_paths(value, &source, &target);
    }
    let target_sep = std::path::MAIN_SEPARATOR;
    let target_dir = format!(
        "{}{target_sep}",
        to_str
            .trim_end_matches(['/', '\\'])
            .replace(['/', '\\'], &target_sep.to_string())
    );
    for separator in ['/', '\\'] {
        let source_dir = format!(
            "{}{separator}",
            from.trim_end_matches(['/', '\\'])
                .replace(['/', '\\'], &separator.to_string())
        );
        rewrite_paths(value, &source_dir, &target_dir);
    }
}

fn attachment_name(id: &str) -> String {
    format!("{id}_attachments")
}

fn target_is_reserved(root: &Path, id: &str) -> Result<bool, String> {
    let dir = root.join("conversations");
    if directory_exists(&dir.join(attachment_name(id)))? {
        return Ok(true);
    }
    for prefix in ["", "live-", "imported-"] {
        if root
            .join("external-agent-sessions")
            .join(format!("{prefix}{id}.json"))
            .try_exists()
            .map_err(error)?
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn has_file_entry(path: &Path) -> Result<bool, String> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(error(err)),
    }
}

pub(super) fn select(
    root: &Path,
    source_root: &str,
    incoming: &Path,
    selected: &Path,
) -> Result<usize, String> {
    let live = root.join("conversations");
    let local_ids: HashMap<_, _> = if directory_exists(&live)? {
        conversation_file_ids_in_dir(&live)?
            .into_iter()
            .map(|id| (id.to_ascii_lowercase(), id))
            .collect()
    } else {
        HashMap::new()
    };
    let mut staged_ids = std::collections::HashSet::<String>::new();
    fs::create_dir(selected).map_err(error)?;
    let mut count = 0;
    for id in conversation_file_ids_in_dir(incoming)? {
        let path = incoming.join(format!("{id}.json"));
        let mut chat = read_chat(&path, &id)?;
        let old_attachment_name = attachment_name(&id);
        let old_dir = live.join(&old_attachment_name);
        let source_dir = format!(
            "{}/conversations/{old_attachment_name}",
            source_root.trim_end_matches(['/', '\\']),
        );
        // Normalize embedded attachment paths from the backup's source_root to the
        // local live dir BEFORE reading history, so re-importing the same cross-machine
        // archive matches the already-imported conversation instead of false-diverging.
        if !source_root.trim().is_empty() {
            let mut normalized = serde_json::to_value(&chat).map_err(error)?;
            rewrite_directory(&mut normalized, &source_dir, &old_dir);
            chat = serde_json::from_value(normalized).map_err(error)?;
        }
        let history = History::read(&chat)?;
        let id_lower = id.to_ascii_lowercase();
        let local = local_ids.get(&id_lower);
        if let Some(local) = local {
            let path = conversation_path_in_dir(&live, local)?;
            let local = read_chat(&path, local)?;
            if History::read(&local)?.includes(&history) {
                continue;
            }
        }

        let is_copy =
            local.is_some() || staged_ids.contains(&id_lower) || target_is_reserved(root, &id)?;
        let next = if is_copy {
            copy_id(&id, &history)?
        } else {
            id.clone()
        };
        let next_lower = next.to_ascii_lowercase();
        if local_ids.contains_key(&next_lower) || staged_ids.contains(&next_lower) {
            continue;
        }
        if is_copy && target_is_reserved(root, &next)? {
            return Err(format!("备份导入目标已被占用：{next}"));
        }

        chat.id.clone_from(&next);
        chat.revision = 0;
        chat.pinned = false;
        chat.archived = false;
        chat.folder = None;
        chat.project_id = None;
        chat.set_id = None;
        chat.bot_id = None;
        chat.forked_from = None;
        chat.apply_assistant(None);
        chat.knowledge_base_ids.clear();
        chat.force_knowledge_search = false;
        chat.additional_directories.clear();
        chat.worktree = None;
        chat.external_cwd = None;
        chat.agent_runtime.external_sandbox = None;
        chat.agent_runtime.external_agent_preset = None;
        chat.goal_state = None;
        chat.agent_plan_state = Default::default();
        chat.external_history = chat
            .agent_runtime
            .is_external()
            .then(|| ExternalHistoryTransition::new(&chat, ExternalHistoryMethod::Replay));
        if is_copy {
            const SUFFIX: &str = "（备份副本）";
            chat.title = format!(
                "{}{SUFFIX}",
                crate::chat::agent::execute::truncate_chars(
                    &chat.title,
                    40 - SUFFIX.chars().count()
                )
            );
        }

        let new_attachment_name = attachment_name(&next);
        let new_dir = live.join(&new_attachment_name);
        crate::chat::storage::rewrite_conversation_artifact_paths(
            &mut chat,
            &[(old_dir.clone(), new_dir.clone())],
        )?;
        let mut value = serde_json::to_value(chat).map_err(error)?;
        rewrite_directory(&mut value, &old_dir.to_string_lossy(), &new_dir);
        rewrite_directory(&mut value, &source_dir, &new_dir);

        let file = fs::File::create(selected.join(format!("{next}.json"))).map_err(error)?;
        serde_json::to_writer(&file, &value).map_err(error)?;
        file.sync_all().map_err(error)?;
        let attachments = incoming.join(old_attachment_name);
        if directory_exists(&attachments)? {
            fs::rename(attachments, selected.join(new_attachment_name)).map_err(error)?;
        }
        staged_ids.insert(next_lower);
        count += 1;
    }
    Ok(count)
}

/// Called before the conversation index and other services open. Publish the
/// body after its attachments, so an interrupted import resumes on next start.
pub(super) fn install(root: &Path, stage: &Path) -> Result<(), String> {
    let incoming = stage.join("data/conversations");
    let live = root.join("conversations");
    if !directory_exists(&live)? {
        fs::create_dir_all(&live).map_err(error)?;
    }
    let ids = conversation_file_ids_in_dir(&incoming)?;
    // Pre-validate every staged conversation target before moving any file so a
    // late collision cannot leave a partially published merge on disk.
    for id in &ids {
        let target = live.join(format!("{id}.json"));
        if has_file_entry(&target)? || has_file_entry(&live.join(format!("{id}.sqlite3")))? {
            return Err(format!("备份导入目标已被占用：{id}"));
        }
        let attachments = incoming.join(attachment_name(id));
        if directory_exists(&attachments)? && directory_exists(&live.join(attachment_name(id)))? {
            return Err(format!("备份导入目标的附件目录已被占用：{id}"));
        }
    }
    for id in ids {
        let source = incoming.join(format!("{id}.json"));
        let target = live.join(format!("{id}.json"));
        let attachments = incoming.join(attachment_name(&id));
        if directory_exists(&attachments)? {
            fs::rename(attachments, live.join(attachment_name(&id))).map_err(error)?;
        }
        fs::rename(source, target).map_err(error)?;
    }
    let cleanup = tempfile::tempdir_in(root.parent().ok_or("无效数据目录")?).map_err(error)?;
    fs::rename(stage, cleanup.path().join("completed")).map_err(error)?;
    Ok(())
}
