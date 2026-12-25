//! Thin host bridge & re-exports for `kivio_chat_core::repository`.

use std::path::Path;

use crate::host::{AppHandle, Emitter, Manager, State};
pub use kivio_chat_core::repository::*;

pub fn repository(app: &AppHandle) -> State<'_, ConversationRepository> {
    app.state::<ConversationRepository>()
}

pub(crate) async fn recover_committed(
    app: &AppHandle,
    error: ConversationRepositoryError,
) -> Result<(super::Conversation, String), String> {
    let repo = repository(app);
    recover_committed_with_repo(&repo, app, error).await
}

fn emit_updated_if_idle(
    app: &AppHandle,
    item: &crate::chat::types::ConversationListItem,
    revision: u64,
) {
    let is_running = app
        .try_state::<crate::state::AppState>()
        .is_some_and(|state| state.chat_protocol().single_running_id(&item.id).is_some());
    if !is_running {
        crate::chat::protocol::emit_conversation_event(
            app,
            &item.id,
            revision,
            crate::chat::protocol::ChatConversationEvent::ConversationUpdated {
                archived: item.archived,
            },
        );
    }
}

impl ConversationHost for AppHandle {
    async fn prepare_selection<'a>(
        &'a self,
        chat: &mut super::Conversation,
        previous: &super::AgentRuntimeConfig,
        provider: &str,
        model: &str,
        imported: bool,
    ) -> Result<Option<FinishSwitch<'a>>, String> {
        if !crate::chat::agent_handoff::update_selection(
            self, chat, previous, provider, model, imported,
        )? {
            return Ok(None);
        }
        let id = chat.id.clone();
        let lease = if let Some(state) = self.try_state::<crate::state::AppState>() {
            Some(
                state
                    .inner()
                    .external_live_sessions()
                    .retire_conversation(&id)
                    .await?,
            )
        } else {
            None
        };
        Ok(Some(Box::new(move || {
            let _lease = lease;
            crate::external_agents::session::clear_history_rewound(self, &id);
            crate::external_agents::session::forget_native_session(self, &id)
        })))
    }

    fn publish(&self, event: RepositoryEvent<'_>) {
        let notify_queue = match event {
            RepositoryEvent::GoalPaused(chat) => {
                return crate::chat::goal::emit_goal_state(self, chat)
            }
            RepositoryEvent::IndexRepaired => None,
            RepositoryEvent::Deleted(id) => {
                crate::remote_web::record_shell_conversation_deleted(self, id);
                None
            }
            RepositoryEvent::BulkUpserted(entries) => {
                let items: Vec<_> = entries.iter().map(|(item, _)| item.clone()).collect();
                crate::remote_web::record_shell_conversations_upserted(self, &items);
                for (item, revision) in entries {
                    emit_updated_if_idle(self, item, *revision);
                }
                None
            }
            RepositoryEvent::ShellUpdated { item, revision } => {
                crate::remote_web::record_shell_conversation_upserted(self, item, false);
                emit_updated_if_idle(self, item, revision);
                return;
            }
            RepositoryEvent::BodyUpdated { item, revision } => {
                emit_updated_if_idle(self, item, revision);
                return;
            }
            RepositoryEvent::Upserted {
                item,
                created,
                delegation_changed,
                revision,
            } => {
                crate::remote_web::record_shell_conversation_upserted(self, item, created);
                if !created {
                    emit_updated_if_idle(self, item, revision);
                }
                delegation_changed.then_some(&item.id)
            }
        };
        let _ = self.emit(CONVERSATIONS_CHANGED_EVENT, ());
        if let Some(id) = notify_queue {
            if let Some(queue) =
                self.try_state::<crate::chat::orchestration_queue::OrchestrationQueue>()
            {
                queue.notify_conversation_metadata_changed(id);
            }
        }
    }

    fn has_running_chats(&self) -> bool {
        self.try_state::<crate::state::AppState>()
            .is_some_and(|state| state.chat_runtime().has_running_chats())
    }

    fn export_chat_archive(&self, root: &Path, target: &Path) -> Result<(), String> {
        let export = || crate::backup::chat_archive::export(root, target);
        if let Some(bots) = crate::bots::try_service(self) {
            bots.store.with_conn(|_| export())
        } else {
            export()
        }
    }
}
