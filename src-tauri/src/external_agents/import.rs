//! Thin host persistence & conversation-import orchestration over `kivio_external_agents::import`.

pub use kivio_external_agents::import::*;

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::chat::storage::ChatDataRoot;
use crate::chat::types::{
    AgentPlanState, AgentRuntimeConfig, AgentRuntimeKind, Attachment, ChatMessage, Conversation,
    ConversationContextState,
};
use crate::external_agents::import_history::{ImportedChatMessage, ImportedMessage};
use crate::external_agents::registry::{get_agent_def, AGENT_DEFS};
use crate::external_agents::types::{
    HistorySourceStrategy, ImportDiscoveryStrategy, RuntimeAgentDef, StreamFormat,
};
use crate::host::{AppHandle, Manager};

fn imported_message_to_chat_message(msg: ImportedChatMessage) -> ChatMessage {
    ChatMessage {
        turn_model: None,
        turn_diff: None,
        delegation_task_id: None,
        bot_direct_reply_to: None,
        bot_direct_message: None,
        irc_message: None,
        id: msg.id,
        role: msg.role,
        content: msg.content,
        attachments: Vec::new(),
        reasoning: msg.reasoning,
        artifacts: Vec::new(),
        tool_calls: msg.tool_calls,
        segments: msg.segments,
        agent_plan: None,
        api_messages: Vec::new(),
        // 快照不参与模型输入（ADR-0002）——`model_messages` 刻意留空。
        model_messages: Vec::new(),
        active_skill_id: None,
        run_entry: None,
        stream_outcome: None,
        external_possibly_sent: None,
        degraded: None,
        usage: None,
        anchor_usage: None,
        cache_pair_input: None,
        cache_pair_read: None,
        run_duration_ms: None,
        group_id: None,
        // 导入的消息不归属任何 Kivio provider——续聊由 CLI 承担（ADR-0001）。
        provider_id: None,
        model: None,
        timestamp: msg.timestamp,
    }
}

pub fn save_import_record(app: &AppHandle, record: &ImportRecord) -> Result<(), String> {
    let root = app.chat_data_root()?;
    save_import_record_in(&root, record)
}

pub(crate) fn has_import_record(app: &dyn ChatDataRoot, conversation_id: &str) -> bool {
    app.chat_data_root()
        .map(|root| has_import_record_in(&root, conversation_id))
        .unwrap_or(true)
}

pub fn load_import_record(app: &AppHandle, conversation_id: &str) -> Option<ImportRecord> {
    let root = app.chat_data_root().ok()?;
    load_import_record_in(&root, conversation_id)
}

pub fn bound_sessions(app: &AppHandle) -> HashMap<(String, String), BoundConversation> {
    let Ok(base) = app.path().app_data_dir() else {
        return HashMap::new();
    };
    let mut bound = scan_bound_sessions_in(&base);
    // 自愈：对话已经不存在的绑定一律丢掉。
    bound.retain(|_, hit| {
        crate::chat::storage::conversation_file_path(app, &hit.conversation_id)
            .map(|path| path.exists())
            .unwrap_or(false)
    });
    bound
}

/// 列出某个项目下所有可导入的会话（读文件的 + 走 ACP 的），并标出已导入的。
pub async fn list_importable_for_project(
    app: &AppHandle,
    project_id: &str,
) -> Result<Vec<ImportableSession>, String> {
    let project = crate::chat::storage::find_project_by_id(app, project_id)?;
    let root = project
        .root_path
        .filter(|p| !p.trim().is_empty())
        .ok_or_else(|| "该项目没有绑定本地目录，无法按工作目录匹配会话".to_string())?;
    if !Path::new(&root).is_dir() {
        return Err(format!("项目目录不存在：{root}"));
    }

    let mut sessions = list_file_based_sessions(&root);
    let protocol_lists = AGENT_DEFS
        .iter()
        .filter(|def| {
            !matches!(
                def.import.discovery,
                ImportDiscoveryStrategy::None | ImportDiscoveryStrategy::FileHistory
            )
        })
        .map(|def| list_sessions_for(def, &root));
    for mut list in futures::future::join_all(protocol_lists)
        .await
        .into_iter()
        .flatten()
    {
        sessions.append(&mut list);
    }

    let bound = bound_sessions(app);
    for session in sessions.iter_mut() {
        if let Some(hit) = bound.get(&(session.agent_id.clone(), session.session_id.clone())) {
            session.already_imported = hit.imported;
            session.bound_conversation_id = Some(hit.conversation_id.clone());
        }
    }
    sessions.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    Ok(sessions)
}

pub(crate) fn cleanup_unpublished_conversation(app: &AppHandle, id: &str) {
    let Ok(body) = crate::chat::storage::conversation_file_path(app, id) else {
        return;
    };
    if body.exists() {
        return;
    }
    for warning in crate::external_agents::session::remove_all_bindings(app, id) {
        eprintln!("{warning}");
    }
    if let Ok(path) = crate::chat::storage::conversation_attachments_path(app, id) {
        if path.exists() {
            if let Err(error) = std::fs::remove_dir_all(&path) {
                eprintln!("remove staged attachments: {error}");
            }
        }
    }
}

pub(crate) struct ConversationStaging {
    pub app: AppHandle,
    pub id: String,
}

impl Drop for ConversationStaging {
    fn drop(&mut self) {
        cleanup_unpublished_conversation(&self.app, &self.id);
    }
}

fn recover_unpublished_imports(
    app: &AppHandle,
    agent_id: &str,
    session_id: &str,
) -> Result<(), String> {
    let directory = app
        .path()
        .app_data_dir()
        .map_err(|error| error.to_string())?
        .join("external-agent-sessions");
    let Ok(entries) = std::fs::read_dir(directory) else {
        return Ok(());
    };
    for entry in entries.flatten() {
        if !entry.file_name().to_string_lossy().starts_with("imported-") {
            continue;
        }
        let Ok(raw) = std::fs::read_to_string(entry.path()) else {
            continue;
        };
        let Ok(record) = serde_json::from_str::<ImportRecord>(&raw) else {
            continue;
        };
        if record.agent_id == agent_id && record.session_id == session_id {
            cleanup_unpublished_conversation(app, &record.conversation_id);
        }
    }
    Ok(())
}

/// 导入一条会话，返回新建的对话 id。
pub async fn import_one_session(
    app: &AppHandle,
    project_id: &str,
    agent_id: &str,
    session_id: &str,
) -> Result<String, String> {
    let (app, project_id, agent_id, session_id) = (
        app.clone(),
        project_id.to_owned(),
        agent_id.to_owned(),
        session_id.to_owned(),
    );
    crate::host::async_runtime::spawn(async move {
        let lock = import_lock(&agent_id, &session_id);
        let _guard = lock.lock().await;
        import_one_session_owned(&app, &project_id, &agent_id, &session_id).await
    })
    .await
    .map_err(|error| error.to_string())?
}

async fn import_one_session_owned(
    app: &AppHandle,
    project_id: &str,
    agent_id: &str,
    session_id: &str,
) -> Result<String, String> {
    let def = get_agent_def(agent_id).ok_or_else(|| format!("未知的 CLI：{agent_id}"))?;
    let project = crate::chat::storage::find_project_by_id(app, project_id)?;
    let root = project
        .root_path
        .clone()
        .filter(|p| !p.trim().is_empty())
        .ok_or_else(|| "该项目没有绑定本地目录".to_string())?;

    if !Path::new(&root).is_dir() {
        return Err(format!("项目目录不存在：{root}"));
    }
    let canonical_root = crate::utils::strip_windows_verbatim_prefix(
        std::fs::canonicalize(&root).map_err(|error| error.to_string())?,
    )
    .to_string_lossy()
    .into_owned();
    if let Some(id) = existing_import(app, agent_id, session_id, &canonical_root).await? {
        return Ok(id);
    }
    let source_root = if def.import.history_source == HistorySourceStrategy::PiJsonl {
        &root
    } else {
        &canonical_root
    };
    let selected = list_sessions_for(def, source_root)
        .await?
        .into_iter()
        .find(|item| item.agent_id == agent_id && item.session_id == session_id)
        .ok_or_else(|| "原生会话不属于此项目目录，请刷新导入列表".to_string())?;
    if !paths_match(&selected.cwd, &canonical_root) {
        return Err("原生会话工作目录不匹配".into());
    }
    let (messages, source, source_mtime) =
        load_import_history(def, source_root, session_id).await?;
    publish_import(
        app,
        project_id,
        def,
        &selected,
        canonical_root,
        (messages, source, source_mtime),
    )
    .await
}

async fn existing_import(
    app: &AppHandle,
    agent_id: &str,
    session_id: &str,
    project_root: &str,
) -> Result<Option<String>, String> {
    recover_unpublished_imports(app, agent_id, session_id)?;
    if let Some(bound) = bound_sessions(app).get(&(agent_id.into(), session_id.into())) {
        if let Some(cwd) =
            crate::external_agents::workspace::bound_original_cwd(app, &bound.conversation_id)?
        {
            crate::external_agents::workspace::validate_bound_cwd(
                &cwd,
                Some(Path::new(project_root)),
            )?;
        }
        crate::chat::repository::repository(app)
            .list(app, 0, 1, None, None, None)
            .await
            .map_err(crate::chat::repository::repository_error)?;
        return Ok(Some(bound.conversation_id.clone()));
    }
    Ok(None)
}

async fn publish_import(
    app: &AppHandle,
    project_id: &str,
    def: &RuntimeAgentDef,
    selected: &ImportableSession,
    root: String,
    history: (Vec<ImportedMessage>, Option<PathBuf>, Option<i64>),
) -> Result<String, String> {
    let agent_id = def.id;
    let session_id = &selected.session_id;
    let (messages, source, source_mtime) = history;

    let now = chrono::Local::now().timestamp();
    let conversation_id = format!("conv_{}", uuid::Uuid::new_v4());
    let _staging = ConversationStaging {
        app: app.clone(),
        id: conversation_id.clone(),
    };
    save_import_record(
        app,
        &ImportRecord {
            conversation_id: conversation_id.clone(),
            agent_id: agent_id.into(),
            session_id: session_id.into(),
            source_path: source
                .as_ref()
                .map(|path| path.to_string_lossy().into_owned()),
            source_mtime_ms: source_mtime,
            message_count: messages.len(),
            imported_at: now,
            original_cwd: Some(root.clone()),
        },
    )?;

    let mut chat_messages = Vec::with_capacity(messages.len());
    let mut image_seq = 0usize;
    for item in messages {
        let mut message = imported_message_to_chat_message(item.message);
        for image in item.images {
            image_seq += 1;
            let ext = match image.media_type.as_str() {
                "image/jpeg" | "image/jpg" => "jpg",
                "image/webp" => "webp",
                "image/gif" => "gif",
                _ => "png",
            };
            let name = format!("imported-{image_seq}.{ext}");
            write_imported_image(app, &conversation_id, &name, &image.data_base64)?;
            message.attachments.push(Attachment {
                id: uuid::Uuid::new_v4().to_string(),
                attachment_type: "image".into(),
                name: name.clone(),
                path: name,
                content: None,
            });
        }
        chat_messages.push(message);
    }

    let native_title = match def.stream_format {
        StreamFormat::AntigravityAcp | StreamFormat::DshJsonRpc | StreamFormat::PiRpc => {
            selected.title.as_deref().map(truncate_title)
        }
        _ => source_title(agent_id, source.as_deref()),
    };
    let title = native_title
        .or_else(|| {
            chat_messages
                .iter()
                .find(|m| m.role == "user" && !m.content.trim().is_empty())
                .map(|m| truncate_title(&m.content))
        })
        .unwrap_or_else(|| format!("{} 导入的会话", def.name));

    let conversation = Conversation {
        builtin_history: None,
        external_history: None,
        agent_handoffs: Vec::new(),
        external_cwd: None,
        worktree: None,
        runtime_locked: false,
        id: conversation_id.clone(),
        revision: 0,
        title,
        provider_id: String::new(),
        model: String::new(),
        messages: chat_messages,
        active_skill_id: None,
        assistant_id: None,
        assistant_snapshot: None,
        created_at: now,
        updated_at: now,
        pinned: false,
        archived: false,
        folder: None,
        project_id: Some(project_id.to_string()),
        set_id: None,
        bot_id: None,
        context_state: ConversationContextState::default(),
        agent_todo_state: Default::default(),
        agent_plan_state: AgentPlanState::default(),
        goal_state: None,
        knowledge_base_ids: Vec::new(),
        force_knowledge_search: false,
        additional_directories: Vec::new(),
        thinking_level: None,
        web_search_mode: None,
        reply_models: Vec::new(),
        group_selections: HashMap::new(),
        forked_from: None,
        agent_runtime: AgentRuntimeConfig {
            kind: AgentRuntimeKind::External,
            external_agent_id: Some(agent_id.to_string()),
            external_model: None,
            external_reasoning: None,
            external_service_tier: None,
            external_sandbox: None,
            external_agent_preset: None,
        },
    };
    if def.resumes_session_via_cli {
        crate::external_agents::session::save_session(
            app,
            &crate::external_agents::types::ExternalAgentSession {
                conversation_id: conversation_id.clone(),
                agent_id: agent_id.to_string(),
                session_id: session_id.to_string(),
                stable_prompt_hash: None,
                recorded_prompt_hash: None,
                model: None,
            },
        )?;
    }
    if !def.resumes_session_via_cli
        || matches!(
            def.stream_format,
            StreamFormat::PiRpc | StreamFormat::AntigravityAcp
        )
    {
        crate::external_agents::session::save_live_handle(
            app,
            &conversation_id,
            &crate::external_agents::session::LiveSessionHandle {
                supports_load: true,
                agent_id: agent_id.to_string(),
                protocol: kivio_external_agents::persistent_protocol_tag(def.stream_format)
                    .to_string(),
                native_id: session_id.to_string(),
                native_path: source
                    .as_deref()
                    .filter(|_| def.stream_format == StreamFormat::PiRpc)
                    .map(|path| path.to_string_lossy().into_owned()),
                cwd: root.clone(),
            },
        )?;
    }

    let current_project = crate::chat::storage::find_project_by_id(app, project_id)?;
    let current_root = crate::external_agents::workspace::project_cli_root(current_project)?;
    crate::external_agents::workspace::validate_bound_cwd(&root, Some(&current_root))?;
    match crate::chat::repository::repository(app)
        .create(app, conversation)
        .await
    {
        Ok(_) => {}
        Err(error) => {
            return Err(format!(
                "导入保存失败（可重试恢复 {conversation_id}）：{error}"
            ))
        }
    }

    Ok(conversation_id)
}

pub(super) fn imported_pi_source(
    app: &AppHandle,
    conversation_id: &str,
    native_id: Option<&str>,
) -> Option<PathBuf> {
    let native_id = native_id?;
    let record =
        load_import_record(app, conversation_id).filter(|record| record.agent_id == "pi")?;
    if record.session_id == native_id {
        return record.source_path.map(PathBuf::from);
    }
    crate::external_agents::session::load_live_handle(app, conversation_id)
        .filter(|handle| handle.agent_id == "pi" && handle.native_id == native_id)?
        .native_path
        .map(PathBuf::from)
}

pub fn cli_session_title(app: &AppHandle, conversation_id: &str) -> Option<String> {
    let (agent_id, session_id) = binding_for_conversation(app, conversation_id)?;
    let root = crate::chat::storage::load_conversation(app, conversation_id)
        .ok()
        .and_then(|c| c.project_id)
        .and_then(|pid| crate::chat::storage::find_project_by_id(app, &pid).ok())
        .and_then(|p| p.root_path)
        .unwrap_or_default();
    let source = history_source_path(&agent_id, &session_id, &root)?;
    source_title(&agent_id, Some(source.as_path()))
}

fn binding_for_conversation(app: &AppHandle, conversation_id: &str) -> Option<(String, String)> {
    bound_sessions(app)
        .into_iter()
        .find(|(_, hit)| hit.conversation_id == conversation_id)
        .map(|((agent, session), _)| (agent, session))
}

fn write_imported_image(
    app: &AppHandle,
    conversation_id: &str,
    name: &str,
    data_base64: &str,
) -> Result<(), String> {
    use base64::Engine;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data_base64.trim())
        .map_err(|e| format!("base64 解码失败：{e}"))?;
    if bytes.is_empty() {
        return Err("图片数据为空".to_string());
    }
    let dir = crate::chat::storage::conversation_attachments_dir(app, conversation_id)?;
    std::fs::write(dir.join(name), bytes).map_err(|e| format!("写入图片失败：{e}"))
}

pub fn imported_history_is_stale(app: &AppHandle, conversation_id: &str) -> bool {
    let Some(record) = load_import_record(app, conversation_id) else {
        return false;
    };
    record_history_is_stale(&record)
}

#[cfg(test)]
#[path = "history_lifecycle_tests.rs"]
mod history_lifecycle_tests;
