//! Thin host assembly for `kivio-remote`'s `remote_web` HTTP/WS gateway and
//! shell projection observers.

mod backend;
pub(crate) mod commands;
pub(crate) mod push;

pub use kivio_remote::remote_web::{
    auth, policy, server, types, BoxRpcFuture, ExtensionRpcHandler, RemoteWebGateway, CHANGED_EVENT,
};

use std::sync::Arc;

use serde_json::json;
use uuid::Uuid;

use crate::chat::protocol::ChatProtocolEvent;
use crate::host::{AppHandle, Emitter, Manager};
use crate::kivio_link::ownership::ServerOwnershipGuard;
use crate::kivio_link::shell::ShellAggregateKind;

/// Attaches the host `RemoteBackend` and snapshot event listeners to `gateway`
/// so both desktop and headless `kivio up` share one setup.
pub(crate) fn attach_host_hooks(app: &AppHandle, gateway: &Arc<RemoteWebGateway>) {
    gateway.set_backend(Arc::new(backend::HostBackend(app.clone())));
    gateway.install_connector_session_revoker();
    let app_for_remote = app.clone();
    gateway.set_snapshot_listener(Arc::new(move |snap| {
        let _ = app_for_remote.emit(CHANGED_EVENT, snap);
    }));
    let app_for_link = app.clone();
    gateway
        .kivio_link()
        .connector()
        .set_snapshot_listener(Arc::new(move |snap| {
            crate::kivio_link::commands::emit_kivio_link_snapshot(&app_for_link, &snap);
        }));
}

// Durable work follows the session that authorized it, even after the
// controller closes. Never use an open socket as proof of continued access.
pub(crate) fn full_session_active(app: &AppHandle, id: Uuid) -> bool {
    app.try_state::<Arc<RemoteWebGateway>>()
        .is_some_and(|gateway| gateway.full_session_active(id))
}

pub(crate) fn install(app: &AppHandle) {
    let gateway = Arc::clone(app.state::<Arc<RemoteWebGateway>>().inner());
    attach_host_hooks(app, &gateway);
    crate::host::async_runtime::spawn(async move {
        gateway.start().await;
    });
}

pub(crate) fn shutdown(app: &AppHandle) -> Option<ServerOwnershipGuard> {
    if let Some(client) = app.try_state::<crate::kivio_link::ClientTunnels>() {
        crate::host::async_runtime::block_on(client.shutdown());
    }
    let gateway = app.try_state::<Arc<RemoteWebGateway>>()?;
    crate::host::async_runtime::block_on(gateway.stop())
}

pub(crate) fn observe_protocol<R: crate::host::Runtime>(
    app: &AppHandle<R>,
    event: &ChatProtocolEvent,
    summary: Option<kivio_host_core::chat_protocol::ChatConversationRunSummary>,
) {
    if let Some(gateway) = app.try_state::<Arc<RemoteWebGateway>>() {
        gateway.observe_protocol_with_summary(event, summary);
    }
}

fn build_shell_row_for_item(
    app: &AppHandle,
    item: &crate::chat::types::ConversationListItem,
    pinned_group_ids: &std::collections::HashSet<String>,
) -> crate::kivio_link::shell::ShellConversationRow {
    let queue = app.try_state::<crate::chat::orchestration_queue::OrchestrationQueue>();
    let parent_conversation_id = queue.as_ref().and_then(|q| q.delegation_owner(&item.id));
    let is_subagent = parent_conversation_id.is_some();
    let run_summary = app
        .try_state::<crate::state::AppState>()
        .map(|st| st.chat_protocol().conversation_run_summary(&item.id))
        .unwrap_or_default();
    let is_pinned = item.pinned || pinned_group_ids.contains(&item.id);
    let extra = serde_json::to_value(item).ok();
    crate::kivio_link::shell::ShellConversationRow {
        id: item.id.clone(),
        title: item.title.clone(),
        project_id: item.project_id.clone(),
        set_id: item.set_id.clone(),
        bot_id: item.bot_id.clone(),
        parent_conversation_id,
        is_subagent,
        is_running: run_summary.is_running,
        wait_kind: run_summary.wait_kind.map(str::to_owned),
        is_pinned,
        archived: item.archived,
        unread: queue.is_some_and(|q| q.is_marked_unread(&item.id)),
        updated_at: item.updated_at,
        created_at: item.created_at,
        model: (!item.model.is_empty()).then(|| item.model.clone()),
        provider_id: (!item.provider_id.is_empty()).then(|| item.provider_id.clone()),
        extra,
    }
}

/// Reconciles any conversations (`isRunning: true`) or bots (`runningCount > 0`)
/// left running in `shell_state.sqlite` across an unclean host exit or restart
/// before new turns begin.
pub(crate) async fn reconcile_shell_after_startup(
    app: &AppHandle,
    gateway: &Arc<RemoteWebGateway>,
) {
    match gateway
        .kivio_link()
        .shell()
        .stale_running_conversation_ids()
    {
        Ok(stale_ids) if !stale_ids.is_empty() => {
            let mut wanted = std::collections::HashSet::new();
            for stale_id in &stale_ids {
                if kivio_host_core::shell::is_bot_group_seat_conversation_id(stale_id) {
                    let _ = gateway.kivio_link().shell().record_event(
                        ShellAggregateKind::Conversation,
                        stale_id,
                        "conversation.deleted",
                        json!({ "id": stale_id, "deleted": true }),
                        false,
                        false,
                        false,
                    );
                } else {
                    wanted.insert(stale_id.clone());
                }
            }
            let existing = if wanted.is_empty() {
                Vec::new()
            } else {
                crate::chat::repository::repository(app)
                    .list_by_ids(app, wanted)
                    .await
                    .unwrap_or_default()
            };
            let existing_ids: std::collections::HashSet<String> =
                existing.iter().map(|item| item.id.clone()).collect();
            if !existing.is_empty() {
                record_shell_conversations_upserted(app, &existing);
            }
            for missing_id in stale_ids {
                if kivio_host_core::shell::is_bot_group_seat_conversation_id(&missing_id)
                    || existing_ids.contains(&missing_id)
                {
                    continue;
                }
                let _ = gateway.kivio_link().shell().record_event(
                    ShellAggregateKind::Conversation,
                    &missing_id,
                    "conversation.run_cancelled",
                    json!({
                        "id": missing_id,
                        "conversationId": missing_id,
                        "isRunning": false,
                        "status": "idle",
                        "waitKind": null,
                    }),
                    false,
                    false,
                    false,
                );
            }
        }
        Ok(_) => {}
        Err(err) => {
            eprintln!("Failed to scan stale running shell conversations: {err}");
        }
    }

    match gateway.kivio_link().shell().stale_running_bot_ids() {
        Ok(stale_bot_ids) if !stale_bot_ids.is_empty() => {
            let Some(bots) = crate::bots::try_service(app) else {
                return;
            };
            let Ok(snapshot) = bots.snapshot() else {
                return;
            };
            let by_id: std::collections::HashMap<&str, &crate::bots::types::BotSummary> = snapshot
                .bots
                .iter()
                .map(|summary| (summary.bot.id.as_str(), summary))
                .collect();
            for bot_id in stale_bot_ids {
                if let Some(summary) = by_id.get(bot_id.as_str()) {
                    if let Ok(payload) = serde_json::to_value(summary) {
                        let _ = gateway.kivio_link().shell().record_event(
                            ShellAggregateKind::Bot,
                            &bot_id,
                            "bot.updated",
                            payload,
                            false,
                            false,
                            true,
                        );
                    }
                } else {
                    record_shell_bot_deleted(app, &bot_id);
                }
            }
        }
        Ok(_) => {}
        Err(err) => {
            eprintln!("Failed to scan stale running shell bots: {err}");
        }
    }
}

pub(crate) fn record_shell_conversation_upserted(
    app: &AppHandle,
    item: &crate::chat::types::ConversationListItem,
    is_created: bool,
) {
    if kivio_host_core::shell::is_bot_group_seat_conversation_id(&item.id) {
        return;
    }
    let Some(gateway) = app.try_state::<Arc<RemoteWebGateway>>() else {
        return;
    };
    let pinned_group_ids: std::collections::HashSet<String> =
        crate::chat::storage::load_conversation_pins(app)
            .unwrap_or_default()
            .into_values()
            .flatten()
            .map(|pin| pin.id)
            .collect();
    let row = build_shell_row_for_item(app, item, &pinned_group_ids);
    let is_subagent_created = is_created && row.is_subagent && !row.archived;
    if let Ok(payload) = serde_json::to_value(&row) {
        let _ = gateway.kivio_link().shell().record_event(
            ShellAggregateKind::Conversation,
            &row.id,
            if is_created {
                "conversation.created"
            } else {
                "conversation.updated"
            },
            payload,
            false,
            is_subagent_created,
            true,
        );
    }
}

pub(crate) fn record_shell_conversations_upserted(
    app: &AppHandle,
    items: &[crate::chat::types::ConversationListItem],
) {
    if items.is_empty()
        || items
            .iter()
            .all(|item| kivio_host_core::shell::is_bot_group_seat_conversation_id(&item.id))
    {
        return;
    }
    let Some(gateway) = app.try_state::<Arc<RemoteWebGateway>>() else {
        return;
    };
    let pinned_group_ids: std::collections::HashSet<String> =
        crate::chat::storage::load_conversation_pins(app)
            .unwrap_or_default()
            .into_values()
            .flatten()
            .map(|pin| pin.id)
            .collect();
    for item in items {
        if kivio_host_core::shell::is_bot_group_seat_conversation_id(&item.id) {
            continue;
        }
        let row = build_shell_row_for_item(app, item, &pinned_group_ids);
        if let Ok(payload) = serde_json::to_value(&row) {
            let _ = gateway.kivio_link().shell().record_event(
                ShellAggregateKind::Conversation,
                &row.id,
                "conversation.updated",
                payload,
                false,
                false,
                true,
            );
        }
    }
}

pub(crate) fn record_shell_conversation_deleted(app: &AppHandle, conversation_id: &str) {
    if kivio_host_core::shell::is_bot_group_seat_conversation_id(conversation_id) {
        return;
    }
    if let Some(gateway) = app.try_state::<Arc<RemoteWebGateway>>() {
        let _ = gateway.kivio_link().shell().record_event(
            ShellAggregateKind::Conversation,
            conversation_id,
            "conversation.deleted",
            json!({ "id": conversation_id, "deleted": true }),
            false,
            false,
            true,
        );
    }
}

pub(crate) fn record_shell_conversation_pins_changed(app: &AppHandle, changed: &[(String, bool)]) {
    if changed.is_empty() {
        return;
    }
    if let Some(gateway) = app.try_state::<Arc<RemoteWebGateway>>() {
        for (cid, is_pinned) in changed {
            if kivio_host_core::shell::is_bot_group_seat_conversation_id(cid) {
                continue;
            }
            let _ = gateway.kivio_link().shell().record_event(
                ShellAggregateKind::Conversation,
                cid,
                "conversation.patched",
                json!({ "id": cid, "isPinned": is_pinned }),
                false,
                false,
                true,
            );
        }
    }
}

pub(crate) fn record_shell_conversation_unread_changed(
    app: &AppHandle,
    conversation_id: &str,
    unread: bool,
) {
    if kivio_host_core::shell::is_bot_group_seat_conversation_id(conversation_id) {
        return;
    }
    if let Some(gateway) = app.try_state::<Arc<RemoteWebGateway>>() {
        let _ = gateway.kivio_link().shell().record_event(
            ShellAggregateKind::Conversation,
            conversation_id,
            "conversation.patched",
            json!({ "id": conversation_id, "unread": unread }),
            false,
            false,
            true,
        );
    }
}

pub(crate) fn record_shell_project_upserted(
    app: &AppHandle,
    project: &crate::chat::types::ChatProject,
) {
    if let Some(gateway) = app.try_state::<Arc<RemoteWebGateway>>() {
        if let Ok(payload) = serde_json::to_value(project) {
            let _ = gateway.kivio_link().shell().record_event(
                ShellAggregateKind::Project,
                &project.id,
                "project.updated",
                payload,
                false,
                false,
                true,
            );
        }
    }
}

pub(crate) fn record_shell_projects_upserted(
    app: &AppHandle,
    projects: &[crate::chat::types::ChatProject],
) {
    for project in projects {
        record_shell_project_upserted(app, project);
    }
}

pub(crate) fn record_shell_project_deleted(app: &AppHandle, project_id: &str) {
    if let Some(gateway) = app.try_state::<Arc<RemoteWebGateway>>() {
        let _ = gateway.kivio_link().shell().record_event(
            ShellAggregateKind::Project,
            project_id,
            "project.deleted",
            json!({ "id": project_id, "deleted": true }),
            false,
            false,
            true,
        );
    }
}

pub(crate) fn record_shell_set_upserted(app: &AppHandle, set: &crate::chat::types::ChatSet) {
    if let Some(gateway) = app.try_state::<Arc<RemoteWebGateway>>() {
        if let Ok(payload) = serde_json::to_value(set) {
            let _ = gateway.kivio_link().shell().record_event(
                ShellAggregateKind::Set,
                &set.id,
                "set.updated",
                payload,
                false,
                false,
                true,
            );
        }
    }
}

pub(crate) fn record_shell_sets_upserted(app: &AppHandle, sets: &[crate::chat::types::ChatSet]) {
    for set in sets {
        record_shell_set_upserted(app, set);
    }
}

pub(crate) fn record_shell_set_deleted(app: &AppHandle, set_id: &str) {
    if let Some(gateway) = app.try_state::<Arc<RemoteWebGateway>>() {
        let _ = gateway.kivio_link().shell().record_event(
            ShellAggregateKind::Set,
            set_id,
            "set.deleted",
            json!({ "id": set_id, "deleted": true }),
            false,
            false,
            true,
        );
    }
}

pub(crate) fn record_shell_bots_snapshot<R: crate::host::Runtime>(
    app: &AppHandle<R>,
    snapshot: &crate::bots::types::BotsSnapshot,
) {
    if let Some(gateway) = app.try_state::<Arc<RemoteWebGateway>>() {
        for summary in &snapshot.bots {
            if let Ok(payload) = serde_json::to_value(summary) {
                let _ = gateway.kivio_link().shell().record_event(
                    ShellAggregateKind::Bot,
                    &summary.bot.id,
                    "bot.updated",
                    payload,
                    false,
                    false,
                    true,
                );
            }
        }
    }
}

pub(crate) fn record_shell_bot_deleted(app: &AppHandle, bot_id: &str) {
    if let Some(gateway) = app.try_state::<Arc<RemoteWebGateway>>() {
        let _ = gateway.kivio_link().shell().record_event(
            ShellAggregateKind::Bot,
            bot_id,
            "bot.deleted",
            json!({ "id": bot_id, "deleted": true }),
            false,
            false,
            true,
        );
    }
}

#[cfg(test)]
mod multi_device_tests;
#[cfg(test)]
mod policy_matrix_tests;
