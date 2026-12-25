//! Thin host projection & model-probe adapter over `kivio_external_agents::context`.

use std::path::Path;

pub use kivio_external_agents::context::{
    apply_external_context_event, cli_reported_context_tokens, context_window_for_external_model,
    parse_context_window_label, reset_changed_external_meter, ExternalSessionUsage,
    CONTEXT_SOURCE_BUILTIN, CONTEXT_SOURCE_EXTERNAL, TOKEN_COUNT_CLI, TOKEN_COUNT_ESTIMATED,
    TOKEN_COUNT_PROVIDER_REPORTED,
};
use kivio_external_agents::context::{
    context_state_from_reading, external_runtime, has_settled_context,
    invalidate_external_history_meter_state, read_external_measurement, uses_grok_session_default,
    ExternalContextConversation, ExternalContextMessage,
};

use crate::chat::model::ModelUsage;
use crate::chat::types::{Conversation, ConversationContextState};
use crate::external_agents::registry::get_agent_def;
use crate::external_agents::types::RuntimeModelOption;

fn project_conversation(conversation: &Conversation) -> ExternalContextConversation {
    ExternalContextConversation {
        id: conversation.id.clone(),
        project_id: conversation.project_id.clone(),
        agent_runtime: conversation.agent_runtime.clone(),
        context_state: conversation.context_state.clone(),
        messages: conversation
            .messages
            .iter()
            .map(|message| ExternalContextMessage {
                id: message.id.clone(),
                role: message.role.clone(),
                content: message.content.clone(),
                usage: message.usage.clone(),
            })
            .collect(),
    }
}

pub fn collect_external_session_usage(
    conversation: &Conversation,
    agent_id: &str,
    wire_session: Option<(&Path, Option<&str>)>,
) -> ExternalSessionUsage {
    let projected = project_conversation(conversation);
    kivio_external_agents::context::collect_external_session_usage(
        &projected,
        agent_id,
        wire_session,
    )
}

pub(crate) fn invalidate_external_history_meter(conversation: &mut Conversation) {
    invalidate_external_history_meter_state(
        &mut conversation.context_state,
        &conversation.agent_runtime,
    );
}

pub fn compute_external_context_state(
    conversation: &Conversation,
    agent_id: &str,
    model: &str,
    detected_models: Option<&[RuntimeModelOption]>,
    compact_usage: Option<&ModelUsage>,
    wire_session: Option<(&Path, Option<&str>)>,
) -> ConversationContextState {
    let projected = project_conversation(conversation);
    kivio_external_agents::context::compute_external_context_state(
        &projected,
        agent_id,
        model,
        detected_models,
        compact_usage,
        wire_session,
    )
}

/// Use the same cached model discovery as the picker for a missing capacity.
pub async fn compute_external_context_state_with_probe(
    app: &crate::host::AppHandle,
    state: &crate::state::AppState,
    conversation: &Conversation,
    work_dir: &Path,
) -> ConversationContextState {
    let projected = project_conversation(conversation);
    let (agent_id, model) = external_runtime(&projected);
    let native_id = kimi_meter_session(app, &projected, agent_id, None);
    let reading = read_external_measurement(
        &projected,
        agent_id,
        model,
        None,
        Some((work_dir, native_id.as_deref())),
    );
    let def = get_agent_def(agent_id)
        .filter(|_| reading.needs_model_capacity() && !uses_grok_session_default(agent_id, model));
    let catalog = if let Some(def) = def {
        super::commands::discover_agent_models(
            app,
            state,
            def,
            Some(&conversation.id),
            None,
            false,
            false,
        )
        .await
        .ok()
        .map(|(catalog, _, _)| catalog.models)
    } else {
        None
    };
    context_state_from_reading(&projected, agent_id, model, catalog.as_deref(), reading)
}

pub(crate) fn compute_cached_external_context_state(
    app: &crate::host::AppHandle,
    conversation: &Conversation,
    compact_usage: Option<&ModelUsage>,
    models: Option<&[RuntimeModelOption]>,
    work_dir: Option<&Path>,
) -> ConversationContextState {
    let projected = project_conversation(conversation);
    let (agent_id, model) = external_runtime(&projected);
    let native_id = kimi_meter_session(app, &projected, agent_id, compact_usage);
    kivio_external_agents::context::compute_external_context_state(
        &projected,
        agent_id,
        model,
        models,
        compact_usage,
        work_dir.map(|cwd| (cwd, native_id.as_deref())),
    )
}

fn kimi_meter_session(
    app: &crate::host::AppHandle,
    conversation: &ExternalContextConversation,
    agent_id: &str,
    compact_usage: Option<&ModelUsage>,
) -> Option<String> {
    (agent_id == "kimi" && !has_settled_context(conversation, compact_usage))
        .then(|| super::session::bound_native_session_id(app, &conversation.id))
        .flatten()
}
