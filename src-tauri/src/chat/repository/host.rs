//! The file transaction owns revision checks, durable writes and publication
//! order. Only the host knows how to switch a live CLI or notify subscribers.
use super::{AgentRuntimeConfig, Conversation, ConversationListItem, CONVERSATIONS_CHANGED_EVENT};
use crate::chat::storage::ChatDataRoot;
use crate::host::{AppHandle, Emitter, Manager};

/// Holds the retired session lease across the body and index commits. A
/// failed body write drops the lease without forgetting the old binding.
pub type FinishSwitch<'a> = Box<dyn FnOnce() -> Result<(), String> + Send + 'a>;

/// Emitted only after the corresponding durable write completes.
pub enum RepositoryEvent<'a> {
    Upserted {
        item: &'a ConversationListItem,
        created: bool,
        delegation_changed: bool,
    },
    BulkUpserted(&'a [ConversationListItem]),
    IndexRepaired,
    GoalPaused(&'a Conversation),
}

pub trait ConversationHost: ChatDataRoot + Clone + Send + 'static {
    fn prepare_selection<'a>(
        &'a self,
        chat: &mut Conversation,
        previous: &AgentRuntimeConfig,
        provider: &str,
        model: &str,
        imported: bool,
    ) -> impl std::future::Future<Output = Result<Option<FinishSwitch<'a>>, String>> + Send;

    fn publish(&self, event: RepositoryEvent<'_>);
}

impl ConversationHost for AppHandle {
    async fn prepare_selection<'a>(
        &'a self,
        chat: &mut Conversation,
        previous: &AgentRuntimeConfig,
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
            RepositoryEvent::BulkUpserted(items) => {
                crate::remote_web::record_shell_conversations_upserted(self, items);
                None
            }
            RepositoryEvent::Upserted {
                item,
                created,
                delegation_changed,
            } => {
                crate::remote_web::record_shell_conversation_upserted(self, item, created);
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
}
