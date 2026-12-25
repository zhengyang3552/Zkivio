//! Dock 文件树命令：单层列表、搜索、增删改名、系统打开。
//! 路径安全思路参考 LiveAgent `commands/workspace/fs.rs`，精简为
//! `Result<T, String>` 错误模型。

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use base64::{engine::general_purpose::STANDARD, Engine as _};
use ignore::WalkBuilder;
use serde::Serialize;

use super::cache::{is_same_or_child_key, normalize_path_key, SingleFlightTtlCache};
use super::watch;

/// 单层列表上限：超出置 hasMore，前端提示收敛目录。
const FS_LIST_MAX_ENTRIES: usize = 1000;
/// 搜索候选池上限：遍历是深度优先，只收到 max_results 会让浅层结果被先填满，
/// 先收一批更大的候选再按匹配质量排序截断。
const FS_SEARCH_CANDIDATE_LIMIT: usize = 2000;
const FS_SEARCH_DEFAULT_MAX_RESULTS: usize = 100;
/// 工作区文件搜索内存索引单仓上限（纯内存，不落盘）。
const WORKSPACE_INDEX_MAX_ENTRIES: usize = 25_000;
/// 进程内最多缓存的工作区搜索索引数（按最近访问淘汰）。
const WORKSPACE_INDEX_MAX_WORKSPACES: usize = 16;
/// 工作区搜索索引空闲淘汰时长（15 分钟）。
const WORKSPACE_INDEX_IDLE_TTL: Duration = Duration::from_secs(15 * 60);
/// 当工作目录未被原生 watcher 监听时的短兜底 TTL，避免逐字输入重复扫盘同时快速感知外部变动。
const WORKSPACE_INDEX_UNWATCHED_TTL: Duration = Duration::from_secs(3);
/// 项目图标正负内存缓存策略：命中 5 分钟，未找到 60 秒。
const PROJECT_ICON_POSITIVE_TTL: Duration = Duration::from_secs(5 * 60);
const PROJECT_ICON_NEGATIVE_TTL: Duration = Duration::from_secs(60);
const PROJECT_ICON_CACHE_CAPACITY: usize = 256;
const PROJECT_ICON_CACHE_MAX_BYTES: usize = 16 * 1024 * 1024;
/// 搜索时跳过的常见大目录（遍历时整棵剪枝）。
const FS_SEARCH_SKIP_DIRS: &[&str] = &[
    "node_modules",
    "target",
    "dist",
    "build",
    "out",
    "vendor",
    "Pods",
    "DerivedData",
    "__pycache__",
    "venv",
    ".git",
];

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DockFsEntry {
    pub path: String,
    pub kind: String,
    pub hidden: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FsListResponse {
    pub entries: Vec<DockFsEntry>,
    pub has_more: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FsSearchResponse {
    pub entries: Vec<DockFsEntry>,
    pub truncated: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FsWriteResponse {
    pub path: String,
    pub kind: String,
}

/// 文件查看器单次读取上限（1 MiB）：超出让用户走系统应用，不做分页。
const FS_READ_MAX_BYTES: u64 = 1024 * 1024;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FsReadResponse {
    pub path: String,
    pub content: String,
    pub size: u64,
}

// ---- 路径安全 ----

/// workdir 必须是已存在的绝对目录，canonicalize 后作为一切校验的基准。
fn canonicalize_workdir(workdir: &str) -> Result<PathBuf, String> {
    let raw = workdir.trim();
    if raw.is_empty() {
        return Err("工作目录不能为空。".to_string());
    }
    let path = PathBuf::from(raw);
    if !path.is_absolute() {
        return Err(format!("工作目录必须是绝对路径：{raw}"));
    }
    let meta = fs::metadata(&path).map_err(|_| format!("工作目录不存在：{raw}"))?;
    if !meta.is_dir() {
        return Err(format!("工作目录不是目录：{raw}"));
    }
    fs::canonicalize(&path).map_err(|e| format!("解析工作目录失败：{e}"))
}

fn is_windows_reserved_name(input: &str) -> bool {
    let stem = input
        .split('.')
        .next()
        .unwrap_or(input)
        .trim_matches(|ch| ch == ' ' || ch == '.')
        .to_ascii_uppercase();
    matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.as_bytes()[3].is_ascii_digit()
            && stem.as_bytes()[3] != b'0')
}

/// 清洗相对路径：拒绝 `..`、根/前缀组件、`:`（Windows 盘符/ADS）、Windows
/// 保留名。保留名在所有平台都拒绝——workspace 可能跨平台共享，且单测在 macOS 跑。
fn sanitize_rel_path_core(input: &str) -> Result<Option<PathBuf>, String> {
    let normalized = input.trim().replace('\\', "/");
    if normalized.is_empty() {
        return Err("路径不能为空。".to_string());
    }
    let mut out = PathBuf::new();
    for component in Path::new(&normalized).components() {
        match component {
            Component::Prefix(_) | Component::RootDir | Component::ParentDir => {
                return Err(format!("路径不合法：{input}"));
            }
            Component::CurDir => {}
            Component::Normal(seg) => {
                let segment = seg.to_string_lossy();
                if segment.contains(':') || is_windows_reserved_name(&segment) {
                    return Err(format!("路径不合法：{input}"));
                }
                out.push(seg);
            }
        }
    }
    if out.as_os_str().is_empty() {
        return Ok(None);
    }
    Ok(Some(out))
}

fn sanitize_rel_path(input: &str) -> Result<PathBuf, String> {
    sanitize_rel_path_core(input)?.ok_or_else(|| format!("路径不合法：{input}"))
}

fn sanitize_optional_rel_path(input: Option<String>) -> Result<Option<PathBuf>, String> {
    match input {
        None => Ok(None),
        Some(value) => {
            if value.trim().is_empty() {
                return Ok(None);
            }
            sanitize_rel_path_core(&value)
        }
    }
}

/// 解析已存在的目标：canonicalize 后必须仍在 workdir 内（防 symlink 逃逸）。
fn resolve_target(workdir: &Path, rel: &Path) -> Result<PathBuf, String> {
    let target = workdir.join(rel);
    let canon =
        fs::canonicalize(&target).map_err(|e| format!("路径不存在：{}（{e}）", rel.display()))?;
    if !canon.starts_with(workdir) {
        return Err(format!("路径越出工作目录：{}", rel.display()));
    }
    Ok(canon)
}

/// 写入类操作校验父目录（目标本身尚不存在，无法 canonicalize）。
fn resolve_parent_for_write(
    workdir: &Path,
    rel: &Path,
) -> Result<(PathBuf, std::ffi::OsString), String> {
    let name = rel
        .file_name()
        .ok_or_else(|| "目标路径不合法。".to_string())?
        .to_os_string();
    let parent_rel = rel.parent().map(Path::to_path_buf).unwrap_or_default();
    let parent = resolve_target(workdir, &parent_rel)?;
    if !parent.is_dir() {
        return Err(format!("父路径不是目录：{}", parent_rel.display()));
    }
    Ok((parent, name))
}

fn rel_to_workdir_str(workdir: &Path, abs: &Path) -> String {
    abs.strip_prefix(workdir)
        .unwrap_or(abs)
        .to_string_lossy()
        .replace('\\', "/")
}

// ---- 遍历 ----

fn build_walker(base: &Path, max_depth: Option<usize>, show_hidden: bool) -> ignore::Walk {
    let mut builder = WalkBuilder::new(base);
    // show_hidden=false：过滤点文件且尊重 .gitignore；true：全量放开，
    // hidden 标记由调用方与可见遍历 diff 得出。require_git(false) 让
    // .gitignore 在非 git 仓库目录同样生效（chat-workspaces 通常不是仓库）。
    builder
        .hidden(!show_hidden)
        .ignore(!show_hidden)
        .git_ignore(!show_hidden)
        .git_global(!show_hidden)
        .git_exclude(!show_hidden)
        .require_git(false)
        .follow_links(false);
    if let Some(depth) = max_depth {
        builder.max_depth(Some(depth));
    }
    builder.build()
}

fn visible_paths(base: &Path, max_depth: Option<usize>) -> HashSet<PathBuf> {
    build_walker(base, max_depth, false)
        .filter_map(Result::ok)
        .map(|entry| entry.into_path())
        .collect()
}

// ---- 命令实现 ----

fn fs_list_impl(
    workdir: &Path,
    path: Option<String>,
    max_results: Option<usize>,
    show_hidden: Option<bool>,
) -> Result<FsListResponse, String> {
    let rel = sanitize_optional_rel_path(path)?;
    let base = match rel.as_ref() {
        None => workdir.to_path_buf(),
        Some(rel) => resolve_target(workdir, rel)?,
    };
    let show_hidden = show_hidden.unwrap_or(false);
    let max_results = max_results
        .unwrap_or(FS_LIST_MAX_ENTRIES)
        .clamp(1, FS_LIST_MAX_ENTRIES);

    let meta = fs::metadata(&base).map_err(|e| format!("读取路径失败：{e}"))?;
    if meta.is_file() {
        return Ok(FsListResponse {
            entries: vec![DockFsEntry {
                path: rel_to_workdir_str(workdir, &base),
                kind: "file".to_string(),
                hidden: false,
            }],
            has_more: false,
        });
    }
    if !meta.is_dir() {
        return Err("只能列目录或文件。".to_string());
    }

    // show_hidden 时用一次可见遍历做 diff，给放开的条目标 hidden 标记。
    let normally_visible = show_hidden.then(|| visible_paths(&base, Some(1)));
    let mut entries = Vec::new();
    let mut has_more = false;
    for result in build_walker(&base, Some(1), show_hidden) {
        let entry = match result {
            Ok(entry) => entry,
            Err(_) => continue,
        };
        if entry.path() == base.as_path() {
            continue;
        }
        let Some(file_type) = entry.file_type() else {
            continue;
        };
        if entries.len() >= max_results {
            has_more = true;
            break;
        }
        entries.push(DockFsEntry {
            path: rel_to_workdir_str(workdir, entry.path()),
            kind: if file_type.is_dir() { "dir" } else { "file" }.to_string(),
            hidden: normally_visible
                .as_ref()
                .is_some_and(|paths| !paths.contains(entry.path())),
        });
    }
    // 目录优先排序由前端做，这里只需稳定顺序。
    entries.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(FsListResponse { entries, has_more })
}

// The root response stays readable by older clients. Missing branches always
// fall back to the regular single-directory call (including its error handling).
#[derive(Debug, Serialize)]
pub struct FsTreeListing {
    #[serde(flatten)]
    root: FsListResponse,
    #[serde(skip_serializing_if = "Option::is_none")]
    expanded: Option<Vec<ExpandedDirectory>>,
}

#[derive(Debug, Serialize)]
struct ExpandedDirectory {
    path: String,
    #[serde(flatten)]
    listing: FsListResponse,
}

fn list_expanded(
    wd: &Path,
    root: &FsListResponse,
    paths: Vec<String>,
    limit: Option<usize>,
    show_hidden: Option<bool>,
) -> Vec<ExpandedDirectory> {
    const MAX_DIRS: usize = 16;
    let mut remaining_entries = 2_000;
    let mut remaining_bytes = 384 * 1024;
    let mut visible = HashSet::new();
    let mut result = Vec::new();
    let dirs = |listing: &FsListResponse| {
        listing
            .entries
            .iter()
            .filter(|e| e.kind == "dir")
            .map(|e| e.path.clone())
            .collect::<Vec<_>>()
    };
    visible.extend(dirs(root));
    // Only walk immediate children actually returned by the previous level.
    // Each child also goes through the same canonical path checks as a manual click.
    for path in paths.into_iter().take(MAX_DIRS) {
        if remaining_entries == 0 || remaining_bytes == 0 {
            break;
        }
        if path.len() > 4096 || path.trim() != path || !visible.remove(&path) {
            continue;
        }
        let Ok(listing) = fs_list_impl(wd, Some(path.clone()), limit, show_hidden) else {
            continue;
        };
        if listing.entries.len() > remaining_entries {
            continue;
        }
        let dir = ExpandedDirectory { path, listing };
        let Ok(encoded) = serde_json::to_vec(&dir) else {
            continue;
        };
        if encoded.len() + 1 > remaining_bytes {
            break;
        }
        remaining_bytes -= encoded.len() + 1;
        remaining_entries -= dir.listing.entries.len();
        visible.extend(dirs(&dir.listing));
        result.push(dir);
    }
    result
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn dock_fs_list(
    workdir: String,
    path: Option<String>,
    max_results: Option<usize>,
    show_hidden: Option<bool>,
    expanded_paths: Option<Vec<String>>,
) -> Result<FsTreeListing, String> {
    crate::host::async_runtime::spawn_blocking(move || {
        let wd = canonicalize_workdir(&workdir)?;
        let is_root = path.as_deref().unwrap_or_default().is_empty();
        let root = fs_list_impl(&wd, path, max_results, show_hidden)?;
        let expanded = expanded_paths
            .filter(|_| is_root)
            .map(|paths| list_expanded(&wd, &root, paths, max_results, show_hidden));
        Ok(FsTreeListing { root, expanded })
    })
    .await
    .map_err(|e| format!("dock_fs_list join: {e}"))?
}

#[derive(Debug, Clone)]
struct IndexedEntry {
    path: String,
    path_lower: String,
    is_dir: bool,
    hidden: bool,
}

#[derive(Debug)]
struct WorkspaceIndexSnapshot {
    entries: Vec<IndexedEntry>,
    truncated: bool,
    built_at: Instant,
    watch_active: bool,
    fs_revision: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct SearchIndexKey {
    workdir_key: String,
    show_hidden: bool,
}

struct WorkspaceIndexRecord {
    snapshot: Arc<WorkspaceIndexSnapshot>,
    last_accessed: Instant,
}

enum IndexInFlightOutcome {
    Pending,
    Ready(Result<Arc<WorkspaceIndexSnapshot>, String>),
    Aborted,
}

struct IndexInFlightSlot {
    invalidated: AtomicBool,
    outcome: Mutex<IndexInFlightOutcome>,
    condvar: Condvar,
}

impl IndexInFlightSlot {
    fn new() -> Self {
        Self {
            invalidated: AtomicBool::new(false),
            outcome: Mutex::new(IndexInFlightOutcome::Pending),
            condvar: Condvar::new(),
        }
    }

    fn wait(&self) -> Option<Result<Arc<WorkspaceIndexSnapshot>, String>> {
        let mut guard = self
            .outcome
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        loop {
            match &*guard {
                IndexInFlightOutcome::Pending => {
                    guard = self
                        .condvar
                        .wait(guard)
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                }
                IndexInFlightOutcome::Ready(result) => return Some(result.clone()),
                IndexInFlightOutcome::Aborted => return None,
            }
        }
    }

    fn complete(&self, result: Result<Arc<WorkspaceIndexSnapshot>, String>) {
        let mut guard = self
            .outcome
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = IndexInFlightOutcome::Ready(result);
        self.condvar.notify_all();
    }

    fn abort(&self) {
        let mut guard = self
            .outcome
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if matches!(*guard, IndexInFlightOutcome::Pending) {
            *guard = IndexInFlightOutcome::Aborted;
            self.condvar.notify_all();
        }
    }
}

#[derive(Default)]
struct SearchIndexInner {
    entries: HashMap<SearchIndexKey, WorkspaceIndexRecord>,
    inflight: HashMap<SearchIndexKey, Arc<IndexInFlightSlot>>,
}

struct IndexLeaderGuard<'a> {
    inner: &'a Mutex<SearchIndexInner>,
    key: &'a SearchIndexKey,
    slot: &'a Arc<IndexInFlightSlot>,
    finished: bool,
}

impl Drop for IndexLeaderGuard<'_> {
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

/// 按 canonical workdir 维护的纯内存工作区文件路径索引：
/// - 单仓上限 25,000 条、15 分钟空闲淘汰、无 watcher 时短 TTL 兜底；
/// - 接入 `dock::watch` 版本号与事件失效，支持 single-flight 防并发扫盘风暴；
/// - 绝不落盘。
struct WorkspaceSearchIndexCache {
    max_entries: usize,
    max_workspaces: usize,
    idle_ttl: Duration,
    unwatched_ttl: Duration,
    inner: Mutex<SearchIndexInner>,
    #[cfg(test)]
    build_count: std::sync::atomic::AtomicUsize,
}

impl WorkspaceSearchIndexCache {
    fn new(
        max_entries: usize,
        max_workspaces: usize,
        idle_ttl: Duration,
        unwatched_ttl: Duration,
    ) -> Self {
        Self {
            max_entries: max_entries.max(1),
            max_workspaces: max_workspaces.max(1),
            idle_ttl,
            unwatched_ttl,
            inner: Mutex::new(SearchIndexInner::default()),
            #[cfg(test)]
            build_count: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    fn is_snapshot_valid(
        &self,
        snapshot: &WorkspaceIndexSnapshot,
        watch_state: watch::WatchRevisionSnapshot,
        now: Instant,
    ) -> bool {
        if watch_state.active {
            snapshot.watch_active && snapshot.fs_revision == watch_state.fs_revision
        } else {
            !snapshot.watch_active
                && now.saturating_duration_since(snapshot.built_at) < self.unwatched_ttl
        }
    }

    fn sweep_idle_locked(&self, inner: &mut SearchIndexInner, now: Instant) {
        inner.entries.retain(|_, record| {
            now.saturating_duration_since(record.last_accessed) < self.idle_ttl
        });
    }

    fn evict_overflow_locked(&self, inner: &mut SearchIndexInner) {
        while inner.entries.len() > self.max_workspaces {
            let oldest = inner
                .entries
                .iter()
                .min_by_key(|(_, record)| record.last_accessed)
                .map(|(k, _)| k.clone());
            let Some(oldest) = oldest else {
                break;
            };
            inner.entries.remove(&oldest);
        }
    }

    fn get_or_build(
        &self,
        workdir: &Path,
        show_hidden: bool,
    ) -> Result<Arc<WorkspaceIndexSnapshot>, String> {
        let key = SearchIndexKey {
            workdir_key: normalize_path_key(workdir),
            show_hidden,
        };
        loop {
            let watch_before = watch::watch_snapshot(workdir);
            let slot_or_leader = {
                let mut inner = self
                    .inner
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let now = Instant::now();
                self.sweep_idle_locked(&mut inner, now);
                if let Some(record) = inner.entries.get_mut(&key) {
                    if self.is_snapshot_valid(&record.snapshot, watch_before, now) {
                        record.last_accessed = now;
                        return Ok(Arc::clone(&record.snapshot));
                    }
                    inner.entries.remove(&key);
                }
                if let Some(existing) = inner.inflight.get(&key) {
                    Err(Arc::clone(existing))
                } else {
                    let slot = Arc::new(IndexInFlightSlot::new());
                    inner.inflight.insert(key.clone(), Arc::clone(&slot));
                    Ok(slot)
                }
            };

            match slot_or_leader {
                Err(existing_slot) => {
                    if let Some(result) = existing_slot.wait() {
                        return result;
                    }
                    continue;
                }
                Ok(slot) => {
                    let mut guard = IndexLeaderGuard {
                        inner: &self.inner,
                        key: &key,
                        slot: &slot,
                        finished: false,
                    };
                    #[cfg(test)]
                    self.build_count.fetch_add(1, Ordering::SeqCst);
                    let built =
                        build_workspace_index(workdir, show_hidden, self.max_entries, watch_before);
                    let watch_after = watch::watch_snapshot(workdir);
                    let result = built.map(Arc::new);
                    {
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
                        if let Ok(ref snapshot) = result {
                            let revision_unchanged = !watch_after.active
                                || (watch_before.active
                                    && watch_before.fs_revision == watch_after.fs_revision);
                            if !slot.invalidated.load(Ordering::Acquire) && revision_unchanged {
                                inner.entries.insert(
                                    key.clone(),
                                    WorkspaceIndexRecord {
                                        snapshot: Arc::clone(snapshot),
                                        last_accessed: now,
                                    },
                                );
                                self.sweep_idle_locked(&mut inner, now);
                                self.evict_overflow_locked(&mut inner);
                            }
                        }
                    }
                    guard.finished = true;
                    slot.complete(result.clone());
                    return result;
                }
            }
        }
    }

    fn invalidate_prefix(&self, workdir_key: &str) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner
            .entries
            .retain(|key, _| !is_same_or_child_key(&key.workdir_key, workdir_key));
        inner.inflight.retain(|key, slot| {
            if is_same_or_child_key(&key.workdir_key, workdir_key) {
                slot.invalidated.store(true, Ordering::Release);
                false
            } else {
                true
            }
        });
    }
}

fn workspace_search_index_cache() -> &'static WorkspaceSearchIndexCache {
    static CACHE: OnceLock<WorkspaceSearchIndexCache> = OnceLock::new();
    CACHE.get_or_init(|| {
        WorkspaceSearchIndexCache::new(
            WORKSPACE_INDEX_MAX_ENTRIES,
            WORKSPACE_INDEX_MAX_WORKSPACES,
            WORKSPACE_INDEX_IDLE_TTL,
            WORKSPACE_INDEX_UNWATCHED_TTL,
        )
    })
}

fn build_search_walker(workdir: &Path, show_hidden: bool) -> ignore::Walk {
    // 大目录整棵剪枝：文件本身也大概率是构建产物，搜索价值低。
    let mut builder = WalkBuilder::new(workdir);
    builder
        .hidden(!show_hidden)
        .ignore(!show_hidden)
        .git_ignore(!show_hidden)
        .git_global(!show_hidden)
        .git_exclude(!show_hidden)
        .require_git(false)
        .follow_links(false)
        .filter_entry(|entry| {
            !entry.file_type().is_some_and(|ft| ft.is_dir())
                || entry
                    .file_name()
                    .to_str()
                    .is_some_and(|name| !FS_SEARCH_SKIP_DIRS.contains(&name))
        });
    builder.build()
}

fn build_workspace_index(
    workdir: &Path,
    show_hidden: bool,
    max_entries: usize,
    watch_state: watch::WatchRevisionSnapshot,
) -> Result<WorkspaceIndexSnapshot, String> {
    let normally_visible = show_hidden.then(|| {
        build_search_walker(workdir, false)
            .filter_map(Result::ok)
            .filter(|entry| entry.path() != workdir)
            .map(|entry| rel_to_workdir_str(workdir, entry.path()))
            .collect::<HashSet<String>>()
    });

    let mut entries = Vec::new();
    let mut truncated = false;
    for result in build_search_walker(workdir, show_hidden) {
        let entry = match result {
            Ok(entry) => entry,
            Err(_) => continue,
        };
        if entry.path() == workdir {
            continue;
        }
        let Some(file_type) = entry.file_type() else {
            continue;
        };
        if entries.len() >= max_entries {
            truncated = true;
            break;
        }
        let rel = rel_to_workdir_str(workdir, entry.path());
        let hidden = normally_visible
            .as_ref()
            .is_some_and(|visible| !visible.contains(&rel));
        let path_lower = rel.to_lowercase();
        entries.push(IndexedEntry {
            path: rel,
            path_lower,
            is_dir: file_type.is_dir(),
            hidden,
        });
    }

    Ok(WorkspaceIndexSnapshot {
        entries,
        truncated,
        built_at: Instant::now(),
        watch_active: watch_state.active,
        fs_revision: watch_state.fs_revision,
    })
}

fn search_sort_key<'a>(path: &'a str, path_lower: &'a str, query: &str) -> (usize, usize, &'a str) {
    let name = path_lower.rsplit('/').next().unwrap_or(path_lower);
    let rank = if name.starts_with(query) {
        0
    } else if path_lower.starts_with(query) {
        1
    } else if name.contains(query) {
        2
    } else {
        3
    };
    (
        rank,
        path.bytes().filter(|b| *b == b'/').count(),
        path_lower,
    )
}

fn fs_search_with_cache(
    cache: &WorkspaceSearchIndexCache,
    workdir: &Path,
    query: String,
    max_results: Option<usize>,
    show_hidden: Option<bool>,
) -> Result<FsSearchResponse, String> {
    let query = query.trim().replace('\\', "/").to_lowercase();
    if query.is_empty() {
        return Ok(FsSearchResponse {
            entries: Vec::new(),
            truncated: false,
        });
    }
    let max_results = max_results.unwrap_or(FS_SEARCH_DEFAULT_MAX_RESULTS).max(1);
    let show_hidden = show_hidden.unwrap_or(false);
    let snapshot = cache.get_or_build(workdir, show_hidden)?;

    let mut matched_indices: Vec<usize> = Vec::new();
    let mut truncated = snapshot.truncated;
    for (idx, entry) in snapshot.entries.iter().enumerate() {
        if !entry.path_lower.contains(&query) {
            continue;
        }
        if matched_indices.len() >= FS_SEARCH_CANDIDATE_LIMIT {
            truncated = true;
            break;
        }
        matched_indices.push(idx);
    }

    matched_indices.sort_by(|&a, &b| {
        let ea = &snapshot.entries[a];
        let eb = &snapshot.entries[b];
        search_sort_key(&ea.path, &ea.path_lower, &query).cmp(&search_sort_key(
            &eb.path,
            &eb.path_lower,
            &query,
        ))
    });
    if matched_indices.len() > max_results {
        truncated = true;
        matched_indices.truncate(max_results);
    }

    let entries = matched_indices
        .into_iter()
        .map(|idx| {
            let entry = &snapshot.entries[idx];
            DockFsEntry {
                path: entry.path.clone(),
                kind: if entry.is_dir { "dir" } else { "file" }.to_string(),
                hidden: entry.hidden,
            }
        })
        .collect();
    Ok(FsSearchResponse { entries, truncated })
}

fn fs_search_impl(
    workdir: &Path,
    query: String,
    max_results: Option<usize>,
    show_hidden: Option<bool>,
) -> Result<FsSearchResponse, String> {
    fs_search_with_cache(
        workspace_search_index_cache(),
        workdir,
        query,
        max_results,
        show_hidden,
    )
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn dock_fs_search(
    workdir: String,
    query: String,
    max_results: Option<usize>,
    show_hidden: Option<bool>,
) -> Result<FsSearchResponse, String> {
    crate::host::async_runtime::spawn_blocking(move || {
        let wd = canonicalize_workdir(&workdir)?;
        fs_search_impl(&wd, query, max_results, show_hidden)
    })
    .await
    .map_err(|e| format!("dock_fs_search join: {e}"))?
}

/// Explicitly page only validated text under the same root as dock_fs_read.
/// Seek to a byte offset returned by the previous page, never split a UTF-8 codepoint.
pub(crate) fn mobile_page(
    workdir: &str,
    path: String,
    offset: u64,
) -> Result<serde_json::Value, String> {
    use std::io::{Read, Seek, SeekFrom};
    let root = canonicalize_workdir(workdir)?;
    let target = resolve_target(&root, &sanitize_rel_path(&path)?)?;
    if !target.is_file() {
        return Err("Expected a regular file".into());
    }
    let mut file = fs::File::open(&target).map_err(|_| "Cannot open file")?;
    let info = file.metadata().map_err(|_| "Cannot read file metadata")?;
    let size = info.len();
    if !info.is_file() || offset > size {
        return Err("Invalid file or offset".into());
    }
    let modified = info
        .modified()
        .ok()
        .and_then(|d| d.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos().to_string());
    file.seek(SeekFrom::Start(offset))
        .map_err(|_| "Invalid offset")?;
    let mut bytes = Vec::new();
    file.take((size - offset).min(65536))
        .read_to_end(&mut bytes)
        .map_err(|_| "Cannot read file")?;
    let text = match std::str::from_utf8(&bytes) {
        Ok(s) if !s.contains('\0') => Some(s),
        Err(e)
            if e.error_len().is_none()
                && offset + (bytes.len() as u64) < size
                && !bytes.contains(&0) =>
        {
            std::str::from_utf8(&bytes[..e.valid_up_to()]).ok()
        }
        _ => None,
    };
    let next = offset + text.map_or(0, str::len) as u64;
    Ok(
        serde_json::json!({"size":size,"modified":modified,"content":text,"next":next,"binary":text.is_none()}),
    )
}

/// 文本读取：拒绝二进制（含 NUL 字节）与超大文件；非法 UTF-8 有损替换。
fn fs_read_impl(workdir: &Path, path: String) -> Result<FsReadResponse, String> {
    let rel = sanitize_rel_path(&path)?;
    let logical = rel.to_string_lossy().replace('\\', "/");
    let target = resolve_target(workdir, &rel)?;
    let meta = fs::metadata(&target).map_err(|e| format!("读取失败：{e}"))?;
    if !meta.is_file() {
        return Err(format!("目标不是文件：{logical}"));
    }
    let size = meta.len();
    if size > FS_READ_MAX_BYTES {
        return Err(format!(
            "文件过大（{} KB，上限 {} KB），请用系统应用打开。",
            size / 1024,
            FS_READ_MAX_BYTES / 1024
        ));
    }
    let bytes = fs::read(&target).map_err(|e| format!("读取失败：{e}"))?;
    if bytes.contains(&0) {
        return Err("二进制文件，无法预览。".to_string());
    }
    Ok(FsReadResponse {
        path: logical,
        content: String::from_utf8_lossy(&bytes).into_owned(),
        size,
    })
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn dock_fs_read(workdir: String, path: String) -> Result<FsReadResponse, String> {
    crate::host::async_runtime::spawn_blocking(move || {
        let wd = canonicalize_workdir(&workdir)?;
        fs_read_impl(&wd, path)
    })
    .await
    .map_err(|e| format!("dock_fs_read join: {e}"))?
}

/// Small, conventional project branding assets only; no recursive directory scan.
fn project_icon(workdir: &Path) -> Option<String> {
    use std::io::Read;
    const MAX_BYTES: u64 = 256 * 1024;
    for directory in ["", "public/", "assets/", "src/assets/", "src-tauri/icons/"] {
        for name in [
            "logo.svg",
            "logo.png",
            "icon.svg",
            "icon.png",
            "favicon.svg",
            "favicon.png",
            "favicon.ico",
        ] {
            let relative = format!("{directory}{name}");
            let Ok(path) = resolve_target(workdir, Path::new(&relative)) else {
                continue;
            };
            let Ok(file) = fs::File::open(&path) else {
                continue;
            };
            if !file
                .metadata()
                .is_ok_and(|meta| meta.is_file() && meta.len() <= MAX_BYTES)
            {
                continue;
            }
            let mut bytes = Vec::new();
            if file.take(MAX_BYTES + 1).read_to_end(&mut bytes).is_err()
                || bytes.is_empty()
                || bytes.len() as u64 > MAX_BYTES
            {
                continue;
            }
            let mime = if name.ends_with(".svg") {
                if !String::from_utf8_lossy(&bytes).contains("<svg") {
                    continue;
                }
                "image/svg+xml"
            } else {
                match image::guess_format(&bytes).ok() {
                    Some(image::ImageFormat::Png) => "image/png",
                    Some(image::ImageFormat::Ico) => "image/x-icon",
                    _ => continue,
                }
            };
            return Some(format!("data:{mime};base64,{}", STANDARD.encode(bytes)));
        }
    }
    None
}

struct ProjectIconCache {
    positive_ttl: Duration,
    negative_ttl: Duration,
    cache: SingleFlightTtlCache<String, Option<String>>,
}

impl ProjectIconCache {
    fn new(
        capacity: usize,
        max_bytes: usize,
        positive_ttl: Duration,
        negative_ttl: Duration,
    ) -> Self {
        Self {
            positive_ttl,
            negative_ttl,
            cache: SingleFlightTtlCache::new(capacity, Some(max_bytes)),
        }
    }

    fn get_or_probe<F>(&self, workdir: &Path, mut probe: F) -> Result<Option<String>, String>
    where
        F: FnMut() -> Option<String>,
    {
        let key = normalize_path_key(workdir);
        let positive_ttl = self.positive_ttl;
        let negative_ttl = self.negative_ttl;
        self.cache.get_or_load(
            key,
            || Ok(probe()),
            |value| {
                Some(if value.is_some() {
                    positive_ttl
                } else {
                    negative_ttl
                })
            },
            |value| value.as_ref().map_or(0, String::len),
        )
    }

    fn invalidate_prefix(&self, workdir_key: &str) {
        self.cache
            .invalidate_where(|key| is_same_or_child_key(key, workdir_key));
    }
}

fn project_icon_cache() -> &'static ProjectIconCache {
    static CACHE: OnceLock<ProjectIconCache> = OnceLock::new();
    CACHE.get_or_init(|| {
        ProjectIconCache::new(
            PROJECT_ICON_CACHE_CAPACITY,
            PROJECT_ICON_CACHE_MAX_BYTES,
            PROJECT_ICON_POSITIVE_TTL,
            PROJECT_ICON_NEGATIVE_TTL,
        )
    })
}

fn is_project_icon_relevant_path(rel: &str) -> bool {
    let normalized = rel.trim().replace('\\', "/");
    let normalized = normalized.trim_start_matches("./");
    if normalized.is_empty() || !normalized.contains('/') {
        return true;
    }
    matches!(
        normalized,
        "public" | "assets" | "src" | "src/assets" | "src-tauri" | "src-tauri/icons"
    ) || normalized.starts_with("public/")
        || normalized.starts_with("assets/")
        || normalized.starts_with("src/assets/")
        || normalized.starts_with("src-tauri/icons/")
}

/// 由 `dock::watch` 在观察到工作区 fs 变更时主动调用，及时使搜索索引与项目图标缓存失效。
pub(super) fn invalidate_from_watch(workdir_key: &str, changed_paths: &[String], truncated: bool) {
    workspace_search_index_cache().invalidate_prefix(workdir_key);
    if truncated
        || changed_paths.is_empty()
        || changed_paths
            .iter()
            .any(|path| is_project_icon_relevant_path(path))
    {
        project_icon_cache().invalidate_prefix(workdir_key);
    }
}

fn invalidate_after_fs_mutation(workdir: &Path, paths: &[&str], affects_tree: bool) {
    let key = normalize_path_key(workdir);
    if affects_tree {
        workspace_search_index_cache().invalidate_prefix(&key);
    }
    if paths.iter().any(|path| is_project_icon_relevant_path(path)) {
        project_icon_cache().invalidate_prefix(&key);
    }
    super::git::invalidate_dynamic_for_workdir(workdir);
}

fn project_icon_cached(workdir: &Path) -> Result<Option<String>, String> {
    project_icon_cache().get_or_probe(workdir, || project_icon(workdir))
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn dock_project_icon(workdir: String) -> Result<Option<String>, String> {
    crate::host::async_runtime::spawn_blocking(move || {
        let root = canonicalize_workdir(&workdir)?;
        project_icon_cached(&root)
    })
    .await
    .map_err(|e| format!("dock_project_icon join: {e}"))?
}

/// 查看器保存：只覆写已存在的文件（新建走 dock_fs_create），路径守卫同读取。
fn fs_write_impl(workdir: &Path, path: String, content: String) -> Result<FsWriteResponse, String> {
    let rel = sanitize_rel_path(&path)?;
    let logical = rel.to_string_lossy().replace('\\', "/");
    let target = resolve_target(workdir, &rel)?;
    if !target.is_file() {
        return Err(format!("目标不是文件：{logical}"));
    }
    fs::write(&target, content).map_err(|e| format!("保存失败：{e}"))?;
    invalidate_after_fs_mutation(workdir, &[logical.as_str()], false);
    Ok(FsWriteResponse {
        path: logical,
        kind: "file".to_string(),
    })
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn dock_fs_write(
    workdir: String,
    path: String,
    content: String,
) -> Result<FsWriteResponse, String> {
    crate::host::async_runtime::spawn_blocking(move || {
        let wd = canonicalize_workdir(&workdir)?;
        fs_write_impl(&wd, path, content)
    })
    .await
    .map_err(|e| format!("dock_fs_write join: {e}"))?
}

fn fs_create_impl(workdir: &Path, path: String, kind: String) -> Result<FsWriteResponse, String> {
    let rel = sanitize_rel_path(&path)?;
    let logical = rel.to_string_lossy().replace('\\', "/");
    let (parent, name) = resolve_parent_for_write(workdir, &rel)?;
    let target = parent.join(&name);
    match fs::symlink_metadata(&target) {
        Ok(_) => return Err(format!("目标已存在：{logical}")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("检查目标失败：{e}")),
    }
    match kind.as_str() {
        "file" => {
            fs::File::create(&target).map_err(|e| format!("创建文件失败：{e}"))?;
        }
        "dir" => {
            fs::create_dir(&target).map_err(|e| format!("创建目录失败：{e}"))?;
        }
        other => return Err(format!("kind 只支持 file/dir，收到：{other}")),
    }
    invalidate_after_fs_mutation(workdir, &[logical.as_str()], true);
    Ok(FsWriteResponse {
        path: logical,
        kind,
    })
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn dock_fs_create(
    workdir: String,
    path: String,
    kind: String,
) -> Result<FsWriteResponse, String> {
    crate::host::async_runtime::spawn_blocking(move || {
        let wd = canonicalize_workdir(&workdir)?;
        fs_create_impl(&wd, path, kind)
    })
    .await
    .map_err(|e| format!("dock_fs_create join: {e}"))?
}

fn fs_rename_impl(
    workdir: &Path,
    from_path: String,
    to_path: String,
) -> Result<FsWriteResponse, String> {
    let from_rel = sanitize_rel_path(&from_path)?;
    let to_rel = sanitize_rel_path(&to_path)?;
    // 只支持同目录改名：跨目录移动容易误操作，文件树 UI 也只暴露改名。
    if from_rel.parent() != to_rel.parent() {
        return Err("重命名只支持同目录改名。".to_string());
    }
    let to_logical = to_rel.to_string_lossy().replace('\\', "/");
    let (parent, from_name) = resolve_parent_for_write(workdir, &from_rel)?;
    let to_name = to_rel
        .file_name()
        .ok_or_else(|| "目标路径不合法。".to_string())?
        .to_os_string();
    let source = parent.join(&from_name);
    let target = parent.join(&to_name);

    let meta = fs::symlink_metadata(&source).map_err(|e| format!("源路径不存在：{e}"))?;
    let kind = if meta.file_type().is_symlink() {
        "symlink"
    } else if meta.is_file() {
        "file"
    } else if meta.is_dir() {
        "dir"
    } else {
        return Err("只支持重命名常规文件、目录或符号链接。".to_string());
    };
    match fs::symlink_metadata(&target) {
        Ok(_) => return Err(format!("目标已存在：{to_logical}")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("检查目标失败：{e}")),
    }
    fs::rename(&source, &target).map_err(|e| format!("重命名失败：{e}"))?;
    let from_logical = from_rel.to_string_lossy().replace('\\', "/");
    invalidate_after_fs_mutation(workdir, &[from_logical.as_str(), to_logical.as_str()], true);
    Ok(FsWriteResponse {
        path: to_logical,
        kind: kind.to_string(),
    })
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn dock_fs_rename(
    workdir: String,
    from_path: String,
    to_path: String,
) -> Result<FsWriteResponse, String> {
    crate::host::async_runtime::spawn_blocking(move || {
        let wd = canonicalize_workdir(&workdir)?;
        fs_rename_impl(&wd, from_path, to_path)
    })
    .await
    .map_err(|e| format!("dock_fs_rename join: {e}"))?
}

/// 拖拽移动：把条目移入另一目录（文件名不变）。与 rename 分开——rename 有意只支持
/// 同目录改名；移动的自嵌套/越界守卫在这里。`to_dir` 为空串表示根目录。
fn fs_move_impl(
    workdir: &Path,
    from_path: String,
    to_dir: String,
) -> Result<FsWriteResponse, String> {
    let from_rel = sanitize_rel_path(&from_path)?;
    let (parent, name) = resolve_parent_for_write(workdir, &from_rel)?;
    let source = parent.join(&name);
    let target_dir = match sanitize_optional_rel_path(Some(to_dir))? {
        Some(rel) => resolve_target(workdir, &rel)?,
        None => workdir.to_path_buf(),
    };
    if !target_dir.is_dir() {
        return Err("目标不是目录。".to_string());
    }
    let target = target_dir.join(&name);
    if target == source {
        return Err("目标位置与源相同。".to_string());
    }
    let meta = fs::symlink_metadata(&source).map_err(|e| format!("源路径不存在：{e}"))?;
    if !meta.file_type().is_symlink() {
        let canonical_source =
            fs::canonicalize(&source).map_err(|e| format!("读取源路径失败：{e}"))?;
        if target_dir.starts_with(&canonical_source) {
            return Err("不能把目录移动到它自身内部。".to_string());
        }
    }
    let kind = if meta.file_type().is_symlink() {
        "symlink"
    } else if meta.is_file() {
        "file"
    } else if meta.is_dir() {
        "dir"
    } else {
        return Err("只支持移动常规文件、目录或符号链接。".to_string());
    };
    match fs::symlink_metadata(&target) {
        Ok(_) => {
            return Err(format!(
                "目标已存在：{}",
                rel_to_workdir_str(workdir, &target)
            ))
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("检查目标失败：{e}")),
    }
    fs::rename(&source, &target).map_err(|e| format!("移动失败：{e}"))?;
    let from_logical = from_rel.to_string_lossy().replace('\\', "/");
    let moved_path = rel_to_workdir_str(workdir, &target);
    invalidate_after_fs_mutation(workdir, &[from_logical.as_str(), moved_path.as_str()], true);
    Ok(FsWriteResponse {
        path: moved_path,
        kind: kind.to_string(),
    })
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn dock_fs_move(
    workdir: String,
    from_path: String,
    to_dir: String,
) -> Result<FsWriteResponse, String> {
    crate::host::async_runtime::spawn_blocking(move || {
        let wd = canonicalize_workdir(&workdir)?;
        fs_move_impl(&wd, from_path, to_dir)
    })
    .await
    .map_err(|e| format!("dock_fs_move join: {e}"))?
}

fn fs_delete_impl(workdir: &Path, path: String) -> Result<FsWriteResponse, String> {
    let rel = sanitize_rel_path(&path)?;
    let logical = rel.to_string_lossy().replace('\\', "/");
    let (parent, name) = resolve_parent_for_write(workdir, &rel)?;
    let target = parent.join(&name);

    let meta = fs::symlink_metadata(&target).map_err(|e| format!("路径不存在：{e}"))?;
    // symlink 一律解链（remove_file 语义），绝不跟随删目标内容。
    let kind = if meta.file_type().is_symlink() {
        remove_symlink(&target)?;
        "symlink"
    } else if meta.is_file() {
        fs::remove_file(&target).map_err(|e| format!("删除文件失败：{e}"))?;
        "file"
    } else if meta.is_dir() {
        fs::remove_dir_all(&target).map_err(|e| format!("删除目录失败：{e}"))?;
        "dir"
    } else {
        return Err("只支持删除常规文件、目录或符号链接。".to_string());
    };
    invalidate_after_fs_mutation(workdir, &[logical.as_str()], true);
    Ok(FsWriteResponse {
        path: logical,
        kind: kind.to_string(),
    })
}

#[cfg(not(windows))]
fn remove_symlink(target: &Path) -> Result<(), String> {
    fs::remove_file(target).map_err(|e| format!("删除符号链接失败：{e}"))
}

#[cfg(windows)]
fn remove_symlink(target: &Path) -> Result<(), String> {
    // Windows 上目录符号链接必须用 remove_dir 解链；is_dir 跟随链接判断指向类型。
    if target.is_dir() {
        fs::remove_dir(target).map_err(|e| format!("删除符号链接失败：{e}"))
    } else {
        fs::remove_file(target).map_err(|e| format!("删除符号链接失败：{e}"))
    }
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn dock_fs_delete(workdir: String, path: String) -> Result<FsWriteResponse, String> {
    crate::host::async_runtime::spawn_blocking(move || {
        let wd = canonicalize_workdir(&workdir)?;
        fs_delete_impl(&wd, path)
    })
    .await
    .map_err(|e| format!("dock_fs_delete join: {e}"))?
}

#[cfg(target_os = "macos")]
fn spawn_open_command(target: &Path, kind: &str, mode: &str) -> Result<(), String> {
    let mut command = Command::new("open");
    if mode == "reveal" && kind == "file" {
        command.arg("-R");
    }
    command.arg(target);
    command
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("系统打开失败（macOS open）：{e}"))
}

#[cfg(any(target_os = "windows", test))]
fn normalize_windows_shell_path(raw: &str) -> String {
    let normalized = raw.replace('/', r"\");
    if let Some(unc) = normalized.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{unc}")
    } else {
        normalized
            .strip_prefix(r"\\?\")
            .unwrap_or(&normalized)
            .to_string()
    }
}

#[cfg(any(target_os = "windows", test))]
fn windows_explorer_select_arg(path: &str) -> Result<String, String> {
    if path.contains('"') || path.contains('\0') {
        return Err("无效的 Windows 路径".to_string());
    }
    // 仅保留盘符根目录（如 C:\）的尾随反斜杠，避免结尾的 \ 转义 raw_arg 中的闭合引号。
    let trimmed = if path.len() > 3 {
        path.trim_end_matches('\\')
    } else {
        path
    };
    Ok(format!("/select,\"{trimmed}\""))
}

/// 转为系统默认程序 / 文件管理器可接受的路径字符串：
/// Windows 下去掉 `\\?\` 前缀并统一为反斜杠，避免 Explorer 回退打开桌面或默认程序拒开。
pub(crate) fn shell_path_string(target: &Path) -> Result<String, String> {
    let text = target
        .to_str()
        .ok_or_else(|| "路径不是 UTF-8".to_string())?;
    #[cfg(target_os = "windows")]
    {
        Ok(normalize_windows_shell_path(text))
    }
    #[cfg(not(target_os = "windows"))]
    {
        Ok(text.to_string())
    }
}

#[cfg(target_os = "windows")]
fn spawn_open_command(target: &Path, kind: &str, mode: &str) -> Result<(), String> {
    use std::os::windows::process::CommandExt;

    let target_text = shell_path_string(target)?;
    let mut command = Command::new("explorer.exe");
    if mode == "reveal" && kind == "file" {
        command.raw_arg(windows_explorer_select_arg(&target_text)?);
    } else {
        command.arg(target_text);
    }
    command
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("系统打开失败（Windows Explorer）：{e}"))
}

#[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
fn spawn_open_command(target: &Path, kind: &str, mode: &str) -> Result<(), String> {
    let open_target = if mode == "reveal" && kind == "file" {
        target.parent().unwrap_or(target)
    } else {
        target
    };
    Command::new("xdg-open")
        .arg(open_target)
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("系统打开失败（xdg-open）：{e}"))
}

/// The caller must resolve and validate the file before revealing it.
pub(crate) fn reveal_file_in_manager(target: &Path) -> Result<(), String> {
    spawn_open_command(target, "file", "reveal")
}

fn fs_open_path_impl(
    workdir: &Path,
    path: String,
    mode: Option<String>,
) -> Result<FsWriteResponse, String> {
    let rel = sanitize_rel_path(&path)?;
    let logical = rel.to_string_lossy().replace('\\', "/");
    let target = resolve_target(workdir, &rel)?;
    let meta = fs::metadata(&target).map_err(|e| format!("读取路径失败：{e}"))?;
    let kind = if meta.is_file() {
        "file"
    } else if meta.is_dir() {
        "dir"
    } else {
        return Err("只支持打开常规文件或目录。".to_string());
    };
    let mode = match mode
        .as_deref()
        .unwrap_or("open")
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "" | "open" => "open",
        "reveal" => "reveal",
        other => return Err(format!("mode 只支持 open/reveal，收到：{other}")),
    };
    spawn_open_command(&target, kind, mode)?;
    Ok(FsWriteResponse {
        path: logical,
        kind: kind.to_string(),
    })
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn dock_fs_open_path(
    workdir: String,
    path: String,
    mode: Option<String>,
) -> Result<FsWriteResponse, String> {
    crate::host::async_runtime::spawn_blocking(move || {
        let wd = canonicalize_workdir(&workdir)?;
        fs_open_path_impl(&wd, path, mode)
    })
    .await
    .map_err(|e| format!("dock_fs_open_path join: {e}"))?
}

/// 支持的编辑器：(id, PATH 上的启动命令)。文件管理器走 dock_fs_open_path，不在此列。
const EDITORS: &[(&str, &str)] = &[
    ("vscode", "code"),
    ("cursor", "cursor"),
    ("zed", "zed"),
    ("windsurf", "windsurf"),
];

fn find_on_path(command: &str, paths: &std::ffi::OsStr) -> Option<PathBuf> {
    // Windows 只认可执行扩展名：VS Code 的 bin 目录同时放着无扩展名的 sh 脚本。
    let suffixes: &[&str] = if cfg!(target_os = "windows") {
        &[".exe", ".cmd", ".bat"]
    } else {
        &[""]
    };
    std::env::split_paths(paths)
        .filter(|dir| !dir.as_os_str().is_empty())
        .find_map(|dir| {
            suffixes
                .iter()
                .map(|suffix| dir.join(format!("{command}{suffix}")))
                .find(|candidate| candidate.is_file())
        })
}

fn editor_install_roots() -> Vec<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        std::env::var_os("LOCALAPPDATA")
            .map(|path| PathBuf::from(path).join("Programs"))
            .into_iter()
            .chain(
                ["ProgramFiles", "ProgramFiles(x86)"]
                    .into_iter()
                    .filter_map(std::env::var_os)
                    .map(PathBuf::from),
            )
            .collect()
    }
    #[cfg(target_os = "macos")]
    {
        std::env::var_os("HOME")
            .map(|path| PathBuf::from(path).join("Applications"))
            .into_iter()
            .chain([PathBuf::from("/Applications")])
            .collect()
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        Vec::new()
    }
}

fn find_editor_launcher(
    command: &str,
    paths: &std::ffi::OsStr,
    install_roots: &[PathBuf],
) -> Option<PathBuf> {
    find_on_path(command, paths).or_else(|| {
        #[cfg(target_os = "windows")]
        let candidates: &[&str] = match command {
            "code" => &[
                "Microsoft VS Code/bin/code.cmd",
                "Microsoft VS Code/Code.exe",
            ],
            "cursor" => &["cursor/resources/app/bin/cursor.cmd", "cursor/Cursor.exe"],
            "zed" => &["Zed/bin/zed.exe"],
            "windsurf" => &["Windsurf/bin/windsurf.cmd", "Windsurf/Windsurf.exe"],
            _ => &[],
        };
        #[cfg(target_os = "macos")]
        let candidates: &[&str] = match command {
            "code" => &["Visual Studio Code.app/Contents/Resources/app/bin/code"],
            "cursor" => &["Cursor.app/Contents/Resources/app/bin/cursor"],
            "zed" => &["Zed.app/Contents/MacOS/cli"],
            "windsurf" => &["Windsurf.app/Contents/Resources/app/bin/windsurf"],
            _ => &[],
        };
        #[cfg(not(any(target_os = "windows", target_os = "macos")))]
        let candidates: &[&str] = &[];
        install_roots
            .iter()
            .flat_map(|root| candidates.iter().map(move |path| root.join(path)))
            .find(|path| path.is_file())
    })
}

fn editor_launcher(command: &str) -> Option<PathBuf> {
    find_editor_launcher(
        command,
        &std::env::var_os("PATH").unwrap_or_default(),
        &editor_install_roots(),
    )
}

/// 在 PATH 或常规安装目录中找到启动器的编辑器 id；与打开命令共用查找规则。
#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn dock_available_editors() -> Result<Vec<String>, String> {
    crate::host::async_runtime::spawn_blocking(|| {
        EDITORS
            .iter()
            .filter(|(_, command)| editor_launcher(command).is_some())
            .map(|(id, _)| (*id).to_string())
            .collect()
    })
    .await
    .map_err(|e| format!("dock_available_editors join: {e}"))
}

/// 用指定编辑器打开工作目录。直接运行解析出的启动器：.cmd 由标准库负责参数转义，
/// 路径中的 `&` 等字符不会被 cmd 当作命令分隔符。
#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn dock_open_in_editor(workdir: String, editor: String) -> Result<(), String> {
    crate::host::async_runtime::spawn_blocking(move || {
        let Some((_, program)) = EDITORS.iter().find(|(id, _)| *id == editor) else {
            return Err(format!("不支持的编辑器：{editor}"));
        };
        let wd = canonicalize_workdir(&workdir)?;
        let launcher = editor_launcher(program).ok_or_else(|| {
            format!("找不到 {editor}：请安装编辑器或将 {program} 命令加入 PATH。")
        })?;
        let mut command = Command::new(&launcher);
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::process::CommandExt;
            let text = wd.to_string_lossy();
            command.arg(text.strip_prefix(r"\\?\").unwrap_or(&text));
            command.creation_flags(0x08000000); // CREATE_NO_WINDOW
        }
        #[cfg(not(target_os = "windows"))]
        command.arg(&wd);
        let mut child = command
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|e| format!("无法启动 {editor}：{e}"))?;
        // 启动器很快退出；回收它，避免留下僵尸进程。
        std::thread::spawn(move || {
            let _ = child.wait();
        });
        Ok(())
    })
    .await
    .map_err(|e| format!("dock_open_in_editor join: {e}"))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    #[test]
    fn page_keeps_multibyte_characters_and_rejects_invalid_offsets() {
        let root = tempfile::tempdir().unwrap();
        let data = "a".repeat(65535) + "中🧡";
        fs::write(root.path().join("file.txt"), data).unwrap();
        let page = |offset| mobile_page(root.path().to_str().unwrap(), "file.txt".into(), offset);
        let first = page(0).unwrap();
        assert_eq!(first["next"], 65535);
        assert_eq!(page(65535).unwrap()["content"], "中🧡");
        assert!(page(99999).is_err());
        assert!(mobile_page(root.path().to_str().unwrap(), "../file.txt".into(), 0).is_err());
        fs::write(root.path().join("file.txt"), b"a\0b").unwrap();
        assert_eq!(page(0).unwrap()["binary"], true);
    }

    static TEMP_COUNTER: AtomicU32 = AtomicU32::new(0);

    /// 无 tempfile 依赖（不新增 crate），用进程 id + 自增序号造唯一临时目录。
    fn temp_workdir(tag: &str) -> PathBuf {
        let id = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("kivio-dock-fs-{tag}-{}-{id}", std::process::id()));
        fs::create_dir_all(&dir).expect("create temp workdir");
        fs::canonicalize(&dir).expect("canonicalize temp workdir")
    }

    #[test]
    fn editor_launcher_lookup_ignores_extensionless_scripts_on_windows() {
        let first = temp_workdir("editor-path-a");
        let second = temp_workdir("editor-path-b");
        fs::write(first.join("code"), "#!/bin/sh").unwrap();
        let expected = if cfg!(target_os = "windows") {
            fs::write(second.join("code.cmd"), "@echo off").unwrap();
            second.join("code.cmd")
        } else {
            first.join("code")
        };
        let paths = std::env::join_paths([&first, &second]).unwrap();
        assert_eq!(find_on_path("code", &paths), Some(expected));
        assert_eq!(find_on_path("zed", &paths), None);
        fs::remove_dir_all(first).unwrap();
        fs::remove_dir_all(second).unwrap();
    }

    #[cfg(any(target_os = "windows", target_os = "macos"))]
    #[test]
    fn editor_launcher_finds_all_supported_editors_without_path() {
        let root = temp_workdir("editors-without-path");
        #[cfg(target_os = "windows")]
        let launchers = [
            ("code", "Microsoft VS Code/bin/code.cmd"),
            ("cursor", "cursor/resources/app/bin/cursor.cmd"),
            ("zed", "Zed/bin/zed.exe"),
            ("windsurf", "Windsurf/bin/windsurf.cmd"),
        ];
        #[cfg(target_os = "macos")]
        let launchers = [
            (
                "code",
                "Visual Studio Code.app/Contents/Resources/app/bin/code",
            ),
            ("cursor", "Cursor.app/Contents/Resources/app/bin/cursor"),
            ("zed", "Zed.app/Contents/MacOS/cli"),
            (
                "windsurf",
                "Windsurf.app/Contents/Resources/app/bin/windsurf",
            ),
        ];
        for (command, rel) in launchers {
            assert_eq!(
                find_editor_launcher(
                    command,
                    std::ffi::OsStr::new(""),
                    std::slice::from_ref(&root)
                ),
                None
            );
            let expected = root.join(rel);
            fs::create_dir_all(expected.parent().unwrap()).unwrap();
            fs::write(&expected, "launcher").unwrap();
            assert_eq!(
                find_editor_launcher(
                    command,
                    std::ffi::OsStr::new(""),
                    std::slice::from_ref(&root)
                ),
                Some(expected)
            );
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn editor_launcher_uses_native_executables_when_cli_is_missing() {
        let root = temp_workdir("editors-native-exe");
        for (command, rel) in [
            ("code", "Microsoft VS Code/Code.exe"),
            ("cursor", "cursor/Cursor.exe"),
            ("windsurf", "Windsurf/Windsurf.exe"),
        ] {
            let expected = root.join(rel);
            fs::create_dir_all(expected.parent().unwrap()).unwrap();
            fs::write(&expected, "launcher").unwrap();
            assert_eq!(
                find_editor_launcher(
                    command,
                    std::ffi::OsStr::new(""),
                    std::slice::from_ref(&root)
                ),
                Some(expected)
            );
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(any(target_os = "windows", target_os = "macos"))]
    #[test]
    fn editor_launcher_preserves_path_precedence_and_searches_system_installs() {
        let user = temp_workdir("editors-user");
        let system = temp_workdir("editors-system");
        let path_dir = temp_workdir("editors-path");
        #[cfg(target_os = "windows")]
        let (rel, filename) = ("Zed/bin/zed.exe", "zed.exe");
        #[cfg(target_os = "macos")]
        let (rel, filename) = ("Zed.app/Contents/MacOS/cli", "zed");
        let expected = system.join(rel);
        fs::create_dir_all(expected.parent().unwrap()).unwrap();
        fs::write(&expected, "launcher").unwrap();
        let roots = [user.clone(), system.clone()];
        assert_eq!(
            find_editor_launcher("zed", std::ffi::OsStr::new(""), &roots),
            Some(expected)
        );
        let path_launcher = path_dir.join(filename);
        fs::write(&path_launcher, "launcher").unwrap();
        let paths = std::env::join_paths([&path_dir]).unwrap();
        assert_eq!(
            find_editor_launcher("zed", &paths, &roots),
            Some(path_launcher)
        );
        for dir in [user, system, path_dir] {
            fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn project_icon_uses_bounded_branding_candidates() {
        let root = temp_workdir("project-icon");
        assert_eq!(project_icon(&root), None);
        fs::create_dir(root.join("public")).unwrap();
        let svg = b"<svg xmlns='http://www.w3.org/2000/svg'><circle r='4'/></svg>";
        fs::write(root.join("public/logo.svg"), svg).unwrap();
        // Invalid or oversized root assets must not hide a usable nested logo.
        fs::write(root.join("logo.png"), b"not an image").unwrap();
        fs::write(root.join("logo.svg"), vec![b'x'; 256 * 1024 + 1]).unwrap();
        let url = project_icon(&root).expect("project logo");
        assert_eq!(
            url,
            format!("data:image/svg+xml;base64,{}", STANDARD.encode(svg))
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn project_icon_does_not_follow_links_outside_project() {
        let root = temp_workdir("icon-link");
        let outside = temp_workdir("icon-outside");
        fs::write(outside.join("logo.svg"), b"<svg/>").unwrap();
        std::os::unix::fs::symlink(outside.join("logo.svg"), root.join("logo.svg")).unwrap();
        assert_eq!(project_icon(&root), None);
        fs::remove_dir_all(root).unwrap();
        fs::remove_dir_all(outside).unwrap();
    }

    #[test]
    fn sanitize_rejects_parent_absolute_and_reserved() {
        for input in [
            "../evil",
            "a/../../b",
            "/etc/passwd",
            "C:/windows",
            "a:b",
            "CON",
            "com1.txt",
            "lpt9",
        ] {
            assert!(
                sanitize_rel_path(input).is_err(),
                "{input} should be rejected"
            );
        }
        for input in ["src/main.rs", "a/./b.txt", "console.log"] {
            assert!(
                sanitize_rel_path(input).is_ok(),
                "{input} should be accepted"
            );
        }
    }

    #[test]
    fn move_into_dir_with_guards() {
        let workdir = temp_workdir("move");
        fs::create_dir(workdir.join("sub")).expect("mkdir sub");
        fs::write(workdir.join("a.txt"), "x").expect("write a.txt");

        // 移入子目录，再移回根（to_dir 空串 = 根）。
        let moved = fs_move_impl(&workdir, "a.txt".into(), "sub".into()).expect("move into sub");
        assert_eq!(moved.path, "sub/a.txt");
        let back = fs_move_impl(&workdir, "sub/a.txt".into(), String::new()).expect("move to root");
        assert_eq!(back.path, "a.txt");

        // 守卫：同位置 / 目录移入自身 / 目标重名。
        assert!(fs_move_impl(&workdir, "a.txt".into(), String::new()).is_err());
        assert!(fs_move_impl(&workdir, "sub".into(), "sub".into()).is_err());
        fs::write(workdir.join("sub/a.txt"), "y").expect("write dup");
        assert!(fs_move_impl(&workdir, "a.txt".into(), "sub".into())
            .unwrap_err()
            .contains("已存在"));
        fs::remove_dir_all(&workdir).ok();
    }

    #[test]
    fn read_write_roundtrip_and_binary_reject() {
        let workdir = temp_workdir("readwrite");
        fs::write(workdir.join("a.txt"), "hello").expect("write a.txt");
        fs::write(workdir.join("bin.dat"), [0u8, 1, 2]).expect("write bin.dat");

        let read = fs_read_impl(&workdir, "a.txt".to_string()).expect("read a.txt");
        assert_eq!(read.content, "hello");
        assert_eq!(read.path, "a.txt");

        fs_write_impl(&workdir, "a.txt".to_string(), "changed 中文".to_string())
            .expect("write back");
        let read = fs_read_impl(&workdir, "a.txt".to_string()).expect("re-read");
        assert_eq!(read.content, "changed 中文");

        // 二进制（含 NUL）拒绝预览；写入不存在的文件拒绝（新建走 create）。
        assert!(fs_read_impl(&workdir, "bin.dat".to_string())
            .unwrap_err()
            .contains("二进制"));
        assert!(fs_write_impl(&workdir, "missing.txt".to_string(), String::new()).is_err());
        fs::remove_dir_all(&workdir).ok();
    }

    #[cfg(unix)]
    #[test]
    fn resolve_target_rejects_symlink_escape() {
        let workdir = temp_workdir("symlink");
        let outside = temp_workdir("outside");
        std::os::unix::fs::symlink(&outside, workdir.join("link")).expect("create symlink");
        let err = resolve_target(&workdir, Path::new("link")).unwrap_err();
        assert!(err.contains("越出工作目录"), "unexpected error: {err}");
        fs::remove_dir_all(&workdir).ok();
        fs::remove_dir_all(&outside).ok();
    }

    #[tokio::test]
    async fn expanded_listing_only_reads_visible_children_and_preserves_legacy_shape() {
        let wd = temp_workdir("expanded");
        fs::create_dir_all(wd.join("src/a/b")).unwrap();
        fs::create_dir_all(wd.join(".private")).unwrap();
        fs::create_dir_all(wd.join("closed/sub")).unwrap();
        fs::write(wd.join("src/a/b/file"), b"x").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(wd.parent().unwrap(), wd.join("outside")).unwrap();
        let read = |paths| {
            dock_fs_list(
                wd.to_string_lossy().into_owned(),
                None,
                None,
                Some(false),
                paths,
            )
        };
        let original = serde_json::to_value(read(None).await.unwrap()).unwrap();
        assert!(original.get("expanded").is_none());
        let paths = [
            "src",
            "outside",
            ".private",
            "../",
            "C:/foreign",
            "closed/sub",
            "src/a",
            "src",
            "src/a/b",
        ];
        let tree = read(Some(paths.into_iter().map(String::from).collect()))
            .await
            .unwrap();
        let data = serde_json::to_value(tree).unwrap();
        assert_eq!(data["entries"], original["entries"]);
        assert_eq!(data["hasMore"], original["hasMore"]);
        let expanded = data["expanded"].as_array().unwrap();
        assert_eq!(expanded.len(), 3);
        assert_eq!(expanded[2]["path"], "src/a/b");
        assert_eq!(expanded[2]["entries"][0]["path"], "src/a/b/file");
        fs::remove_dir_all(wd).ok();
    }

    #[test]
    fn expanded_listing_bounds_work_and_skips_missing_children() {
        let wd = temp_workdir("expanded-budget");
        let paths: Vec<_> = (0..24).map(|n| format!("D{n}")).collect();
        for name in &paths {
            fs::create_dir(wd.join(name)).unwrap();
        }
        let root = fs_list_impl(&wd, None, None, None).unwrap();
        assert_eq!(
            list_expanded(&wd, &root, paths.clone(), None, None).len(),
            16
        );
        fs::remove_dir(wd.join("D0")).unwrap();
        let remaining = list_expanded(&wd, &root, paths, None, None);
        assert_eq!(remaining.len(), 15);
        assert_eq!(remaining[0].path, "D1");
        fs::remove_dir_all(wd).ok();
    }

    #[test]
    fn list_respects_gitignore_and_marks_hidden() {
        let workdir = temp_workdir("list");
        fs::write(workdir.join(".gitignore"), "ignored.txt\n").expect("write .gitignore");
        fs::write(workdir.join("ignored.txt"), "x").expect("write ignored");
        fs::write(workdir.join("visible.txt"), "x").expect("write visible");
        fs::write(workdir.join(".secret"), "x").expect("write hidden");

        let visible = fs_list_impl(&workdir, None, None, Some(false)).expect("list visible");
        let paths: Vec<&str> = visible.entries.iter().map(|e| e.path.as_str()).collect();
        assert!(paths.contains(&"visible.txt"));
        assert!(
            !paths.contains(&".gitignore"),
            "dotfiles filtered when show_hidden=false"
        );
        assert!(!paths.contains(&"ignored.txt"));
        assert!(visible.entries.iter().all(|e| !e.hidden));

        let all = fs_list_impl(&workdir, None, None, Some(true)).expect("list all");
        let by_path = |p: &str| all.entries.iter().find(|e| e.path == p);
        assert!(by_path("visible.txt").is_some_and(|e| !e.hidden));
        assert!(
            by_path("ignored.txt").is_some_and(|e| e.hidden),
            "gitignored entry marked hidden"
        );
        assert!(
            by_path(".secret").is_some_and(|e| e.hidden),
            "dotfile marked hidden"
        );
        fs::remove_dir_all(&workdir).ok();
    }

    #[test]
    fn rename_rejects_cross_directory() {
        let workdir = temp_workdir("rename");
        fs::create_dir(workdir.join("sub")).expect("create sub");
        fs::write(workdir.join("a.txt"), "x").expect("write a.txt");
        let err =
            fs_rename_impl(&workdir, "a.txt".to_string(), "sub/a.txt".to_string()).unwrap_err();
        assert!(err.contains("同目录"), "unexpected error: {err}");
        fs_rename_impl(&workdir, "a.txt".to_string(), "b.txt".to_string())
            .expect("same-dir rename");
        assert!(workdir.join("b.txt").exists());
        fs::remove_dir_all(&workdir).ok();
    }

    #[test]
    fn search_skips_common_dirs_and_ranks() {
        let workdir = temp_workdir("search");
        fs::create_dir_all(workdir.join("node_modules/pkg")).expect("mkdir node_modules");
        fs::write(workdir.join("node_modules/pkg/app.js"), "x").expect("write dep");
        fs::create_dir_all(workdir.join("src")).expect("mkdir src");
        fs::write(workdir.join("src/app.ts"), "x").expect("write src/app.ts");
        fs::write(workdir.join("my-app-notes.md"), "x").expect("write notes");

        let result =
            fs_search_impl(&workdir, "app".to_string(), None, Some(false)).expect("search");
        let paths: Vec<&str> = result.entries.iter().map(|e| e.path.as_str()).collect();
        assert!(
            !paths.iter().any(|p| p.contains("node_modules")),
            "node_modules skipped: {paths:?}"
        );
        // 名称前缀匹配（app.ts）排在名称包含（my-app-notes.md）之前。
        let pos_app = paths
            .iter()
            .position(|p| *p == "src/app.ts")
            .expect("app.ts ranked");
        let pos_notes = paths
            .iter()
            .position(|p| *p == "my-app-notes.md")
            .expect("notes ranked");
        assert!(
            pos_app < pos_notes,
            "basename-prefix should rank first: {paths:?}"
        );
        fs::remove_dir_all(&workdir).ok();
    }

    #[test]
    fn search_index_caches_queries_and_invalidates_on_watch_and_fs_mutations() {
        let workdir = temp_workdir("search-index-watch");
        fs::create_dir_all(workdir.join("node_modules/dep")).unwrap();
        fs::write(workdir.join("node_modules/dep/app.js"), "x").unwrap();
        fs::create_dir_all(workdir.join("src")).unwrap();
        fs::write(workdir.join("src/app.ts"), "x").unwrap();
        fs::write(workdir.join(".gitignore"), "ignored.log\n").unwrap();
        fs::write(workdir.join("ignored.log"), "x").unwrap();

        watch::set_watched_for_test(&workdir, true);
        let cache = WorkspaceSearchIndexCache::new(
            WORKSPACE_INDEX_MAX_ENTRIES,
            4,
            Duration::from_secs(60),
            Duration::from_secs(3),
        );

        let r1 = fs_search_with_cache(&cache, &workdir, "app".into(), None, Some(false)).unwrap();
        assert_eq!(r1.entries.len(), 1);
        assert_eq!(r1.entries[0].path, "src/app.ts");
        assert_eq!(cache.build_count.load(Ordering::SeqCst), 1);

        // 连续不同查询命中同一份热内存索引，不再重新 WalkBuilder。
        let r2 = fs_search_with_cache(&cache, &workdir, "src".into(), None, Some(false)).unwrap();
        assert!(r2.entries.iter().any(|e| e.path == "src/app.ts"));
        let r3 =
            fs_search_with_cache(&cache, &workdir, "ignored".into(), None, Some(false)).unwrap();
        assert!(r3.entries.is_empty());
        assert_eq!(cache.build_count.load(Ordering::SeqCst), 1);

        // 磁盘新增文件：watch 未通知前继续命中热索引；watch 通知后版本推进，自动重建索引。
        fs::write(workdir.join("src/app_extra.ts"), "x").unwrap();
        let cached_before_watch =
            fs_search_with_cache(&cache, &workdir, "app_extra".into(), None, Some(false)).unwrap();
        assert!(cached_before_watch.entries.is_empty());
        assert_eq!(cache.build_count.load(Ordering::SeqCst), 1);

        watch::record_watch_activity(
            &workdir,
            true,
            false,
            &["src/app_extra.ts".to_string()],
            false,
        );
        let after_watch =
            fs_search_with_cache(&cache, &workdir, "app_extra".into(), None, Some(false)).unwrap();
        assert_eq!(after_watch.entries.len(), 1);
        assert_eq!(after_watch.entries[0].path, "src/app_extra.ts");
        assert_eq!(cache.build_count.load(Ordering::SeqCst), 2);

        // show_hidden=true 走独立索引并正确标记 hidden。
        let hidden_res =
            fs_search_with_cache(&cache, &workdir, "ignored".into(), None, Some(true)).unwrap();
        assert_eq!(hidden_res.entries.len(), 1);
        assert!(hidden_res.entries[0].hidden);

        // 全局索引在 Dock 自身创建/删除文件后立刻失效。
        let _ = fs_search_impl(&workdir, "app".into(), None, Some(false)).unwrap();
        fs_create_impl(&workdir, "src/created_app.ts".into(), "file".into()).unwrap();
        let created = fs_search_impl(&workdir, "created_app".into(), None, Some(false)).unwrap();
        assert_eq!(created.entries.len(), 1);
        fs_delete_impl(&workdir, "src/created_app.ts".into()).unwrap();
        let deleted = fs_search_impl(&workdir, "created_app".into(), None, Some(false)).unwrap();
        assert!(deleted.entries.is_empty());

        watch::set_watched_for_test(&workdir, false);
        fs::remove_dir_all(&workdir).ok();
    }

    #[test]
    fn search_index_handles_unwatched_ttl_idle_eviction_and_entry_cap() {
        let workdir = temp_workdir("search-index-ttl");
        for i in 0..6 {
            fs::write(workdir.join(format!("item_{i}.txt")), "x").unwrap();
        }

        // 1. 无 watcher 时走短兜底 TTL。
        let unwatched_cache = WorkspaceSearchIndexCache::new(
            100,
            4,
            Duration::from_secs(60),
            Duration::from_millis(40),
        );
        let _ = fs_search_with_cache(&unwatched_cache, &workdir, "item".into(), None, Some(false))
            .unwrap();
        let _ = fs_search_with_cache(&unwatched_cache, &workdir, "item".into(), None, Some(false))
            .unwrap();
        assert_eq!(unwatched_cache.build_count.load(Ordering::SeqCst), 1);
        std::thread::sleep(Duration::from_millis(55));
        let _ = fs_search_with_cache(&unwatched_cache, &workdir, "item".into(), None, Some(false))
            .unwrap();
        assert_eq!(unwatched_cache.build_count.load(Ordering::SeqCst), 2);

        // 2. 有 watcher 但超出空闲淘汰时长时自动释放并重建。
        watch::set_watched_for_test(&workdir, true);
        let idle_cache =
            WorkspaceSearchIndexCache::new(3, 4, Duration::from_millis(40), Duration::from_secs(3));
        let capped =
            fs_search_with_cache(&idle_cache, &workdir, "item".into(), None, Some(false)).unwrap();
        assert!(capped.truncated, "index entry cap must mark truncated");
        assert!(capped.entries.len() <= 3);
        assert_eq!(idle_cache.build_count.load(Ordering::SeqCst), 1);
        std::thread::sleep(Duration::from_millis(55));
        let _ =
            fs_search_with_cache(&idle_cache, &workdir, "item".into(), None, Some(false)).unwrap();
        assert_eq!(idle_cache.build_count.load(Ordering::SeqCst), 2);

        watch::set_watched_for_test(&workdir, false);
        fs::remove_dir_all(&workdir).ok();
    }

    #[test]
    fn search_index_coalesces_concurrent_cold_builds() {
        let workdir = temp_workdir("search-index-coalesce");
        for i in 0..32 {
            fs::write(workdir.join(format!("mod_{i}.rs")), "fn main() {}").unwrap();
        }
        watch::set_watched_for_test(&workdir, true);
        let cache = Arc::new(WorkspaceSearchIndexCache::new(
            WORKSPACE_INDEX_MAX_ENTRIES,
            4,
            Duration::from_secs(60),
            Duration::from_secs(3),
        ));
        let barrier = Arc::new(std::sync::Barrier::new(4));
        let mut handles = Vec::new();
        for _ in 0..4 {
            let cache = Arc::clone(&cache);
            let workdir = workdir.clone();
            let barrier = Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                barrier.wait();
                fs_search_with_cache(&cache, &workdir, "mod_1".into(), None, Some(false)).unwrap()
            }));
        }
        for handle in handles {
            let res = handle.join().unwrap();
            assert!(!res.entries.is_empty());
        }
        assert_eq!(cache.build_count.load(Ordering::SeqCst), 1);

        watch::set_watched_for_test(&workdir, false);
        fs::remove_dir_all(&workdir).ok();
    }

    #[test]
    fn project_icon_cache_positive_negative_ttl_and_watch_invalidation() {
        let workdir = temp_workdir("icon-cache");
        let cache = ProjectIconCache::new(
            16,
            1024 * 1024,
            Duration::from_millis(180),
            Duration::from_millis(40),
        );
        let probes = std::sync::atomic::AtomicUsize::new(0);
        let probe = || {
            probes.fetch_add(1, Ordering::SeqCst);
            project_icon(&workdir)
        };

        // 负缓存命中。
        assert_eq!(cache.get_or_probe(&workdir, probe).unwrap(), None);
        assert_eq!(cache.get_or_probe(&workdir, probe).unwrap(), None);
        assert_eq!(probes.load(Ordering::SeqCst), 1);

        // 负缓存过期（40ms）后重扫并写入正缓存。
        std::thread::sleep(Duration::from_millis(55));
        let svg1 = b"<svg xmlns='http://www.w3.org/2000/svg'><circle r='1'/></svg>";
        fs::write(workdir.join("logo.svg"), svg1).unwrap();
        let first_icon = cache
            .get_or_probe(&workdir, probe)
            .unwrap()
            .expect("svg1 cached");
        assert_eq!(probes.load(Ordering::SeqCst), 2);

        // 超过负 TTL 但仍在正 TTL 内：仍命中正缓存。
        std::thread::sleep(Duration::from_millis(55));
        let second_icon = cache
            .get_or_probe(&workdir, probe)
            .unwrap()
            .expect("svg1 still cached");
        assert_eq!(first_icon, second_icon);
        assert_eq!(probes.load(Ordering::SeqCst), 2);

        // 全局缓存集成：非根/非图标目录变更不失效，根目录变更立刻失效。
        let _ = project_icon_cached(&workdir).unwrap();
        let svg2 = b"<svg xmlns='http://www.w3.org/2000/svg'><rect width='4' height='4'/></svg>";
        fs::write(workdir.join("logo.svg"), svg2).unwrap();
        watch::record_watch_activity(
            &workdir,
            true,
            false,
            &["src/components/App.tsx".to_string()],
            false,
        );
        assert_eq!(
            project_icon_cached(&workdir).unwrap().as_deref(),
            Some(first_icon.as_str()),
            "unrelated deep file change should not flush project icon cache"
        );
        watch::record_watch_activity(&workdir, true, false, &["logo.svg".to_string()], false);
        assert_eq!(
            project_icon_cached(&workdir).unwrap(),
            Some(format!(
                "data:image/svg+xml;base64,{}",
                STANDARD.encode(svg2)
            ))
        );

        fs::remove_dir_all(&workdir).ok();
    }

    #[test]
    fn windows_shell_path_normalizes_slashes_and_verbatim_prefixes() {
        assert_eq!(
            normalize_windows_shell_path("C:/Users/ZYH/design/sidebar-design-v3.html"),
            r"C:\Users\ZYH\design\sidebar-design-v3.html"
        );
        assert_eq!(
            normalize_windows_shell_path(r"\\?\C:\Work\Kivio\design\sidebar-design-v3.html"),
            r"C:\Work\Kivio\design\sidebar-design-v3.html"
        );
        assert_eq!(
            normalize_windows_shell_path("//?/C:/Work/Kivio/design/sidebar-design-v3.html"),
            r"C:\Work\Kivio\design\sidebar-design-v3.html"
        );
        assert_eq!(
            normalize_windows_shell_path(r"\\?\UNC\server\share\a b\report.html"),
            r"\\server\share\a b\report.html"
        );
    }

    #[test]
    fn windows_explorer_select_arg_quotes_only_the_path_after_switch() {
        assert_eq!(
            windows_explorer_select_arg(r"C:\Users\ZYH\My Docs\a, b\sidebar-design-v3.html")
                .unwrap(),
            r#"/select,"C:\Users\ZYH\My Docs\a, b\sidebar-design-v3.html""#
        );
        assert_eq!(
            windows_explorer_select_arg(r"C:\Users\ZYH\dir\").unwrap(),
            r#"/select,"C:\Users\ZYH\dir""#
        );
        assert!(windows_explorer_select_arg(r#"C:\bad"path\a.html"#).is_err());
        assert!(windows_explorer_select_arg("C:\\bad\0path\\a.html").is_err());
    }
}
