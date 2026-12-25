//! Kivio Bots（全能数字员工）host-independent domain core.

pub mod connector;
pub mod direct;
pub mod group_mentions;
pub mod group_rooms;
pub mod items;
pub mod memory;
pub mod peer;
pub mod remote;
pub mod routing;
pub mod runtime;
pub mod store;
pub mod templates;
pub mod tidy_up;
pub mod tools;
pub mod types;
pub mod vault;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use kivio_chat_core::types::Conversation;
use store::BotStore;

pub const CHANGED_EVENT: &str = "bots-changed";

#[derive(Default)]
struct BotActivity {
    deleting: bool,
    conversations: HashMap<String, usize>,
}

pub struct BotActivityGuard<'a> {
    bots: &'a Bots,
    bot_id: String,
    conversation_id: String,
}

impl Drop for BotActivityGuard<'_> {
    fn drop(&mut self) {
        let mut activities = self.bots.activities.lock();
        if let Some(activity) = activities.get_mut(&self.bot_id) {
            if let Some(count) = activity.conversations.get_mut(&self.conversation_id) {
                *count -= 1;
                if *count == 0 {
                    activity.conversations.remove(&self.conversation_id);
                }
            }
            if activity.conversations.is_empty() && !activity.deleting {
                activities.remove(&self.bot_id);
            }
        }
        self.bots.activity_changed.notify_waiters();
    }
}

pub struct BotDeletionGuard<'a> {
    bots: &'a Bots,
    bot_id: &'a str,
}

impl Drop for BotDeletionGuard<'_> {
    fn drop(&mut self) {
        let mut activities = self.bots.activities.lock();
        if let Some(activity) = activities.get_mut(self.bot_id) {
            activity.deleting = false;
            if activity.conversations.is_empty() {
                activities.remove(self.bot_id);
            }
        }
    }
}

pub struct Bots {
    pub store: BotStore,
    pub memory_turns: memory::MemoryTurnRegistry,
    pub context_cache: runtime::BotTurnContextCache,
    peer_send_lock: tokio::sync::Mutex<()>,
    peer_mail_changed: tokio::sync::Notify,
    remote_receipts_changed: tokio::sync::Notify,
    activities: parking_lot::Mutex<HashMap<String, BotActivity>>,
    activity_changed: tokio::sync::Notify,
    home_locks: parking_lot::Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

impl Bots {
    pub fn load(root: PathBuf) -> Result<Self, String> {
        let store = BotStore::open(root)?;
        Ok(Self {
            store,
            memory_turns: memory::MemoryTurnRegistry::default(),
            context_cache: runtime::BotTurnContextCache::default(),
            peer_send_lock: tokio::sync::Mutex::new(()),
            peer_mail_changed: tokio::sync::Notify::new(),
            remote_receipts_changed: tokio::sync::Notify::new(),
            activities: Default::default(),
            activity_changed: tokio::sync::Notify::new(),
            home_locks: parking_lot::Mutex::new(HashMap::new()),
        })
    }

    pub fn ensure_available(&self, bot_id: &str) -> Result<(), String> {
        let activities = self.activities.lock();
        self.check_activity_admission(&activities, bot_id)
    }

    pub fn snapshot(&self) -> Result<types::BotsSnapshot, String> {
        let mut snap = self.store.snapshot()?;
        let activities = self.activities.lock();
        for summary in &mut snap.bots {
            summary.running_count = activities
                .get(&summary.bot.id)
                .map_or(0, |a| a.conversations.values().copied().sum());
        }
        Ok(snap)
    }

    fn check_activity_admission(
        &self,
        activities: &HashMap<String, BotActivity>,
        bot_id: &str,
    ) -> Result<(), String> {
        if activities
            .get(bot_id)
            .is_some_and(|activity| activity.deleting)
            || self.store.has_retired_home(bot_id)
        {
            return Err("Bot 正在删除，请等待删除完成".into());
        }
        self.store.get_bot(bot_id).map(|_| ())
    }

    pub fn begin_activity(
        &self,
        bot_id: &str,
        conversation_id: &str,
    ) -> Result<BotActivityGuard<'_>, String> {
        let mut activities = self.activities.lock();
        self.check_activity_admission(&activities, bot_id)?;
        let activity = activities.entry(bot_id.to_owned()).or_default();
        *activity
            .conversations
            .entry(conversation_id.to_owned())
            .or_default() += 1;
        Ok(BotActivityGuard {
            bots: self,
            bot_id: bot_id.into(),
            conversation_id: conversation_id.into(),
        })
    }

    pub fn begin_deletion<'a>(&'a self, bot_id: &'a str) -> Result<BotDeletionGuard<'a>, String> {
        let mut activities = self.activities.lock();
        self.store.get_bot(bot_id)?;
        let activity = activities.entry(bot_id.to_owned()).or_default();
        if activity.deleting {
            return Err("Bot 已有删除操作正在执行".into());
        }
        activity.deleting = true;
        Ok(BotDeletionGuard { bots: self, bot_id })
    }

    pub fn active_conversations(&self, bot_id: &str) -> Vec<String> {
        self.activities
            .lock()
            .get(bot_id)
            .map(|activity| activity.conversations.keys().cloned().collect())
            .unwrap_or_default()
    }

    pub async fn wait_until_idle(&self, bot_id: &str) -> Result<(), String> {
        tokio::time::timeout(std::time::Duration::from_secs(15), async {
            loop {
                let mut notified = std::pin::pin!(self.activity_changed.notified());
                notified.as_mut().enable();
                if self.active_conversations(bot_id).is_empty() {
                    break;
                }
                notified.await;
            }
        })
        .await
        .map_err(|_| "Bot 的后台任务仍在停止中，请重试删除".to_owned())
    }

    pub fn home_mutex(&self, bot_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.home_locks
            .lock()
            .entry(bot_id.to_string())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    }

    pub fn evict_home_lock(&self, bot_id: &str) {
        self.home_locks.lock().remove(bot_id);
    }

    pub async fn lock_peer_send(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.peer_send_lock.lock().await
    }

    pub fn notify_peer_mail_changed(&self) {
        self.peer_mail_changed.notify_one();
    }

    pub async fn wait_peer_mail_changed(&self) {
        self.peer_mail_changed.notified().await;
    }

    pub fn notify_remote_receipts_changed(&self) {
        self.remote_receipts_changed.notify_one();
    }

    pub async fn wait_remote_receipts_changed(&self) {
        self.remote_receipts_changed.notified().await;
    }
}

pub struct PreparedBotTurnPrompts {
    pub standing_instructions: String,
    pub dynamic_turn_context: Option<String>,
    pub is_kickoff_turn: bool,
}

pub fn check_and_refresh_bot_skills_in(bots: &Bots, conversation: &Conversation) -> bool {
    let Some(bot_id) = conversation
        .bot_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
    else {
        return false;
    };
    let Ok(bot) = bots.store.get_bot(bot_id) else {
        return false;
    };
    let (fp, _, _) = bots.store.read_exclusive_skills_cached(&bot);
    bots.context_cache
        .observe_skills_fingerprint(&conversation.id, &fp)
}

pub fn resolve_bot_home_in(bots: &Bots, bot_id: &str) -> Result<PathBuf, String> {
    bots.store.bot_home_dir_by_id(bot_id)
}

pub fn is_bot_home_conversation_in(bots: &Bots, conversation: &Conversation) -> bool {
    let Some(bot_id) = conversation.bot_id.as_deref() else {
        return false;
    };
    bots.store
        .get_bot(bot_id)
        .ok()
        .and_then(|bot| bot.home_conversation_id)
        .is_some_and(|home_id| home_id == conversation.id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use types::BotCreateInput;

    #[test]
    fn bot_deletion_guard_blocks_concurrent_activity_and_releases_on_drop() {
        let dir = tempfile::tempdir().unwrap();
        let bots = Bots::load(dir.path().to_path_buf()).unwrap();
        let (bot, _) = bots
            .store
            .create_bot(BotCreateInput {
                name: "Guard Test".into(),
                ..Default::default()
            })
            .unwrap();
        {
            let _deleting = bots.begin_deletion(&bot.id).unwrap();
            assert!(bots.ensure_available(&bot.id).is_err());
            assert!(bots.begin_activity(&bot.id, "conv_1").is_err());
        }
        assert!(bots.ensure_available(&bot.id).is_ok());
        let _active = bots.begin_activity(&bot.id, "conv_1").unwrap();
        assert_eq!(bots.active_conversations(&bot.id), vec!["conv_1"]);
    }
}
