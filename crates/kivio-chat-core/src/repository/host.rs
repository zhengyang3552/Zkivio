//! The file transaction owns revision checks, durable writes and publication
//! order. Only the host knows how to switch a live CLI or notify subscribers.

use super::{AgentRuntimeConfig, Conversation, ConversationListItem};
use crate::storage::ChatDataRoot;

/// Holds the retired session lease across the body and index commits. A
/// failed body write drops the lease without forgetting the old binding.
pub type FinishSwitch<'a> = Box<dyn FnOnce() -> Result<(), String> + Send + 'a>;

/// Emitted only after the corresponding durable write completes.
pub enum RepositoryEvent<'a> {
    Upserted {
        item: &'a ConversationListItem,
        created: bool,
        delegation_changed: bool,
        revision: u64,
    },
    ShellUpdated {
        item: &'a ConversationListItem,
        revision: u64,
    },
    BodyUpdated {
        item: &'a ConversationListItem,
        revision: u64,
    },
    BulkUpserted(&'a [(ConversationListItem, u64)]),
    Deleted(&'a str),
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

    fn has_running_chats(&self) -> bool {
        false
    }

    fn export_chat_archive(
        &self,
        _root: &std::path::Path,
        _target: &std::path::Path,
    ) -> Result<(), String> {
        Err("Chat archive export is not configured in this host".to_string())
    }
}
