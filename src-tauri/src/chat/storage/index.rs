use super::conversations::{index_revision, read_conversation_file};
use super::*;

struct ConversationIndexCacheEntry {
    index: ConversationIndex,
    positions: HashMap<String, usize>,
    needs_persist: bool,
}

impl ConversationIndexCacheEntry {
    fn new(index: ConversationIndex, needs_persist: bool) -> Self {
        let positions = index
            .conversations
            .iter()
            .enumerate()
            .map(|(pos, row)| (row.id.clone(), pos))
            .collect();
        Self {
            index,
            positions,
            needs_persist,
        }
    }

    fn select(&self, ids: &HashSet<String>) -> Vec<ConversationListItem> {
        let mut positions: Vec<_> = ids
            .iter()
            .filter_map(|id| self.positions.get(id).copied())
            .collect();
        // Preserve the index order expected by existing sidebar callers.
        positions.sort_unstable();
        positions
            .into_iter()
            .map(|i| self.index.conversations[i].clone())
            .collect()
    }
}

fn conversation_index_cache() -> &'static Mutex<HashMap<PathBuf, ConversationIndexCacheEntry>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, ConversationIndexCacheEntry>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// A legacy revision is reusable only for the exact authoritative file verified at startup.
pub(super) fn verified_legacy_revision(path: &Path, source: &str) -> Option<u64> {
    let id = path.file_stem()?.to_str()?;
    let cache = conversation_index_cache()
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    let entry = cache.get(path.parent()?)?;
    let row = &entry.index.conversations[*entry.positions.get(id)?];
    row.legacy_header
        .as_ref()
        .filter(|header| header.source == source)?;
    row.revision
}

pub(super) fn forget_index_cache(dir: &Path) {
    conversation_index_cache()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .remove(dir);
}

fn remember_conversation_index_cache(dir: PathBuf, index: ConversationIndex, needs_persist: bool) {
    let entry = ConversationIndexCacheEntry::new(index, needs_persist);
    conversation_index_cache()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(dir, entry);
}

pub(crate) fn conversation_index_needs_persist(app: &dyn ChatDataRoot) -> bool {
    let Ok(dir) = conversations_dir(app) else {
        return false;
    };
    conversation_index_cache()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(&dir)
        .is_some_and(|entry| entry.needs_persist)
}

/// 把内存里补齐的索引写回 `index.json`。调用方必须持有 `index_lock`。
pub(crate) fn persist_healed_conversation_index(app: &dyn ChatDataRoot) -> Result<(), String> {
    if !conversation_index_needs_persist(app) {
        return Ok(());
    }
    let index = load_index_or_scan(app)?;
    save_index(app, &index)
}

pub(crate) fn load_index_or_scan(app: &dyn ChatDataRoot) -> Result<ConversationIndex, String> {
    with_cached_index(&conversations_dir(app)?, |entry| entry.index.clone())
}

pub(crate) fn index_rows_by_id(
    app: &dyn ChatDataRoot,
    ids: &HashSet<String>,
) -> Result<Vec<ConversationListItem>, String> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    with_cached_index(&conversations_dir(app)?, |entry| entry.select(ids))
}

fn with_cached_index<T>(
    dir: &Path,
    read: impl FnOnce(&ConversationIndexCacheEntry) -> T,
) -> Result<T, String> {
    let mut cache = conversation_index_cache()
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    if let Some(entry) = cache.get(dir) {
        return Ok(read(entry));
    }
    let (index, needs_persist) = load_index_or_scan_in_dir(dir)?;
    let entry = ConversationIndexCacheEntry::new(index, needs_persist);
    let result = read(&entry);
    cache.insert(dir.to_owned(), entry);
    Ok(result)
}

/// Reconcile only when the in-process index is cold. Existing rows need a
/// header check because a crash may have committed a body without its index.
/// Repository writers own index publication; this read cannot overwrite them.
pub(super) fn load_index_or_scan_in_dir(dir: &Path) -> Result<(ConversationIndex, bool), String> {
    let file_ids = conversation_file_ids_in_dir(dir)?;
    let (mut index, mut healed) = match load_index_in_dir(dir) {
        Ok(index) => (index, false),
        Err(e) => {
            eprintln!("conversation index unavailable, rebuilding list from files: {e}");
            (ConversationIndex::default(), true)
        }
    };
    let positions: HashMap<_, _> = index
        .conversations
        .iter()
        .enumerate()
        .map(|(position, item)| (item.id.clone(), position))
        .collect();
    for id in file_ids {
        let path = conversation_path_in_dir(dir, &id)?;
        let position = positions.get(&id).copied();
        if let Some(position) = position {
            match index_revision(&path) {
                Ok(revision) if index.conversations[position].revision != Some(revision) => {}
                _ => continue,
            }
        }
        healed = true;
        match read_conversation_file(&path, &id) {
            Ok(conversation) => {
                let item = ConversationListItem::from(&conversation);
                if let Some(position) = position {
                    index.conversations[position] = item;
                } else {
                    index.conversations.push(item);
                }
            }
            Err(error) => eprintln!("skip corrupt conversation file {id}: {error}"),
        }
    }
    Ok((index, healed))
}

/// Called under the index publication lock. A concurrent save or delete can replace
/// a file while background verification is reading its old inode.
pub(crate) fn publish_verified_legacy_rows(
    app: &dyn ChatDataRoot,
    rows: Vec<ConversationListItem>,
) -> Result<bool, String> {
    let dir = conversations_dir(app)?;
    let mut index = load_index_or_scan(app)?;
    let mut changed = false;
    let positions: HashMap<_, _> = index
        .conversations
        .iter()
        .enumerate()
        .map(|(i, r)| (r.id.clone(), i))
        .collect();
    for row in rows {
        let Some(pos) = positions.get(&row.id).copied() else {
            continue;
        };
        let path = dir.join(format!("{}.json", row.id));
        let stamp = fs::File::open(path)
            .ok()
            .and_then(|file| crate::chat::history_projection::stamp(&file).ok());
        let Some(header) = &row.legacy_header else {
            continue;
        };
        if stamp.as_ref() != Some(&header.source) {
            continue;
        }
        index.conversations[pos] = row;
        changed = true;
    }
    if changed {
        save_index(app, &index)?;
    }
    Ok(changed)
}

/// 纯逻辑:扫描给定目录,收集有效对话 id(只看文件名,不读内容)。
/// `validate_conversation_id` 要求 `conv_` 前缀 → 天然排除 index/projects/assistants.json。
pub(crate) fn conversation_file_ids_in_dir(dir: &Path) -> Result<Vec<String>, String> {
    let mut ids = Vec::new();
    for entry in fs::read_dir(dir).map_err(|e| format!("read conversations dir: {e}"))? {
        let entry = entry.map_err(|e| format!("read conversation directory entry: {e}"))?;
        let path = entry.path();
        if !matches!(
            path.extension().and_then(|ext| ext.to_str()),
            Some("json" | "sqlite3")
        ) {
            continue;
        }
        if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
            if validate_conversation_id(stem).is_ok() {
                ids.push(stem.to_string());
            }
        }
    }
    ids.sort_unstable();
    ids.dedup();
    Ok(ids)
}

/// 加载对话索引
pub fn load_index(app: &dyn ChatDataRoot) -> Result<ConversationIndex, String> {
    load_index_in_dir(&conversations_dir(app)?)
}

pub(super) fn load_index_in_dir(dir: &Path) -> Result<ConversationIndex, String> {
    let path = dir.join("index.json");
    if !path.exists() {
        return Ok(ConversationIndex::default());
    }

    let content = fs::read_to_string(&path).map_err(|e| format!("read index file: {e}"))?;
    serde_json::from_str(&content).map_err(|e| format!("parse index file: {e}"))
}

/// 保存对话索引
pub(crate) fn save_index(app: &dyn ChatDataRoot, index: &ConversationIndex) -> Result<(), String> {
    let path = index_file_path(app)?;
    let content = serde_json::to_string(index).map_err(|e| format!("serialize index: {e}"))?;
    let result = atomic_write(&path, &content, "index");
    if let Some(dir) = path.parent() {
        // The body is already durable. Keep its newest row for this process
        // and leave the index marked for retry if this write failed.
        remember_conversation_index_cache(dir.to_path_buf(), index.clone(), result.is_err());
    }
    result
}

#[cfg(test)]
mod selected_rows_tests {
    use super::*;

    fn history(count: usize) -> ConversationIndex {
        let row: ConversationListItem = serde_json::from_value(serde_json::json!({
            "id": "conv_0", "title": "Review a change", "preview": "x".repeat(100),
            "provider_id": "provider", "model": "model", "message_count": 10,
            "created_at": 1, "updated_at": 1
        }))
        .unwrap();
        ConversationIndex {
            conversations: (0..count)
                .map(|i| ConversationListItem {
                    id: format!("conv_{i}"),
                    updated_at: ((i * 7919) % count) as i64,
                    ..row.clone()
                })
                .collect(),
        }
    }

    #[test]
    fn targeted_reads_follow_published_index_order_across_replacement_and_eviction() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path();
        let ids = HashSet::from([
            "conv_7".to_string(),
            "conv_0".to_string(),
            "conv_missing".to_string(),
        ]);
        let read = || {
            with_cached_index(path, |entry| {
                entry
                    .select(&ids)
                    .into_iter()
                    .map(|r| r.id)
                    .collect::<Vec<_>>()
            })
            .unwrap()
        };
        let mut index = history(10);
        remember_conversation_index_cache(path.to_owned(), index.clone(), false);
        assert_eq!(read(), ["conv_0", "conv_7"]);
        index.conversations.reverse();
        remember_conversation_index_cache(path.to_owned(), index, true);
        assert_eq!(read(), ["conv_7", "conv_0"]);
        forget_index_cache(path);
        assert!(read().is_empty());
        forget_index_cache(path);
        assert!(with_cached_index(&path.join("missing"), |entry| entry.select(&ids)).is_err());
    }

    // Run each case in a new process under /usr/bin/time -l for peak RSS.
    // This isolates warm summary selection and encoding, excluding transport.
    #[test]
    #[ignore = "manual warm-index microbenchmark"]
    fn measure_summary_selection() {
        let count: usize = std::env::var("KIVIO_HISTORY").unwrap().parse().unwrap();
        let dirty: usize = std::env::var("KIVIO_DIRTY").unwrap().parse().unwrap();
        let indexed = std::env::var("KIVIO_LOOKUP").unwrap() == "indexed";
        let ids: HashSet<_> = (0..dirty)
            .map(|i| format!("conv_{}", count - 1 - i))
            .collect();
        let index = history(count);
        let (cache, old) = if indexed {
            (Some(ConversationIndexCacheEntry::new(index, false)), None)
        } else {
            (None, Some(index))
        };
        let mut samples = Vec::new();
        let mut bytes = 0;
        for n in 0..35 {
            let start = std::time::Instant::now();
            let selected = if let Some(cache) = &cache {
                cache.select(&ids)
            } else {
                let mut rows = old.as_ref().unwrap().conversations.clone();
                rows.sort_by_key(|r| std::cmp::Reverse(r.updated_at));
                rows.retain(|row| ids.contains(&row.id));
                rows
            };
            assert_eq!(selected.len(), dirty);
            bytes = std::hint::black_box(serde_json::to_vec(&selected).unwrap()).len();
            if n >= 5 {
                samples.push(start.elapsed().as_nanos());
            }
        }
        samples.sort_unstable();
        println!(
            "history={count} dirty={dirty} indexed={indexed} median_ns={} p95_ns={} bytes={bytes}",
            samples[15], samples[28]
        );
    }
}
