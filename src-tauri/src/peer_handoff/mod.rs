//! Thin `src-tauri` host bridge and Tauri IPC wrappers for `kivio_work::peer_handoff`.
//!
//! All domain logic (`PeerLinkStore`, `PeerThreadEventHub`, `PeerThreadRelayClient`,
//! `ThreadHandoffManager`, `HandoffGit`, `PeerHandoffService`, and the `/peer/v1` HTTP router)
//! lives in `kivio-work`. This module implements `AppThreadReadBackend`, `AppHandoffHostBackend`,
//! `AppHandle`-scoped fencing lookups, `observe_protocol`, and Tauri commands.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use base64::{engine::general_purpose::STANDARD, Engine as _};
use chrono::Utc;
use serde::Deserialize;
use serde_json::{json, Value};
use uuid::Uuid;

use crate::host::{AppHandle, Emitter, Manager};

pub use kivio_work::peer_handoff::*;
pub use kivio_work::peer_handoff::{git, handoff, store};

pub mod relay {
    pub use super::AppThreadReadBackend;
    pub use kivio_work::peer_handoff::relay::*;
}

// ============================================================================
// AppHandle-backed ThreadReadBackend
// ============================================================================

/// Real `AppHandle`-backed thread reader reading `ConversationRepository`, `ChatProtocolState`,
/// and `OrchestrationQueue`.
pub struct AppThreadReadBackend {
    app: AppHandle,
    /// Optional lookup of delegated peer-host task UUID -> `(conversation_id, phase_status)`.
    task_resolver:
        Option<Arc<dyn Fn(Uuid, Uuid) -> Option<(Option<String>, String)> + Send + Sync>>,
}

impl AppThreadReadBackend {
    pub fn new(
        app: AppHandle,
        task_resolver: Option<
            Arc<dyn Fn(Uuid, Uuid) -> Option<(Option<String>, String)> + Send + Sync>,
        >,
    ) -> Self {
        Self { app, task_resolver }
    }

    fn resolve_target_conversation(
        &self,
        link: &AuthenticatedIncomingLink,
        requested: &str,
    ) -> Option<(Option<String>, Option<String>)> {
        if requested.starts_with("conv_") {
            return Some((Some(requested.to_owned()), None));
        }
        if let (Some(resolver), Ok(job_id)) = (&self.task_resolver, Uuid::parse_str(requested)) {
            if let Some((thread_opt, phase_status)) = resolver(link.link_id, job_id) {
                return Some((thread_opt, Some(phase_status)));
            }
        }
        Some((Some(requested.to_owned()), None))
    }
}

impl ThreadReadBackend for AppThreadReadBackend {
    fn read_snapshot(
        &self,
        link: &AuthenticatedIncomingLink,
        requested_thread: &str,
    ) -> Result<Option<PeerThreadSnapshot>, String> {
        let Some((conv_id_opt, pending_status)) =
            self.resolve_target_conversation(link, requested_thread)
        else {
            return Ok(None);
        };

        let Some(conv_id) = conv_id_opt else {
            return Ok(Some(PeerThreadSnapshot {
                thread_id: requested_thread.to_owned(),
                title: "Delegated task".into(),
                status: pending_status.unwrap_or_else(|| "awaiting_approval".into()),
                revision: 0,
                updated_at: Utc::now().timestamp_millis(),
                messages: Vec::new(),
                has_more_history: false,
                history_cursor: None,
                active_run: None,
                output: None,
                response: None,
                error: None,
            }));
        };

        let Ok(conv) = crate::chat::storage::load_conversation(&self.app, &conv_id) else {
            return Ok(None);
        };

        let active_run = self
            .app
            .try_state::<crate::state::AppState>()
            .and_then(|st| {
                st.chat_protocol()
                    .single_running(&conv_id, |run| serde_json::to_value(run).ok())
                    .flatten()
                    .or_else(|| {
                        (st.chat_protocol().has_running_run(&conv_id)
                            || st.chat_runtime().has_active_generation(&conv_id))
                        .then(|| json!({ "active": true }))
                    })
            });

        let status = if active_run.is_some() {
            "running".to_owned()
        } else if let Some(phase) = pending_status {
            if phase == "submitted" {
                relay::infer_conversation_status(&conv)
            } else {
                phase
            }
        } else {
            relay::infer_conversation_status(&conv)
        };

        let total = conv.messages.len();
        let mut window = Vec::new();
        let mut approx_bytes = 0usize;
        let mut oldest_idx = total;
        for (idx, msg) in conv.messages.iter().enumerate().rev() {
            if window.len() >= relay::INITIAL_SNAPSHOT_MESSAGE_LIMIT {
                break;
            }
            let summary = relay::summarize_chat_message(msg);
            let entry_bytes = summary.content.len() + 256;
            if !window.is_empty() && approx_bytes + entry_bytes > relay::INITIAL_SNAPSHOT_MAX_BYTES
            {
                break;
            }
            approx_bytes += entry_bytes;
            oldest_idx = idx;
            window.push(summary);
        }
        window.reverse();

        let has_more_history = oldest_idx > 0;
        let history_cursor = has_more_history
            .then(|| window.first().map(|m| m.id.clone()))
            .flatten();
        let response = conv
            .messages
            .iter()
            .rev()
            .find(|m| m.role == "assistant" && !m.content.trim().is_empty())
            .map(|m| relay::truncate_str(&m.content, 16_384));

        Ok(Some(PeerThreadSnapshot {
            thread_id: conv.id,
            title: conv.title,
            status,
            revision: conv.revision,
            updated_at: conv.updated_at,
            messages: window,
            has_more_history,
            history_cursor,
            active_run,
            output: None,
            response,
            error: None,
        }))
    }

    fn read_history_page(
        &self,
        link: &AuthenticatedIncomingLink,
        requested_thread: &str,
        cursor: Option<&str>,
        limit: usize,
    ) -> Result<Option<PeerThreadHistoryPage>, String> {
        let Some((Some(conv_id), _)) = self.resolve_target_conversation(link, requested_thread)
        else {
            return Ok(None);
        };
        let Ok(conv) = crate::chat::storage::load_conversation(&self.app, &conv_id) else {
            return Ok(None);
        };
        Ok(Some(relay::slice_history_page(
            &conv.id,
            &conv
                .messages
                .iter()
                .map(relay::summarize_chat_message)
                .collect::<Vec<_>>(),
            cursor,
            limit,
        )))
    }

    fn read_item_detail(
        &self,
        link: &AuthenticatedIncomingLink,
        requested_thread: &str,
        item_id: &str,
    ) -> Result<Option<PeerThreadItemDetail>, String> {
        let Some((Some(conv_id), _)) = self.resolve_target_conversation(link, requested_thread)
        else {
            return Ok(None);
        };
        let Ok(conv) = crate::chat::storage::load_conversation(&self.app, &conv_id) else {
            return Ok(None);
        };
        for msg in &conv.messages {
            if msg.id == item_id {
                return Ok(Some(PeerThreadItemDetail {
                    thread_id: conv.id,
                    item_id: item_id.to_owned(),
                    kind: "message".into(),
                    item: json!({
                        "id": msg.id,
                        "role": msg.role,
                        "content": msg.content,
                        "reasoning": msg.reasoning,
                        "model": msg.model,
                        "providerId": msg.provider_id,
                        "streamOutcome": msg.stream_outcome,
                        "timestamp": msg.timestamp,
                        "toolCalls": msg.tool_calls,
                        "artifacts": msg.artifacts,
                    }),
                }));
            }
            for tc in &msg.tool_calls {
                if tc.id == item_id {
                    return Ok(Some(PeerThreadItemDetail {
                        thread_id: conv.id,
                        item_id: item_id.to_owned(),
                        kind: "tool_call".into(),
                        item: serde_json::to_value(tc).unwrap_or(Value::Null),
                    }));
                }
            }
        }
        Ok(Some(PeerThreadItemDetail {
            thread_id: conv.id,
            item_id: item_id.to_owned(),
            kind: "not_found".into(),
            item: Value::Null,
        }))
    }
}

// ============================================================================
// AppHandle-backed HandoffHostBackend
// ============================================================================

pub struct AppHandoffHostBackend {
    app: AppHandle,
    store: PeerLinkStore,
}

impl AppHandoffHostBackend {
    pub fn new(app: AppHandle, store: PeerLinkStore) -> Self {
        Self { app, store }
    }

    fn default_clone_parent(&self) -> Option<PathBuf> {
        if let Ok(projects) = crate::chat::storage::get_projects(&self.app) {
            for proj in projects {
                if let Some(root) = proj.root_path {
                    if let Some(parent) = Path::new(&root).parent() {
                        if parent.is_dir() {
                            return Some(parent.to_path_buf());
                        }
                    }
                }
            }
        }
        let dir = self.app.path().app_data_dir().ok()?.join("projects");
        let _ = fs::create_dir_all(&dir);
        Some(dir)
    }
}

impl HandoffHostBackend for AppHandoffHostBackend {
    fn list_projects(&self) -> Result<Vec<HandoffProjectChoice>, String> {
        let projects = crate::chat::storage::get_projects(&self.app)?;
        Ok(projects
            .into_iter()
            .filter_map(|p| {
                let root = p.root_path?.trim().to_owned();
                (!root.is_empty()).then_some(HandoffProjectChoice {
                    id: p.id,
                    name: p.name,
                    root_path: root,
                })
            })
            .collect())
    }

    fn can_auto_clone(&self) -> bool {
        self.default_clone_parent().is_some()
    }

    fn auto_clone_repository<'a>(
        &'a self,
        remote_url: &'a str,
        parent_dir: Option<&'a str>,
        preferred_name: &'a str,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<HandoffProjectChoice, String>> + Send + 'a>,
    > {
        Box::pin(async move {
            let parent = match parent_dir.map(str::trim).filter(|s| !s.is_empty()) {
                Some(explicit) => PathBuf::from(explicit),
                None => self.default_clone_parent().ok_or_else(|| {
                    "No destination parent folder available for auto-clone.".to_string()
                })?,
            };
            let clean_base = handoff::sanitize_folder_slug(preferred_name);
            let mut folder_name = clean_base.clone();
            let mut suffix = 2u32;
            while parent.join(&folder_name).exists()
                || crate::chat::storage::find_project_by_name(&self.app, &folder_name)?.is_some()
            {
                folder_name = format!("{clean_base}-{suffix}");
                suffix += 1;
            }
            let cloned = crate::chat::project_clone::clone_project(
                &self.app,
                remote_url,
                &parent.to_string_lossy(),
                &folder_name,
            )
            .await?;
            Ok(HandoffProjectChoice {
                id: cloned.id,
                name: cloned.name,
                root_path: cloned.root_path.unwrap_or_default(),
            })
        })
    }

    fn load_source_thread<'a>(
        &'a self,
        thread_id: &'a str,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<SourceThreadSnapshot, String>> + Send + 'a>,
    > {
        Box::pin(async move {
            let conv = crate::chat::storage::load_conversation(&self.app, thread_id)?;
            let is_busy = self
                .app
                .try_state::<crate::state::AppState>()
                .is_some_and(|st| {
                    st.chat_protocol().single_running_id(thread_id).is_some()
                        || st.chat_runtime().has_active_reply(thread_id)
                });

            let project = crate::chat::storage::resolve_conversation_project(&self.app, &conv)?;
            let cwd = if let Some(wt) = &conv.worktree {
                Some(PathBuf::from(&wt.path))
            } else if let Some(ext) = &conv.external_cwd {
                Some(PathBuf::from(ext))
            } else {
                project
                    .as_ref()
                    .and_then(|p| p.root_path.as_ref())
                    .map(PathBuf::from)
            };

            let tracked_folders: Vec<(PathBuf, String)> = conv
                .additional_directories
                .iter()
                .map(|d| (PathBuf::from(&d.path), d.display_name().to_owned()))
                .collect();

            let mut has_running_subagents = false;
            let mut subagents = Vec::new();
            if let Ok(records) =
                crate::chat::sub_agent::lifecycle::discover(&self.app, thread_id).await
            {
                for rec in records {
                    if rec.status == crate::chat::sub_agent::registry::AgentStatus::Running {
                        has_running_subagents = true;
                    }
                    subagents.push(SourceSubagentSummary {
                        title: rec.display_name.clone(),
                        status: format!("{:?}", rec.status).to_ascii_lowercase(),
                        prompt: rec
                            .activity
                            .clone()
                            .unwrap_or_else(|| rec.agent_type.clone()),
                        report: fs::read_to_string(&rec.output_file).unwrap_or_default(),
                        worktree_path: None,
                        branch: None,
                    });
                }
            }

            let attachments_dir =
                crate::chat::storage::conversation_attachments_path(&self.app, thread_id).ok();
            let messages =
                handoff::extract_bounded_messages(&conv.messages, attachments_dir.as_deref());

            let peer_meta = self
                .store
                .get_thread_metadata(thread_id)
                .unwrap_or_default();

            let caller_mode_ceiling = if crate::chat::orchestration::is_read_only(&conv)
                || peer_meta.moved_to.is_some()
            {
                PeerAccessLevel::ReadOnly
            } else if peer_meta
                .link_origin
                .as_ref()
                .is_some_and(|o| o.is_fenced())
            {
                peer_meta
                    .link_origin
                    .as_ref()
                    .map(|o| o.access)
                    .unwrap_or(PeerAccessLevel::WorkspaceWrite)
            } else {
                PeerAccessLevel::FullAccess
            };

            Ok(SourceThreadSnapshot {
                id: conv.id,
                title: conv.title,
                archived: conv.archived,
                is_busy,
                has_running_subagents,
                link_origin: peer_meta.link_origin,
                moved_to: peer_meta.moved_to,
                project_id: project.as_ref().map(|p| p.id.clone()).or(conv.project_id),
                project_name: project.map(|p| p.name),
                cwd,
                tracked_folders,
                carried_subagent_branches: peer_meta.moved_subagent_branches,
                subagents,
                messages,
                provider_id: conv.provider_id,
                model: conv.model,
                agent_runtime: conv.agent_runtime,
                caller_mode_ceiling,
            })
        })
    }

    fn mark_source_departed<'a>(
        &'a self,
        thread_id: &'a str,
        moved: ConversationMovedTarget,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), String>> + Send + 'a>> {
        Box::pin(async move {
            let payload_event = json!({
                "threadId": thread_id,
                "state": "departed",
                "movedTo": moved,
            });
            self.store.update_thread_metadata(thread_id, |meta| {
                meta.moved_to = Some(moved);
            })?;
            crate::chat::repository::repository(&self.app)
                .mutate(&self.app, thread_id, move |conv| {
                    conv.updated_at = chrono::Local::now().timestamp();
                    Ok(())
                })
                .await
                .map_err(crate::chat::repository::repository_error)?;
            let _ = self.app.emit("kivio-peer-handoff-changed", payload_event);
            Ok(())
        })
    }

    fn import_arriving_thread<'a>(
        &'a self,
        arriving: ArrivingThreadImport,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<String, String>> + Send + 'a>>
    {
        Box::pin(async move {
            let new_id = format!("conv_moved_{}", Uuid::new_v4().simple());
            let now = chrono::Local::now().timestamp();

            let mut runtime = arriving.agent_runtime;
            handoff::clamp_runtime_to_access(&mut runtime, arriving.effective_access);

            let att_dir = crate::chat::storage::conversation_attachments_dir(&self.app, &new_id)?;
            let mut chat_messages = Vec::with_capacity(arriving.messages.len());
            for m in arriving.messages {
                let mut saved_atts = Vec::new();
                for att in m.attachments {
                    if let Some(raw_b64) = att.bytes_base64 {
                        if let Ok(bytes) = STANDARD.decode(raw_b64) {
                            let safe_name = handoff::sanitize_attachment_filename(&att.name);
                            let rel_name = format!("{}_{}", Uuid::new_v4().simple(), safe_name);
                            let dest = att_dir.join(&rel_name);
                            if fs::write(&dest, &bytes).is_ok() {
                                saved_atts.push(crate::chat::Attachment {
                                    id: att.id,
                                    attachment_type: att.attachment_type,
                                    name: att.name,
                                    path: rel_name,
                                    content: None,
                                });
                            }
                        }
                    } else if att.text_content.is_some() {
                        saved_atts.push(crate::chat::Attachment {
                            id: att.id,
                            attachment_type: att.attachment_type,
                            name: att.name,
                            path: "memory://".into(),
                            content: att.text_content,
                        });
                    }
                }
                chat_messages.push(crate::chat::ChatMessage {
                    turn_model: None,
                    turn_diff: None,
                    id: m.id,
                    role: m.role,
                    content: m.content,
                    delegation_task_id: None,
                    bot_direct_message: None,
                    bot_direct_reply_to: None,
                    irc_message: None,
                    attachments: saved_atts,
                    reasoning: m.reasoning,
                    artifacts: Vec::new(),
                    tool_calls: Vec::new(),
                    segments: Vec::new(),
                    agent_plan: None,
                    api_messages: Vec::new(),
                    model_messages: Vec::new(),
                    active_skill_id: None,
                    run_entry: None,
                    stream_outcome: Some("completed".into()),
                    external_possibly_sent: None,
                    run_duration_ms: None,
                    degraded: None,
                    usage: None,
                    anchor_usage: None,
                    cache_pair_input: None,
                    cache_pair_read: None,
                    group_id: None,
                    provider_id: None,
                    model: None,
                    timestamp: m.timestamp,
                });
            }

            let worktree = arriving.worktree_path.as_ref().map(|wt| {
                crate::chat::types::ConversationWorktree {
                    path: wt.to_string_lossy().into_owned(),
                    branch: arriving.branch.clone().unwrap_or_else(|| {
                        format!(
                            "handoff/{}",
                            &arriving.handoff_id[..8.min(arriving.handoff_id.len())]
                        )
                    }),
                }
            });
            let external_cwd = arriving
                .worktree_path
                .as_ref()
                .map(|wt| wt.to_string_lossy().into_owned());

            let conv = crate::chat::Conversation {
                id: new_id.clone(),
                revision: 0,
                goal_state: None,
                agent_runtime: runtime,
                builtin_history: None,
                external_history: None,
                agent_handoffs: Vec::new(),
                external_cwd,
                worktree,
                runtime_locked: false,
                title: arriving.title,
                provider_id: arriving.provider_id,
                model: arriving.model,
                messages: chat_messages,
                active_skill_id: None,
                assistant_id: None,
                assistant_snapshot: None,
                created_at: now,
                updated_at: now,
                pinned: false,
                archived: false,
                folder: None,
                project_id: arriving.project_id,
                set_id: None,
                bot_id: None,
                context_state: Default::default(),
                agent_todo_state: Default::default(),
                agent_plan_state: Default::default(),
                knowledge_base_ids: Vec::new(),
                force_knowledge_search: false,
                additional_directories: Vec::new(),
                thinking_level: None,
                web_search_mode: None,
                reply_models: Vec::new(),
                group_selections: HashMap::new(),
                forked_from: None,
            };

            crate::chat::repository::repository(&self.app)
                .create(&self.app, conv)
                .await
                .map_err(crate::chat::repository::repository_error)?;

            let moved_from = ConversationMovedSource {
                handoff_id: arriving.handoff_id.clone(),
                source_environment_id: arriving.source_environment_id,
                source_label: arriving.source_label,
                source_thread_id: arriving.source_thread_id,
                moved_at: now,
            };
            let link_origin = arriving.link_origin;
            let sub_branches = arriving.subagent_branches;
            self.store.update_thread_metadata(&new_id, |meta| {
                meta.link_origin = Some(link_origin);
                meta.moved_from = Some(moved_from);
                meta.moved_subagent_branches = sub_branches;
            })?;

            if arriving.resume_on_arrival && !arriving.continuation_prompt.trim().is_empty() {
                if let Some(grant) =
                    crate::chat::orchestration::credential_grant(&self.app, &new_id)
                {
                    let _ = crate::chat::orchestration::enqueue_workspace_event(
                        &self.app,
                        &new_id,
                        &grant,
                        arriving.continuation_prompt.trim(),
                        &format!("handoff-continue:{}", arriving.handoff_id),
                    )
                    .await;
                }
            }

            let _ = self.app.emit(
                "kivio-peer-handoff-changed",
                json!({ "threadId": new_id, "state": "arrived" }),
            );
            Ok(new_id)
        })
    }

    fn adopt_fenced_thread<'a>(
        &'a self,
        thread_id: &'a str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<bool, String>> + Send + 'a>>
    {
        Box::pin(async move {
            let _ = crate::chat::storage::load_conversation(&self.app, thread_id)?;
            let existing = self
                .store
                .get_thread_metadata(thread_id)
                .unwrap_or_default();
            if existing.link_origin.is_none() {
                return Err("This conversation did not arrive from a linked environment.".into());
            }
            let mut changed = false;
            self.store.update_thread_metadata(thread_id, |meta| {
                if let Some(origin) = meta.link_origin.as_mut() {
                    if origin.fenced {
                        origin.fenced = false;
                        changed = true;
                    }
                }
            })?;
            if changed {
                let _ = self.app.emit(
                    "kivio-peer-handoff-changed",
                    json!({ "threadId": thread_id, "state": "adopted" }),
                );
            }
            Ok(changed)
        })
    }
}

// ============================================================================
// AppHandle Service Lifecycle, Fencing Lookups & Tauri Commands
// ============================================================================

fn load_service_for_app(app: &AppHandle) -> Result<Arc<PeerHandoffService>, String> {
    let data_dir = app
        .path()
        .app_data_dir()
        .map_err(|e| format!("app_data_dir unavailable: {e}"))?;
    let kivio_link_dir = data_dir.join("kivio_link");
    let store = PeerLinkStore::load_or_init(kivio_link_dir, default_machine_label())?;

    let app_for_tasks = app.clone();
    let task_resolver = Arc::new(move |link_id: Uuid, job_id: Uuid| {
        let server = app_for_tasks.try_state::<crate::app_mcp::KivioServer>()?;
        server.resolve_peer_host_job(link_id, job_id)
    });
    let thread_backend: Arc<dyn ThreadReadBackend> =
        Arc::new(AppThreadReadBackend::new(app.clone(), Some(task_resolver)));
    let handoff_backend: Arc<dyn HandoffHostBackend> =
        Arc::new(AppHandoffHostBackend::new(app.clone(), store.clone()));

    let service = PeerHandoffService::from_store(
        store,
        RelayTimingConfig::default(),
        thread_backend,
        handoff_backend,
    );

    let app_for_actions = app.clone();
    service.set_action_dispatcher(Arc::new(move |admitted, payload| {
        let app = app_for_actions.clone();
        Box::pin(async move {
            let server = app.state::<crate::app_mcp::KivioServer>();
            server
                .dispatch_incoming_peer_action(&app, admitted, payload)
                .await
        })
    }));
    Ok(service)
}

pub fn ensure_service(app: &AppHandle) -> Result<Arc<PeerHandoffService>, String> {
    if let Some(existing) = app.try_state::<Arc<PeerHandoffService>>() {
        return Ok(Arc::clone(&existing));
    }
    app.manage(load_service_for_app(app)?);
    Ok(Arc::clone(&app.state::<Arc<PeerHandoffService>>()))
}

/// Forwards live `ChatProtocolEvent` frames to connected `/peer/v1/thread-stream` SSE subscribers.
pub fn observe_protocol<R: crate::host::Runtime>(
    app: &AppHandle<R>,
    event: &crate::chat::protocol::ChatProtocolEvent,
) {
    if let Some(svc) = app.try_state::<Arc<PeerHandoffService>>() {
        svc.event_hub().publish_chat_protocol_event(event);
    }
    if let Some(server) = app.try_state::<crate::app_mcp::KivioServer>() {
        server.publish_peer_protocol_event(event);
    }
}

/// Resolves the effective fencing `ConversationLinkOrigin` of `conversation_id` or any of its
/// delegating ancestors in `OrchestrationQueue`.
pub fn resolve_fencing_origin_in_app(
    app: &AppHandle,
    conversation_id: &str,
) -> Result<Option<ConversationLinkOrigin>, String> {
    let Some(svc) = app
        .try_state::<Arc<PeerHandoffService>>()
        .map(|s| Arc::clone(&s))
        .or_else(|| ensure_service(app).ok())
    else {
        return Ok(None);
    };
    let store = svc.store();
    if let Some(origin) = store
        .get_thread_metadata(conversation_id)
        .and_then(|m| m.link_origin)
        .filter(|o| o.is_fenced())
    {
        return Ok(Some(origin));
    }
    let Some(queue) = app.try_state::<crate::chat::orchestration_queue::OrchestrationQueue>()
    else {
        return Ok(None);
    };
    let mut visited = HashSet::from([conversation_id.to_owned()]);
    let mut current_id = conversation_id.to_owned();
    while let Some(parent_id) = queue.owner(&current_id) {
        if !visited.insert(parent_id.clone()) {
            break;
        }
        if let Some(origin) = store
            .get_thread_metadata(&parent_id)
            .and_then(|m| m.link_origin)
            .filter(|o| o.is_fenced())
        {
            return Ok(Some(origin));
        }
        current_id = parent_id;
    }
    Ok(None)
}

/// Resolves the `ConversationLinkOrigin` (fenced or unfenced) of `conversation_id` or any
/// delegating ancestor in `OrchestrationQueue`.
pub fn resolve_effective_link_origin_in_app(
    app: &AppHandle,
    conversation_id: &str,
) -> Option<ConversationLinkOrigin> {
    let svc = app
        .try_state::<Arc<PeerHandoffService>>()
        .map(|s| Arc::clone(&s))
        .or_else(|| ensure_service(app).ok())?;
    let store = svc.store();
    if let Some(origin) = store
        .get_thread_metadata(conversation_id)
        .and_then(|m| m.link_origin)
    {
        return Some(origin);
    }
    let queue = app.try_state::<crate::chat::orchestration_queue::OrchestrationQueue>()?;
    let mut visited = HashSet::from([conversation_id.to_owned()]);
    let mut current_id = conversation_id.to_owned();
    while let Some(parent_id) = queue.owner(&current_id) {
        if !visited.insert(parent_id.clone()) {
            break;
        }
        if let Some(origin) = store
            .get_thread_metadata(&parent_id)
            .and_then(|m| m.link_origin)
        {
            return Some(origin);
        }
        current_id = parent_id;
    }
    None
}

pub fn thread_moved_to_in_app(
    app: &AppHandle,
    conversation_id: &str,
) -> Option<ConversationMovedTarget> {
    let svc = app
        .try_state::<Arc<PeerHandoffService>>()
        .map(|s| Arc::clone(&s))
        .or_else(|| ensure_service(app).ok())?;
    svc.store()
        .get_thread_metadata(conversation_id)
        .and_then(|m| m.moved_to)
}

pub fn attach_thread_peer_metadata(app: &AppHandle, conversation_id: &str, json_obj: &mut Value) {
    let Some(svc) = app
        .try_state::<Arc<PeerHandoffService>>()
        .map(|s| Arc::clone(&s))
        .or_else(|| ensure_service(app).ok())
    else {
        return;
    };
    let Some(meta) = svc.store().get_thread_metadata(conversation_id) else {
        return;
    };
    let Some(map) = json_obj.as_object_mut() else {
        return;
    };
    if let Some(origin) = meta.link_origin {
        if let Ok(v) = serde_json::to_value(origin) {
            map.insert("link_origin".into(), v);
        }
    }
    if let Some(moved_to) = meta.moved_to {
        if let Ok(v) = serde_json::to_value(moved_to) {
            map.insert("moved_to".into(), v);
        }
    }
    if let Some(moved_from) = meta.moved_from {
        if let Ok(v) = serde_json::to_value(moved_from) {
            map.insert("moved_from".into(), v);
        }
    }
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn kivio_peer_client_pairing(
    app: AppHandle,
    input: PeerClientPairingInput,
) -> Result<PeerClientPairingResult, String> {
    let svc = ensure_service(&app)?;
    svc.request_client_pairing(input).await
}

#[derive(Debug, Deserialize)]
#[serde(
    tag = "action",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum PeerThreadRelayCommandAction {
    Subscribe {
        #[serde(default)]
        subscription_id: Option<String>,
        environment_id: Uuid,
        thread_id: String,
    },
    Unsubscribe {
        subscription_id: String,
    },
    History {
        environment_id: Uuid,
        thread_id: String,
        #[serde(default)]
        cursor: Option<String>,
        #[serde(default)]
        limit: Option<usize>,
    },
    Item {
        environment_id: Uuid,
        thread_id: String,
        item_id: String,
    },
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn kivio_peer_thread_relay(
    app: AppHandle,
    action: PeerThreadRelayCommandAction,
) -> Result<Value, String> {
    let svc = ensure_service(&app)?;
    match action {
        PeerThreadRelayCommandAction::Subscribe {
            subscription_id,
            environment_id,
            thread_id,
        } => {
            let sub_id = subscription_id
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| format!("peer_sub_{}", Uuid::new_v4().simple()));
            let app_emit = app.clone();
            let (id, label, snapshot) = svc
                .relay_client()
                .subscribe_for_client(
                    sub_id,
                    environment_id,
                    thread_id,
                    Arc::new(move |payload| {
                        let _ = app_emit.emit("kivio-peer-thread-stream", payload);
                    }),
                )
                .await
                .map_err(|e| e.message)?;
            Ok(json!({
                "subscriptionId": id,
                "label": label,
                "snapshot": snapshot,
            }))
        }
        PeerThreadRelayCommandAction::Unsubscribe { subscription_id } => {
            let stopped = svc.relay_client().unsubscribe_client(&subscription_id);
            Ok(json!({ "stopped": stopped }))
        }
        PeerThreadRelayCommandAction::History {
            environment_id,
            thread_id,
            cursor,
            limit,
        } => {
            let page = svc
                .relay_client()
                .fetch_history_page(environment_id, &thread_id, cursor.as_deref(), limit)
                .await
                .map_err(|e| e.message)?;
            serde_json::to_value(page).map_err(|e| e.to_string())
        }
        PeerThreadRelayCommandAction::Item {
            environment_id,
            thread_id,
            item_id,
        } => {
            let detail = svc
                .relay_client()
                .fetch_item_detail(environment_id, &thread_id, &item_id)
                .await
                .map_err(|e| e.message)?;
            serde_json::to_value(detail).map_err(|e| e.to_string())
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(
    tag = "action",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum PeerHandoffCommandAction {
    Options {
        thread_id: String,
    },
    Start(ThreadHandoffStartInput),
    Cancel {
        thread_id: String,
        #[serde(default)]
        handoff_id: Option<String>,
    },
    Adopt {
        thread_id: String,
    },
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn kivio_peer_handoff(
    app: AppHandle,
    action: PeerHandoffCommandAction,
) -> Result<Value, String> {
    let svc = ensure_service(&app)?;
    match action {
        PeerHandoffCommandAction::Options { thread_id } => {
            let opts = svc.handoff().options(&thread_id).await?;
            serde_json::to_value(opts).map_err(|e| e.to_string())
        }
        PeerHandoffCommandAction::Start(input) => {
            let status = svc.handoff().start(input).await?;
            serde_json::to_value(status).map_err(|e| e.to_string())
        }
        PeerHandoffCommandAction::Cancel {
            thread_id,
            handoff_id,
        } => {
            let cancelled = svc.handoff().cancel(&thread_id, handoff_id.as_deref())?;
            Ok(json!({ "cancelled": cancelled }))
        }
        PeerHandoffCommandAction::Adopt { thread_id } => {
            let adopted = svc.handoff().adopt(&thread_id).await?;
            Ok(json!({ "adopted": adopted, "threadId": thread_id }))
        }
    }
}

#[cfg(test)]
mod app_tests {
    use super::*;
    use kivio_work::peer_handoff::test_support::{spawn_peer_node, TestPeerNode};
    use std::time::Duration;

    #[tokio::test(flavor = "multi_thread", worker_threads = 3)]
    async fn linked_bots_return_to_the_sending_topic_without_a_ui() {
        use crate::{
            bots::{
                tools::{execute_bot_tool, BOT_SEND_TOOL},
                types::BotCreateInput,
                Bots,
            },
            chat::{
                agent::loop_::tests::{test_provider, MockModelServer, MockResponse},
                orchestration_queue::OrchestrationQueue,
                repository::{repository, ConversationRepository},
                storage::load_conversation,
            },
            host::{AppHandle, Manager},
            state::{test_app_state, AppState},
        };
        async fn setup(node: &TestPeerNode, reply: &str) -> (AppHandle, String, MockModelServer) {
            let model = MockModelServer::start(vec![MockResponse::Sse(vec![
                json!({"choices":[{"delta":{"content":reply},"finish_reason":"stop"}]}).to_string(),
                "[DONE]".into(),
            ])]);
            let provider = test_provider(&model.base_url);
            let root = node.temp.path();
            let app = AppHandle::new(root.join("app"));
            app.manage(Arc::clone(&node.service));
            app.manage(test_app_state());
            app.manage(ConversationRepository::default());
            app.manage(OrchestrationQueue::load(&root.join("queue")).unwrap());
            app.manage(
                crate::scheduled_tasks::ScheduledTasks::load(root.join("schedules")).unwrap(),
            );
            app.manage(Bots::load(root.join("bots")).unwrap());
            app.manage(crate::app_mcp::KivioServer::default());
            let bot = crate::bots::service(&app)
                .store
                .create_bot(BotCreateInput {
                    name: "Reviewer".into(),
                    ..Default::default()
                })
                .unwrap()
                .0;
            let chat = serde_json::from_value(json!({
                "id":"conv_bot","title":bot.name,"bot_id":bot.id,"provider_id":provider.id,"model":"test-model",
                "messages":[],"created_at":1,"updated_at":1
            }))
            .unwrap();
            repository(&app).create(&app, chat).await.unwrap();
            crate::bots::service(&app)
                .store
                .set_home_conversation_id(&bot.id, "conv_bot")
                .unwrap();
            app.state::<AppState>().update_settings_for_test(|s| {
                s.providers = vec![provider];
                s.chat_completion_notifications = false;
            });
            let host = app.clone();
            node.service
                .set_action_dispatcher(Arc::new(move |link, payload| {
                    let app = host.clone();
                    Box::pin(async move {
                        app.state::<crate::app_mcp::KivioServer>()
                            .dispatch_incoming_peer_action(&app, link, payload)
                            .await
                    })
                }));
            crate::bots::peer::spawn_delivery_worker(app.clone());
            (app, bot.id, model)
        }
        let a = spawn_peer_node("sender", RelayTimingConfig::default()).await;
        let b = spawn_peer_node("receiver", RelayTimingConfig::default()).await;
        let (source, _, sender_model) = setup(&a, "Received the result").await;
        let (_destination, bot, receiver_model) = setup(&b, "Verified on B").await;
        let env = b.service.store().environment_id();
        let invite = b
            .service
            .store()
            .create_invite(
                PeerAccessLevel::FullAccess,
                None,
                "receiver".into(),
                None,
                vec![b.base_url.clone()],
            )
            .unwrap();
        a.service
            .store()
            .link_peer(
                PeerLinkCreateInput {
                    url: b.base_url.clone(),
                    alternate_urls: vec![],
                    pairing_code: invite.code,
                    access: PeerAccessLevel::FullAccess,
                    expected_environment_id: Some(env),
                    expected_label: None,
                },
                false,
            )
            .await
            .unwrap();
        let list = execute_bot_tool(
            &source,
            "conv_bot",
            BOT_SEND_TOOL,
            &json!({"action":"list"}),
        )
        .await
        .unwrap();
        assert_eq!(list["linkedEnvironments"][0]["environment_id"], json!(env));
        let directory = execute_bot_tool(
            &source,
            "conv_bot",
            BOT_SEND_TOOL,
            &json!({"action":"list","environment_id":env}),
        )
        .await
        .unwrap();
        assert_eq!(directory["bots"][0]["id"], bot);
        let sender = LinkedSenderThread {
            environment_id: a.service.store().environment_id().to_string(),
            thread_id: "conv_bot".into(),
            title: "Reviewer".into(),
        };
        let denied = crate::app_mcp::peers::post_persistent_peer_action(
            a.service.store(),
            env,
            &crate::app_mcp::peers::Action::Bot {
                request: crate::bots::remote::Request::Directory,
            },
            Some(PeerAccessLevel::ReadOnly),
            Some(&sender),
        )
        .await;
        assert!(denied.is_err());

        let mut input = json!({
            "action":"send", "environment_id":env, "to":bot, "purpose":"handoff",
            "subject":"check", "body":"Check the build", "operation_key":"one"
        });
        for _ in 0..2 {
            let result = execute_bot_tool(&source, "conv_bot", BOT_SEND_TOOL, &input)
                .await
                .unwrap();
            assert_eq!(result["status"], "pending");
        }
        input["body"] = json!("Different task");
        assert!(execute_bot_tool(&source, "conv_bot", BOT_SEND_TOOL, &input)
            .await
            .is_err());
        tokio::time::timeout(Duration::from_secs(25), async {
            loop {
                let thread = load_conversation(&source, "conv_bot").unwrap();
                if thread
                    .messages
                    .iter()
                    .any(|m| m.role == "assistant" && m.content.contains("Received the result"))
                {
                    assert!(thread
                        .messages
                        .iter()
                        .any(|m| m.role == "user" && m.content.contains("Verified on B")));
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(sender_model.captured_bodies().len(), 1);
        assert_eq!(receiver_model.captured_bodies().len(), 1);
        input["operation_key"] = json!("bounce");
        let bounce = execute_bot_tool(&source, "conv_bot", BOT_SEND_TOOL, &input)
            .await
            .unwrap_err();
        assert!(bounce.contains("循环转交"));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn bot_send_local_environment_normalization_schema_gating_and_diagnostics() {
        use crate::{
            bots::{
                tools::{
                    append_tools, execute_bot_tool, mcp_definitions_for_conversation, BOT_SEND_TOOL,
                },
                types::BotCreateInput,
                Bots,
            },
            chat::{
                orchestration_queue::OrchestrationQueue,
                repository::{repository, ConversationRepository},
            },
            host::{AppHandle, Manager},
            state::test_app_state,
        };

        let a = spawn_peer_node("local-host", RelayTimingConfig::default()).await;
        let b = spawn_peer_node("remote-host", RelayTimingConfig::default()).await;
        let root = a.temp.path();
        let app = AppHandle::new(root.join("app"));
        app.manage(Arc::clone(&a.service));
        app.manage(test_app_state());
        app.manage(ConversationRepository::default());
        app.manage(OrchestrationQueue::load(&root.join("queue")).unwrap());
        app.manage(Bots::load(root.join("bots")).unwrap());
        app.manage(crate::app_mcp::KivioServer::default());

        let store = &crate::bots::service(&app).store;
        let cto = store
            .create_bot(BotCreateInput {
                name: "CTO".into(),
                ..Default::default()
            })
            .unwrap()
            .0;
        let monitor = store
            .create_bot(BotCreateInput {
                name: "监控喵".into(),
                ..Default::default()
            })
            .unwrap()
            .0;
        for (bot, id) in [(&cto, "conv_cto"), (&monitor, "conv_monitor")] {
            let chat = serde_json::from_value(json!({
                "id": id,
                "title": bot.name,
                "bot_id": bot.id,
                "provider_id": "",
                "model": "",
                "messages": [],
                "created_at": 1,
                "updated_at": 1
            }))
            .unwrap();
            repository(&app).create(&app, chat).await.unwrap();
            store.set_home_conversation_id(&bot.id, id).unwrap();
        }

        // 1. With zero linked peers, tool schema omits `environment_id` in both native and MCP defs.
        let mut native_tools = Vec::new();
        append_tools(&app, "conv_cto", false, &mut native_tools);
        let send_tool = native_tools
            .iter()
            .find(|t| t.name == BOT_SEND_TOOL)
            .expect("bot_send mounted");
        assert!(send_tool.input_schema["properties"]
            .get("environment_id")
            .is_none());
        let mcp_defs = mcp_definitions_for_conversation(&app, "conv_cto", true);
        let mcp_send = mcp_defs
            .iter()
            .find(|d| d["name"] == BOT_SEND_TOOL)
            .expect("mcp bot_send mounted");
        assert!(mcp_send["inputSchema"]["properties"]
            .get("environment_id")
            .is_none());

        // 2. Local Bot sends succeed when `environment_id` is null, blank, "local", or self UUID (snake & camelCase).
        let self_env = a.service.store().environment_id();
        for (idx, extra) in [
            json!({"environment_id": null}),
            json!({"environment_id": ""}),
            json!({"environment_id": "local"}),
            json!({"environment_id": self_env}),
            json!({"environmentId": self_env}),
        ]
        .into_iter()
        .enumerate()
        {
            let mut payload = json!({
                "action": "send",
                "to": "监控喵",
                "purpose": "question",
                "subject": format!("巡检请求 {idx}"),
                "body": format!("请检查监控告警 #{idx}"),
                "operation_key": format!("local-norm-{idx}")
            });
            payload
                .as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            let receipt = execute_bot_tool(&app, "conv_cto", BOT_SEND_TOOL, &payload)
                .await
                .unwrap_or_else(|e| panic!("case {idx} failed unexpectedly: {e}"));
            assert_eq!(receipt["toBotId"], monitor.id);
        }

        // 3. Passing an unknown remote UUID for a local Bot name must NOT redirect locally,
        //    and must give actionable local-Bot guidance instead of an opaque error.
        let bogus_env = Uuid::new_v4();
        let err = execute_bot_tool(
            &app,
            "conv_cto",
            BOT_SEND_TOOL,
            &json!({
                "action": "send",
                "environment_id": bogus_env,
                "to": "监控喵",
                "purpose": "question",
                "subject": "巡检",
                "body": "状态如何",
                "operation_key": "bogus-env-op"
            }),
        )
        .await
        .unwrap_err();
        assert!(err.starts_with("该设备没有可用的完整宿主连接"));
        assert!(err.contains("监控喵"));
        assert!(err.contains("省略 environment_id"));

        // 4. Restricted (WorkspaceWrite) persistent link keeps `environment_id` out of schema
        //    and explains the exact access-level mismatch when invoked.
        let remote_env = b.service.store().environment_id();
        let restricted_invite = b
            .service
            .store()
            .create_invite(
                PeerAccessLevel::WorkspaceWrite,
                None,
                "remote-host".into(),
                None,
                vec![b.base_url.clone()],
            )
            .unwrap();
        a.service
            .store()
            .link_peer(
                PeerLinkCreateInput {
                    url: b.base_url.clone(),
                    alternate_urls: vec![],
                    pairing_code: restricted_invite.code,
                    access: PeerAccessLevel::WorkspaceWrite,
                    expected_environment_id: Some(remote_env),
                    expected_label: None,
                },
                false,
            )
            .await
            .unwrap();
        let mut restricted_tools = Vec::new();
        append_tools(&app, "conv_cto", false, &mut restricted_tools);
        let restricted_send = restricted_tools
            .iter()
            .find(|t| t.name == BOT_SEND_TOOL)
            .unwrap();
        assert!(restricted_send.input_schema["properties"]
            .get("environment_id")
            .is_none());
        let restricted_err = execute_bot_tool(
            &app,
            "conv_cto",
            BOT_SEND_TOOL,
            &json!({
                "action": "list",
                "environmentId": remote_env
            }),
        )
        .await
        .unwrap_err();
        assert!(restricted_err.starts_with("该设备没有可用的完整宿主连接"));
        assert!(restricted_err.contains("workspace_write"));

        // 5. Upgrading to a FullAccess persistent link exposes `environment_id` in the schema.
        let full_invite = b
            .service
            .store()
            .create_invite(
                PeerAccessLevel::FullAccess,
                None,
                "remote-host".into(),
                None,
                vec![b.base_url.clone()],
            )
            .unwrap();
        a.service
            .store()
            .link_peer(
                PeerLinkCreateInput {
                    url: b.base_url.clone(),
                    alternate_urls: vec![],
                    pairing_code: full_invite.code,
                    access: PeerAccessLevel::FullAccess,
                    expected_environment_id: Some(remote_env),
                    expected_label: None,
                },
                false,
            )
            .await
            .unwrap();
        let mut full_tools = Vec::new();
        append_tools(&app, "conv_cto", false, &mut full_tools);
        let full_send = full_tools.iter().find(|t| t.name == BOT_SEND_TOOL).unwrap();
        assert!(full_send.input_schema["properties"]
            .get("environment_id")
            .is_some());

        // 6. Unified bot_send(action="reply"): DM accepts request_id + reply_kind (or omitted kind),
        //    and peer work request accepts reply_to + kind (or omitted kind).
        let dm_question = execute_bot_tool(
            &app,
            "conv_cto",
            BOT_SEND_TOOL,
            &json!({
                "action": "send",
                "to": "监控喵",
                "purpose": "question",
                "subject": "统一回复参数测试",
                "body": "请汇报系统负载",
                "operation_key": "unified-dm-q1"
            }),
        )
        .await
        .unwrap();
        let dm_id = dm_question["messageId"].as_str().unwrap().to_string();
        assert!(dm_id.starts_with("msg_dm_"));
        let dm_reply = execute_bot_tool(
            &app,
            "conv_monitor",
            BOT_SEND_TOOL,
            &json!({
                "action": "reply",
                "request_id": dm_id,
                "reply_kind": "completed",
                "body": "系统负载正常，CPU 18%"
            }),
        )
        .await
        .unwrap();
        assert_eq!(dm_reply["status"], "saved");
        assert_eq!(dm_reply["toBotId"], cto.id);

        // Create an ordinary work conversation consultation (`msg_peer_*`) to 监控喵,
        // then reply using DM-style `reply_to` + `kind: "answer"`.
        let work_chat = serde_json::from_value(json!({
            "id": "conv_work_consult",
            "title": "发布检查",
            "provider_id": "",
            "model": "",
            "messages": [],
            "created_at": 1,
            "updated_at": 1
        }))
        .unwrap();
        repository(&app).create(&app, work_chat).await.unwrap();
        let consult = execute_bot_tool(
            &app,
            "conv_work_consult",
            BOT_SEND_TOOL,
            &json!({
                "action": "send",
                "to": "监控喵",
                "purpose": "question",
                "subject": "确认告警",
                "body": "现在是否有未消除告警？"
            }),
        )
        .await
        .unwrap();
        let peer_id = consult["messageId"].as_str().unwrap().to_string();
        assert!(peer_id.starts_with("msg_peer_"));
        let peer_reply = execute_bot_tool(
            &app,
            "conv_monitor",
            BOT_SEND_TOOL,
            &json!({
                "action": "reply",
                "reply_to": peer_id,
                "kind": "answer",
                "body": "当前零告警，可以发布。"
            }),
        )
        .await
        .unwrap();
        assert_eq!(peer_reply["receiptKind"], "work_reply");
        assert_eq!(peer_reply["replyKind"], "completed");
        assert_eq!(peer_reply["requestId"], peer_id);
    }
}
