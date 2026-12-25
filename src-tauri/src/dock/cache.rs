//! Dock 内部内存缓存基础设施：路径键归一化、有界 TTL 缓存与 panic 安全的 single-flight 并发合并。
//! 纯内存实现，不落盘，不存放任何凭据或密钥。

use std::collections::HashMap;
use std::hash::Hash;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// 将任意工作目录/仓库路径归一化为跨模块一致的缓存键：
/// - 尽可能 canonicalize 以消除符号链接和相对段差异；
/// - 去除 Windows `\\?\` / `\\?\UNC\` 前缀并统一为 `/`；
/// - 去掉非根路径尾随 `/`；
/// - Windows 路径大小写不敏感，统一小写。
pub(super) fn normalize_path_key(path: &Path) -> String {
    let resolved = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    normalize_path_str(&resolved.to_string_lossy())
}

pub(super) fn normalize_path_str(raw: &str) -> String {
    let trimmed = raw.trim();
    let stripped = if let Some(unc) = trimmed.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{unc}")
    } else if let Some(rest) = trimmed.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        trimmed.to_string()
    };
    let mut normalized = stripped.replace('\\', "/");
    while normalized.len() > 1 && normalized.ends_with('/') {
        // 保留 Windows 盘符根目录（如 `C:/`）。
        if normalized.len() == 3 && normalized.as_bytes()[1] == b':' {
            break;
        }
        normalized.pop();
    }
    #[cfg(windows)]
    {
        normalized = normalized.to_lowercase();
    }
    normalized
}

/// 判断 `candidate` 是否与 `root` 相同或位于 `root` 之下（均须为 `normalize_path_key` 产物）。
pub(super) fn is_same_or_child_key(candidate: &str, root: &str) -> bool {
    if candidate == root {
        return true;
    }
    if root.is_empty() {
        return false;
    }
    if root.ends_with('/') {
        candidate.starts_with(root)
    } else {
        candidate.len() > root.len()
            && candidate.starts_with(root)
            && candidate.as_bytes()[root.len()] == b'/'
    }
}

struct CacheEntry<V> {
    value: V,
    expires_at: Instant,
    last_accessed: Instant,
    approx_bytes: usize,
}

enum InFlightOutcome<V> {
    Pending,
    Ready(Result<V, String>),
    Aborted,
}

struct InFlightSlot<V> {
    invalidated: AtomicBool,
    outcome: Mutex<InFlightOutcome<V>>,
    condvar: Condvar,
}

impl<V> InFlightSlot<V> {
    fn new() -> Self {
        Self {
            invalidated: AtomicBool::new(false),
            outcome: Mutex::new(InFlightOutcome::Pending),
            condvar: Condvar::new(),
        }
    }

    fn wait(&self) -> Option<Result<V, String>>
    where
        V: Clone,
    {
        let mut guard = self
            .outcome
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        loop {
            match &*guard {
                InFlightOutcome::Pending => {
                    guard = self
                        .condvar
                        .wait(guard)
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                }
                InFlightOutcome::Ready(result) => return Some(result.clone()),
                InFlightOutcome::Aborted => return None,
            }
        }
    }

    fn complete(&self, result: Result<V, String>) {
        let mut guard = self
            .outcome
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = InFlightOutcome::Ready(result);
        self.condvar.notify_all();
    }

    fn abort(&self) {
        let mut guard = self
            .outcome
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if matches!(*guard, InFlightOutcome::Pending) {
            *guard = InFlightOutcome::Aborted;
            self.condvar.notify_all();
        }
    }
}

struct CacheInner<K, V> {
    entries: HashMap<K, CacheEntry<V>>,
    inflight: HashMap<K, Arc<InFlightSlot<V>>>,
    total_bytes: usize,
}

impl<K, V> Default for CacheInner<K, V> {
    fn default() -> Self {
        Self {
            entries: HashMap::new(),
            inflight: HashMap::new(),
            total_bytes: 0,
        }
    }
}

/// 保证 leader 线程即使 panic 也会清理 inflight 槽位并唤醒等待线程，防止死锁。
struct LeaderCleanupGuard<'a, K: Eq + Hash, V> {
    inner: &'a Mutex<CacheInner<K, V>>,
    key: &'a K,
    slot: &'a Arc<InFlightSlot<V>>,
    finished: bool,
}

impl<K: Eq + Hash, V> Drop for LeaderCleanupGuard<'_, K, V> {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        {
            let mut inner = self
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if inner
                .inflight
                .get(self.key)
                .is_some_and(|existing| Arc::ptr_eq(existing, self.slot))
            {
                inner.inflight.remove(self.key);
            }
        }
        self.slot.abort();
    }
}

/// 线程安全的有界内存 TTL 缓存，带 single-flight 并发合并与失效后防迟到写回。
pub(super) struct SingleFlightTtlCache<K, V> {
    capacity: usize,
    max_bytes: Option<usize>,
    inner: Mutex<CacheInner<K, V>>,
}

impl<K, V> SingleFlightTtlCache<K, V>
where
    K: Eq + Hash + Clone,
    V: Clone,
{
    pub(super) fn new(capacity: usize, max_bytes: Option<usize>) -> Self {
        Self {
            capacity: capacity.max(1),
            max_bytes,
            inner: Mutex::new(CacheInner::default()),
        }
    }

    /// 先查内存缓存；未命中则合并同 key 并发请求，仅由单个 leader 执行 `loader`。
    /// `loader` 返回 `(value, ttl_override)`：
    /// - 返回 `Some(ttl)` 且 `ttl > ZERO` 时写入内存缓存；
    /// - 返回 `None` 或 `Duration::ZERO`（以及任何 `Err`）不写入缓存；
    /// - 若加载期间发生针对该 key 的失效，leader 结果不会回填缓存（防迟到写回）。
    pub(super) fn get_or_load_with_ttl<F, SizeFn>(
        &self,
        key: K,
        mut loader: F,
        size_fn: SizeFn,
    ) -> Result<V, String>
    where
        F: FnMut() -> Result<(V, Option<Duration>), String>,
        SizeFn: Fn(&V) -> usize,
    {
        loop {
            let slot_or_leader = {
                let mut inner = self
                    .inner
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let now = Instant::now();
                if let Some(entry) = inner.entries.get_mut(&key) {
                    if entry.expires_at > now {
                        entry.last_accessed = now;
                        return Ok(entry.value.clone());
                    }
                    if let Some(expired) = inner.entries.remove(&key) {
                        inner.total_bytes = inner.total_bytes.saturating_sub(expired.approx_bytes);
                    }
                }
                if let Some(existing) = inner.inflight.get(&key) {
                    Err(Arc::clone(existing))
                } else {
                    let slot = Arc::new(InFlightSlot::new());
                    inner.inflight.insert(key.clone(), Arc::clone(&slot));
                    Ok(slot)
                }
            };

            match slot_or_leader {
                Err(existing_slot) => {
                    if let Some(result) = existing_slot.wait() {
                        return result;
                    }
                    // leader 异常退出（panic）时重新竞争执行。
                    continue;
                }
                Ok(slot) => {
                    let mut guard = LeaderCleanupGuard {
                        inner: &self.inner,
                        key: &key,
                        slot: &slot,
                        finished: false,
                    };
                    let loaded = loader();
                    let result: Result<V, String> = match loaded {
                        Ok((value, ttl)) => {
                            let now = Instant::now();
                            let mut inner = self
                                .inner
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                            if inner
                                .inflight
                                .get(&key)
                                .is_some_and(|existing| Arc::ptr_eq(existing, &slot))
                            {
                                inner.inflight.remove(&key);
                            }
                            if !slot.invalidated.load(Ordering::Acquire) {
                                if let Some(ttl) = ttl.filter(|d| !d.is_zero()) {
                                    let approx_bytes = size_fn(&value);
                                    let fits_budget =
                                        self.max_bytes.is_none_or(|limit| approx_bytes <= limit);
                                    if fits_budget {
                                        if let Some(prev) = inner.entries.remove(&key) {
                                            inner.total_bytes =
                                                inner.total_bytes.saturating_sub(prev.approx_bytes);
                                        }
                                        inner.total_bytes =
                                            inner.total_bytes.saturating_add(approx_bytes);
                                        inner.entries.insert(
                                            key.clone(),
                                            CacheEntry {
                                                value: value.clone(),
                                                expires_at: now + ttl,
                                                last_accessed: now,
                                                approx_bytes,
                                            },
                                        );
                                        self.evict_locked(&mut inner, now);
                                    }
                                }
                            }
                            Ok(value)
                        }
                        Err(error) => {
                            let mut inner = self
                                .inner
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                            if inner
                                .inflight
                                .get(&key)
                                .is_some_and(|existing| Arc::ptr_eq(existing, &slot))
                            {
                                inner.inflight.remove(&key);
                            }
                            Err(error)
                        }
                    };
                    guard.finished = true;
                    slot.complete(result.clone());
                    return result;
                }
            }
        }
    }

    pub(super) fn get_or_load<F, TtlFn, SizeFn>(
        &self,
        key: K,
        mut loader: F,
        ttl_fn: TtlFn,
        size_fn: SizeFn,
    ) -> Result<V, String>
    where
        F: FnMut() -> Result<V, String>,
        TtlFn: Fn(&V) -> Option<Duration>,
        SizeFn: Fn(&V) -> usize,
    {
        self.get_or_load_with_ttl(
            key,
            || {
                let value = loader()?;
                let ttl = ttl_fn(&value);
                Ok((value, ttl))
            },
            size_fn,
        )
    }

    #[cfg(test)]
    pub(super) fn get_cached(&self, key: &K) -> Option<V> {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let now = Instant::now();
        if let Some(entry) = inner.entries.get_mut(key) {
            if entry.expires_at > now {
                entry.last_accessed = now;
                return Some(entry.value.clone());
            }
            if let Some(expired) = inner.entries.remove(key) {
                inner.total_bytes = inner.total_bytes.saturating_sub(expired.approx_bytes);
            }
        }
        None
    }

    pub(super) fn invalidate_where<P>(&self, mut predicate: P)
    where
        P: FnMut(&K) -> bool,
    {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut removed_bytes = 0usize;
        inner.entries.retain(|key, entry| {
            if predicate(key) {
                removed_bytes = removed_bytes.saturating_add(entry.approx_bytes);
                false
            } else {
                true
            }
        });
        inner.total_bytes = inner.total_bytes.saturating_sub(removed_bytes);

        inner.inflight.retain(|key, slot| {
            if predicate(key) {
                slot.invalidated.store(true, Ordering::Release);
                false
            } else {
                true
            }
        });
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .entries
            .len()
    }

    fn evict_locked(&self, inner: &mut CacheInner<K, V>, now: Instant) {
        let mut removed_bytes = 0usize;
        inner.entries.retain(|_, entry| {
            if entry.expires_at <= now {
                removed_bytes = removed_bytes.saturating_add(entry.approx_bytes);
                false
            } else {
                true
            }
        });
        inner.total_bytes = inner.total_bytes.saturating_sub(removed_bytes);

        while inner.entries.len() > self.capacity
            || self
                .max_bytes
                .is_some_and(|limit| inner.total_bytes > limit && !inner.entries.is_empty())
        {
            let oldest_key = inner
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.last_accessed)
                .map(|(k, _)| k.clone());
            let Some(oldest_key) = oldest_key else {
                break;
            };
            if let Some(evicted) = inner.entries.remove(&oldest_key) {
                inner.total_bytes = inner.total_bytes.saturating_sub(evicted.approx_bytes);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use std::sync::Barrier;
    use std::thread;

    #[test]
    fn normalize_path_str_strips_verbatim_and_trailing_slash() {
        let a = normalize_path_str(r"\\?\C:\Work\Repo\");
        let b = normalize_path_str("C:/Work/Repo");
        assert_eq!(a, b);
        assert_eq!(normalize_path_str("/tmp/demo/"), "/tmp/demo");
        assert_eq!(normalize_path_str("/"), "/");
    }

    #[test]
    fn is_same_or_child_key_matches_boundaries() {
        assert!(is_same_or_child_key("/a/b", "/a/b"));
        assert!(is_same_or_child_key("/a/b/c", "/a/b"));
        assert!(!is_same_or_child_key("/a/bc", "/a/b"));
        assert!(is_same_or_child_key("/a/b", "/"));
    }

    #[test]
    fn single_flight_coalesces_concurrent_loads() {
        let cache = Arc::new(SingleFlightTtlCache::<String, usize>::new(16, None));
        let calls = Arc::new(AtomicUsize::new(0));
        let barrier = Arc::new(Barrier::new(4));

        let mut handles = Vec::new();
        for _ in 0..4 {
            let cache = Arc::clone(&cache);
            let calls = Arc::clone(&calls);
            let barrier = Arc::clone(&barrier);
            handles.push(thread::spawn(move || {
                barrier.wait();
                cache
                    .get_or_load(
                        "k".to_string(),
                        || {
                            let n = calls.fetch_add(1, Ordering::SeqCst) + 1;
                            thread::sleep(Duration::from_millis(40));
                            Ok(n * 10)
                        },
                        |_| Some(Duration::from_secs(60)),
                        |_| 8,
                    )
                    .unwrap()
            }));
        }

        let results: Vec<usize> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        assert_eq!(results, vec![10, 10, 10, 10]);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn invalidation_during_inflight_prevents_stale_writeback() {
        let cache = Arc::new(SingleFlightTtlCache::<String, String>::new(16, None));
        let started = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));

        let cache_bg = Arc::clone(&cache);
        let started_bg = Arc::clone(&started);
        let release_bg = Arc::clone(&release);
        let handle = thread::spawn(move || {
            cache_bg
                .get_or_load(
                    "repo".to_string(),
                    || {
                        started_bg.wait();
                        release_bg.wait();
                        Ok("stale".to_string())
                    },
                    |_| Some(Duration::from_secs(60)),
                    String::len,
                )
                .unwrap()
        });

        started.wait();
        cache.invalidate_where(|k| k == "repo");
        release.wait();

        assert_eq!(handle.join().unwrap(), "stale");
        assert_eq!(cache.get_cached(&"repo".to_string()), None);

        let fresh = cache
            .get_or_load(
                "repo".to_string(),
                || Ok("fresh".to_string()),
                |_| Some(Duration::from_secs(60)),
                String::len,
            )
            .unwrap();
        assert_eq!(fresh, "fresh");
    }

    #[test]
    fn ttl_zero_and_errors_are_not_cached_and_byte_budget_evicts() {
        let cache = SingleFlightTtlCache::<String, String>::new(10, Some(10));
        let err = cache.get_or_load(
            "bad".to_string(),
            || Err("transient".to_string()),
            |_| Some(Duration::from_secs(60)),
            String::len,
        );
        assert!(err.is_err());
        assert_eq!(cache.len(), 0);

        let _ = cache
            .get_or_load(
                "a".to_string(),
                || Ok("123456".to_string()),
                |_| Some(Duration::from_secs(60)),
                String::len,
            )
            .unwrap();
        thread::sleep(Duration::from_millis(5));
        let _ = cache
            .get_or_load(
                "b".to_string(),
                || Ok("abcdef".to_string()),
                |_| Some(Duration::from_secs(60)),
                String::len,
            )
            .unwrap();
        // 总字节 12 > 10，淘汰最老的 "a"。
        assert_eq!(cache.get_cached(&"a".to_string()), None);
        assert_eq!(
            cache.get_cached(&"b".to_string()).as_deref(),
            Some("abcdef")
        );
    }
}
