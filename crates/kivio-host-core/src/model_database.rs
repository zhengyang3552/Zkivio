//! Official model data lifecycle and pure model metadata lookup.
//! Downloaded data never shares the user's overlay file.
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, OnceLock, RwLock};

use kivio_agent_sdk::model::anthropic::claude_thinking_profile;
use serde::Serialize;
use serde_json::{Map, Value};

use crate::oauth::{antigravity_model_includes_effort, is_antigravity_oauth_provider};
use crate::settings::{ModelInfo, ModelProvider, ProviderApiFormat};
use crate::storage::atomic_write_file;

pub const BUNDLED: &str = include_str!("../../../src/data/modelDatabase.json");
pub const CACHE_FILE: &str = "modelDatabase.official.v1.json";
pub const USER_FILE: &str = "modelDatabase.json";
pub const MAX_BYTES: usize = 4 * 1024 * 1024;

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    // A host restart resets revision and can pick up new user overrides.
    pub snapshot_id: String,
    pub revision: u64,
    pub version: String,
    pub database: Map<String, Value>,
    #[serde(skip)]
    pub exact_norm: HashMap<String, String>,
    #[serde(skip)]
    pub pairs: Vec<(String, String)>,
}

pub fn version_key(value: &str) -> Result<Vec<u32>, String> {
    let parts: Vec<_> = value.split(['-', '.']).collect();
    if parts.len() != 4 || parts[0].len() != 4 || parts[1].len() != 2 || parts[2].len() != 2 {
        return Err("Invalid model database version; expected YYYY-MM-DD.N".into());
    }
    let numbers = parts
        .iter()
        .map(|p| {
            if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) {
                return Err("Invalid model database version".into());
            }
            p.parse::<u32>()
                .map_err(|_| "Invalid model database version".to_string())
        })
        .collect::<Result<Vec<_>, String>>()?;
    if !(1..=12).contains(&numbers[1]) || !(1..=31).contains(&numbers[2]) || numbers[3] == 0 {
        return Err("Invalid model database version".into());
    }
    Ok(numbers)
}

pub fn validate(text: &str) -> Result<Map<String, Value>, String> {
    if text.len() > MAX_BYTES {
        return Err("Model database is too large".into());
    }
    let data: Map<String, Value> =
        serde_json::from_str(text).map_err(|e| format!("Invalid model database JSON: {e}"))?;
    let meta = data
        .get("_meta")
        .ok_or("Model database metadata is missing")?;
    if meta.get("schemaVersion").and_then(Value::as_u64) != Some(1) {
        return Err("Unsupported model database format; update Kivio first".into());
    }
    version_key(
        meta.get("version")
            .and_then(Value::as_str)
            .ok_or("Model database version is missing")?,
    )?;
    if data.len() < 2 {
        return Err("Model database is empty".into());
    }
    for (id, entry) in data.iter().filter(|(id, _)| id.as_str() != "_meta") {
        let invalid = || format!("Invalid model database entry: {id}");
        if id.is_empty() || id.trim() != id || id.to_ascii_lowercase() != *id {
            return Err(invalid());
        }
        let entry = entry.as_object().ok_or_else(invalid)?;
        if !entry
            .get("displayName")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty())
        {
            return Err(invalid());
        }
        for field in ["contextWindow", "maxOutput", "dimensions"] {
            if let Some(v) = entry.get(field) {
                if !v.as_u64().is_some_and(|n| n <= u32::MAX as u64) {
                    return Err(invalid());
                }
            } else if field == "contextWindow" {
                return Err(invalid());
            }
        }
        if let (Some(context), Some(output)) = (
            entry.get("contextWindow").and_then(Value::as_u64),
            entry.get("maxOutput").and_then(Value::as_u64),
        ) {
            if context > 0 && output > context {
                return Err(invalid());
            }
        }
        if !entry
            .get("capabilities")
            .and_then(Value::as_object)
            .is_some_and(|caps| caps.values().all(Value::is_boolean))
        {
            return Err(invalid());
        }
        if let Some(v) = entry.get("pricing") {
            let prices = v.as_object().ok_or_else(invalid)?;
            if !prices
                .values()
                .all(|p| p.as_f64().is_some_and(|n| n.is_finite() && n >= 0.0))
            {
                return Err(invalid());
            }
        }
        if let Some(v) = entry.get("reasoningEfforts") {
            if !v.as_array().is_some_and(|levels| {
                levels.iter().all(|l| {
                    l.as_str().is_some_and(|l| {
                        ["minimal", "low", "medium", "high", "xhigh", "max"].contains(&l)
                    })
                })
            }) {
                return Err(invalid());
            }
        }
        for field in ["thinkingOff", "multilingual"] {
            if entry.get(field).is_some_and(|v| !v.is_boolean()) {
                return Err(invalid());
            }
        }
        if entry
            .get("temperature")
            .is_some_and(|v| !v.as_f64().is_some_and(|n| (0.0..=2.0).contains(&n)))
        {
            return Err(invalid());
        }
    }
    Ok(data)
}

pub fn merge_user_entries(base: &mut Map<String, Value>, user: Map<String, Value>) {
    for (key, value) in user {
        let key = key.trim().to_ascii_lowercase();
        if key.is_empty() || key == "_meta" {
            continue;
        }
        match (base.get_mut(&key).and_then(Value::as_object_mut), value) {
            (Some(existing), Value::Object(fields)) => existing.extend(fields),
            (_, Value::Object(fields)) => {
                base.insert(key, Value::Object(fields));
            }
            _ => {}
        }
    }
}

impl Snapshot {
    pub fn new(mut database: Map<String, Value>, dir: Option<&Path>, revision: u64) -> Self {
        let version = database["_meta"]["version"].as_str().unwrap().to_owned();
        if let Some(user) = dir
            .and_then(|dir| std::fs::read_to_string(dir.join(USER_FILE)).ok())
            .and_then(|text| serde_json::from_str::<Map<String, Value>>(&text).ok())
        {
            merge_user_entries(&mut database, user);
        }
        let mut exact_norm = HashMap::new();
        let pairs = database
            .keys()
            .filter(|key| key.as_str() != "_meta")
            .map(|key| {
                let norm = key.replace('.', "-");
                exact_norm
                    .entry(norm.clone())
                    .or_insert_with(|| key.clone());
                (key.clone(), norm)
            })
            .collect();
        Self {
            snapshot_id: uuid::Uuid::new_v4().to_string(),
            revision,
            version,
            database,
            exact_norm,
            pairs,
        }
    }
}

pub struct DatabaseStore(RwLock<Arc<Snapshot>>);

impl DatabaseStore {
    pub fn load(bundled: &str, dir: Option<&Path>) -> Self {
        let mut database = validate(bundled).expect("Bundled model database must pass validation");
        if let Some(cached) = dir
            .and_then(|d| std::fs::read_to_string(d.join(CACHE_FILE)).ok())
            .and_then(|t| validate(&t).ok())
        {
            if version_key(cached["_meta"]["version"].as_str().unwrap()).unwrap()
                > version_key(database["_meta"]["version"].as_str().unwrap()).unwrap()
            {
                database = cached;
            }
        }
        Self(RwLock::new(Arc::new(Snapshot::new(database, dir, 0))))
    }

    pub fn snapshot(&self) -> Arc<Snapshot> {
        self.0.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn install(&self, text: &str, dir: &Path) -> Result<Arc<Snapshot>, String> {
        let database = validate(text)?;
        let mut current = self.0.write().map_err(|_| "Model database lock failed")?;
        let incoming = database["_meta"]["version"].as_str().unwrap();
        if version_key(incoming)? <= version_key(&current.version)? {
            return Ok(current.clone());
        }
        let next = Arc::new(Snapshot::new(database, Some(dir), current.revision + 1));
        atomic_write_file(&dir.join(CACHE_FILE), text.as_bytes(), "model database")?;
        *current = next.clone();
        Ok(next)
    }
}

fn store() -> &'static DatabaseStore {
    static STORE: OnceLock<DatabaseStore> = OnceLock::new();
    STORE.get_or_init(|| DatabaseStore::load(BUNDLED, crate::app_data_dir().as_deref()))
}

pub fn snapshot() -> Arc<Snapshot> {
    store().snapshot()
}

pub fn install_in_dir(text: &str, dir: &Path) -> Result<Arc<Snapshot>, String> {
    store().install(text, dir)
}

/// 版本分隔符归一化：数据库键用点号（`claude-sonnet-4.6`），不少 provider 返回连字符
/// （`claude-sonnet-4-6`）。与前端 `src/data/modelMatching.ts` 的 `normalizeSep` 同构。
pub fn normalize_model_sep(value: &str) -> String {
    value.replace('.', "-")
}

/// 版本延续判定：DB key 以数字结尾，且候选紧跟 1~2 位纯数字分段（`gpt-5` ← `gpt-5-6-luna`）
/// 时，不能退化到基础版本，否则会把未知次级版本错配成 `gpt-5`。
/// 日期/快照后缀（≥3 位数字段，如 `claude-opus-4-8-20260101`）不算版本延续。
/// 与前端 `isVersionContinuation` 同构。
pub fn is_version_continuation(key_norm: &str, candidate: &str, end_idx: usize) -> bool {
    let Some(last) = key_norm.chars().last() else {
        return false;
    };
    if !last.is_ascii_digit() {
        return false;
    }
    if candidate.as_bytes().get(end_idx) != Some(&b'-') {
        return false;
    }
    let next_segment = candidate[end_idx + 1..].split('-').next().unwrap();
    let len = next_segment.len();
    (1..=2).contains(&len) && next_segment.bytes().all(|b| b.is_ascii_digit())
}

/// 归一化模型名：小写 + 去 `models/` 前缀 + trim。
pub fn normalize_model_name(model: &str) -> String {
    let lower = model.trim().to_ascii_lowercase();
    lower
        .strip_prefix("models/")
        .unwrap_or(&lower)
        .trim()
        .to_string()
}

/// 从内置模型库匹配条目。
pub fn model_database_entry(model: &str) -> Option<Value> {
    let model = model.trim();
    if model.is_empty() {
        return None;
    }

    let snapshot = snapshot();
    let entries = &snapshot.database;
    let name = model.to_ascii_lowercase();
    let stripped = name.rsplit('/').next().unwrap_or(name.as_str());

    if let Some(entry) = entries.get(name.as_str()) {
        return Some(entry.clone());
    }
    if stripped != name.as_str() {
        if let Some(entry) = entries.get(stripped) {
            return Some(entry.clone());
        }
    }

    let index = &snapshot;

    if let Some(orig) = index
        .exact_norm
        .get(&normalize_model_sep(&name))
        .or_else(|| index.exact_norm.get(&normalize_model_sep(stripped)))
    {
        return entries.get(orig).cloned();
    }

    let norm_name = normalize_model_sep(&name);
    let norm_stripped = normalize_model_sep(stripped);
    let candidates: Vec<&str> = if norm_name == norm_stripped {
        vec![norm_stripped.as_str()]
    } else {
        vec![norm_name.as_str(), norm_stripped.as_str()]
    };

    let mut best_prefix: Option<(&str, usize)> = None;
    for (orig, norm) in &index.pairs {
        let norm_len = norm.len();
        let hit = candidates.iter().any(|candidate| {
            candidate.starts_with(norm.as_str())
                && norm_len < candidate.len()
                && !is_version_continuation(norm, candidate, norm_len)
        });
        if hit && best_prefix.map_or(true, |(_, len)| norm_len > len) {
            best_prefix = Some((orig.as_str(), norm_len));
        }
    }
    if let Some((orig, _)) = best_prefix {
        return entries.get(orig).cloned();
    }

    let mut best_contains: Option<(&str, usize)> = None;
    for (orig, norm) in &index.pairs {
        let norm_len = norm.len();
        let hit = candidates.iter().any(|candidate| {
            if norm.as_str() == *candidate {
                return false;
            }
            match candidate.find(norm.as_str()) {
                Some(idx) => !is_version_continuation(norm, candidate, idx + norm_len),
                None => false,
            }
        });
        if hit && best_contains.map_or(true, |(_, len)| norm_len > len) {
            best_contains = Some((orig.as_str(), norm_len));
        }
    }
    best_contains.and_then(|(orig, _)| entries.get(orig).cloned())
}

/// Resolve Kimi Code aliases only for its own provider, without widening global matching.
pub fn provider_model_database_id<'a>(provider: Option<&ModelProvider>, model: &'a str) -> &'a str {
    let kimi = provider.is_some_and(|p| {
        p.request
            .oauth
            .as_ref()
            .is_some_and(|a| a.provider == "kimi")
            || url::Url::parse(&p.base_url).ok().is_some_and(|url| {
                url.host_str() == Some("api.kimi.com")
                    && (url.path() == "/coding" || url.path().starts_with("/coding/"))
            })
    });
    if !kimi {
        return model;
    }
    match model.trim().to_ascii_lowercase().as_str() {
        "k3" => "kimi-code/k3",
        "k3-256k" => "kimi-code/k3-256k",
        "kimi-for-coding" => "kimi-code/kimi-for-coding",
        "kimi-for-coding-highspeed" => "kimi-code/kimi-for-coding-highspeed",
        _ => model,
    }
}

pub fn override_model_info<'a>(provider: &'a ModelProvider, model: &str) -> Option<&'a ModelInfo> {
    if let Some(info) = provider.model_overrides.get(model) {
        return Some(info);
    }
    let normalized = normalize_model_name(model);
    provider
        .model_overrides
        .iter()
        .find(|(key, _)| normalize_model_name(key) == normalized)
        .map(|(_, info)| info)
}

const REASONING_EFFORT_LEVELS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

fn sanitize_efforts<'a>(items: impl Iterator<Item = &'a str>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for item in items {
        if REASONING_EFFORT_LEVELS.contains(&item) && !out.iter().any(|kept| kept == item) {
            out.push(item.to_string());
        }
    }
    out
}

pub fn reasoning_efforts_for_model(provider: Option<&ModelProvider>, model: &str) -> Vec<String> {
    if provider.is_some_and(|p| is_antigravity_oauth_provider(p.request.oauth.as_ref()))
        && antigravity_model_includes_effort(model)
    {
        return vec![];
    }
    if let Some(list) = provider
        .and_then(|provider| override_model_info(provider, model))
        .and_then(|info| info.reasoning_efforts.as_deref())
    {
        return sanitize_efforts(list.iter().map(String::as_str));
    }
    if let Some(list) = model_database_entry(provider_model_database_id(provider, model))
        .as_ref()
        .and_then(|entry| entry.get("reasoningEfforts"))
        .and_then(Value::as_array)
    {
        return sanitize_efforts(list.iter().filter_map(Value::as_str));
    }
    let id = normalize_model_name(provider_model_database_id(provider, model));
    if id.contains("gemini-3.1-flash-lite-image") {
        return vec!["high".into()];
    }
    if id.contains("gemini-3-pro") {
        return vec!["low".into(), "high".into()];
    }
    if provider.map(ModelProvider::api_format_kind) == Some(ProviderApiFormat::AnthropicMessages) {
        if let Some(profile) = claude_thinking_profile(model) {
            return profile.effort_levels();
        }
    }
    vec!["low".into(), "medium".into(), "high".into()]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn database(version: &str, context: u64) -> String {
        serde_json::json!({"_meta":{"version":version,"schemaVersion":1},"sample-1":{"displayName":"Sample","contextWindow":context,"capabilities":{"vision":true},"pricing":{"input":2}}}).to_string()
    }

    #[test]
    fn update_persists_refreshes_indexes_preserves_overlays_and_survives_restart() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(USER_FILE),
            r#"{"SAMPLE-1":{"pricing":{"input":9}},"private-model":{"contextWindow":123}}"#,
        )
        .unwrap();
        let bundled = database("2026-10-13.1", 100);
        let store = DatabaseStore::load(&bundled, Some(dir.path()));
        let old = store.snapshot();
        let mut incoming = validate(&database("2026-10-13.2", 200)).unwrap();
        incoming.insert("new-2.1".into(), incoming["sample-1"].clone());
        let updated = store
            .install(&serde_json::to_string(&incoming).unwrap(), dir.path())
            .unwrap();
        assert_eq!(updated.database["sample-1"]["contextWindow"], 200);
        assert_eq!(updated.database["sample-1"]["pricing"]["input"], 9);
        assert_eq!(updated.database["private-model"]["contextWindow"], 123);
        assert_eq!(updated.exact_norm["new-2-1"], "new-2.1");
        assert_eq!(old.database["sample-1"]["contextWindow"], 100);
        assert_eq!(updated.revision, 1);
        assert_eq!(updated.snapshot_id, store.snapshot().snapshot_id);
        assert_ne!(old.snapshot_id, updated.snapshot_id);
        assert_ne!(
            DatabaseStore::load(&bundled, None).snapshot().snapshot_id,
            old.snapshot_id
        );
        assert_eq!(
            DatabaseStore::load(&bundled, Some(dir.path()))
                .snapshot()
                .version,
            "2026-10-13.2"
        );
        assert_eq!(store.install(&bundled, dir.path()).unwrap().revision, 1);
        assert_eq!(
            DatabaseStore::load(&database("2026-10-14.1", 300), Some(dir.path()))
                .snapshot()
                .database["sample-1"]["contextWindow"],
            300
        );
    }

    #[test]
    fn invalid_download_and_write_failure_leave_last_good_data_intact() {
        let dir = tempfile::tempdir().unwrap();
        let bundled = database("2026-10-13.1", 100);
        let store = DatabaseStore::load(&bundled, Some(dir.path()));
        store
            .install(&database("2026-10-13.2", 200), dir.path())
            .unwrap();
        let saved = std::fs::read_to_string(dir.path().join(CACHE_FILE)).unwrap();
        let mut oversized_output: Value =
            serde_json::from_str(&database("2026-10-13.3", 300)).unwrap();
        oversized_output["sample-1"]["maxOutput"] = Value::from(301);
        for invalid in [
            "{}".into(),
            "broken JSON".into(),
            database("2026-10-13.3", 300).replace("\"schemaVersion\":1", "\"schemaVersion\":2"),
            database("2026-10-13.3", 300).replace("\"vision\":true", "\"vision\":\"yes\""),
            oversized_output.to_string(),
        ] {
            assert!(store.install(&invalid, dir.path()).is_err());
            assert_eq!(store.snapshot().version, "2026-10-13.2");
            assert_eq!(
                std::fs::read_to_string(dir.path().join(CACHE_FILE)).unwrap(),
                saved
            );
        }
        let blocked = dir.path().join("file-not-directory");
        std::fs::write(&blocked, "keep").unwrap();
        assert!(store
            .install(&database("2026-10-13.3", 300), &blocked)
            .is_err());
        assert_eq!(store.snapshot().version, "2026-10-13.2");
        std::fs::write(dir.path().join(CACHE_FILE), "truncated").unwrap();
        assert_eq!(
            DatabaseStore::load(&bundled, Some(dir.path()))
                .snapshot()
                .version,
            "2026-10-13.1"
        );
    }

    #[test]
    fn output_capacity_allows_the_context_boundary_and_unknown_windows() {
        for context in [300, 0] {
            let mut data: Value = serde_json::from_str(&database("2026-10-13.1", context)).unwrap();
            data["sample-1"]["maxOutput"] = Value::from(300);
            assert_eq!(
                validate(&data.to_string()).unwrap()["sample-1"]["maxOutput"],
                300
            );
        }
    }

    #[test]
    fn bundled_catalog_is_valid_and_version_revisions_sort_numerically() {
        validate(BUNDLED).unwrap();
        assert!(version_key("2026-10-13.10").unwrap() > version_key("2026-10-13.9").unwrap());
    }
}
