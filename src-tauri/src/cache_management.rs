//! Rebuildable disk cache inspection and safe one-click cleanup.
//!
//! Only targets derived, rebuildable cache directories and files:
//! - `external_cli`: `app_cache_dir()/external-cli/`
//! - `pull_requests`: `app_cache_dir()/pull-requests/`
//! - `workspace_board`: `app_cache_dir()/workspace-board/`
//! - `worktree_checkouts`: `app_cache_dir()/worktree-checkouts/`
//! - `shell_env`: `app_cache_dir()/shell-env-v1.json`
//! - `search_index`: `<chat_data_root>/caches/conversation-search-v1.sqlite3` (+ `-wal`/`-shm`/`-journal`)
//!
//! Invariant: never reads, counts, or deletes authoritative application data such as
//! `usage.sqlite3`, `*-quota-v1.json`, `conversations/`, `bots/`, `settings.json`,
//! or any credentials.

use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::chat::storage::ChatDataRoot;
use crate::host::{AppHandle, Manager, State};
use crate::state::AppState;

const EXTERNAL_CLI_DIR: &str = "external-cli";
const PULL_REQUESTS_DIR: &str = "pull-requests";
const WORKSPACE_BOARD_DIR: &str = "workspace-board";
const WORKTREE_CHECKOUTS_DIR: &str = "worktree-checkouts";
const SHELL_ENV_FILE: &str = "shell-env-v1.json";
const SEARCH_INDEX_DIR: &str = "caches";
const SEARCH_INDEX_FILE: &str = "conversation-search-v1.sqlite3";
const SQLITE_SIDECAR_SUFFIXES: [&str; 3] = ["-wal", "-shm", "-journal"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CacheCategoryId {
    ExternalCli,
    PullRequests,
    WorkspaceBoard,
    WorktreeCheckouts,
    ShellEnv,
    SearchIndex,
}

impl CacheCategoryId {
    pub const ALL: [Self; 6] = [
        Self::ExternalCli,
        Self::PullRequests,
        Self::WorkspaceBoard,
        Self::WorktreeCheckouts,
        Self::ShellEnv,
        Self::SearchIndex,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ExternalCli => "external_cli",
            Self::PullRequests => "pull_requests",
            Self::WorkspaceBoard => "workspace_board",
            Self::WorktreeCheckouts => "worktree_checkouts",
            Self::ShellEnv => "shell_env",
            Self::SearchIndex => "search_index",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "external_cli" => Some(Self::ExternalCli),
            "pull_requests" => Some(Self::PullRequests),
            "workspace_board" => Some(Self::WorkspaceBoard),
            "worktree_checkouts" => Some(Self::WorktreeCheckouts),
            "shell_env" => Some(Self::ShellEnv),
            "search_index" => Some(Self::SearchIndex),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CacheCategorySummary {
    pub id: String,
    pub bytes: u64,
    pub file_count: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CacheStorageSummary {
    pub total_bytes: u64,
    pub total_files: u64,
    pub categories: Vec<CacheCategorySummary>,
}

enum CategoryTarget {
    Directory(PathBuf),
    SingleFile(PathBuf),
    SqliteWithSidecars(PathBuf),
}

fn category_target(
    category: CacheCategoryId,
    cache_root: &Path,
    data_root: &Path,
) -> CategoryTarget {
    match category {
        CacheCategoryId::ExternalCli => {
            CategoryTarget::Directory(cache_root.join(EXTERNAL_CLI_DIR))
        }
        CacheCategoryId::PullRequests => {
            CategoryTarget::Directory(cache_root.join(PULL_REQUESTS_DIR))
        }
        CacheCategoryId::WorkspaceBoard => {
            CategoryTarget::Directory(cache_root.join(WORKSPACE_BOARD_DIR))
        }
        CacheCategoryId::WorktreeCheckouts => {
            CategoryTarget::Directory(cache_root.join(WORKTREE_CHECKOUTS_DIR))
        }
        CacheCategoryId::ShellEnv => CategoryTarget::SingleFile(cache_root.join(SHELL_ENV_FILE)),
        CacheCategoryId::SearchIndex => CategoryTarget::SqliteWithSidecars(
            data_root.join(SEARCH_INDEX_DIR).join(SEARCH_INDEX_FILE),
        ),
    }
}

fn sidecar_path(base: &Path, suffix: &str) -> PathBuf {
    let mut os = base.as_os_str().to_os_string();
    os.push(suffix);
    PathBuf::from(os)
}

fn measure_regular_file(path: &Path) -> (u64, u64) {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_file() => (meta.len(), 1),
        _ => (0, 0),
    }
}

fn measure_directory(root: &Path) -> (u64, u64) {
    let Ok(meta) = fs::symlink_metadata(root) else {
        return (0, 0);
    };
    if !meta.file_type().is_dir() {
        return (0, 0);
    }

    let mut total_bytes = 0u64;
    let mut total_files = 0u64;
    let mut stack = vec![root.to_path_buf()];

    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            // Never traverse or count symlinks so external targets are never touched.
            if file_type.is_symlink() {
                continue;
            }
            let path = entry.path();
            if file_type.is_dir() {
                stack.push(path);
            } else if file_type.is_file() {
                if let Ok(file_meta) = fs::symlink_metadata(&path) {
                    total_bytes = total_bytes.saturating_add(file_meta.len());
                    total_files = total_files.saturating_add(1);
                }
            }
        }
    }

    (total_bytes, total_files)
}

fn measure_target(target: &CategoryTarget) -> (u64, u64) {
    match target {
        CategoryTarget::Directory(dir) => measure_directory(dir),
        CategoryTarget::SingleFile(file) => measure_regular_file(file),
        CategoryTarget::SqliteWithSidecars(base) => {
            let (mut bytes, mut files) = measure_regular_file(base);
            for suffix in SQLITE_SIDECAR_SUFFIXES {
                let (sidecar_bytes, sidecar_files) =
                    measure_regular_file(&sidecar_path(base, suffix));
                bytes = bytes.saturating_add(sidecar_bytes);
                files = files.saturating_add(sidecar_files);
            }
            (bytes, files)
        }
    }
}

fn is_ignorable_remove_error(err: &io::Error) -> bool {
    if err.kind() == io::ErrorKind::NotFound {
        return true;
    }
    #[cfg(windows)]
    {
        // ERROR_SHARING_VIOLATION (32) / ERROR_LOCK_VIOLATION (33): active warm handle
        // (for example, an in-process WAL SQLite connection) keeps the file open on Windows.
        if matches!(err.raw_os_error(), Some(32 | 33)) {
            return true;
        }
    }
    false
}

fn remove_regular_file(path: &Path) -> Result<(), String> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(format!("inspect {}: {err}", path.display())),
    };
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return Ok(());
    }
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(err) if is_ignorable_remove_error(&err) => Ok(()),
        Err(err) => Err(format!("remove {}: {err}", path.display())),
    }
}

fn remove_directory_safe(root: &Path) -> Result<(), String> {
    let meta = match fs::symlink_metadata(root) {
        Ok(meta) => meta,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(format!("inspect {}: {err}", root.display())),
    };
    if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
        return Ok(());
    }

    let mut dirs_to_remove = vec![root.to_path_buf()];
    let mut scan_stack = vec![root.to_path_buf()];
    let mut first_error: Option<String> = None;

    while let Some(dir) = scan_stack.pop() {
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
            Err(err) => {
                if first_error.is_none() {
                    first_error = Some(format!("read {}: {err}", dir.display()));
                }
                continue;
            }
        };
        for entry in entries.flatten() {
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            let path = entry.path();
            if file_type.is_symlink() {
                continue;
            }
            if file_type.is_dir() {
                scan_stack.push(path.clone());
                dirs_to_remove.push(path);
            } else if file_type.is_file() {
                if let Err(err) = fs::remove_file(&path) {
                    if !is_ignorable_remove_error(&err) && first_error.is_none() {
                        first_error = Some(format!("remove {}: {err}", path.display()));
                    }
                }
            }
        }
    }

    for dir in dirs_to_remove.into_iter().rev() {
        match fs::remove_dir(&dir) {
            Ok(()) => {}
            Err(err)
                if err.kind() == io::ErrorKind::NotFound
                    || err.kind() == io::ErrorKind::DirectoryNotEmpty => {}
            Err(err) if is_ignorable_remove_error(&err) => {}
            Err(err) => {
                if first_error.is_none() {
                    first_error = Some(format!("remove dir {}: {err}", dir.display()));
                }
            }
        }
    }

    if let Some(err) = first_error {
        Err(err)
    } else {
        Ok(())
    }
}

fn clear_target(target: &CategoryTarget) -> Result<(), String> {
    match target {
        CategoryTarget::Directory(dir) => remove_directory_safe(dir),
        CategoryTarget::SingleFile(file) => remove_regular_file(file),
        CategoryTarget::SqliteWithSidecars(base) => {
            let mut first_error: Option<String> = None;
            if let Err(err) = remove_regular_file(base) {
                first_error = Some(err);
            }
            for suffix in SQLITE_SIDECAR_SUFFIXES {
                if let Err(err) = remove_regular_file(&sidecar_path(base, suffix)) {
                    if first_error.is_none() {
                        first_error = Some(err);
                    }
                }
            }
            if let Some(err) = first_error {
                Err(err)
            } else {
                Ok(())
            }
        }
    }
}

pub fn resolve_categories(raw: Option<&[String]>) -> Result<Vec<CacheCategoryId>, String> {
    let Some(list) = raw else {
        return Ok(CacheCategoryId::ALL.to_vec());
    };
    let mut seen = HashSet::with_capacity(list.len());
    let mut out = Vec::with_capacity(list.len());
    for item in list {
        let Some(cat) = CacheCategoryId::parse(item) else {
            return Err(format!("Unknown cache category: {item}"));
        };
        if seen.insert(cat) {
            out.push(cat);
        }
    }
    Ok(out)
}

pub fn inspect_cache_storage(cache_root: &Path, data_root: &Path) -> CacheStorageSummary {
    let mut total_bytes = 0u64;
    let mut total_files = 0u64;
    let mut categories = Vec::with_capacity(CacheCategoryId::ALL.len());

    for category in CacheCategoryId::ALL {
        let target = category_target(category, cache_root, data_root);
        let (bytes, file_count) = measure_target(&target);
        total_bytes = total_bytes.saturating_add(bytes);
        total_files = total_files.saturating_add(file_count);
        categories.push(CacheCategorySummary {
            id: category.as_str().to_string(),
            bytes,
            file_count,
        });
    }

    CacheStorageSummary {
        total_bytes,
        total_files,
        categories,
    }
}

pub fn clear_cache_storage(
    cache_root: &Path,
    data_root: &Path,
    categories: Option<&[CacheCategoryId]>,
) -> Result<CacheStorageSummary, String> {
    let selected: &[CacheCategoryId] = categories.unwrap_or(&CacheCategoryId::ALL);
    let mut first_error: Option<String> = None;

    for &category in selected {
        let target = category_target(category, cache_root, data_root);
        if let Err(err) = clear_target(&target) {
            if first_error.is_none() {
                first_error = Some(err);
            }
        }
    }

    if let Some(err) = first_error {
        return Err(err);
    }

    Ok(inspect_cache_storage(cache_root, data_root))
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub(crate) async fn get_cache_storage_summary(
    app: AppHandle,
    _state: State<'_, AppState>,
) -> Result<CacheStorageSummary, String> {
    let cache_root = app
        .path()
        .app_cache_dir()
        .map_err(|e| format!("app_cache_dir unavailable: {e}"))?;
    let data_root = app.chat_data_root()?;

    crate::host::async_runtime::spawn_blocking(move || {
        inspect_cache_storage(&cache_root, &data_root)
    })
    .await
    .map_err(|e| format!("cache inspection task failed: {e}"))
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub(crate) async fn clear_app_caches(
    app: AppHandle,
    state: State<'_, AppState>,
    categories: Option<Vec<String>>,
) -> Result<CacheStorageSummary, String> {
    let selected = resolve_categories(categories.as_deref())?;
    let clear_external_cli = selected.contains(&CacheCategoryId::ExternalCli);
    let cache_root = app
        .path()
        .app_cache_dir()
        .map_err(|e| format!("app_cache_dir unavailable: {e}"))?;
    let data_root = app.chat_data_root()?;

    let summary = crate::host::async_runtime::spawn_blocking(move || {
        clear_cache_storage(&cache_root, &data_root, Some(&selected))
    })
    .await
    .map_err(|e| format!("cache clear task failed: {e}"))??;

    if clear_external_cli {
        let discovery = state.external_discovery();
        discovery.clear_detected_agents_cache();
        discovery.clear_all_external_agent_models_cache();
    }

    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn write_bytes(path: &Path, content: &[u8]) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, content).unwrap();
    }

    fn category_of<'a>(summary: &'a CacheStorageSummary, id: &str) -> &'a CacheCategorySummary {
        summary
            .categories
            .iter()
            .find(|c| c.id == id)
            .unwrap_or_else(|| panic!("missing category {id}"))
    }

    #[test]
    fn inspect_and_clear_only_rebuildable_caches_and_preserve_authoritative_data() {
        let temp = tempdir().unwrap();
        let cache_root = temp.path().join("cache");
        let data_root = temp.path().join("data");

        // Rebuildable cache targets (all 6 categories)
        write_bytes(&cache_root.join("external-cli/availability.json"), b"12345");
        write_bytes(
            &cache_root.join("external-cli/nested/models.json"),
            b"67890",
        );
        write_bytes(&cache_root.join("pull-requests/pr-1.json"), b"abcdef");
        write_bytes(&cache_root.join("workspace-board/p1.v1.json"), b"ghij");
        write_bytes(
            &cache_root.join("worktree-checkouts/wt1/file.txt"),
            b"klmno",
        );
        write_bytes(&cache_root.join("shell-env-v1.json"), b"pqrs");
        write_bytes(
            &data_root.join("caches/conversation-search-v1.sqlite3"),
            b"sqlite-db",
        );
        write_bytes(
            &data_root.join("caches/conversation-search-v1.sqlite3-wal"),
            b"wal",
        );
        write_bytes(
            &data_root.join("caches/conversation-search-v1.sqlite3-shm"),
            b"shm!",
        );

        // Authoritative & sensitive data that MUST NEVER be counted or touched
        let usage_db = data_root.join("usage.sqlite3");
        let quota_file = data_root.join("usage/claude-quota-v1.json");
        let conv_file = data_root.join("conversations/conv_1.json");
        let bot_file = data_root.join("bots/assistant/SOUL.md");
        let settings_file = data_root.join("settings.json");
        let oauth_cred = data_root.join("provider-oauth/openai.json");
        let remote_auth = data_root.join("remote_web/auth.json");
        let other_cache_file = cache_root.join("unrelated-file.bin");

        write_bytes(&usage_db, b"authoritative-usage-ledger");
        write_bytes(&quota_file, b"{\"remaining\":100}");
        write_bytes(&conv_file, b"{\"id\":\"conv_1\"}");
        write_bytes(&bot_file, b"# Bot Soul");
        write_bytes(&settings_file, b"{\"settings\":{}}");
        write_bytes(&oauth_cred, b"{\"token\":\"secret\"}");
        write_bytes(&remote_auth, b"{\"master\":\"secret\"}");
        write_bytes(&other_cache_file, b"keep-me-out-of-scope");

        let before = inspect_cache_storage(&cache_root, &data_root);
        assert_eq!(category_of(&before, "external_cli").bytes, 10);
        assert_eq!(category_of(&before, "external_cli").file_count, 2);
        assert_eq!(category_of(&before, "pull_requests").bytes, 6);
        assert_eq!(category_of(&before, "pull_requests").file_count, 1);
        assert_eq!(category_of(&before, "workspace_board").bytes, 4);
        assert_eq!(category_of(&before, "workspace_board").file_count, 1);
        assert_eq!(category_of(&before, "worktree_checkouts").bytes, 5);
        assert_eq!(category_of(&before, "worktree_checkouts").file_count, 1);
        assert_eq!(category_of(&before, "shell_env").bytes, 4);
        assert_eq!(category_of(&before, "shell_env").file_count, 1);
        assert_eq!(category_of(&before, "search_index").bytes, 16);
        assert_eq!(category_of(&before, "search_index").file_count, 3);
        assert_eq!(before.total_bytes, 45);
        assert_eq!(before.total_files, 9);

        // Selective clear removes only requested categories
        let partial = clear_cache_storage(
            &cache_root,
            &data_root,
            Some(&[CacheCategoryId::PullRequests, CacheCategoryId::ShellEnv]),
        )
        .unwrap();
        assert_eq!(category_of(&partial, "pull_requests").bytes, 0);
        assert_eq!(category_of(&partial, "shell_env").bytes, 0);
        assert_eq!(category_of(&partial, "external_cli").bytes, 10);
        assert_eq!(category_of(&partial, "search_index").bytes, 16);
        assert_eq!(partial.total_bytes, 35);

        // Full clear removes all remaining rebuildable caches
        let after = clear_cache_storage(&cache_root, &data_root, None).unwrap();
        assert_eq!(after.total_bytes, 0);
        assert_eq!(after.total_files, 0);
        assert!(after
            .categories
            .iter()
            .all(|c| c.bytes == 0 && c.file_count == 0));

        // Authoritative & sensitive files remain completely intact
        assert_eq!(fs::read(&usage_db).unwrap(), b"authoritative-usage-ledger");
        assert_eq!(fs::read(&quota_file).unwrap(), b"{\"remaining\":100}");
        assert_eq!(fs::read(&conv_file).unwrap(), b"{\"id\":\"conv_1\"}");
        assert_eq!(fs::read(&bot_file).unwrap(), b"# Bot Soul");
        assert_eq!(fs::read(&settings_file).unwrap(), b"{\"settings\":{}}");
        assert_eq!(fs::read(&oauth_cred).unwrap(), b"{\"token\":\"secret\"}");
        assert_eq!(fs::read(&remote_auth).unwrap(), b"{\"master\":\"secret\"}");
        assert_eq!(
            fs::read(&other_cache_file).unwrap(),
            b"keep-me-out-of-scope"
        );
    }

    #[test]
    fn clear_ignores_missing_targets_and_rejects_unknown_categories() {
        let temp = tempdir().unwrap();
        let cache_root = temp.path().join("missing-cache");
        let data_root = temp.path().join("missing-data");

        let summary = clear_cache_storage(&cache_root, &data_root, None).unwrap();
        assert_eq!(summary.total_bytes, 0);
        assert_eq!(summary.total_files, 0);
        assert_eq!(summary.categories.len(), CacheCategoryId::ALL.len());

        let err = resolve_categories(Some(&["usage_sqlite".to_string()])).unwrap_err();
        assert!(err.contains("Unknown cache category"));
    }

    #[test]
    fn resolve_categories_deduplicates_and_handles_empty_selection() {
        let selected = resolve_categories(Some(&[
            "external_cli".to_string(),
            "search_index".to_string(),
            "external_cli".to_string(),
        ]))
        .unwrap();
        assert_eq!(
            selected,
            vec![CacheCategoryId::ExternalCli, CacheCategoryId::SearchIndex]
        );

        let empty = resolve_categories(Some(&[])).unwrap();
        assert!(empty.is_empty());
    }
}
