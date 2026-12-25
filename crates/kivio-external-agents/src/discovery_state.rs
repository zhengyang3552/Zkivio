//! TTL caches and single-flight permits for external CLI discovery.

#[cfg(test)]
mod tests {
    use super::*;
    fn models() -> CachedAgentModels {
        CachedAgentModels {
            models: vec![crate::types::default_model_option()],
            source: crate::types::ModelSource::Probed,
            reasoning_options: Vec::new(),
            reasoning_by_model: Default::default(),
            current_model: Some("configured".into()),
            current_reasoning: Some("high".into()),
            probe_error: None,
        }
    }

    #[test]
    fn model_snapshots_survive_restart_and_isolate_configurations() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("models.json");
        let state = ExternalDiscoveryState::default();
        state.save_model_snapshot(&path, "cli:project:config-a".into(), models());
        let restarted = ExternalDiscoveryState::default();
        assert_eq!(
            restarted
                .load_model_snapshot(&path, "cli:project:config-a")
                .unwrap()
                .current_reasoning
                .as_deref(),
            Some("high")
        );
        assert!(restarted
            .load_model_snapshot(&path, "cli:project:config-b")
            .is_none());
        assert!(restarted
            .get_cached_external_agent_models(
                "cli:project:config-a",
                Duration::from_secs(300),
                Duration::from_secs(30)
            )
            .is_none());
        std::fs::write(&path, "broken").unwrap();
        assert!(restarted
            .load_model_snapshot(&path, "cli:project:config-a")
            .is_none());
        restarted.save_model_snapshot(&path, "repaired".into(), models());
        assert!(restarted.load_model_snapshot(&path, "repaired").is_some());
    }

    #[test]
    fn model_snapshots_are_bounded_and_updates_replace_the_previous_entry() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("models.json");
        let state = ExternalDiscoveryState::default();
        for index in 0..=EXTERNAL_DISCOVERY_CACHE_CAPACITY {
            state.save_model_snapshot(&path, index.to_string(), models());
        }
        assert!(state.load_model_snapshot(&path, "0").is_none());
        let mut updated = models();
        updated.current_model = Some("updated".into());
        state.save_model_snapshot(&path, "1".into(), updated);
        assert_eq!(
            read_model_snapshots(&path).len(),
            EXTERNAL_DISCOVERY_CACHE_CAPACITY
        );
        assert_eq!(
            state
                .load_model_snapshot(&path, "1")
                .unwrap()
                .current_model
                .as_deref(),
            Some("updated")
        );
    }

    #[test]
    fn model_snapshot_reads_legacy_array_and_falls_back_to_legacy_path() {
        let dir = tempfile::tempdir().unwrap();
        let legacy_path = dir.path().join("legacy-models.json");
        let primary_path = dir.path().join("external-cli").join("models.json");
        let legacy_payload = serde_json::json!([
            {
                "key": "cli:legacy",
                "models": models(),
            }
        ]);
        std::fs::write(&legacy_path, legacy_payload.to_string()).unwrap();

        let state = ExternalDiscoveryState::default();
        let loaded = state
            .load_model_snapshot_with_fallback(&primary_path, Some(&legacy_path), "cli:legacy")
            .expect("should fall back to legacy bare-array snapshot");
        assert_eq!(loaded.current_reasoning.as_deref(), Some("high"));

        // Saving writes versioned envelope to primary path; primary then wins over legacy.
        let mut fresh = models();
        fresh.current_model = Some("from-primary".into());
        state.save_model_snapshot(&primary_path, "cli:legacy".into(), fresh);
        let from_primary = state
            .load_model_snapshot_with_fallback(&primary_path, Some(&legacy_path), "cli:legacy")
            .unwrap();
        assert_eq!(from_primary.current_model.as_deref(), Some("from-primary"));

        let envelope: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&primary_path).unwrap()).unwrap();
        assert_eq!(
            envelope["schemaVersion"].as_u64(),
            Some(EXTERNAL_CLI_SNAPSHOT_SCHEMA_VERSION as u64)
        );
    }

    #[test]
    fn slash_commands_snapshot_persists_bounds_lru_validates_schema_and_recovers_corrupt() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("external-agent-slash-commands.json");
        let state = ExternalDiscoveryState::default();
        let cmd = |name: &str| crate::types::ExternalCliSlashCommand {
            is_skill: false,
            name: name.into(),
            slash: format!("/{name}"),
            description: Some(format!("Run {name}")),
            argument_hint: None,
        };

        for index in 0..=EXTERNAL_DISCOVERY_CACHE_CAPACITY {
            state.save_slash_commands_snapshot(
                &path,
                format!("key-{index}"),
                vec![cmd(&format!("cmd{index}"))],
            );
        }
        // Entry 0 was evicted by LRU capacity 64.
        assert!(state.load_slash_commands_snapshot(&path, "key-0").is_none());
        let loaded = state
            .load_slash_commands_snapshot(&path, "key-1")
            .expect("key-1 present");
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].slash, "/cmd1");

        // Wrong schemaVersion is discarded cleanly.
        let wrong_version = serde_json::json!({
            "schemaVersion": EXTERNAL_CLI_SNAPSHOT_SCHEMA_VERSION + 7,
            "entries": [{ "key": "key-1", "updatedAtMs": 1, "value": [cmd("old")] }]
        });
        std::fs::write(&path, wrong_version.to_string()).unwrap();
        assert!(state.load_slash_commands_snapshot(&path, "key-1").is_none());

        // Corrupt JSON is discarded and subsequent save recovers.
        std::fs::write(&path, "{not-valid-json").unwrap();
        assert!(state.load_slash_commands_snapshot(&path, "key-1").is_none());
        state.save_slash_commands_snapshot(&path, "repaired".into(), vec![cmd("review")]);
        assert_eq!(
            state
                .load_slash_commands_snapshot(&path, "repaired")
                .unwrap()[0]
                .slash,
            "/review"
        );
    }

    #[test]
    fn composer_plugins_snapshot_persists_bounds_lru_and_deduplicates_background_refresh() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("external-agent-composer-plugins.json");
        let state = ExternalDiscoveryState::default();
        let item = |id: &str| crate::composer_plugins::ComposerPluginItem {
            id: id.into(),
            name: id.into(),
            slug: Some(id.into()),
            kind: "plugin".into(),
            status: "connected".into(),
            description: Some("desc".into()),
            icon_url: None,
            icon_dark_url: None,
            mention_uri: None,
            settings_target: "cli".into(),
            settings_plugin_id: None,
            runtime_ref_id: Some(id.into()),
        };

        for index in 0..=EXTERNAL_DISCOVERY_CACHE_CAPACITY {
            state.save_composer_plugins_snapshot(
                &path,
                format!("plugin-key-{index}"),
                vec![item(&format!("p{index}"))],
            );
        }
        assert!(state
            .load_composer_plugins_snapshot(&path, "plugin-key-0")
            .is_none());
        assert_eq!(
            state
                .load_composer_plugins_snapshot(&path, "plugin-key-1")
                .unwrap()[0]
                .id,
            "p1"
        );

        let guard = state
            .try_begin_background_refresh("slash:claude:/repo")
            .expect("first acquire succeeds");
        assert!(state
            .try_begin_background_refresh("slash:claude:/repo")
            .is_none());
        drop(guard);
        assert!(state
            .try_begin_background_refresh("slash:claude:/repo")
            .is_some());
    }

    #[tokio::test]
    async fn invalidation_rejects_late_probes_and_concurrent_waiters_reuse_completion() {
        let state = ExternalDiscoveryState::default();
        let generation = state.model_generation();
        let permit = state.acquire_model_probe("cli:project").await;
        let waiting_since = Instant::now();
        assert!(state.set_models_if_current("cli:project".into(), models(), generation));
        drop(permit);
        let _waiter = state.acquire_model_probe("cli:project").await;
        assert!(state
            .models_completed_since("cli:project", waiting_since)
            .is_some());
        state.clear_all_external_agent_models_cache();
        assert!(!state.set_models_if_current("cli:project".into(), models(), generation));
        assert!(state
            .models_completed_since("cli:project", waiting_since)
            .is_none());
    }

    #[test]
    fn bounded_cache_sweeps_all_expired_entries_on_read() {
        let cache = Mutex::new(HashMap::from([
            (
                "expired".to_string(),
                TimedCacheEntry {
                    created_at: Instant::now() - Duration::from_secs(10),
                    last_accessed: Instant::now() - Duration::from_secs(10),
                    value: 1u32,
                },
            ),
            (
                "fresh".to_string(),
                TimedCacheEntry {
                    created_at: Instant::now(),
                    last_accessed: Instant::now() - Duration::from_secs(1),
                    value: 2u32,
                },
            ),
        ]));

        assert_eq!(get_cached(&cache, "fresh", Duration::from_secs(5)), Some(2));
        let guard = cache.lock().unwrap();
        assert_eq!(guard.len(), 1);
        assert!(!guard.contains_key("expired"));
    }
    #[test]
    fn bounded_cache_evicts_least_recently_used_entry() {
        let cache = Mutex::new(HashMap::new());
        set_cached(&cache, "a".into(), 1u32, Duration::from_secs(60), 2);
        set_cached(&cache, "b".into(), 2u32, Duration::from_secs(60), 2);
        assert_eq!(get_cached(&cache, "a", Duration::from_secs(60)), Some(1));
        set_cached(&cache, "c".into(), 3u32, Duration::from_secs(60), 2);

        let guard = cache.lock().unwrap();
        assert!(guard.contains_key("a"));
        assert!(guard.contains_key("c"));
        assert!(!guard.contains_key("b"));
    }
    #[test]
    fn bounded_cache_update_replaces_value_and_refreshes_ttl() {
        let cache = Mutex::new(HashMap::new());
        set_cached(&cache, "same".into(), 1u32, Duration::from_secs(60), 2);
        {
            let mut guard = cache.lock().unwrap();
            let entry = guard.get_mut("same").unwrap();
            entry.created_at = Instant::now() - Duration::from_secs(10);
            entry.last_accessed = entry.created_at;
        }

        set_cached(&cache, "same".into(), 2u32, Duration::from_secs(5), 2);

        assert_eq!(get_cached(&cache, "same", Duration::from_secs(5)), Some(2));
        assert_eq!(cache.lock().unwrap().len(), 1);
    }
    #[test]
    fn bounded_cache_remains_within_capacity_under_concurrent_writes() {
        let cache = Arc::new(Mutex::new(HashMap::new()));
        let threads: Vec<_> = (0..8)
            .map(|worker| {
                let cache = Arc::clone(&cache);
                std::thread::spawn(move || {
                    for item in 0..32 {
                        set_cached(
                            &cache,
                            format!("{worker}:{item}"),
                            item,
                            Duration::from_secs(60),
                            16,
                        );
                    }
                })
            })
            .collect();
        for thread in threads {
            thread.join().unwrap();
        }
        assert!(cache.lock().unwrap().len() <= 16);
    }
}
// Map locks never span awaits. Probe permit precedes the cache recheck.
use crate::types::CachedAgentModels;
use serde::{de::DeserializeOwned, Serialize};
use std::collections::HashSet;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

pub const EXTERNAL_CLI_SNAPSHOT_SCHEMA_VERSION: u32 = 1;

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct DiskSnapshotEnvelope<V> {
    schema_version: u32,
    entries: Vec<DiskSnapshotEntry<V>>,
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct DiskSnapshotEntry<V> {
    key: String,
    #[serde(default)]
    updated_at_ms: i64,
    value: V,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct LegacyModelSnapshot {
    key: String,
    models: CachedAgentModels,
}

fn read_disk_snapshots<V: DeserializeOwned>(path: &Path) -> Vec<DiskSnapshotEntry<V>> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let Ok(envelope) = serde_json::from_str::<DiskSnapshotEnvelope<V>>(&text) else {
        return Vec::new();
    };
    if envelope.schema_version != EXTERNAL_CLI_SNAPSHOT_SCHEMA_VERSION {
        return Vec::new();
    }
    envelope.entries
}

fn read_model_snapshots(path: &Path) -> Vec<DiskSnapshotEntry<CachedAgentModels>> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    if let Ok(envelope) = serde_json::from_str::<DiskSnapshotEnvelope<CachedAgentModels>>(&text) {
        if envelope.schema_version == EXTERNAL_CLI_SNAPSHOT_SCHEMA_VERSION {
            return envelope.entries;
        }
        return Vec::new();
    }
    // Transparent backward-compatibility with legacy unversioned array snapshots.
    serde_json::from_str::<Vec<LegacyModelSnapshot>>(&text)
        .map(|legacy| {
            legacy
                .into_iter()
                .map(|entry| DiskSnapshotEntry {
                    key: entry.key,
                    updated_at_ms: 0,
                    value: entry.models,
                })
                .collect()
        })
        .unwrap_or_default()
}

fn write_disk_snapshots<V: Serialize>(
    path: &Path,
    mut entries: Vec<DiskSnapshotEntry<V>>,
    key: String,
    value: V,
    label: &str,
) {
    entries.retain(|s| s.key != key);
    entries.push(DiskSnapshotEntry {
        key,
        updated_at_ms: chrono::Utc::now().timestamp_millis(),
        value,
    });
    let excess = entries
        .len()
        .saturating_sub(EXTERNAL_DISCOVERY_CACHE_CAPACITY);
    entries.drain(..excess);
    let envelope = DiskSnapshotEnvelope {
        schema_version: EXTERNAL_CLI_SNAPSHOT_SCHEMA_VERSION,
        entries,
    };
    let result = serde_json::to_string(&envelope)
        .map_err(|e| e.to_string())
        .and_then(|text| crate::platform::atomic_write(path, &text, label));
    if let Err(error) = result {
        eprintln!("[external-agent] 保存{label}失败: {error}");
    }
}

/// RAII guard preventing duplicate concurrent background SWR refreshes for the same key.
pub struct BackgroundRefreshGuard {
    key: String,
    in_flight: Arc<Mutex<HashSet<String>>>,
}

impl Drop for BackgroundRefreshGuard {
    fn drop(&mut self) {
        self.in_flight
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.key);
    }
}
#[derive(Debug)]
struct TimedCacheEntry<V> {
    created_at: Instant,
    last_accessed: Instant,
    value: V,
}
const EXTERNAL_DISCOVERY_CACHE_CAPACITY: usize = 64;
const EXTERNAL_DISCOVERY_CACHE_RETENTION: Duration = Duration::from_secs(300);

/// 共享的 TTL 缓存读取：每次访问全表清理过期项，命中时刷新 LRU 时间。
fn get_cached<V: Clone>(
    cache: &Mutex<HashMap<String, TimedCacheEntry<V>>>,
    key: &str,
    ttl: Duration,
) -> Option<V> {
    let mut cache = cache.lock().unwrap_or_else(|e| e.into_inner());
    cache.retain(|_, entry| entry.created_at.elapsed() <= ttl);
    let entry = cache.get_mut(key)?;
    entry.last_accessed = Instant::now();
    Some(entry.value.clone())
}

/// 共享的有界缓存写入：先清理历史项，再按 LRU 淘汰到容量以内。
fn set_cached<V>(
    cache: &Mutex<HashMap<String, TimedCacheEntry<V>>>,
    key: String,
    value: V,
    retention: Duration,
    capacity: usize,
) {
    let now = Instant::now();
    let mut cache = cache.lock().unwrap_or_else(|e| e.into_inner());
    insert_cached(&mut cache, key, value, retention, capacity, now);
}

fn insert_cached<V>(
    cache: &mut HashMap<String, TimedCacheEntry<V>>,
    key: String,
    value: V,
    retention: Duration,
    capacity: usize,
    now: Instant,
) {
    cache.retain(|_, entry| entry.created_at.elapsed() <= retention);
    cache.insert(
        key,
        TimedCacheEntry {
            created_at: now,
            last_accessed: now,
            value,
        },
    );
    while cache.len() > capacity.max(1) {
        let Some(oldest_key) = cache
            .iter()
            .min_by(|(key_a, entry_a), (key_b, entry_b)| {
                entry_a
                    .last_accessed
                    .cmp(&entry_b.last_accessed)
                    .then_with(|| entry_a.created_at.cmp(&entry_b.created_at))
                    .then_with(|| key_a.cmp(key_b))
            })
            .map(|(key, _)| key.clone())
        else {
            break;
        };
        cache.remove(&oldest_key);
    }
}

#[derive(Default)]
pub struct ExternalDiscoveryState {
    external_slash_commands_cache:
        Mutex<HashMap<String, TimedCacheEntry<Vec<crate::types::ExternalCliSlashCommand>>>>,
    composer_plugins_cache:
        Mutex<HashMap<String, TimedCacheEntry<Vec<crate::composer_plugins::ComposerPluginItem>>>>,
    external_agent_models_cache:
        Mutex<HashMap<String, TimedCacheEntry<crate::types::CachedAgentModels>>>,
    external_detected_agents_cache:
        Mutex<HashMap<String, TimedCacheEntry<Vec<crate::types::DetectedAgent>>>>,
    availability_probe_lock: tokio::sync::Mutex<()>,
    model_probe_locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    model_generation: AtomicU64,
    model_snapshot_lock: Mutex<()>,
    slash_snapshot_lock: Mutex<()>,
    composer_plugins_snapshot_lock: Mutex<()>,
    in_flight_background_refreshes: Arc<Mutex<HashSet<String>>>,
}
impl ExternalDiscoveryState {
    pub fn model_generation(&self) -> u64 {
        self.model_generation.load(Ordering::SeqCst)
    }

    pub fn try_begin_background_refresh(
        &self,
        key: impl Into<String>,
    ) -> Option<BackgroundRefreshGuard> {
        let key = key.into();
        let mut guard = self
            .in_flight_background_refreshes
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if !guard.insert(key.clone()) {
            return None;
        }
        Some(BackgroundRefreshGuard {
            key,
            in_flight: Arc::clone(&self.in_flight_background_refreshes),
        })
    }

    pub fn load_model_snapshot(&self, path: &Path, key: &str) -> Option<CachedAgentModels> {
        let _guard = self
            .model_snapshot_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        read_model_snapshots(path)
            .into_iter()
            .find(|s| s.key == key)
            .map(|s| s.value)
    }

    pub fn load_model_snapshot_with_fallback(
        &self,
        primary: &Path,
        legacy: Option<&Path>,
        key: &str,
    ) -> Option<CachedAgentModels> {
        self.load_model_snapshot(primary, key)
            .or_else(|| legacy.and_then(|path| self.load_model_snapshot(path, key)))
    }

    pub fn save_model_snapshot(&self, path: &Path, key: String, models: CachedAgentModels) {
        let _guard = self
            .model_snapshot_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let snapshots = read_model_snapshots(path);
        write_disk_snapshots(path, snapshots, key, models, "外部 CLI 模型快照");
    }

    pub fn load_slash_commands_snapshot(
        &self,
        path: &Path,
        key: &str,
    ) -> Option<Vec<crate::types::ExternalCliSlashCommand>> {
        let _guard = self
            .slash_snapshot_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        read_disk_snapshots(path)
            .into_iter()
            .find(|s| s.key == key)
            .map(|s| s.value)
    }

    pub fn load_slash_commands_snapshot_with_fallback(
        &self,
        primary: &Path,
        legacy: Option<&Path>,
        key: &str,
    ) -> Option<Vec<crate::types::ExternalCliSlashCommand>> {
        self.load_slash_commands_snapshot(primary, key)
            .or_else(|| legacy.and_then(|path| self.load_slash_commands_snapshot(path, key)))
    }

    pub fn save_slash_commands_snapshot(
        &self,
        path: &Path,
        key: String,
        commands: Vec<crate::types::ExternalCliSlashCommand>,
    ) {
        let _guard = self
            .slash_snapshot_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let snapshots = read_disk_snapshots(path);
        write_disk_snapshots(path, snapshots, key, commands, "外部 CLI 斜杠命令快照");
    }

    pub fn load_composer_plugins_snapshot(
        &self,
        path: &Path,
        key: &str,
    ) -> Option<Vec<crate::composer_plugins::ComposerPluginItem>> {
        let _guard = self
            .composer_plugins_snapshot_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        read_disk_snapshots(path)
            .into_iter()
            .find(|s| s.key == key)
            .map(|s| s.value)
    }

    pub fn load_composer_plugins_snapshot_with_fallback(
        &self,
        primary: &Path,
        legacy: Option<&Path>,
        key: &str,
    ) -> Option<Vec<crate::composer_plugins::ComposerPluginItem>> {
        self.load_composer_plugins_snapshot(primary, key)
            .or_else(|| legacy.and_then(|path| self.load_composer_plugins_snapshot(path, key)))
    }

    pub fn save_composer_plugins_snapshot(
        &self,
        path: &Path,
        key: String,
        items: Vec<crate::composer_plugins::ComposerPluginItem>,
    ) {
        let _guard = self
            .composer_plugins_snapshot_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let snapshots = read_disk_snapshots(path);
        write_disk_snapshots(path, snapshots, key, items, "外部 CLI 插件快照");
    }

    pub fn set_models_if_current(
        &self,
        key: String,
        models: CachedAgentModels,
        generation: u64,
    ) -> bool {
        let mut cache = self
            .external_agent_models_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if self.model_generation() != generation {
            return false;
        }
        insert_cached(
            &mut cache,
            key,
            models,
            EXTERNAL_DISCOVERY_CACHE_RETENTION,
            EXTERNAL_DISCOVERY_CACHE_CAPACITY,
            Instant::now(),
        );
        true
    }

    pub fn models_completed_since(&self, key: &str, started: Instant) -> Option<CachedAgentModels> {
        let cache = self
            .external_agent_models_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        cache
            .get(key)
            .filter(|entry| entry.created_at >= started)
            .map(|entry| entry.value.clone())
    }
    pub async fn acquire_availability_probe(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.availability_probe_lock.lock().await
    }
    pub fn try_acquire_availability_probe(&self) -> Option<tokio::sync::MutexGuard<'_, ()>> {
        self.availability_probe_lock.try_lock().ok()
    }
    pub async fn acquire_model_probe(&self, key: &str) -> tokio::sync::OwnedMutexGuard<()> {
        self.model_probe_lock_for(key).lock_owned().await
    }
    pub fn get_cached_external_slash_commands(
        &self,
        cache_key: &str,
        full_ttl: Duration,
        empty_ttl: Duration,
    ) -> Option<Vec<crate::types::ExternalCliSlashCommand>> {
        let mut cache = self
            .external_slash_commands_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let max_ttl = full_ttl.max(empty_ttl);
        cache.retain(|_, entry| entry.created_at.elapsed() <= max_ttl);
        let entry = cache.get_mut(cache_key)?;
        let ttl = if entry.value.is_empty() {
            empty_ttl
        } else {
            full_ttl
        };
        if entry.created_at.elapsed() > ttl {
            return None;
        }
        entry.last_accessed = Instant::now();
        Some(entry.value.clone())
    }

    pub fn set_cached_external_slash_commands(
        &self,
        cache_key: String,
        commands: Vec<crate::types::ExternalCliSlashCommand>,
    ) {
        set_cached(
            &self.external_slash_commands_cache,
            cache_key,
            commands,
            EXTERNAL_DISCOVERY_CACHE_RETENTION,
            EXTERNAL_DISCOVERY_CACHE_CAPACITY,
        );
    }

    pub fn get_cached_composer_plugins(
        &self,
        cache_key: &str,
        full_ttl: Duration,
        empty_ttl: Duration,
    ) -> Option<Vec<crate::composer_plugins::ComposerPluginItem>> {
        let mut cache = self
            .composer_plugins_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let max_ttl = full_ttl.max(empty_ttl);
        cache.retain(|_, entry| entry.created_at.elapsed() <= max_ttl);
        let entry = cache.get_mut(cache_key)?;
        let ttl = if entry.value.is_empty() {
            empty_ttl
        } else {
            full_ttl
        };
        if entry.created_at.elapsed() > ttl {
            return None;
        }
        entry.last_accessed = Instant::now();
        Some(entry.value.clone())
    }

    pub fn set_cached_composer_plugins(
        &self,
        cache_key: String,
        items: Vec<crate::composer_plugins::ComposerPluginItem>,
    ) {
        set_cached(
            &self.composer_plugins_cache,
            cache_key,
            items,
            EXTERNAL_DISCOVERY_CACHE_RETENTION,
            EXTERNAL_DISCOVERY_CACHE_CAPACITY,
        );
    }

    pub fn get_cached_external_agent_models(
        &self,
        cache_key: &str,
        probed_ttl: Duration,
        fallback_ttl: Duration,
    ) -> Option<crate::types::CachedAgentModels> {
        use crate::types::ModelSource;
        let mut cache = self
            .external_agent_models_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let max_ttl = probed_ttl.max(fallback_ttl);
        cache.retain(|_, entry| entry.created_at.elapsed() <= max_ttl);
        let entry = cache.get_mut(cache_key)?;
        let ttl = match entry.value.source {
            ModelSource::Probed => probed_ttl,
            ModelSource::Fallback => fallback_ttl,
        };
        if entry.created_at.elapsed() > ttl {
            return None;
        }
        entry.last_accessed = Instant::now();
        Some(entry.value.clone())
    }

    pub fn clear_external_agent_models_cache(&self, agent_id: &str) {
        let prefix = format!("{agent_id}:");
        let mut cache = self
            .external_agent_models_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        self.model_generation.fetch_add(1, Ordering::SeqCst);
        cache.retain(|key, _| !key.starts_with(&prefix));
    }

    pub fn clear_all_external_agent_models_cache(&self) {
        let mut cache = self
            .external_agent_models_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        self.model_generation.fetch_add(1, Ordering::SeqCst);
        cache.clear();
    }

    pub fn clear_detected_agents_cache(&self) {
        self.external_detected_agents_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }

    pub fn get_cached_detected_agents(
        &self,
        cache_key: &str,
        ttl: Duration,
    ) -> Option<Vec<crate::types::DetectedAgent>> {
        get_cached(&self.external_detected_agents_cache, cache_key, ttl)
    }

    pub fn set_cached_detected_agents(
        &self,
        cache_key: String,
        agents: Vec<crate::types::DetectedAgent>,
    ) {
        set_cached(
            &self.external_detected_agents_cache,
            cache_key,
            agents,
            EXTERNAL_DISCOVERY_CACHE_RETENTION,
            EXTERNAL_DISCOVERY_CACHE_CAPACITY,
        );
    }

    fn model_probe_lock_for(&self, key: &str) -> std::sync::Arc<tokio::sync::Mutex<()>> {
        let mut locks = self
            .model_probe_locks
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        locks
            .entry(key.to_string())
            .or_insert_with(|| std::sync::Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    }
}
