use super::index::conversation_file_ids_in_dir;
use super::migration::{
    conversation_has_project_binding, conversation_list_item_has_project_binding,
};
use super::*;
use std::io::Seek;

pub fn read_conversation_file(path: &Path, id: &str) -> Result<Conversation, String> {
    let content =
        conversation_content(path).map_err(|e| format!("读取对话文件失败（{id}）：{e}"))?;
    serde_json::from_str(&content).map_err(|e| format!("对话文件已损坏，无法加载（{id}）：{e}"))
}

pub(super) fn conversation_content(path: &Path) -> Result<String, String> {
    if conversation_db::is_primary(path) {
        conversation_db::read_body(path).map_err(|e| e.to_string())
    } else {
        fs::read_to_string(path).map_err(|e| e.to_string())
    }
}

pub use crate::types::RestartGoal;

// Modern files start with id, revision and goal_state. Old files can put megabytes
// of native history first. Sidebar reads leave these to background startup recovery.
const HEADER_BYTES: u64 = 8192;

pub(super) fn index_revision(path: &Path) -> Result<u64, String> {
    if conversation_db::is_primary(path) {
        return conversation_db::revision(path);
    }
    let file = fs::File::open(path).map_err(|e| e.to_string())?;
    read_conversation_field(file.take(HEADER_BYTES), "revision").map(|rev| rev.unwrap_or(0))
}

/// Stop as soon as goal_state is decoded. New files put it before messages;
/// legacy files are streamed through IgnoredAny without allocating the history.
/// This is candidate discovery, not full-file validation: candidates are loaded
/// normally again under the repository lock before any change is persisted.
pub(super) fn read_restart_goal(reader: impl Read) -> Result<Option<RestartGoal>, String> {
    read_conversation_field::<Option<RestartGoal>>(reader, "goal_state").map(Option::flatten)
}

pub fn conversation_stop_goal(path: &Path) -> Result<Option<RestartGoal>, String> {
    if conversation_db::is_primary(path) {
        return conversation_db::header_field(path, "$.goal_state");
    }
    let file = fs::File::open(path).map_err(|error| format!("open conversation Goal: {error}"))?;
    read_restart_goal(file)
}

pub fn conversation_uses_external_runtime(path: &Path) -> Result<bool, String> {
    let runtime = if conversation_db::is_primary(path) {
        conversation_db::header_field::<crate::types::AgentRuntimeConfig>(path, "$.agent_runtime")
    } else {
        let file =
            fs::File::open(path).map_err(|error| format!("open conversation runtime: {error}"))?;
        read_conversation_field(file, "agent_runtime")
    };
    runtime.map(|runtime| runtime.is_some_and(|runtime| runtime.is_external()))
}

/// Per-conversation freshness reads the authoritative atomic body, independently of index.json.
pub fn conversation_file_revision(path: &Path) -> Result<Option<u64>, String> {
    let mut file = match fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("open conversation revision: {error}")),
    };
    if conversation_db::is_primary(path) {
        return index_revision(path).map(Some);
    }
    let mut prefix = (&mut file).take(HEADER_BYTES);
    match read_conversation_field(&mut prefix, "revision") {
        Ok(rev) => return Ok(Some(rev.unwrap_or(0))),
        Err(error) if prefix.limit() > 0 => return Err(error),
        Err(_) => {}
    }
    if let Some(revision) = crate::history_projection::stamp(&file)
        .ok()
        .and_then(|source| super::index::verified_legacy_revision(path, &source))
    {
        return Ok(Some(revision));
    }
    file.rewind().map_err(|e| e.to_string())?;
    read_conversation_field(file, "revision")
        .map(|rev| Some(rev.unwrap_or(0)))
        .map_err(|e| format!("read conversation revision: {e}"))
}

fn read_conversation_field<T: serde::de::DeserializeOwned>(
    reader: impl Read,
    name: &str,
) -> Result<Option<T>, String> {
    struct FieldVisitor<'a, T> {
        name: &'a str,
        found: &'a mut Option<T>,
    }
    impl<'de, T: serde::de::DeserializeOwned> serde::de::Visitor<'de> for FieldVisitor<'_, T> {
        type Value = ();

        fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
            formatter.write_str("a conversation object")
        }

        fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
            while let Some(key) = map.next_key::<String>()? {
                if key == self.name {
                    let value = map.next_value()?;
                    // EOF can terminate a JSON number even halfway through its digits.
                    // Require its object delimiter before accepting a bounded prefix.
                    map.next_key::<serde::de::IgnoredAny>()?;
                    *self.found = Some(value);
                    // Returning Ok here would make serde_json expect the closing
                    // brace. This private sentinel intentionally cancels parsing;
                    // only a successfully decoded field enables the fast exit.
                    return Err(serde::de::Error::custom("Conversation header decoded"));
                }
                map.next_value::<serde::de::IgnoredAny>()?;
            }
            Ok(())
        }
    }

    let mut found = None;
    let mut deserializer = serde_json::Deserializer::from_reader(BufReader::new(reader));
    let result = serde::Deserializer::deserialize_map(
        &mut deserializer,
        FieldVisitor {
            name,
            found: &mut found,
        },
    );
    match found {
        Some(value) => Ok(Some(value)),
        None => result.map(|()| None).map_err(|error| error.to_string()),
    }
}

#[derive(Default)]
pub struct RestartScan {
    pub goals: Vec<(String, RestartGoal)>,
    pub verified_rows: Vec<ConversationListItem>,
}

pub fn restart_goal_candidates(app: &dyn ChatDataRoot) -> Result<RestartScan, String> {
    restart_goal_candidates_in_dir(&conversations_dir(app)?)
}

pub(super) fn restart_goal_candidates_in_dir(dir: &Path) -> Result<RestartScan, String> {
    let index = super::index::load_index_in_dir(dir).unwrap_or_default();
    let rows: HashMap<_, _> = index
        .conversations
        .into_iter()
        .map(|row| (row.id.clone(), row))
        .collect();
    let mut scan = RestartScan::default();
    for id in conversation_file_ids_in_dir(dir)? {
        let path = conversation_path_in_dir(dir, &id)?;
        let row = rows.get(&id);
        let goal = match scan_restart_file(&path, row, &mut scan.verified_rows) {
            Ok(goal) => goal,
            Err(error) => {
                eprintln!("skip invalid Goal recovery file {id}: {error}");
                continue;
            }
        };
        if let Some(goal) = goal.filter(|g| {
            matches!(
                g.status,
                crate::types::GoalStatus::Active | crate::types::GoalStatus::Verifying
            )
        }) {
            scan.goals.push((id, goal));
        }
    }
    Ok(scan)
}

fn scan_restart_file(
    path: &Path,
    indexed: Option<&ConversationListItem>,
    verified: &mut Vec<ConversationListItem>,
) -> Result<Option<RestartGoal>, String> {
    if conversation_db::is_primary(path) {
        return conversation_stop_goal(path);
    }
    let mut file = fs::File::open(path).map_err(|e| e.to_string())?;
    let stamp = crate::history_projection::stamp(&file).ok();
    if let Some(cache) = indexed
        .and_then(|r| r.legacy_header.as_ref())
        .filter(|h| Some(&h.source) == stamp.as_ref())
    {
        return Ok(cache.goal.clone());
    }
    let mut prefix = Vec::with_capacity(HEADER_BYTES as usize);
    (&mut file)
        .take(HEADER_BYTES)
        .read_to_end(&mut prefix)
        .map_err(|e| e.to_string())?;
    // An import may replace a previously verified legacy file with a modern file
    // at the same revision. Rebuild that row from its new contents as well.
    if indexed.is_none_or(|row| row.legacy_header.is_none()) {
        if let Ok(goal) = read_restart_goal(prefix.as_slice()) {
            if read_conversation_field::<u64>(prefix.as_slice(), "revision").is_ok() {
                return Ok(goal);
            }
        }
    }
    file.rewind().map_err(|e| e.to_string())?;
    let conversation: Conversation =
        serde_json::from_reader(BufReader::new(file)).map_err(|e| e.to_string())?;
    let goal = conversation.goal_state.as_ref().map(|g| RestartGoal {
        id: g.id.clone(),
        version: g.version,
        status: g.status,
    });
    if let Some(source) = stamp {
        let mut row = ConversationListItem::from(&conversation);
        row.legacy_header = Some(crate::types::LegacyIndexHeader {
            source,
            goal: goal.clone(),
        });
        verified.push(row);
    }
    Ok(goal)
}

/// 加载对话详情
pub fn load_conversation(app: &dyn ChatDataRoot, id: &str) -> Result<Conversation, String> {
    let path = conversation_file_path(app, id)?;
    if !path.exists() {
        return Err(format!("对话不存在：{id}"));
    }

    let mut conversation = read_conversation_file(&path, id)?;
    if let Ok(root) = app.chat_data_root() {
        let _ = crate::host::host().apply_pending_subagent_progress(&root, &mut conversation);
        conversation.runtime_locked =
            crate::host::host().has_import_record(&root, &conversation.id);
    }
    Ok(conversation)
}

pub fn write_conversation_file_at_path(
    path: &Path,
    conversation: Conversation,
) -> Result<Conversation, String> {
    // compact 而非 pretty：长对话数 MB 级,pretty 徒增 ~30-50% 体积与序列化时间,
    // 且每个工具轮都要整本重写。人读导出走 export.rs,不靠这份文件的排版。
    let content =
        serde_json::to_string(&conversation).map_err(|e| format!("serialize conversation: {e}"))?;
    if conversation_db::is_primary(path) {
        #[cfg(any(test, feature = "test-support"))]
        check_test_write(path, "conversation")?;
        conversation_db::write(path, &content).map_err(|e| format!("保存对话失败：{e}"))?;
        return Ok(conversation);
    }
    atomic_write(path, &content, "conversation")?;
    if let Err(error) = crate::history_projection::record_write(path, &content) {
        // The JSON commit stands. The next view checks the fingerprint and repairs its rows.
        eprintln!("could not index conversation {}: {error}", conversation.id);
    }
    Ok(conversation)
}

/// 保存对话详情
/// Low-level conversation store primitive. Conversation business code must write via
/// `ConversationRepository`; this function deliberately does not touch the index.
pub fn write_conversation_file(
    app: &dyn ChatDataRoot,
    mut conversation: Conversation,
) -> Result<Conversation, String> {
    let mut path = conversation_file_path(app, &conversation.id)?;
    if !path.try_exists().map_err(|e| e.to_string())? {
        path.set_extension("sqlite3");
    }
    if let Some(history) = &mut conversation.builtin_history {
        crate::attachments::externalize_builtin_history_media(app, &conversation.id, history)?;
    }
    if conversation.messages.iter().any(|message| {
        crate::attachments::message_has_inline_artifact_to_externalize(message)
            || crate::attachments::message_has_model_message_image_to_externalize(message)
            || crate::attachments::message_has_api_message_image_to_externalize(message)
    }) {
        let conv_id = conversation.id.clone();
        for message in conversation.messages.iter_mut() {
            crate::attachments::externalize_message_artifacts(app, &conv_id, message);
        }
    }

    if let Some(replay) = conversation
        .context_state
        .summary
        .as_mut()
        .and_then(|s| s.replay.as_mut())
    {
        crate::attachments::externalize_compaction_images(
            app,
            &conversation.id,
            &mut replay.messages,
        );
    }
    let root = app.chat_data_root().ok();
    let applied = root
        .as_deref()
        .map(|root| crate::host::host().apply_pending_subagent_progress(root, &mut conversation))
        .unwrap_or_default();
    if let Some(root) = root.as_deref() {
        conversation.runtime_locked = crate::host::host().has_import_record(root, &conversation.id);
    }
    let conv_id = conversation.id.clone();
    let persisted = write_conversation_file_at_path(&path, conversation)?;
    super::search_index::sync_saved_conversation(app, &persisted);
    if let Some(root) = root.as_deref() {
        if !applied.is_empty() {
            crate::host::host().clear_applied_subagent_progress(root, &conv_id, &applied);
        }
    }
    Ok(persisted)
}

/// 删除对话。
///
/// **顺序即契约**：先摘掉「决定它还在不在侧栏」的两样东西——对话文件和索引条目——
/// 再清工作区 / 附件 / sandbox 导出这些副产物，且副产物删不掉只记警告、绝不中止。
///
/// 原来是反着来的（先 `remove_dir_all` 工作区，`?` 一路上抛），于是 Windows 上
/// 一个还在跑的 `npm run dev` 把 cwd 钉在 `chat-workspaces/<id>` 里，目录删不掉 →
/// 整个删除中止 → 对话文件和索引条目原封不动。而 `load_index_or_scan` 认「磁盘文件
/// 才是真相源」，下次刷新侧栏就把它重建回来了：用户看到的就是"删了又回来，点好几次
/// 才掉"。副产物残留顶多占点磁盘，比这个轻得多。
///
/// 返回未能清理的副产物说明（供上层提示用户），空 = 全清干净。
pub fn delete_conversation(app: &dyn ChatDataRoot, id: &str) -> Result<Vec<String>, String> {
    validate_conversation_id(id)?;
    let path = conversation_file_path(app, id)?;
    let mut index = load_index_or_scan(app)?;
    let indexed_item = index.conversations.iter().find(|item| item.id == id);

    let remove_workspace = if path.exists() {
        match load_conversation(app, id) {
            Ok(conversation) => !conversation_has_project_binding(app, &conversation)?,
            Err(_) => false,
        }
    } else if let Some(item) = indexed_item {
        !conversation_list_item_has_project_binding(app, item)?
    } else {
        false
    };
    let workspace = if remove_workspace {
        let working_dir = app.configured_working_directory();
        crate::host::host()
            .conversation_workspace_directory(&working_dir, id)
            .ok()
    } else {
        None
    };

    if path.exists() {
        fs::remove_file(&path).map_err(|e| format!("delete conversation file: {e}"))?;
    }
    for suffix in ["-journal", "-wal", "-shm"] {
        let mut sidecar = path.as_os_str().to_os_string();
        sidecar.push(suffix);
        let sidecar = PathBuf::from(sidecar);
        if sidecar.exists() {
            let _ = fs::remove_file(&sidecar);
        }
    }
    let projection_warnings = crate::history_projection::remove_files(&path);
    index.conversations.retain(|c| c.id != id);
    save_index(app, &index)?;
    super::search_index::sync_deleted_conversation(app, id);

    if let Ok(draft) = draft_journal_path(app, id) {
        let _ = fs::remove_file(draft);
    }
    crate::stream_journal::clear_conversation(app, id);
    if let Ok(fence) = crate::draft_journal::stop_fence_path(app, id) {
        let _ = fs::remove_file(fence);
    }
    let attachments_dir = match conversations_dir(app) {
        Ok(dir) => Some(dir.join(format!("{}_attachments", id))),
        Err(e) => {
            eprintln!("delete conversation {id}: attachments dir unavailable: {e}");
            None
        }
    };
    let mut warnings =
        remove_conversation_side_artifacts(workspace.as_deref(), attachments_dir.as_deref());

    warnings.extend(projection_warnings);

    if let Ok(root) = app.chat_data_root() {
        warnings.extend(crate::host::host().remove_all_external_bindings(&root, id));
    }

    crate::host::host().remove_sandbox_exports_for_conversation(id);

    Ok(warnings)
}

/// 删除对话的副产物目录（工作区 / 附件），**只回警告不回错**。
///
/// 单独抽出来是为了能脱离 `AppHandle` 单测这条不变式：任何一个目录删不掉，都不能
/// 变成整个删除失败——对话文件和索引已经在调用方那里先摘掉了，这里再抛错只会让
/// 上层以为删除没成功。
pub(super) fn remove_conversation_side_artifacts(
    workspace: Option<&Path>,
    attachments_dir: Option<&Path>,
) -> Vec<String> {
    let mut warnings = Vec::new();
    for (label, dir) in [("工作区", workspace), ("附件目录", attachments_dir)] {
        let Some(dir) = dir else { continue };
        if !dir.exists() {
            continue;
        }
        if !dir.is_dir() {
            warnings.push(format!("{label}不是目录，已跳过：{}", dir.display()));
            continue;
        }
        if let Err(e) = fs::remove_dir_all(dir) {
            warnings.push(format!("{label}未能清理（{}）：{e}", dir.display()));
        }
    }
    warnings
}

/// 获取对话列表（分页）。**默认排除已归档**（侧栏工作台不应出现归档对话）。
pub fn get_conversations(
    app: &dyn ChatDataRoot,
    offset: usize,
    limit: usize,
    folder: Option<String>,
    project_id: Option<String>,
    set_id: Option<String>,
) -> Result<Vec<ConversationListItem>, String> {
    let mut index = load_index_or_scan(app)?;
    // 侧栏 / 常规列表：归档对话、历史遗留语音编排对话与群聊隐藏席位会话不出现
    index.conversations.retain(|c| {
        !c.archived
            && !c.id.starts_with("conv_bgs_")
            && c.assistant_id.as_deref() != Some(crate::types::VOICE_ORCHESTRATOR_ASSISTANT_ID)
    });
    let set_filter = set_id.and_then(|id| {
        let trimmed = id.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    });
    let project_filter = project_id.and_then(|id| {
        let trimmed = id.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    });

    // 集与项目互斥：优先按 set_id 过滤；否则新项目按 project_id，旧对话回退 folder 名称。
    if let Some(set_id) = set_filter {
        index
            .conversations
            .retain(|c| c.set_id.as_deref() == Some(set_id.as_str()));
    } else if let Some(project_id) = project_filter {
        let fallback_folder = folder.as_deref();
        index.conversations.retain(|c| {
            c.project_id.as_deref() == Some(project_id.as_str())
                || (c.project_id.is_none() && c.folder.as_deref() == fallback_folder)
        });
    } else if let Some(folder_name) = folder {
        index
            .conversations
            .retain(|c| c.folder.as_deref() == Some(&folder_name));
    }

    // 按 updated_at 倒序排序（最新的在前）
    index
        .conversations
        .sort_by(|a, b| b.updated_at.cmp(&a.updated_at));

    // 分页
    Ok(index
        .conversations
        .into_iter()
        .skip(offset)
        .take(limit)
        .collect())
}

pub(super) fn reusable_blank_index_matches(
    item: &ConversationListItem,
    provider_id: &str,
    model: &str,
    folder: Option<&str>,
    project_id: Option<&str>,
    set_id: Option<&str>,
    assistant_id: Option<&str>,
) -> bool {
    // 归档对话只出现在对话库「归档」书架。复用它当新对话，侧栏会在乐观行剪掉后把它吃掉：
    // 用户只能在生成中看到这条会话，结束后找不到。
    !item.archived
        && item.bot_id.is_none()
        && item.message_count == 0
        && item.provider_id == provider_id
        && item.model == model
        && item.folder.as_deref() == folder
        && item.project_id.as_deref() == project_id
        && item.set_id.as_deref() == set_id
        && item.assistant_id.as_deref() == assistant_id
}

pub fn find_reusable_blank_conversation(
    app: &dyn ChatDataRoot,
    provider_id: &str,
    model: &str,
    folder: Option<&str>,
    project_id: Option<&str>,
    set_id: Option<&str>,
    assistant: Option<&ChatAssistantSnapshot>,
) -> Result<Option<Conversation>, String> {
    let assistant_id = assistant.map(|expert| expert.id.as_str());
    let mut index = load_index_or_scan(app)?;
    index
        .conversations
        .sort_by(|a, b| b.updated_at.cmp(&a.updated_at));

    for item in index.conversations {
        if !reusable_blank_index_matches(
            &item,
            provider_id,
            model,
            folder,
            project_id,
            set_id,
            assistant_id,
        ) {
            continue;
        }
        let conversation = match load_conversation(app, &item.id) {
            Ok(conversation) => conversation,
            Err(err) => {
                eprintln!("skip reusable blank conversation {}: {err}", item.id);
                continue;
            }
        };
        if conversation.archived || conversation.bot_id.is_some() {
            continue;
        }
        if conversation.messages.is_empty()
            && !app
                .chat_data_root()
                .ok()
                .is_some_and(|root| crate::host::host().has_native_context(&root, &conversation))
            && conversation.provider_id == provider_id
            && conversation.model == model
            && conversation.folder.as_deref() == folder
            && conversation.project_id.as_deref() == project_id
            && conversation.set_id.as_deref() == set_id
            && conversation.assistant_id.as_deref() == assistant_id
            && assistant.is_none_or(|expert| conversation.matches_new_expert(expert))
        {
            return Ok(Some(conversation));
        }
    }

    Ok(None)
}

/// 集/项目里对话的「钉住位置」。底座仍是更新时间倒序，被拖过的对话钉在 `row` 行，
/// 其余按时间填剩下的空位。显示顺序在前端算（嵌套列表本来就是前端拼的），
/// 后端只负责存 —— 所以这里没有排序逻辑，只有一份 group_id → 钉子表。
///
/// 单独一个文件而不是加到 ChatProject/ChatSet 上：那两个结构有多处构造点，
/// 加字段要挨个改且会动到已有序列化；钉子是纯附加信息，分开存零风险。
pub fn conversation_pins_file_path(app: &dyn ChatDataRoot) -> Result<PathBuf, String> {
    Ok(conversations_dir(app)?.join("conversation-pins.json"))
}

pub fn load_conversation_pins(
    app: &dyn ChatDataRoot,
) -> Result<std::collections::HashMap<String, Vec<ConversationPin>>, String> {
    let path = conversation_pins_file_path(app)?;
    if !path.exists() {
        return Ok(Default::default());
    }
    let content = fs::read_to_string(&path).map_err(|e| format!("read conversation pins: {e}"))?;
    // 坏文件不该让侧栏起不来：钉子丢了最多是顺序回到时间序。
    Ok(serde_json::from_str(&content).unwrap_or_default())
}

pub fn set_conversation_pins(
    app: &dyn ChatDataRoot,
    group_id: &str,
    pins: Vec<ConversationPin>,
) -> Result<(), String> {
    let _catalog = catalog_mutation_lock();
    let mut all = load_conversation_pins(app)?;
    let before_group = all.get(group_id).cloned().unwrap_or_default();
    let before_ids: std::collections::HashSet<String> =
        all.values().flatten().map(|p| p.id.clone()).collect();
    if pins.is_empty() {
        all.remove(group_id);
    } else {
        all.insert(group_id.to_string(), pins);
    }
    let after_group = all.get(group_id).cloned().unwrap_or_default();
    let after_ids: std::collections::HashSet<String> =
        all.values().flatten().map(|p| p.id.clone()).collect();
    let content = serde_json::to_string_pretty(&all)
        .map_err(|e| format!("serialize conversation pins: {e}"))?;
    atomic_write(
        &conversation_pins_file_path(app)?,
        &content,
        "conversation pins",
    )?;
    let mut changed: Vec<(String, bool)> = before_ids
        .symmetric_difference(&after_ids)
        .map(|id| (id.clone(), after_ids.contains(id)))
        .collect();
    if changed.is_empty() && before_group != after_group {
        changed = after_group
            .iter()
            .map(|pin| (pin.id.clone(), true))
            .collect();
    }
    app.notify_shell_conversation_pins_changed(&changed);
    Ok(())
}

#[cfg(test)]
mod persistence_tests {
    use super::*;

    fn conversation() -> Conversation {
        serde_json::from_value(serde_json::json!({
            "id": "conv_restart_read",
            "revision": 7,
            "title": "survives restart",
            "provider_id": "provider",
            "model": "model",
            "created_at": 1,
            "updated_at": 2,
            "messages": [{
                "id": "msg_1",
                "role": "user",
                "content": "persist me",
                "timestamp": 1
            }]
        }))
        .expect("conversation fixture")
    }

    #[test]
    fn persisted_conversation_is_readable_by_a_fresh_storage_owner() {
        let dir = tempfile::tempdir().expect("temporary conversation store");
        let path = dir.path().join("conv_restart_read.json");

        let native = serde_json::json!([
            {"type":"anthropic_thinking", "thinking":" plan ", "signature":"disk-signature"},
            {"type":"anthropic_redacted_thinking", "data":"disk-redacted"},
            {"type":"text", "text":"stored answer"}
        ]);
        let mut saved = conversation();
        saved.messages.push(
            serde_json::from_value(serde_json::json!({
                "id":"signed_assistant", "role":"assistant", "content":"stored answer", "timestamp":2,
                "model_messages":[{"role":"assistant", "content":native}]
            }))
            .unwrap(),
        );
        let persisted = write_conversation_file_at_path(&path, saved)
            .expect("first owner persists conversation");
        drop(persisted);

        let (reloaded_index, healed) = super::super::index::load_index_or_scan_in_dir(dir.path())
            .expect("fresh owner rebuilds its index from disk");
        assert!(healed, "the fresh owner must discover the persisted file");
        assert_eq!(reloaded_index.conversations.len(), 1);
        assert_eq!(reloaded_index.conversations[0].id, "conv_restart_read");

        let reloaded = read_conversation_file(&path, "conv_restart_read")
            .expect("fresh owner reloads persisted conversation");
        assert_eq!(reloaded.id, "conv_restart_read");
        assert_eq!(reloaded.revision, 7);
        assert_eq!(reloaded.title, "survives restart");
        assert_eq!(reloaded.messages.len(), 2);
        assert_eq!(reloaded.messages[0].content, "persist me");
        assert_eq!(reloaded.messages[1].model_messages.len(), 1);
        assert_eq!(reloaded.messages[1].model_messages[0].content.len(), 3);
    }

    fn blank_item(archived: bool) -> ConversationListItem {
        serde_json::from_value(serde_json::json!({
            "id": "conv_blank",
            "title": "新对话",
            "preview": "",
            "provider_id": "p",
            "model": "m",
            "message_count": 0,
            "created_at": 1,
            "updated_at": 1,
            "archived": archived
        }))
        .expect("blank list item")
    }

    #[test]
    fn reusable_blank_skips_archived_index_entries() {
        assert!(super::reusable_blank_index_matches(
            &blank_item(false),
            "p",
            "m",
            None,
            None,
            None,
            None
        ));
        assert!(!super::reusable_blank_index_matches(
            &blank_item(true),
            "p",
            "m",
            None,
            None,
            None,
            None
        ));
    }

    #[test]
    fn get_conversations_excludes_legacy_voice_orchestrator_entries() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().to_path_buf();
        let conv_dir = super::super::conversations_dir(&root).expect("conversations dir");
        let mut regular = blank_item(false);
        regular.id = "conv_regular".into();
        regular.updated_at = 10;
        let mut legacy_voice = blank_item(false);
        legacy_voice.id = "conv_legacy_voice".into();
        legacy_voice.assistant_id = Some(crate::types::VOICE_ORCHESTRATOR_ASSISTANT_ID.into());
        legacy_voice.updated_at = 20;
        let index = super::super::ConversationIndex {
            conversations: vec![regular, legacy_voice],
        };
        std::fs::write(
            conv_dir.join("index.json"),
            serde_json::to_string(&index).unwrap(),
        )
        .unwrap();

        let listed = super::get_conversations(&root, 0, 50, None, None, None).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, "conv_regular");
    }

    #[test]
    fn set_conversation_pins_notifies_when_reordering_within_same_group() {
        struct PinRecorderHost {
            root: std::path::PathBuf,
            events: std::sync::Mutex<Vec<Vec<(String, bool)>>>,
        }
        impl crate::storage::ChatDataRoot for PinRecorderHost {
            fn chat_data_root(&self) -> Result<std::path::PathBuf, String> {
                Ok(self.root.clone())
            }
            fn notify_shell_conversation_pins_changed(&self, changed: &[(String, bool)]) {
                self.events.lock().unwrap().push(changed.to_vec());
            }
        }

        let dir = tempfile::tempdir().expect("tempdir");
        let host = PinRecorderHost {
            root: dir.path().to_path_buf(),
            events: std::sync::Mutex::new(Vec::new()),
        };
        super::set_conversation_pins(
            &host,
            "proj_1",
            vec![
                ConversationPin {
                    id: "conv_a".into(),
                    row: 0,
                },
                ConversationPin {
                    id: "conv_b".into(),
                    row: 1,
                },
            ],
        )
        .unwrap();
        assert_eq!(host.events.lock().unwrap().len(), 1);
        assert_eq!(host.events.lock().unwrap()[0].len(), 2);

        // Reordering existing pins without changing set membership MUST emit a non-empty change list.
        super::set_conversation_pins(
            &host,
            "proj_1",
            vec![
                ConversationPin {
                    id: "conv_b".into(),
                    row: 0,
                },
                ConversationPin {
                    id: "conv_a".into(),
                    row: 1,
                },
            ],
        )
        .unwrap();
        let events = host.events.lock().unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(
            events[1],
            vec![("conv_b".into(), true), ("conv_a".into(), true)]
        );
    }
}
