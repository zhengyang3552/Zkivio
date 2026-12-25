//! Thin host persistence & repository orchestration over `kivio_external_agents::session`.

use std::path::{Path, PathBuf};

use uuid::Uuid;

use crate::external_agents::types::ExternalAgentSession;
use crate::host::{AppHandle, Manager};

pub use kivio_external_agents::session::{
    acp, acp_terminal, claude_init, claude_stream, codex_app_server, codex_goal, dsh_jsonrpc, live,
    native_prompt_matches, native_rewind_point, pi_rpc, pick_bound_native_session_id,
    stable_prompt_hash, AgentResumeContext, HistoryAttempt, LiveSessionHandle, NativeRewindPoint,
    MCP_TOOL_APPROVAL,
};

pub(crate) mod handoff;

fn app_data_root(app: &AppHandle) -> Result<PathBuf, String> {
    app.path()
        .app_data_dir()
        .map_err(|e| format!("app_data_dir unavailable: {e}"))
}

pub(super) fn sessions_dir(app: &AppHandle) -> Result<PathBuf, String> {
    kivio_external_agents::session::sessions_dir_in(&app_data_root(app)?)
}

pub fn load_session(app: &AppHandle, conversation_id: &str) -> Option<ExternalAgentSession> {
    let root = app_data_root(app).ok()?;
    kivio_external_agents::session::load_session_in(&root, conversation_id)
}

pub fn save_session(app: &AppHandle, session: &ExternalAgentSession) -> Result<(), String> {
    kivio_external_agents::session::save_session_in(&app_data_root(app)?, session)
}

pub fn resolve_agent_resume_context(
    app: &AppHandle,
    conversation_id: &str,
    agent_id: &str,
    resumes_via_cli: bool,
    instructions: &str,
    current_model: Option<&str>,
) -> AgentResumeContext {
    let Ok(root) = app_data_root(app) else {
        return AgentResumeContext {
            resume_session_id: None,
            new_session_id: resumes_via_cli.then(|| Uuid::new_v4().to_string()),
            is_resuming: false,
            stored_stable_prompt_hash: None,
            skip_instructions: false,
            recorded_prompt_stale: false,
            delivered_model: current_model
                .map(str::trim)
                .filter(|s| !s.is_empty() && *s != "default")
                .map(str::to_string),
        };
    };
    kivio_external_agents::session::resolve_agent_resume_context_in(
        &root,
        conversation_id,
        agent_id,
        resumes_via_cli,
        instructions,
        current_model,
    )
}

pub fn replace_stored_session_id(
    app: &AppHandle,
    conversation_id: &str,
    agent_id: &str,
    session_id: &str,
) {
    if let Ok(root) = app_data_root(app) {
        kivio_external_agents::session::replace_stored_session_id_in(
            &root,
            conversation_id,
            agent_id,
            session_id,
        );
    }
}

pub fn runtime_locked(app: &AppHandle, conversation: &crate::chat::Conversation) -> bool {
    crate::external_agents::import::has_import_record(app, &conversation.id)
}

pub(crate) fn has_native_context(
    app: &AppHandle,
    conversation: &crate::chat::Conversation,
) -> bool {
    conversation.runtime_locked
        || conversation.external_history.is_some()
        || conversation.external_cwd.is_some()
        || load_session(app, &conversation.id).is_some()
        || load_live_handle(app, &conversation.id).is_some()
}

pub fn has_legacy_rewind(app: &AppHandle, conversation_id: &str) -> bool {
    app_data_root(app).is_ok_and(|root| {
        kivio_external_agents::session::has_legacy_rewind_in(&root, conversation_id)
    })
}

pub fn clear_history_rewound(app: &AppHandle, conversation_id: &str) {
    if let Ok(root) = app_data_root(app) {
        kivio_external_agents::session::clear_history_rewound_in(&root, conversation_id);
    }
}

pub fn forget_native_session(app: &AppHandle, conversation_id: &str) -> Result<(), String> {
    kivio_external_agents::session::forget_native_session_in(&app_data_root(app)?, conversation_id)
}

pub async fn begin_history_delivery(
    app: &AppHandle,
    conversation_id: &str,
    transition_id: &str,
    generation: u64,
    native_id: &str,
) -> Result<HistoryAttempt, String> {
    use crate::chat::types::ExternalHistoryDelivery;
    if native_id.trim().is_empty() {
        return Err("Native session identity is unavailable".into());
    }
    let attempt = HistoryAttempt {
        transition_id: transition_id.into(),
        native_id: native_id.into(),
        attempt_id: Uuid::new_v4().to_string(),
        generation,
    };
    crate::chat::repository::repository(app)
        .mutate(app, conversation_id, |latest| {
            if !app
                .state::<crate::state::AppState>()
                .chat_runtime()
                .is_generation_active(conversation_id, generation)
            {
                return Err("cancelled".into());
            }
            let history = latest
                .external_history
                .as_ref()
                .filter(|history| history.id == transition_id)
                .ok_or_else(|| "External history transition changed".to_string())?;
            history.prefix(latest)?;
            if matches!(
                &history.delivery,
                ExternalHistoryDelivery::MayHaveSent {
                    native_id: previous,
                    ..
                } if previous == native_id
            ) {
                return Err(
                    "History delivery is uncertain; a fresh native session is required".into(),
                );
            }
            latest.external_history.as_mut().unwrap().delivery =
                ExternalHistoryDelivery::MayHaveSent {
                    native_id: attempt.native_id.clone(),
                    attempt_id: attempt.attempt_id.clone(),
                    generation,
                };
            Ok(())
        })
        .await
        .map_err(crate::chat::repository::repository_error)?;
    Ok(attempt)
}

pub fn settle_history_delivery(
    conversation: &mut crate::chat::Conversation,
    attempt: &HistoryAttempt,
) {
    use crate::chat::types::ExternalHistoryDelivery;
    if conversation
        .external_history
        .as_ref()
        .is_some_and(|history| {
            history.id == attempt.transition_id
                && matches!(
                    &history.delivery,
                    ExternalHistoryDelivery::MayHaveSent {
                        native_id,
                        attempt_id,
                        generation
                    } if native_id == &attempt.native_id
                        && attempt_id == &attempt.attempt_id
                        && generation == &attempt.generation
                )
        })
    {
        conversation.external_history = None;
    }
}

pub fn persist_delivered_session(
    app: &AppHandle,
    conversation_id: &str,
    agent_id: &str,
    resume_ctx: &AgentResumeContext,
    actual_session_id: Option<&str>,
    instructions: &str,
    is_slash: bool,
) -> Result<(), String> {
    kivio_external_agents::session::persist_delivered_session_in(
        &app_data_root(app)?,
        conversation_id,
        agent_id,
        resume_ctx,
        actual_session_id,
        instructions,
        is_slash,
    )
}

pub fn load_live_handle(app: &AppHandle, conversation_id: &str) -> Option<LiveSessionHandle> {
    let root = app_data_root(app).ok()?;
    kivio_external_agents::session::load_live_handle_in(&root, conversation_id)
}

/// Prefer the live handle (current binding); Claude's older `{conversation_id}.json` is fallback.
pub fn bound_native_session_id(app: &AppHandle, conversation_id: &str) -> Option<String> {
    let root = app_data_root(app).ok()?;
    kivio_external_agents::session::bound_native_session_id_in(&root, conversation_id)
}

pub fn find_live_binding_by_native_path(
    app: &AppHandle,
    native_path: &Path,
) -> Option<(String, LiveSessionHandle)> {
    let root = app_data_root(app).ok()?;
    kivio_external_agents::session::find_live_binding_by_native_path_in(&root, native_path)
}

pub fn save_live_handle(
    app: &AppHandle,
    conversation_id: &str,
    handle: &LiveSessionHandle,
) -> Result<(), String> {
    kivio_external_agents::session::save_live_handle_in(
        &app_data_root(app)?,
        conversation_id,
        handle,
    )
}

/// Called with the conversation storage lease held, before registering the actor.
pub(super) fn save_live_binding(
    app: &AppHandle,
    conversation_id: &str,
    handle: &LiveSessionHandle,
) -> Result<(), String> {
    kivio_external_agents::session::save_live_binding_in(
        &app_data_root(app)?,
        conversation_id,
        handle,
    )
}

pub fn clear_live_handle(app: &AppHandle, conversation_id: &str) {
    if let Ok(root) = app_data_root(app) {
        kivio_external_agents::session::clear_live_handle_in(&root, conversation_id);
    }
}

pub fn remove_all_bindings(app: &AppHandle, conversation_id: &str) -> Vec<String> {
    let Ok(root) = app_data_root(app) else {
        return Vec::new();
    };
    kivio_external_agents::session::remove_all_bindings_in(&root, conversation_id)
}
