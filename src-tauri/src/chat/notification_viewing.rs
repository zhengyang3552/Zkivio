//! Event-fed notification suppression. No native window getters, UI dispatch,
//! filesystem access or blocking lock acquisition may be added to this path.

use std::{
    collections::BTreeMap,
    sync::Mutex,
    time::{Duration, Instant},
};

const REMOTE_VIEW_LEASE: Duration = Duration::from_secs(90);
const MAX_VIEWING_SOURCES: usize = 256;

struct ViewingEntry {
    conversation_id: String,
    expires_at: Option<Instant>,
}

#[derive(Default)]
struct ViewingWindows(BTreeMap<String, ViewingEntry>);

fn valid_conversation_id(id: &str) -> bool {
    id.starts_with("conv_")
        && id.len() > 5
        && id.len() <= 256
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

impl ViewingWindows {
    fn prune_expired(&mut self, now: Instant) {
        self.0
            .retain(|_, entry| entry.expires_at.is_none_or(|deadline| deadline > now));
    }

    #[cfg(feature = "desktop")]
    fn update(&mut self, label: &str, route: &str, viewing: bool) {
        let id = if !viewing {
            None
        } else if label == "chat" {
            route
                .trim_start_matches('#')
                .split('?')
                .next()
                .and_then(|path| path.strip_prefix("chat/"))
        } else {
            // A popout may only claim the conversation bound to its own label.
            super::popout::conversation_id_from_label(label)
        };
        let id = id.filter(|id| valid_conversation_id(id));
        if let Some(id) = id {
            self.0.insert(
                label.into(),
                ViewingEntry {
                    conversation_id: id.into(),
                    expires_at: None,
                },
            );
        } else {
            self.0.remove(label);
        }
    }

    fn update_remote_lease(
        &mut self,
        connection_key: &str,
        conversation_id: Option<&str>,
        now: Instant,
    ) {
        if !connection_key.starts_with("ws:") || connection_key.len() > 128 {
            return;
        }
        self.prune_expired(now);
        let id = conversation_id.filter(|id| valid_conversation_id(id));
        if let Some(id) = id {
            if self.0.len() >= MAX_VIEWING_SOURCES && !self.0.contains_key(connection_key) {
                return;
            }
            self.0.insert(
                connection_key.into(),
                ViewingEntry {
                    conversation_id: id.into(),
                    expires_at: Some(now + REMOTE_VIEW_LEASE),
                },
            );
        } else {
            self.0.remove(connection_key);
        }
    }

    fn contains_at(&self, conversation_id: &str, now: Instant) -> bool {
        self.0.values().any(|entry| {
            entry.conversation_id == conversation_id
                && entry.expires_at.is_none_or(|deadline| deadline > now)
        })
    }

    #[cfg(test)]
    fn contains(&self, conversation_id: &str) -> bool {
        self.contains_at(conversation_id, Instant::now())
    }
}

static VIEWING: Mutex<ViewingWindows> = Mutex::new(ViewingWindows(BTreeMap::new()));

fn cached_is_viewing(cache: &Mutex<ViewingWindows>, conversation_id: &str) -> bool {
    // Contention can at worst produce an extra notification, never a hung reply.
    cache
        .try_lock()
        .is_ok_and(|windows| windows.contains_at(conversation_id, Instant::now()))
}

pub(super) fn is_viewing(conversation_id: &str) -> bool {
    cached_is_viewing(&VIEWING, conversation_id)
}

#[cfg(feature = "desktop")]
#[tauri::command]
pub(crate) fn chat_report_notification_view(
    window: tauri::WebviewWindow,
    route: String,
    viewing: bool,
) {
    if let Ok(mut windows) = VIEWING.try_lock() {
        windows.update(window.label(), &route, viewing);
    }
}

pub(crate) fn report_remote_view(connection_key: &str, conversation_id: Option<&str>) {
    if let Ok(mut windows) = VIEWING.try_lock() {
        windows.update_remote_lease(connection_key, conversation_id, Instant::now());
    }
}

#[cfg(feature = "desktop")]
pub(crate) fn clear_window(label: &str) {
    if let Ok(mut windows) = VIEWING.try_lock() {
        windows.0.remove(label);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "desktop")]
    #[test]
    fn follows_route_focus_visibility_and_window_destruction() {
        let mut windows = ViewingWindows::default();
        windows.update("chat", "#chat/conv_first?mode=chat", true);
        assert!(windows.contains("conv_first"));
        windows.update("chat", "#chat/conv_second", true);
        assert!(!windows.contains("conv_first"));
        assert!(windows.contains("conv_second"));
        windows.update("chat", "#chat/conv_second", false);
        assert!(!windows.contains("conv_second"));
        windows.update("chat", "#chat/conv_second", true);
        windows.0.remove("chat");
        assert!(!windows.contains("conv_second"));
    }

    #[cfg(feature = "desktop")]
    #[test]
    fn popout_identity_is_independent_of_main_window_and_reported_route() {
        let mut windows = ViewingWindows::default();
        windows.update("chat-popout-conv_pop", "#chat/conv_spoof", true);
        windows.update("chat", "#chat/settings", true);
        assert!(windows.contains("conv_pop"));
        assert!(!windows.contains("conv_spoof"));
        windows.update("chat-popout-conv_pop", "", false);
        assert!(!windows.contains("conv_pop"));
    }

    #[cfg(feature = "desktop")]
    #[test]
    fn non_conversation_routes_and_non_chat_windows_do_not_suppress() {
        let mut windows = ViewingWindows::default();
        for route in [
            "#chat",
            "#chat/settings",
            "#chat/popout/conv_a",
            "#chat/conv_a/extra",
            "#chat/conv_",
        ] {
            windows.update("chat", route, true);
            assert!(windows.0.is_empty());
        }
        windows.update("lens", "#chat/conv_a", true);
        assert!(windows.0.is_empty());
    }

    #[test]
    fn busy_cache_does_not_wait_for_a_lock() {
        let cache = Mutex::new(ViewingWindows::default());
        let _held = cache.lock().unwrap();
        // Same-thread contention: a blocking lock here would deadlock this test.
        assert!(!cached_is_viewing(&cache, "conv_a"));
    }

    #[test]
    fn remote_websocket_lease_suppresses_while_fresh_and_clears_on_disconnect_or_expiry() {
        let mut windows = ViewingWindows::default();
        let start = Instant::now();
        windows.update_remote_lease("ws:conn-1", Some("conv_remote"), start);
        assert!(windows.contains_at("conv_remote", start + Duration::from_secs(30)));
        assert!(!windows.contains_at("conv_remote", start + REMOTE_VIEW_LEASE));

        // Explicit disconnect release clears immediately.
        windows.update_remote_lease("ws:conn-2", Some("conv_live"), start);
        assert!(windows.contains_at("conv_live", start));
        windows.update_remote_lease("ws:conn-2", None, start);
        assert!(!windows.contains_at("conv_live", start));
    }
}
