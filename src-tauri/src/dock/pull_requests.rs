//! Dock「拉取请求」面板：经 GitHub CLI（gh）读取当前仓库的 PR 列表与详情，
//! 检出 PR 分支，为当前分支创建 PR。
//!
//! 列表用一次 GraphQL 请求取齐：查看者、仓库、当前分支的 PR 和一页 PR（含 CI 汇总状态）。
//! `gh pr list --json statusCheckRollup` 会拉取每个检查项，几十个 PR 时明显更慢。
//! 仓库由 gh 按当前目录的远程解析（`{owner}` / `{repo}` 占位符），与 `gh pr` 命令同一口径。

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::host::{AppHandle, Manager};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::cache::SingleFlightTtlCache;
use super::git::{
    ensure_ready_state, git_push_sync, git_status_cached, invalidate_repo_caches,
    operation_response, repo_scope_key, run_gh, trim_output, GitOperationResponse, GitOutput,
};
use crate::app_mcp::{load_linked_pull_requests, LinkedPullRequest};

const PAGE_SIZE: u32 = 30;
const GH_SPAWN_FAILED: &str = "gh 执行失败";
const PR_CACHE_SCHEMA_VERSION: u32 = 1;
const PR_CACHE_TTL: Duration = Duration::from_secs(60);
const PR_CACHE_DISK_MAX_AGE: Duration = Duration::from_secs(24 * 60 * 60);
const PR_CACHE_MEMORY_CAPACITY: usize = 256;
const PR_CACHE_DISK_MAX_FILES: usize = 256;
const PR_CACHE_MAX_ENTRY_BYTES: usize = 2 * 1024 * 1024;
const PR_CACHE_ENTRY_PREFIX: &str = "pr-v1-";
const PR_CACHE_ENTRY_SUFFIX: &str = ".json";
const PR_REVISIONS_FILENAME: &str = "revisions-v1.json";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PullRequestLabel {
    pub name: String,
    /// 不带 `#` 的十六进制颜色。
    pub color: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PullRequestItem {
    pub number: u64,
    pub title: String,
    pub url: String,
    /// "open" | "draft" | "merged" | "closed"
    pub state: String,
    pub created_at: String,
    pub updated_at: String,
    pub additions: u64,
    pub deletions: u64,
    pub changed_files: u64,
    pub head_ref: String,
    pub base_ref: String,
    pub cross_repository: bool,
    pub author: String,
    pub author_avatar: String,
    pub labels: Vec<PullRequestLabel>,
    pub comments: u64,
    /// "success" | "failure" | "pending" | "none"
    pub checks: String,
    /// "approved" | "changes_requested" | "review_required" | ""
    pub review_decision: String,
    pub conflicting: bool,
    /// 当前登录账号在待审查名单里。
    pub review_requested: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PullRequestList {
    /// "ready" | "not_repo" | "gh_missing" | "gh_unauthenticated" | "no_github_remote"
    pub status: String,
    pub hint: String,
    pub viewer: String,
    pub repository: String,
    pub repository_url: String,
    pub default_branch: String,
    /// 本地当前分支；游离 HEAD 时为空。
    pub current_branch: String,
    /// 当前分支最近一次的 PR（任意状态），只在第一页返回。
    pub current: Option<PullRequestItem>,
    pub total_count: u64,
    pub items: Vec<PullRequestItem>,
    pub end_cursor: Option<String>,
    pub has_more: bool,
}

impl PullRequestList {
    fn unavailable(status: &str, hint: &str) -> Self {
        Self {
            status: status.to_string(),
            hint: hint.to_string(),
            viewer: String::new(),
            repository: String::new(),
            repository_url: String::new(),
            default_branch: String::new(),
            current_branch: String::new(),
            current: None,
            total_count: 0,
            items: Vec::new(),
            end_cursor: None,
            has_more: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PullRequestCheck {
    pub name: String,
    pub workflow: String,
    /// "success" | "failure" | "pending" | "skipped"
    pub status: String,
    pub url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PullRequestReview {
    pub author: String,
    /// "approved" | "changes_requested" | "commented" | "dismissed" | "pending"
    pub state: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PullRequestFile {
    pub path: String,
    pub additions: u64,
    pub deletions: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PullRequestDetail {
    pub number: u64,
    pub body: String,
    pub checks: Vec<PullRequestCheck>,
    pub reviews: Vec<PullRequestReview>,
    pub files: Vec<PullRequestFile>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PullRequestCreated {
    pub url: String,
}

// ---- PR 内存 + 磁盘缓存（app_cache_dir()/pull-requests/，严禁存凭据或 Token） ----

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ScopeRevisionEntry {
    revision: String,
    expires_at_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ScopeRevisionsFile {
    schema_version: u32,
    revisions: HashMap<String, ScopeRevisionEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PersistedPrEntry<T> {
    schema_version: u32,
    created_at_ms: u64,
    expires_at_ms: u64,
    scope_revisions: Vec<(String, String)>,
    payload: T,
}

#[derive(Default)]
struct RevisionState {
    loaded_dir: Option<PathBuf>,
    entries: HashMap<String, ScopeRevisionEntry>,
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis().min(u64::MAX as u128) as u64)
        .unwrap_or(0)
}

fn is_pr_entry_filename(name: &str) -> bool {
    let Some(middle) = name
        .strip_prefix(PR_CACHE_ENTRY_PREFIX)
        .and_then(|rest| rest.strip_suffix(PR_CACHE_ENTRY_SUFFIX))
    else {
        return false;
    };
    middle.len() == 64
        && middle
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn entry_file_path(dir: &Path, cache_key: &str) -> PathBuf {
    let digest = Sha256::digest(cache_key.as_bytes());
    dir.join(format!(
        "{PR_CACHE_ENTRY_PREFIX}{digest:x}{PR_CACHE_ENTRY_SUFFIX}"
    ))
}

fn clear_persisted_entries(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if is_pr_entry_filename(&name) || name == PR_REVISIONS_FILENAME {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// 清理 `pull-requests/` 下超过 `max_age`（默认 24 小时）的过期缓存文件，并按 mtime 裁剪超出 `max_files` 的旧文件。
fn prune_expired_entry_files(dir: &Path, max_age: Duration, max_files: usize) -> usize {
    let Ok(read_dir) = fs::read_dir(dir) else {
        return 0;
    };
    let now = SystemTime::now();
    let cutoff = now.checked_sub(max_age);
    let tmp_cutoff = now.checked_sub(Duration::from_secs(60 * 60));
    let mut deleted = 0usize;
    let mut kept: Vec<(PathBuf, SystemTime)> = Vec::new();

    for entry in read_dir.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let mtime = entry
            .metadata()
            .ok()
            .and_then(|meta| meta.modified().ok())
            .unwrap_or(UNIX_EPOCH);

        if is_pr_entry_filename(&name) {
            if cutoff.is_some_and(|limit| mtime < limit) {
                if fs::remove_file(&path).is_ok() {
                    deleted += 1;
                }
            } else {
                kept.push((path, mtime));
            }
        } else if name.contains(".tmp.") && tmp_cutoff.is_some_and(|limit| mtime < limit) {
            if fs::remove_file(&path).is_ok() {
                deleted += 1;
            }
        }
    }

    if kept.len() > max_files {
        kept.sort_by_key(|(_, mtime)| *mtime);
        let overflow = kept.len() - max_files;
        for (path, _) in kept.into_iter().take(overflow) {
            if fs::remove_file(&path).is_ok() {
                deleted += 1;
            }
        }
    }
    deleted
}

struct PrDiskStore {
    dir: Mutex<Option<PathBuf>>,
    revisions: Mutex<RevisionState>,
    cleanup_started: AtomicBool,
    write_counter: AtomicUsize,
    max_files: usize,
}

impl PrDiskStore {
    fn new(dir: Option<PathBuf>, max_files: usize) -> Self {
        Self {
            dir: Mutex::new(dir),
            revisions: Mutex::new(RevisionState::default()),
            cleanup_started: AtomicBool::new(false),
            write_counter: AtomicUsize::new(0),
            max_files: max_files.max(1),
        }
    }

    fn current_dir(&self) -> Option<PathBuf> {
        self.dir
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn configure_dir(&self, dir: PathBuf) {
        {
            let mut slot = self
                .dir
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if slot.as_ref() == Some(&dir) {
                return;
            }
            *slot = Some(dir.clone());
        }
        if !self.cleanup_started.swap(true, Ordering::AcqRel) {
            let max_files = self.max_files;
            let _ = std::thread::Builder::new()
                .name("dock-pr-cache-prune".to_string())
                .spawn(move || {
                    let _ = prune_expired_entry_files(&dir, PR_CACHE_DISK_MAX_AGE, max_files);
                });
        }
    }

    fn ensure_revisions_loaded_locked(&self, state: &mut RevisionState, dir: Option<&Path>) {
        let Some(dir) = dir else {
            return;
        };
        if state.loaded_dir.as_deref() == Some(dir) {
            return;
        }
        let rev_path = dir.join(PR_REVISIONS_FILENAME);
        match fs::read(&rev_path) {
            Ok(bytes) => match serde_json::from_slice::<ScopeRevisionsFile>(&bytes) {
                Ok(parsed) if parsed.schema_version == PR_CACHE_SCHEMA_VERSION => {
                    state.entries = parsed.revisions;
                }
                _ => {
                    // 修订表损坏或版本不兼容：已落盘的 PR 条目无法校验有效性，整体清空并重置。
                    clear_persisted_entries(dir);
                    state.entries.clear();
                }
            },
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                state.entries.clear();
            }
            Err(_) => {
                state.entries.clear();
            }
        }
        state.loaded_dir = Some(dir.to_path_buf());
    }

    fn snapshot_revisions(
        &self,
        scopes: &[String],
        now_ms: u64,
        ttl: Duration,
    ) -> Vec<(String, String)> {
        let dir = self.current_dir();
        let mut state = self
            .revisions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        self.ensure_revisions_loaded_locked(&mut state, dir.as_deref());
        let max_valid_exp = now_ms
            .saturating_add(ttl.as_millis() as u64)
            .saturating_add(5_000);
        scopes
            .iter()
            .map(|scope| {
                let rev = state
                    .entries
                    .get(scope)
                    .filter(|entry| {
                        entry.expires_at_ms > now_ms && entry.expires_at_ms <= max_valid_exp
                    })
                    .map(|entry| entry.revision.clone())
                    .unwrap_or_default();
                (scope.clone(), rev)
            })
            .collect()
    }

    fn revisions_match(
        &self,
        scopes: &[String],
        expected: &[(String, String)],
        now_ms: u64,
        ttl: Duration,
    ) -> bool {
        let current = self.snapshot_revisions(scopes, now_ms, ttl);
        current == expected
    }

    fn invalidate_scope(&self, scope: &str, now_ms: u64, ttl: Duration) {
        let dir = self.current_dir();
        let mut state = self
            .revisions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        self.ensure_revisions_loaded_locked(&mut state, dir.as_deref());
        state
            .entries
            .retain(|_, entry| entry.expires_at_ms > now_ms);
        state.entries.insert(
            scope.to_string(),
            ScopeRevisionEntry {
                revision: uuid::Uuid::new_v4().to_string(),
                expires_at_ms: now_ms.saturating_add(ttl.as_millis() as u64),
            },
        );
        if let Some(dir) = dir.as_deref() {
            let file = ScopeRevisionsFile {
                schema_version: PR_CACHE_SCHEMA_VERSION,
                revisions: state.entries.clone(),
            };
            if let Ok(bytes) = serde_json::to_vec(&file) {
                let rev_path = dir.join(PR_REVISIONS_FILENAME);
                let _ = crate::chat::storage::atomic_write_bytes(
                    &rev_path,
                    &bytes,
                    "pull request cache revisions",
                );
            }
        }
    }

    fn read_entry<T: DeserializeOwned>(
        &self,
        cache_key: &str,
        expected_revisions: &[(String, String)],
        now_ms: u64,
        max_ttl: Duration,
    ) -> Option<(T, Duration)> {
        let dir = self.current_dir()?;
        let path = entry_file_path(&dir, cache_key);
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(_) => return None,
        };
        let entry: PersistedPrEntry<T> = match serde_json::from_slice(&bytes) {
            Ok(entry) => entry,
            Err(_) => {
                // 损坏文件自动丢弃并回退重算。
                let _ = fs::remove_file(&path);
                return None;
            }
        };
        let max_allowed_expires = now_ms
            .saturating_add(max_ttl.as_millis() as u64)
            .saturating_add(5_000);
        if entry.schema_version != PR_CACHE_SCHEMA_VERSION
            || entry.created_at_ms > entry.expires_at_ms
            || now_ms >= entry.expires_at_ms
            || entry.expires_at_ms > max_allowed_expires
        {
            let _ = fs::remove_file(&path);
            return None;
        }
        let revision_ok = expected_revisions.iter().all(|(scope, expected_rev)| {
            expected_rev.is_empty()
                || entry
                    .scope_revisions
                    .iter()
                    .find(|(stored_scope, _)| stored_scope == scope)
                    .is_some_and(|(_, stored_rev)| stored_rev == expected_rev)
        });
        if !revision_ok {
            let _ = fs::remove_file(&path);
            return None;
        }
        let remaining_ms = entry.expires_at_ms.saturating_sub(now_ms);
        if remaining_ms == 0 {
            let _ = fs::remove_file(&path);
            return None;
        }
        Some((entry.payload, Duration::from_millis(remaining_ms)))
    }

    fn write_entry<T: Serialize>(
        &self,
        cache_key: &str,
        scope_revisions: &[(String, String)],
        payload: &T,
        now_ms: u64,
        ttl: Duration,
    ) {
        let Some(dir) = self.current_dir() else {
            return;
        };
        let entry = PersistedPrEntry {
            schema_version: PR_CACHE_SCHEMA_VERSION,
            created_at_ms: now_ms,
            expires_at_ms: now_ms.saturating_add(ttl.as_millis() as u64),
            scope_revisions: scope_revisions.to_vec(),
            payload,
        };
        let Ok(bytes) = serde_json::to_vec(&entry) else {
            return;
        };
        if bytes.len() > PR_CACHE_MAX_ENTRY_BYTES {
            return;
        }
        let path = entry_file_path(&dir, cache_key);
        let _ = crate::chat::storage::atomic_write_bytes(&path, &bytes, "pull request cache");
        let writes = self.write_counter.fetch_add(1, Ordering::Relaxed) + 1;
        if writes % 32 == 0 {
            let _ = prune_expired_entry_files(&dir, PR_CACHE_DISK_MAX_AGE, self.max_files);
        }
    }
}

struct PullRequestCache {
    ttl: Duration,
    lists: SingleFlightTtlCache<String, PullRequestList>,
    details: SingleFlightTtlCache<String, PullRequestDetail>,
    key_scopes: Mutex<HashMap<String, Vec<String>>>,
    disk: PrDiskStore,
}

impl PullRequestCache {
    fn new(cache_dir: Option<PathBuf>, ttl: Duration) -> Self {
        Self {
            ttl,
            lists: SingleFlightTtlCache::new(PR_CACHE_MEMORY_CAPACITY, None),
            details: SingleFlightTtlCache::new(PR_CACHE_MEMORY_CAPACITY, None),
            key_scopes: Mutex::new(HashMap::new()),
            disk: PrDiskStore::new(cache_dir, PR_CACHE_DISK_MAX_FILES),
        }
    }

    fn configure_dir(&self, dir: PathBuf) {
        self.disk.configure_dir(dir);
    }

    fn record_key_scopes(&self, key: &str, scopes: &[String]) {
        let mut map = self
            .key_scopes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        map.insert(key.to_string(), scopes.to_vec());
        if map.len() > PR_CACHE_MEMORY_CAPACITY * 4 {
            map.clear();
        }
    }

    fn get_or_load_typed<T, F, ShouldCache>(
        &self,
        mem_cache: &SingleFlightTtlCache<String, T>,
        cache_key: String,
        scopes: Vec<String>,
        mut loader: F,
        should_cache: ShouldCache,
        size_fn: fn(&T) -> usize,
    ) -> Result<T, String>
    where
        T: Clone + Serialize + DeserializeOwned,
        F: FnMut() -> Result<T, String>,
        ShouldCache: Fn(&T) -> bool,
    {
        self.record_key_scopes(&cache_key, &scopes);
        let ttl = self.ttl;
        mem_cache.get_or_load_with_ttl(
            cache_key.clone(),
            || {
                let start_ms = now_unix_ms();
                let start_revisions = self.disk.snapshot_revisions(&scopes, start_ms, ttl);
                if let Some((cached, remaining)) =
                    self.disk
                        .read_entry::<T>(&cache_key, &start_revisions, start_ms, ttl)
                {
                    return Ok((cached, Some(remaining)));
                }
                let value = loader()?;
                if !should_cache(&value) {
                    return Ok((value, None));
                }
                let finish_ms = now_unix_ms();
                if self
                    .disk
                    .revisions_match(&scopes, &start_revisions, finish_ms, ttl)
                {
                    self.disk
                        .write_entry(&cache_key, &start_revisions, &value, finish_ms, ttl);
                    Ok((value, Some(ttl)))
                } else {
                    Ok((value, None))
                }
            },
            size_fn,
        )
    }

    fn get_or_load_list<F>(
        &self,
        cache_key: String,
        scopes: Vec<String>,
        loader: F,
    ) -> Result<PullRequestList, String>
    where
        F: FnMut() -> Result<PullRequestList, String>,
    {
        self.get_or_load_typed(
            &self.lists,
            cache_key,
            scopes,
            loader,
            |list| list.status == "ready",
            |list| list.items.len() * 256 + 256,
        )
    }

    fn get_or_load_detail<F>(
        &self,
        cache_key: String,
        scopes: Vec<String>,
        loader: F,
    ) -> Result<PullRequestDetail, String>
    where
        F: FnMut() -> Result<PullRequestDetail, String>,
    {
        self.get_or_load_typed(
            &self.details,
            cache_key,
            scopes,
            loader,
            |_| true,
            |detail| detail.body.len() + detail.checks.len() * 128 + detail.files.len() * 64 + 128,
        )
    }

    fn invalidate_scope(&self, scope: &str) {
        let now_ms = now_unix_ms();
        self.disk.invalidate_scope(scope, now_ms, self.ttl);
        let affected_keys: HashSet<String> = {
            let mut map = self
                .key_scopes
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let mut affected = HashSet::new();
            map.retain(|key, scopes| {
                if scopes.iter().any(|s| s == scope) {
                    affected.insert(key.clone());
                    false
                } else {
                    true
                }
            });
            affected
        };
        let scope_needle = format!("\0{scope}\0");
        self.lists
            .invalidate_where(|k| affected_keys.contains(k) || k.contains(&scope_needle));
        self.details
            .invalidate_where(|k| affected_keys.contains(k) || k.contains(&scope_needle));
    }
}

fn pr_cache() -> &'static PullRequestCache {
    static CACHE: OnceLock<PullRequestCache> = OnceLock::new();
    CACHE.get_or_init(|| PullRequestCache::new(None, PR_CACHE_TTL))
}

/// 绑定 `app_cache_dir()/pull-requests/` 并触发一次后台过期文件清理（幂等）。
pub(super) fn configure_app_cache_dir(app: &AppHandle) {
    if let Ok(cache_dir) = app.path().app_cache_dir() {
        pr_cache().configure_dir(cache_dir.join("pull-requests"));
    }
}

fn repo_pr_scope(repo_root: &str) -> String {
    format!("repo:{}", repo_scope_key(repo_root))
}

pub(super) fn invalidate_repo_scope(repo_root: &str) {
    if repo_root.trim().is_empty() {
        return;
    }
    let scope = repo_pr_scope(repo_root);
    pr_cache().invalidate_scope(&scope);
}

// ---- gh 调用与错误分类 ----

enum GhFailure {
    Missing,
    Unauthenticated,
    NoGithubRemote,
    Other(String),
}

fn classify_gh_error(message: &str) -> GhFailure {
    let lower = message.to_ascii_lowercase();
    if message.starts_with(GH_SPAWN_FAILED) {
        GhFailure::Missing
    } else if lower.contains("gh auth login")
        || lower.contains("not logged into")
        || lower.contains("authentication required")
        || lower.contains("bad credentials")
    {
        GhFailure::Unauthenticated
    } else if lower.contains("none of the git remotes")
        || lower.contains("no git remotes")
        || lower.contains("unable to determine base repository")
        || lower.contains("could not determine base repo")
    {
        GhFailure::NoGithubRemote
    } else {
        GhFailure::Other(message.to_string())
    }
}

fn gh_json(repo_root: &str, args: &[&str]) -> Result<Value, GhFailure> {
    let output = run_gh(repo_root, args).map_err(|e| classify_gh_error(&e))?;
    if !output.status.success() {
        let stderr = trim_output(&output.stderr);
        let stdout = trim_output(&output.stdout);
        return Err(classify_gh_error(if stderr.is_empty() {
            &stdout
        } else {
            &stderr
        }));
    }
    let value: Value = serde_json::from_slice(&output.stdout)
        .map_err(|e| GhFailure::Other(format!("无法解析 gh 输出：{e}")))?;
    // GraphQL 局部错误：有 errors 且没有 data 时整体失败。
    if let Some(errors) = value.get("errors").and_then(Value::as_array) {
        if value.get("data").is_none_or(Value::is_null) {
            let message = errors
                .iter()
                .filter_map(|error| error.get("message").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("；");
            return Err(classify_gh_error(&message));
        }
    }
    Ok(value)
}

fn failure_message(failure: GhFailure) -> String {
    match failure {
        GhFailure::Missing => "没有找到 GitHub CLI（gh），请先安装。".to_string(),
        GhFailure::Unauthenticated => {
            "GitHub CLI 未登录，请先在终端运行 gh auth login。".to_string()
        }
        GhFailure::NoGithubRemote => "仓库没有指向 GitHub 的远程。".to_string(),
        GhFailure::Other(message) => message,
    }
}

// ---- JSON → 契约 ----

fn str_at<'a>(value: &'a Value, pointer: &str) -> &'a str {
    value.pointer(pointer).and_then(Value::as_str).unwrap_or("")
}

fn u64_at(value: &Value, pointer: &str) -> u64 {
    value.pointer(pointer).and_then(Value::as_u64).unwrap_or(0)
}

fn nodes<'a>(value: &'a Value, pointer: &str) -> impl Iterator<Item = &'a Value> {
    value
        .pointer(pointer)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
}

fn rollup_state(raw: &str) -> &'static str {
    match raw {
        "SUCCESS" => "success",
        "FAILURE" | "ERROR" => "failure",
        "PENDING" | "EXPECTED" => "pending",
        _ => "none",
    }
}

fn pull_request_from_graphql(node: &Value, viewer: &str) -> Option<PullRequestItem> {
    let number = node.get("number")?.as_u64()?;
    let state = match (
        str_at(node, "/state"),
        node.get("isDraft").and_then(Value::as_bool),
    ) {
        ("MERGED", _) => "merged",
        ("CLOSED", _) => "closed",
        (_, Some(true)) => "draft",
        _ => "open",
    };
    let checks = rollup_state(str_at(
        node,
        "/commits/nodes/0/commit/statusCheckRollup/state",
    ));
    let review_decision = match str_at(node, "/reviewDecision") {
        "APPROVED" => "approved",
        "CHANGES_REQUESTED" => "changes_requested",
        "REVIEW_REQUIRED" => "review_required",
        _ => "",
    };
    let review_requested = !viewer.is_empty()
        && nodes(node, "/reviewRequests/nodes").any(|request| {
            str_at(request, "/requestedReviewer/login").eq_ignore_ascii_case(viewer)
        });
    Some(PullRequestItem {
        number,
        title: str_at(node, "/title").to_string(),
        url: str_at(node, "/url").to_string(),
        state: state.to_string(),
        created_at: str_at(node, "/createdAt").to_string(),
        updated_at: str_at(node, "/updatedAt").to_string(),
        additions: u64_at(node, "/additions"),
        deletions: u64_at(node, "/deletions"),
        changed_files: u64_at(node, "/changedFiles"),
        head_ref: str_at(node, "/headRefName").to_string(),
        base_ref: str_at(node, "/baseRefName").to_string(),
        cross_repository: node
            .get("isCrossRepository")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        author: str_at(node, "/author/login").to_string(),
        author_avatar: str_at(node, "/author/avatarUrl").to_string(),
        labels: nodes(node, "/labels/nodes")
            .map(|label| PullRequestLabel {
                name: str_at(label, "/name").to_string(),
                color: str_at(label, "/color").to_string(),
            })
            .filter(|label| !label.name.is_empty())
            .collect(),
        comments: u64_at(node, "/comments/totalCount"),
        checks: checks.to_string(),
        review_decision: review_decision.to_string(),
        conflicting: matches!(state, "open" | "draft")
            && str_at(node, "/mergeable") == "CONFLICTING",
        review_requested,
    })
}

fn check_from_rollup(entry: &Value) -> PullRequestCheck {
    let is_status_context = str_at(entry, "/__typename") == "StatusContext";
    let status = if is_status_context {
        match str_at(entry, "/state") {
            "SUCCESS" => "success",
            "FAILURE" | "ERROR" => "failure",
            _ => "pending",
        }
    } else if str_at(entry, "/status") != "COMPLETED" {
        "pending"
    } else {
        match str_at(entry, "/conclusion") {
            "SUCCESS" => "success",
            "SKIPPED" | "NEUTRAL" | "STALE" => "skipped",
            _ => "failure",
        }
    };
    let (name, url) = if is_status_context {
        (str_at(entry, "/context"), str_at(entry, "/targetUrl"))
    } else {
        (str_at(entry, "/name"), str_at(entry, "/detailsUrl"))
    };
    PullRequestCheck {
        name: name.to_string(),
        workflow: str_at(entry, "/workflowName").to_string(),
        status: status.to_string(),
        url: url.to_string(),
    }
}

fn detail_from_view(number: u64, value: &Value) -> PullRequestDetail {
    let mut checks: Vec<PullRequestCheck> = nodes(value, "/statusCheckRollup")
        .map(check_from_rollup)
        .collect();
    // 失败与进行中排在前面：用户展开详情时最关心哪项没过。
    let rank = |status: &str| match status {
        "failure" => 0,
        "pending" => 1,
        "success" => 2,
        _ => 3,
    };
    checks.sort_by(|a, b| {
        rank(&a.status)
            .cmp(&rank(&b.status))
            .then(a.name.cmp(&b.name))
    });
    PullRequestDetail {
        number,
        body: str_at(value, "/body").to_string(),
        checks,
        reviews: nodes(value, "/latestReviews")
            .map(|review| PullRequestReview {
                author: str_at(review, "/author/login").to_string(),
                state: str_at(review, "/state").to_ascii_lowercase(),
            })
            .filter(|review| !review.author.is_empty())
            .collect(),
        files: nodes(value, "/files")
            .map(|file| PullRequestFile {
                path: str_at(file, "/path").to_string(),
                additions: u64_at(file, "/additions"),
                deletions: u64_at(file, "/deletions"),
            })
            .collect(),
    }
}

// ---- 列表 ----

const PR_FIELDS: &str = "number title url state isDraft createdAt updatedAt \
additions deletions changedFiles headRefName baseRefName isCrossRepository reviewDecision mergeable \
author { login avatarUrl(size: 48) } labels(first: 6) { nodes { name color } } comments { totalCount } \
reviewRequests(first: 10) { nodes { requestedReviewer { ... on User { login } } } } \
commits(last: 1) { nodes { commit { statusCheckRollup { state } } } }";

fn states_literal(state: &str) -> Result<&'static str, String> {
    match state {
        "open" => Ok("[OPEN]"),
        "merged" => Ok("[MERGED]"),
        "closed" => Ok("[CLOSED]"),
        "all" => Ok("[OPEN, MERGED, CLOSED]"),
        other => Err(format!("未知的 PR 状态筛选：{other}")),
    }
}

fn list_query(states: &str, with_current: bool) -> String {
    let (branch_var, current) = if with_current {
        (
            ", $branch: String!",
            "current: pullRequests(headRefName: $branch, first: 5, states: [OPEN, MERGED, CLOSED], \
orderBy: {field: UPDATED_AT, direction: DESC}) { nodes { ...Pr headRepositoryOwner { login } } }",
        )
    } else {
        ("", "")
    };
    format!(
        "query($owner: String!, $repo: String!, $after: String{branch_var}) {{ \
viewer {{ login }} \
repository(owner: $owner, name: $repo) {{ nameWithOwner url defaultBranchRef {{ name }} {current} \
list: pullRequests(first: {PAGE_SIZE}, after: $after, states: {states}, \
orderBy: {{field: UPDATED_AT, direction: DESC}}) {{ totalCount pageInfo {{ hasNextPage endCursor }} nodes {{ ...Pr }} }} }} }} \
fragment Pr on PullRequest {{ {PR_FIELDS} }}"
    )
}

fn list_from_graphql(value: &Value, current_branch: &str) -> PullRequestList {
    let data = value.get("data").unwrap_or(&Value::Null);
    let viewer = str_at(data, "/viewer/login").to_string();
    let repo = data.get("repository").unwrap_or(&Value::Null);
    let items = nodes(repo, "/list/nodes")
        .filter_map(|node| pull_request_from_graphql(node, &viewer))
        .collect();
    // 只认本仓库或查看者自己 fork 的同名分支：别人 fork 里也可能有 `main`。
    let current = nodes(repo, "/current/nodes")
        .filter(|node| {
            node.get("isCrossRepository").and_then(Value::as_bool) != Some(true)
                || (!viewer.is_empty()
                    && str_at(node, "/headRepositoryOwner/login").eq_ignore_ascii_case(&viewer))
        })
        .find_map(|node| pull_request_from_graphql(node, &viewer));
    let end_cursor = repo
        .pointer("/list/pageInfo/endCursor")
        .and_then(Value::as_str)
        .map(str::to_string);
    PullRequestList {
        status: "ready".to_string(),
        hint: String::new(),
        repository: str_at(repo, "/nameWithOwner").to_string(),
        repository_url: str_at(repo, "/url").to_string(),
        default_branch: str_at(repo, "/defaultBranchRef/name").to_string(),
        current_branch: current_branch.to_string(),
        current,
        total_count: u64_at(repo, "/list/totalCount"),
        items,
        has_more: repo
            .pointer("/list/pageInfo/hasNextPage")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        end_cursor,
        viewer,
    }
}

fn current_branch_of(head: &str) -> &str {
    if head.is_empty() || head == "HEAD" || head == "(detached)" {
        ""
    } else {
        head
    }
}

fn pr_list_uncached(
    repo_root: &str,
    state: &str,
    branch: &str,
    after: Option<&str>,
) -> Result<PullRequestList, String> {
    let with_current = after.is_none() && !branch.is_empty();
    let query = list_query(states_literal(state)?, with_current);
    let query_arg = format!("query={query}");
    let mut args = vec![
        "api",
        "graphql",
        "-F",
        "owner={owner}",
        "-F",
        "repo={repo}",
        "-f",
        query_arg.as_str(),
    ];
    let branch_arg = format!("branch={branch}");
    if with_current {
        args.extend(["-f", branch_arg.as_str()]);
    }
    let after_arg = after.map(|cursor| format!("after={cursor}"));
    if let Some(after_arg) = after_arg.as_deref() {
        args.extend(["-f", after_arg]);
    }
    match gh_json(repo_root, &args) {
        Ok(value) => Ok(list_from_graphql(&value, branch)),
        Err(GhFailure::Missing) => Ok(PullRequestList::unavailable(
            "gh_missing",
            &failure_message(GhFailure::Missing),
        )),
        Err(GhFailure::Unauthenticated) => Ok(PullRequestList::unavailable(
            "gh_unauthenticated",
            &failure_message(GhFailure::Unauthenticated),
        )),
        Err(GhFailure::NoGithubRemote) => Ok(PullRequestList::unavailable(
            "no_github_remote",
            &failure_message(GhFailure::NoGithubRemote),
        )),
        Err(GhFailure::Other(message)) => Err(message),
    }
}

fn pr_list_sync(
    workdir: &str,
    state: &str,
    after: Option<String>,
) -> Result<PullRequestList, String> {
    let repo_state = git_status_cached(workdir)?;
    if repo_state.status != "ready" {
        return Ok(PullRequestList::unavailable("not_repo", ""));
    }
    let _ = states_literal(state)?;
    let branch = current_branch_of(&repo_state.head).to_string();
    let after = after
        .map(|cursor| cursor.trim().to_string())
        .filter(|c| !c.is_empty());
    let with_current = after.is_none() && !branch.is_empty();
    let scope = repo_pr_scope(&repo_state.repo_root);
    let cache_key = format!(
        "list\0{scope}\0{state}\0{}\0{}",
        after.as_deref().unwrap_or(""),
        if with_current { branch.as_str() } else { "" }
    );
    pr_cache().get_or_load_list(cache_key, vec![scope], || {
        pr_list_uncached(&repo_state.repo_root, state, &branch, after.as_deref())
    })
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn dock_pr_list(
    workdir: String,
    state: String,
    after: Option<String>,
) -> Result<PullRequestList, String> {
    crate::host::async_runtime::spawn_blocking(move || pr_list_sync(&workdir, &state, after))
        .await
        .map_err(|e| format!("dock_pr_list join: {e}"))?
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub(crate) async fn dock_pr_links(
    app: AppHandle,
    conversation_id: String,
    workdir: Option<String>,
) -> Result<Vec<LinkedPullRequest>, String> {
    let (_, links) = load_linked_pull_requests(&app, &conversation_id, workdir.as_deref()).await?;
    Ok(links)
}

// ---- 详情 ----

fn pr_detail_sync(
    workdir: &str,
    number: u64,
    reference: &str,
) -> Result<PullRequestDetail, String> {
    let state = git_status_cached(workdir)?;
    if state.status != "ready" {
        return Err(state
            .error
            .unwrap_or_else(|| "当前目录不是 Git 仓库。".to_string()));
    }
    let repo_scope = repo_pr_scope(&state.repo_root);
    let pr_scope = format!("{repo_scope}#pr:{number}");
    let cache_key = format!("detail\0{repo_scope}\0{number}\0{reference}");
    pr_cache().get_or_load_detail(cache_key, vec![repo_scope, pr_scope], || {
        let value = gh_json(
            &state.repo_root,
            &[
                "pr",
                "view",
                reference,
                "--json",
                "body,statusCheckRollup,latestReviews,files",
            ],
        )
        .map_err(failure_message)?;
        Ok(detail_from_view(number, &value))
    })
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn dock_pr_detail(
    app: AppHandle,
    workdir: String,
    number: u64,
    conversation_id: Option<String>,
) -> Result<PullRequestDetail, String> {
    configure_app_cache_dir(&app);
    let (workdir, reference) = if let Some(conversation_id) = conversation_id {
        let (cwd, links) =
            load_linked_pull_requests(&app, &conversation_id, Some(&workdir)).await?;
        let link = links
            .into_iter()
            .find(|link| link.number == number)
            .ok_or("The pull request is no longer linked to this conversation")?;
        (cwd.to_string_lossy().into_owned(), link.url)
    } else {
        (workdir, number.to_string())
    };
    crate::host::async_runtime::spawn_blocking(move || pr_detail_sync(&workdir, number, &reference))
        .await
        .map_err(|e| format!("dock_pr_detail join: {e}"))?
}

// ---- 检出 ----

fn gh_operation(repo_root: &str, args: &[&str]) -> Result<GitOutput, String> {
    let output = run_gh(repo_root, args).map_err(|e| failure_message(classify_gh_error(&e)))?;
    let stdout = trim_output(&output.stdout);
    let stderr = trim_output(&output.stderr);
    if output.status.success() {
        Ok(GitOutput { stdout, stderr })
    } else {
        Err(failure_message(classify_gh_error(if stderr.is_empty() {
            &stdout
        } else {
            &stderr
        })))
    }
}

fn pr_checkout_sync(workdir: &str, number: u64) -> Result<GitOperationResponse, String> {
    let state = ensure_ready_state(workdir)?;
    let number_arg = number.to_string();
    let result = gh_operation(&state.repo_root, &["pr", "checkout", number_arg.as_str()]);
    invalidate_repo_scope(&state.repo_root);
    invalidate_repo_caches(&state.repo_root, true);
    operation_response(workdir, result, "已检出 PR 分支。")
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn dock_pr_checkout(
    workdir: String,
    number: u64,
) -> Result<GitOperationResponse, String> {
    crate::host::async_runtime::spawn_blocking(move || pr_checkout_sync(&workdir, number))
        .await
        .map_err(|e| format!("dock_pr_checkout join: {e}"))?
}

// ---- 创建 ----

fn pr_create_sync(
    workdir: &str,
    title: String,
    body: String,
    base: String,
    draft: bool,
) -> Result<PullRequestCreated, String> {
    let state = ensure_ready_state(workdir)?;
    let branch = current_branch_of(&state.head).to_string();
    if branch.is_empty() {
        return Err("当前不在任何分支上，无法创建 PR。".to_string());
    }
    let title = title.trim();
    if title.is_empty() {
        return Err("PR 标题不能为空。".to_string());
    }
    let base = base.trim();
    if base.is_empty() || base == branch {
        return Err("请选择与当前分支不同的目标分支。".to_string());
    }
    // 远端还没有当前分支或有未推送的提交：先推送（首次推送会建立跟踪），再建 PR。
    if state.upstream.is_empty() || state.ahead > 0 {
        let pushed = git_push_sync(workdir)?;
        if !pushed.ok {
            return Err(pushed.message);
        }
    }
    let mut args = vec![
        "pr",
        "create",
        "--head",
        branch.as_str(),
        "--base",
        base,
        "--title",
        title,
        "--body",
        body.as_str(),
    ];
    if draft {
        args.push("--draft");
    }
    let output = gh_operation(&state.repo_root, &args)?;
    invalidate_repo_scope(&state.repo_root);
    // gh 成功时最后一行是 PR 链接。
    let url = output
        .stdout
        .lines()
        .rev()
        .map(str::trim)
        .find(|line| line.starts_with("https://"))
        .unwrap_or_default()
        .to_string();
    Ok(PullRequestCreated { url })
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn dock_pr_create(
    workdir: String,
    title: String,
    body: String,
    base: String,
    draft: bool,
) -> Result<PullRequestCreated, String> {
    crate::host::async_runtime::spawn_blocking(move || {
        pr_create_sync(&workdir, title, body, base, draft)
    })
    .await
    .map_err(|e| format!("dock_pr_create join: {e}"))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn node(overrides: Value) -> Value {
        let mut base = json!({
            "number": 70,
            "title": "feat: FreeRoute",
            "url": "https://github.com/o/r/pull/70",
            "state": "OPEN",
            "isDraft": false,
            "createdAt": "2026-10-23T07:19:10Z",
            "updatedAt": "2026-11-10T14:51:44Z",
            "additions": 1442,
            "deletions": 9,
            "changedFiles": 39,
            "headRefName": "feat/freeroute",
            "baseRefName": "main",
            "isCrossRepository": false,
            "reviewDecision": null,
            "mergeable": "MERGEABLE",
            "author": { "login": "octo", "avatarUrl": "https://avatars/x" },
            "labels": { "nodes": [{ "name": "bug", "color": "d73a4a" }] },
            "comments": { "totalCount": 2 },
            "reviewRequests": { "nodes": [{ "requestedReviewer": { "login": "Viewer" } }] },
            "commits": { "nodes": [{ "commit": { "statusCheckRollup": { "state": "FAILURE" } } }] }
        });
        if let (Some(target), Some(extra)) = (base.as_object_mut(), overrides.as_object()) {
            for (key, value) in extra {
                target.insert(key.clone(), value.clone());
            }
        }
        base
    }

    #[test]
    fn maps_graphql_pull_request() {
        let item = pull_request_from_graphql(&node(json!({})), "viewer").unwrap();
        assert_eq!(item.number, 70);
        assert_eq!(item.state, "open");
        assert_eq!(item.checks, "failure");
        assert_eq!(item.author, "octo");
        assert_eq!(
            item.labels,
            vec![PullRequestLabel {
                name: "bug".into(),
                color: "d73a4a".into()
            }]
        );
        assert_eq!(item.comments, 2);
        assert!(item.review_requested, "reviewer login match ignores case");
        assert!(!item.conflicting);
        assert_eq!(item.review_decision, "");
    }

    #[test]
    fn derives_state_checks_and_conflicts() {
        let draft = pull_request_from_graphql(
            &node(
                json!({ "isDraft": true, "mergeable": "CONFLICTING", "commits": { "nodes": [] } }),
            ),
            "",
        )
        .unwrap();
        assert_eq!(draft.state, "draft");
        assert_eq!(draft.checks, "none");
        assert!(draft.conflicting);
        assert!(!draft.review_requested, "no viewer means no review request");

        let merged = pull_request_from_graphql(
            &node(json!({ "state": "MERGED", "isDraft": true, "mergeable": "CONFLICTING", "reviewDecision": "APPROVED" })),
            "viewer",
        )
        .unwrap();
        assert_eq!(merged.state, "merged");
        assert!(!merged.conflicting, "merged PRs never show conflicts");
        assert_eq!(merged.review_decision, "approved");

        let pending = pull_request_from_graphql(
            &node(json!({ "commits": { "nodes": [{ "commit": { "statusCheckRollup": { "state": "EXPECTED" } } }] } })),
            "",
        )
        .unwrap();
        assert_eq!(pending.checks, "pending");
    }

    #[test]
    fn builds_list_with_current_branch_and_paging() {
        let value = json!({ "data": {
            "viewer": { "login": "viewer" },
            "repository": {
                "nameWithOwner": "o/r",
                "url": "https://github.com/o/r",
                "defaultBranchRef": { "name": "main" },
                "current": { "nodes": [
                    node(json!({ "number": 24, "isCrossRepository": true, "headRepositoryOwner": { "login": "stranger" } })),
                    node(json!({ "number": 9, "isCrossRepository": true, "headRepositoryOwner": { "login": "Viewer" } }))
                ] },
                "list": {
                    "totalCount": 31,
                    "pageInfo": { "hasNextPage": true, "endCursor": "Y3Vy" },
                    "nodes": [node(json!({})), { "title": "missing number" }]
                }
            }
        }});
        let list = list_from_graphql(&value, "feat/freeroute");
        assert_eq!(list.status, "ready");
        assert_eq!(list.viewer, "viewer");
        assert_eq!(list.repository, "o/r");
        assert_eq!(list.default_branch, "main");
        assert_eq!(list.current_branch, "feat/freeroute");
        assert_eq!(
            list.current.as_ref().map(|pr| pr.number),
            Some(9),
            "same-named branches in other forks are not the current branch"
        );
        assert_eq!(list.items.len(), 1, "nodes without a number are skipped");
        assert_eq!(list.total_count, 31);
        assert!(list.has_more);
        assert_eq!(list.end_cursor.as_deref(), Some("Y3Vy"));
    }

    #[test]
    fn query_only_asks_for_current_branch_on_first_page() {
        assert!(list_query("[OPEN]", true).contains("current: pullRequests(headRefName: $branch"));
        assert!(list_query("[OPEN]", true).contains("$branch: String!"));
        let later = list_query("[OPEN]", false);
        assert!(!later.contains("current:"));
        assert!(
            !later.contains("$branch"),
            "GraphQL rejects unused variables"
        );
        assert!(later.contains("states: [OPEN]"));
        assert!(
            states_literal("draft").is_err(),
            "draft is a client-side filter of open PRs"
        );
    }

    #[test]
    fn classifies_gh_failures() {
        assert!(matches!(
            classify_gh_error("gh 执行失败：program not found"),
            GhFailure::Missing
        ));
        assert!(matches!(
            classify_gh_error("To get started with GitHub CLI, please run:  gh auth login"),
            GhFailure::Unauthenticated
        ));
        assert!(matches!(
            classify_gh_error("none of the git remotes configured for this repository point to a known GitHub host"),
            GhFailure::NoGithubRemote
        ));
        assert!(matches!(classify_gh_error("HTTP 502"), GhFailure::Other(_)));
    }

    #[test]
    fn maps_detail_checks_failures_first() {
        let value = json!({
            "body": "## Why",
            "statusCheckRollup": [
                { "__typename": "CheckRun", "name": "quality", "workflowName": "CI", "status": "COMPLETED", "conclusion": "SUCCESS", "detailsUrl": "https://ci/1" },
                { "__typename": "CheckRun", "name": "windows", "workflowName": "CI", "status": "IN_PROGRESS", "conclusion": "", "detailsUrl": "https://ci/2" },
                { "__typename": "CheckRun", "name": "lint", "workflowName": "CI", "status": "COMPLETED", "conclusion": "TIMED_OUT", "detailsUrl": "https://ci/3" },
                { "__typename": "CheckRun", "name": "docs", "workflowName": "CI", "status": "COMPLETED", "conclusion": "SKIPPED", "detailsUrl": "" },
                { "__typename": "StatusContext", "context": "vercel", "state": "ERROR", "targetUrl": "https://v" }
            ],
            "latestReviews": [{ "author": { "login": "rev" }, "state": "CHANGES_REQUESTED" }],
            "files": [{ "path": "src/a.ts", "additions": 3, "deletions": 1 }]
        });
        let detail = detail_from_view(70, &value);
        let summary: Vec<(&str, &str)> = detail
            .checks
            .iter()
            .map(|check| (check.name.as_str(), check.status.as_str()))
            .collect();
        assert_eq!(
            summary,
            vec![
                ("lint", "failure"),
                ("vercel", "failure"),
                ("windows", "pending"),
                ("quality", "success"),
                ("docs", "skipped"),
            ]
        );
        assert_eq!(detail.checks[4].url, "");
        assert_eq!(
            detail.reviews,
            vec![PullRequestReview {
                author: "rev".into(),
                state: "changes_requested".into()
            }]
        );
        assert_eq!(detail.files[0].additions, 3);
        assert_eq!(detail.body, "## Why");
    }

    fn sample_list(title: &str) -> PullRequestList {
        PullRequestList {
            status: "ready".into(),
            hint: String::new(),
            viewer: "viewer".into(),
            repository: "org/repo".into(),
            repository_url: "https://github.com/org/repo".into(),
            default_branch: "main".into(),
            current_branch: "feat/demo".into(),
            current: None,
            total_count: 1,
            items: vec![PullRequestItem {
                number: 42,
                title: title.into(),
                url: "https://github.com/org/repo/pull/42".into(),
                state: "open".into(),
                created_at: "2026-10-01T00:00:00Z".into(),
                updated_at: "2026-10-02T00:00:00Z".into(),
                additions: 10,
                deletions: 2,
                changed_files: 1,
                head_ref: "feat/demo".into(),
                base_ref: "main".into(),
                cross_repository: false,
                author: "octo".into(),
                author_avatar: "https://avatars/x".into(),
                labels: Vec::new(),
                comments: 0,
                checks: "success".into(),
                review_decision: String::new(),
                conflicting: false,
                review_requested: false,
            }],
            end_cursor: None,
            has_more: false,
        }
    }

    fn sample_detail(body: &str) -> PullRequestDetail {
        PullRequestDetail {
            number: 42,
            body: body.into(),
            checks: Vec::new(),
            reviews: Vec::new(),
            files: vec![PullRequestFile {
                path: "src/lib.rs".into(),
                additions: 5,
                deletions: 1,
            }],
        }
    }

    #[test]
    fn pr_cache_coalesces_concurrent_loads_and_skips_non_ready_or_errors() {
        let cache = std::sync::Arc::new(PullRequestCache::new(None, Duration::from_millis(80)));
        let calls = std::sync::Arc::new(AtomicUsize::new(0));
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(4));

        let mut handles = Vec::new();
        for _ in 0..4 {
            let cache = std::sync::Arc::clone(&cache);
            let calls = std::sync::Arc::clone(&calls);
            let barrier = std::sync::Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                barrier.wait();
                cache
                    .get_or_load_list(
                        "list\0repo:demo\0open\0\0feat".into(),
                        vec!["repo:demo".into()],
                        || {
                            calls.fetch_add(1, Ordering::SeqCst);
                            std::thread::sleep(Duration::from_millis(25));
                            Ok(sample_list("first"))
                        },
                    )
                    .unwrap()
            }));
        }
        for handle in handles {
            assert_eq!(handle.join().unwrap().items[0].title, "first");
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // 非 ready 状态（如 gh_unauthenticated）与错误不缓存。
        let auth_calls = AtomicUsize::new(0);
        for _ in 0..2 {
            let res = cache
                .get_or_load_list(
                    "list\0repo:unauth\0open\0\0".into(),
                    vec!["repo:unauth".into()],
                    || {
                        auth_calls.fetch_add(1, Ordering::SeqCst);
                        Ok(PullRequestList::unavailable("gh_unauthenticated", "login"))
                    },
                )
                .unwrap();
            assert_eq!(res.status, "gh_unauthenticated");
        }
        assert_eq!(auth_calls.load(Ordering::SeqCst), 2);

        // TTL 到期后重新加载。
        std::thread::sleep(Duration::from_millis(95));
        let refreshed = cache
            .get_or_load_list(
                "list\0repo:demo\0open\0\0feat".into(),
                vec!["repo:demo".into()],
                || {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Ok(sample_list("second"))
                },
            )
            .unwrap();
        assert_eq!(refreshed.items[0].title, "second");
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn pr_cache_persists_to_disk_and_invalidates_across_restarts_by_scope_revision() {
        let dir = tempfile::tempdir().expect("tempdir");
        let cache_dir = dir.path().join("pull-requests");
        let list_key = "list\0repo:demo\0open\0\0feat".to_string();
        let detail_key = "detail\0repo:demo\042\042".to_string();

        // 实例 1 写入内存与磁盘。
        let cache1 = PullRequestCache::new(Some(cache_dir.clone()), Duration::from_secs(60));
        let list1 = cache1
            .get_or_load_list(list_key.clone(), vec!["repo:demo".into()], || {
                Ok(sample_list("persisted"))
            })
            .unwrap();
        let detail1 = cache1
            .get_or_load_detail(
                detail_key.clone(),
                vec!["repo:demo".into(), "repo:demo#pr:42".into()],
                || Ok(sample_detail("body-v1")),
            )
            .unwrap();
        assert_eq!(list1.items[0].title, "persisted");
        assert_eq!(detail1.body, "body-v1");

        // 核对落盘信封包含 schemaVersion 且不含任何凭据字段。
        let entry_path = entry_file_path(&cache_dir, &list_key);
        let raw_json: Value =
            serde_json::from_slice(&fs::read(&entry_path).expect("persisted file")).unwrap();
        assert_eq!(raw_json["schemaVersion"], PR_CACHE_SCHEMA_VERSION);
        assert!(raw_json.get("token").is_none());

        // 实例 2（模拟重启，冷内存）：直接从磁盘命中，零 loader 调用。
        let cache2 = PullRequestCache::new(Some(cache_dir.clone()), Duration::from_secs(60));
        let list2 = cache2
            .get_or_load_list(list_key.clone(), vec!["repo:demo".into()], || {
                panic!("must hit persisted disk cache")
            })
            .unwrap();
        let detail2 = cache2
            .get_or_load_detail(
                detail_key.clone(),
                vec!["repo:demo".into(), "repo:demo#pr:42".into()],
                || panic!("must hit persisted detail cache"),
            )
            .unwrap();
        assert_eq!(list2, list1);
        assert_eq!(detail2, detail1);

        // 发生 PR 写操作失效 repo:demo 作用域，写入 revisions-v1.json。
        cache2.invalidate_scope("repo:demo");
        assert!(cache_dir.join(PR_REVISIONS_FILENAME).is_file());

        // 实例 3（再次重启）：读到旧磁盘条目因 revision 不匹配自动作废并重拉。
        let cache3 = PullRequestCache::new(Some(cache_dir.clone()), Duration::from_secs(60));
        let refreshed_list = cache3
            .get_or_load_list(list_key, vec!["repo:demo".into()], || {
                Ok(sample_list("after-mutation"))
            })
            .unwrap();
        let refreshed_detail = cache3
            .get_or_load_detail(
                detail_key,
                vec!["repo:demo".into(), "repo:demo#pr:42".into()],
                || Ok(sample_detail("body-v2")),
            )
            .unwrap();
        assert_eq!(refreshed_list.items[0].title, "after-mutation");
        assert_eq!(refreshed_detail.body, "body-v2");
    }

    #[test]
    fn pr_cache_recovers_from_corrupt_entry_bad_schema_and_corrupt_revisions() {
        let dir = tempfile::tempdir().expect("tempdir");
        let cache_dir = dir.path().join("pull-requests");
        fs::create_dir_all(&cache_dir).unwrap();
        let detail_key = "detail\0repo:corrupt\07\07".to_string();
        let path = entry_file_path(&cache_dir, &detail_key);

        // 1. 损坏 JSON 文件自动丢弃并重算。
        fs::write(&path, b"{not valid json").unwrap();
        let cache = PullRequestCache::new(Some(cache_dir.clone()), Duration::from_secs(60));
        let loaded = cache
            .get_or_load_detail(detail_key.clone(), vec!["repo:corrupt".into()], || {
                Ok(sample_detail("recovered-json"))
            })
            .unwrap();
        assert_eq!(loaded.body, "recovered-json");

        // 2. 不兼容 schemaVersion 自动丢弃并重算。
        let bad_schema = serde_json::json!({
            "schemaVersion": 999,
            "createdAtMs": now_unix_ms(),
            "expiresAtMs": now_unix_ms() + 60_000,
            "scopeRevisions": [],
            "payload": sample_detail("old-schema")
        });
        fs::write(&path, serde_json::to_vec(&bad_schema).unwrap()).unwrap();
        let cache_schema = PullRequestCache::new(Some(cache_dir.clone()), Duration::from_secs(60));
        let loaded = cache_schema
            .get_or_load_detail(detail_key.clone(), vec!["repo:corrupt".into()], || {
                Ok(sample_detail("recovered-schema"))
            })
            .unwrap();
        assert_eq!(loaded.body, "recovered-schema");

        // 3. 损坏 revisions-v1.json 触发整库重置，避免信任陈旧条目。
        fs::write(cache_dir.join(PR_REVISIONS_FILENAME), b"corrupt-revisions").unwrap();
        let cache_rev = PullRequestCache::new(Some(cache_dir.clone()), Duration::from_secs(60));
        let loaded = cache_rev
            .get_or_load_detail(detail_key, vec!["repo:corrupt".into()], || {
                Ok(sample_detail("recovered-revisions"))
            })
            .unwrap();
        assert_eq!(loaded.body, "recovered-revisions");
    }

    #[test]
    fn pr_cache_prunes_expired_files_older_than_24h_and_bounds_count() {
        let dir = tempfile::tempdir().expect("tempdir");
        let cache_dir = dir.path().join("pull-requests");
        fs::create_dir_all(&cache_dir).unwrap();

        let old_path = entry_file_path(&cache_dir, "old-key");
        let fresh_path = entry_file_path(&cache_dir, "fresh-key");
        let unrelated_path = cache_dir.join("keep-me.txt");
        fs::write(&old_path, b"{}").unwrap();
        fs::write(&fresh_path, b"{}").unwrap();
        fs::write(&unrelated_path, b"keep").unwrap();

        let old_time = SystemTime::now() - Duration::from_secs(25 * 60 * 60);
        fs::File::options()
            .write(true)
            .open(&old_path)
            .unwrap()
            .set_modified(old_time)
            .unwrap();

        let deleted = prune_expired_entry_files(&cache_dir, PR_CACHE_DISK_MAX_AGE, 256);
        assert_eq!(deleted, 1);
        assert!(!old_path.exists());
        assert!(fresh_path.exists());
        assert!(unrelated_path.exists());

        // 超过 max_files 上限时按 mtime 裁剪最旧文件。
        for i in 0..4 {
            let p = entry_file_path(&cache_dir, &format!("extra-{i}"));
            fs::write(&p, b"{}").unwrap();
            let t = SystemTime::now() - Duration::from_secs((10 - i as u64) * 60);
            fs::File::options()
                .write(true)
                .open(&p)
                .unwrap()
                .set_modified(t)
                .unwrap();
        }
        let pruned_overflow = prune_expired_entry_files(&cache_dir, PR_CACHE_DISK_MAX_AGE, 3);
        assert_eq!(pruned_overflow, 2);
        let remaining_entries = fs::read_dir(&cache_dir)
            .unwrap()
            .flatten()
            .filter(|e| is_pr_entry_filename(&e.file_name().to_string_lossy()))
            .count();
        assert_eq!(remaining_entries, 3);
    }
}
