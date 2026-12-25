//! Derived, rebuildable SQLite FTS5 trigram index for conversation body search.
//!
//! Stored at `<chat_data_root>/caches/conversation-search-v1.sqlite3`, outside
//! `conversations/` so conversation file scanners, GC, and chat backup archives
//! never treat it as authoritative conversation data.
//!
//! Invariants:
//! - Only stores lowercased `title` and message `content`/`reasoning` text plus
//!   `(conversation_id, revision)` — never credentials, secrets, or raw tool blobs.
//! - Uses `tokenize='trigram'` for both ASCII and CJK substring recall on tokens
//!   of length >= 3 Unicode scalar values.
//! - Tokens shorter than 3 chars (or any SQLite/FTS5 error) fall back cleanly to
//!   the authoritative body scan so search recall never regresses.
//! - Schema version mismatch or SQLite corruption auto-discards the cache DB and
//!   rebuilds transparently.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use kivio_host_core::sqlite::{open_owned_rw, OwnedSqliteOptions, DEFAULT_WAL_CACHE_SIZE_KIB};
use rusqlite::{params, Connection, ErrorCode, TransactionBehavior};

use crate::types::{Conversation, ConversationListItem};

use super::conversations::read_conversation_file;
use super::{conversation_file_path, ChatDataRoot};

const SEARCH_INDEX_SCHEMA_VERSION: i64 = 1;
const SEARCH_INDEX_DIR_NAME: &str = "caches";
const SEARCH_INDEX_FILE_NAME: &str = "conversation-search-v1.sqlite3";

/// Cap individual FTS5 trigram phrase tokens to bound query planning on very long
/// pasted inputs while preserving a strict superset of full-token matches.
const MAX_FTS_TOKEN_CHARS: usize = 128;

const INIT_SCHEMA_SQL: &str = "
CREATE TABLE IF NOT EXISTS conversation_docs (
    doc_id INTEGER PRIMARY KEY AUTOINCREMENT,
    conversation_id TEXT NOT NULL UNIQUE,
    revision INTEGER NOT NULL,
    title TEXT NOT NULL,
    body_text TEXT NOT NULL
);
CREATE VIRTUAL TABLE IF NOT EXISTS conversation_docs_fts USING fts5(
    title,
    body_text,
    content='conversation_docs',
    content_rowid='doc_id',
    tokenize='trigram'
);
CREATE TRIGGER IF NOT EXISTS conversation_docs_ai AFTER INSERT ON conversation_docs BEGIN
    INSERT INTO conversation_docs_fts(rowid, title, body_text)
    VALUES (new.doc_id, new.title, new.body_text);
END;
CREATE TRIGGER IF NOT EXISTS conversation_docs_ad AFTER DELETE ON conversation_docs BEGIN
    INSERT INTO conversation_docs_fts(conversation_docs_fts, rowid, title, body_text)
    VALUES ('delete', old.doc_id, old.title, old.body_text);
END;
CREATE TRIGGER IF NOT EXISTS conversation_docs_au AFTER UPDATE ON conversation_docs BEGIN
    INSERT INTO conversation_docs_fts(conversation_docs_fts, rowid, title, body_text)
    VALUES ('delete', old.doc_id, old.title, old.body_text);
    INSERT INTO conversation_docs_fts(rowid, title, body_text)
    VALUES (new.doc_id, new.title, new.body_text);
END;
PRAGMA user_version = 1;
";

const UPSERT_DOC_SQL: &str = "
INSERT INTO conversation_docs (conversation_id, revision, title, body_text)
VALUES (?1, ?2, ?3, ?4)
ON CONFLICT(conversation_id) DO UPDATE SET
    revision = excluded.revision,
    title = excluded.title,
    body_text = excluded.body_text
WHERE excluded.revision != conversation_docs.revision
   OR excluded.title != conversation_docs.title
   OR excluded.body_text != conversation_docs.body_text
";

const DELETE_DOC_SQL: &str = "DELETE FROM conversation_docs WHERE conversation_id = ?1";
const SELECT_REVISIONS_SQL: &str = "SELECT conversation_id, revision FROM conversation_docs";
const SEARCH_BODY_FTS_SQL: &str = "
SELECT d.conversation_id
FROM conversation_docs_fts f
JOIN conversation_docs d ON d.doc_id = f.rowid
WHERE conversation_docs_fts MATCH ?1
";

/// Path of the derived, rebuildable FTS5 conversation search cache DB.
pub(super) fn search_index_path(app: &dyn ChatDataRoot) -> Result<PathBuf, String> {
    Ok(app
        .chat_data_root()?
        .join(SEARCH_INDEX_DIR_NAME)
        .join(SEARCH_INDEX_FILE_NAME))
}

fn sidecar_path(base: &Path, suffix: &str) -> PathBuf {
    let mut os = base.as_os_str().to_os_string();
    os.push(suffix);
    PathBuf::from(os)
}

fn remove_sqlite_files(path: &Path) {
    let _ = fs::remove_file(path);
    for suffix in ["-wal", "-shm", "-journal"] {
        let _ = fs::remove_file(sidecar_path(path, suffix));
    }
}

#[cfg(unix)]
fn tighten_cache_dir_permissions(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    if let Some(parent) = path.parent() {
        if fs::create_dir_all(parent).is_ok() {
            let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
        }
    }
}

#[cfg(not(unix))]
fn tighten_cache_dir_permissions(_path: &Path) {}

fn is_corruption_or_schema_error(err: &rusqlite::Error) -> bool {
    if matches!(
        err.sqlite_error_code(),
        Some(
            ErrorCode::DatabaseCorrupt
                | ErrorCode::NotADatabase
                | ErrorCode::SchemaChanged
                | ErrorCode::Unknown
        )
    ) {
        return true;
    }
    let msg = err.to_string().to_ascii_lowercase();
    msg.contains("malformed")
        || msg.contains("corrupt")
        || msg.contains("not a database")
        || msg.contains("no such table")
        || msg.contains("no such module: fts5")
        || msg.contains("vtable constructor failed")
}

fn open_verified_connection(path: &Path) -> Result<Connection, String> {
    tighten_cache_dir_permissions(path);
    let mut conn = open_owned_rw(
        path,
        OwnedSqliteOptions::wal().cache_size_kib(DEFAULT_WAL_CACHE_SIZE_KIB),
    )
    .map_err(|e| format!("open search index: {e}"))?;

    let version: i64 = conn
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .map_err(|e| format!("read search index user_version: {e}"))?;

    if version == 0 {
        // Fresh DB (or an interrupted initialization). Ensure no half-initialized
        // objects survive before creating the v1 schema.
        let existing_objects: i64 = conn
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE name IN ('conversation_docs', 'conversation_docs_fts')",
                [],
                |row| row.get(0),
            )
            .map_err(|e| format!("inspect search index schema: {e}"))?;
        if existing_objects != 0 {
            return Err("search index has unversioned partial schema".into());
        }
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| format!("begin search index init: {e}"))?;
        let current: i64 = tx
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .map_err(|e| format!("re-read search index user_version: {e}"))?;
        if current == 0 {
            tx.execute_batch(INIT_SCHEMA_SQL)
                .map_err(|e| format!("init search index schema: {e}"))?;
        } else if current != SEARCH_INDEX_SCHEMA_VERSION {
            return Err(format!("search index schema version mismatch: {current}"));
        }
        tx.commit()
            .map_err(|e| format!("commit search index init: {e}"))?;
    } else if version != SEARCH_INDEX_SCHEMA_VERSION {
        return Err(format!(
            "search index schema version mismatch: expected {SEARCH_INDEX_SCHEMA_VERSION}, got {version}"
        ));
    }

    verify_schema_ready(&conn)?;
    Ok(conn)
}

fn verify_schema_ready(conn: &Connection) -> Result<(), String> {
    let tables: i64 = conn
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name IN ('conversation_docs', 'conversation_docs_fts')",
            [],
            |row| row.get(0),
        )
        .map_err(|e| format!("verify search index tables: {e}"))?;
    if tables != 2 {
        return Err("search index tables missing".into());
    }
    // Lightweight probe: catches corrupted B-tree roots and damaged FTS5 shadow tables.
    conn.prepare_cached("SELECT doc_id FROM conversation_docs LIMIT 1")
        .and_then(|mut stmt| stmt.query([]).and_then(|mut rows| rows.next().map(|_| ())))
        .map_err(|e| format!("probe conversation_docs: {e}"))?;
    conn.prepare_cached("SELECT rowid FROM conversation_docs_fts LIMIT 1")
        .and_then(|mut stmt| stmt.query([]).and_then(|mut rows| rows.next().map(|_| ())))
        .map_err(|e| format!("probe conversation_docs_fts: {e}"))?;
    Ok(())
}

fn open_or_rebuild_connection(path: &Path) -> Result<Connection, String> {
    match open_verified_connection(path) {
        Ok(conn) => Ok(conn),
        Err(first_err) => {
            remove_sqlite_files(path);
            open_verified_connection(path).map_err(|rebuild_err| {
                format!("search index unavailable ({first_err}); rebuild failed: {rebuild_err}")
            })
        }
    }
}

#[cfg(not(any(test, feature = "test-support")))]
struct CachedSearchConn {
    path: PathBuf,
    conn: Connection,
}

#[cfg(not(any(test, feature = "test-support")))]
fn search_conn_slot() -> &'static Mutex<Option<CachedSearchConn>> {
    static SLOT: OnceLock<Mutex<Option<CachedSearchConn>>> = OnceLock::new();
    SLOT.get_or_init(|| Mutex::new(None))
}

#[cfg(any(test, feature = "test-support"))]
fn search_test_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

/// Runs `op` against the search index connection for `app`.
///
/// In production builds, reuses a process-local warm WAL connection so both the
/// 8 MiB SQLite page cache and `prepare_cached` statement cache stay hot across
/// keystrokes and saves. In test builds, closes the handle before returning so
/// Windows temporary directory cleanup never hits sharing violations.
///
/// On SQLite corruption or schema errors during `op`, drops the handle, deletes
/// the cache DB + sidecars, rebuilds cleanly, and retries `op` once.
fn with_search_index<T>(
    app: &dyn ChatDataRoot,
    mut op: impl FnMut(&mut Connection) -> rusqlite::Result<T>,
) -> Result<T, String> {
    let path = search_index_path(app)?;

    #[cfg(not(any(test, feature = "test-support")))]
    {
        let mut slot = search_conn_slot()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let needs_reopen = match slot.as_ref() {
            Some(cached) => cached.path != path || !path.exists(),
            None => true,
        };
        if needs_reopen {
            *slot = None;
            let conn = open_or_rebuild_connection(&path)?;
            *slot = Some(CachedSearchConn {
                path: path.clone(),
                conn,
            });
        }
        let result = {
            let cached = slot.as_mut().expect("search index connection initialized");
            op(&mut cached.conn)
        };
        match result {
            Ok(value) => Ok(value),
            Err(err) if is_corruption_or_schema_error(&err) => {
                *slot = None;
                remove_sqlite_files(&path);
                let mut conn = open_verified_connection(&path).map_err(|rebuild_err| {
                    format!("rebuild search index after {err}: {rebuild_err}")
                })?;
                let retry = op(&mut conn)
                    .map_err(|retry_err| format!("search index retry: {retry_err}"))?;
                *slot = Some(CachedSearchConn { path, conn });
                Ok(retry)
            }
            Err(err) => Err(format!("search index query: {err}")),
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    {
        let _guard = search_test_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut conn = open_or_rebuild_connection(&path)?;
        match op(&mut conn) {
            Ok(value) => Ok(value),
            Err(err) if is_corruption_or_schema_error(&err) => {
                drop(conn);
                remove_sqlite_files(&path);
                let mut rebuilt = open_verified_connection(&path).map_err(|rebuild_err| {
                    format!("rebuild search index after {err}: {rebuild_err}")
                })?;
                op(&mut rebuilt).map_err(|retry_err| format!("search index retry: {retry_err}"))
            }
            Err(err) => Err(format!("search index query: {err}")),
        }
    }
}

fn revision_to_i64(revision: u64) -> i64 {
    i64::try_from(revision).unwrap_or(i64::MAX)
}

fn expected_item_revision(item: &ConversationListItem) -> i64 {
    revision_to_i64(item.revision.unwrap_or(0))
}

fn extract_document(conv: &Conversation) -> (i64, String, String) {
    let title = if crate::host::host().is_placeholder_title(&conv.title) {
        String::new()
    } else {
        conv.title.to_lowercase()
    };
    let mut body = String::new();
    for message in &conv.messages {
        if !message.content.is_empty() {
            if !body.is_empty() {
                body.push('\n');
            }
            body.push_str(&message.content.to_lowercase());
        }
        if let Some(reasoning) = message.reasoning.as_deref() {
            if !reasoning.is_empty() {
                if !body.is_empty() {
                    body.push('\n');
                }
                body.push_str(&reasoning.to_lowercase());
            }
        }
    }
    (revision_to_i64(conv.revision), title, body)
}

fn upsert_conversation_row(conn: &Connection, conv: &Conversation) -> rusqlite::Result<()> {
    let (revision, title, body_text) = extract_document(conv);
    let mut stmt = conn.prepare_cached(UPSERT_DOC_SQL)?;
    stmt.execute(params![conv.id, revision, title, body_text])?;
    Ok(())
}

fn delete_conversation_row(conn: &Connection, id: &str) -> rusqlite::Result<()> {
    let mut stmt = conn.prepare_cached(DELETE_DOC_SQL)?;
    stmt.execute([id])?;
    Ok(())
}

/// Best-effort incremental FTS5 sync called after persisting a conversation
/// (covers create, message update, rename, archive, and metadata saves).
pub(super) fn sync_saved_conversation(app: &dyn ChatDataRoot, conv: &Conversation) {
    if let Err(err) = with_search_index(app, |conn| upsert_conversation_row(conn, conv)) {
        eprintln!("search index upsert skipped for {}: {err}", conv.id);
    }
}

/// Best-effort incremental FTS5 sync called after deleting a conversation.
pub(super) fn sync_deleted_conversation(app: &dyn ChatDataRoot, id: &str) {
    let Ok(path) = search_index_path(app) else {
        return;
    };
    if !path.exists() {
        return;
    }
    if let Err(err) = with_search_index(app, |conn| delete_conversation_row(conn, id)) {
        eprintln!("search index delete skipped for {id}: {err}");
    }
}

/// Returns the deduplicated tokens eligible for trigram FTS5 filtering
/// (`>= 3` Unicode scalar values, no NUL bytes).
pub(super) fn fts_filter_tokens<'a>(tokens: &[&'a str]) -> Vec<&'a str> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for &tok in tokens {
        if !tok.contains('\0') && tok.chars().count() >= 3 && seen.insert(tok) {
            out.push(tok);
        }
    }
    out
}

fn fts_body_phrase_query(token_lower: &str) -> String {
    let bounded: String = token_lower.chars().take(MAX_FTS_TOKEN_CHARS).collect();
    let escaped = bounded.replace('"', "\"\"");
    format!("body_text : \"{escaped}\"")
}

fn query_body_token(conn: &Connection, token_lower: &str) -> rusqlite::Result<HashSet<String>> {
    let expr = fts_body_phrase_query(token_lower);
    let mut stmt = conn.prepare_cached(SEARCH_BODY_FTS_SQL)?;
    let rows = stmt.query_map([expr], |row| row.get::<_, String>(0))?;
    let mut hits = HashSet::new();
    for row in rows {
        hits.insert(row?);
    }
    Ok(hits)
}

fn load_indexed_revisions(conn: &Connection) -> rusqlite::Result<HashMap<String, i64>> {
    let mut stmt = conn.prepare_cached(SELECT_REVISIONS_SQL)?;
    let rows = stmt.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
    })?;
    let mut map = HashMap::new();
    for row in rows {
        let (id, rev) = row?;
        map.insert(id, rev);
    }
    Ok(map)
}

/// Reconciled FTS5 body candidate filter for a single search invocation.
///
/// Only holds candidate sets for tokens with `>= 3` Unicode scalar values.
/// Any token shorter than 3 chars is absent from `token_hits`, so
/// [`Self::might_match_body`] conservatively returns `true` for that token and
/// lets the authoritative body scan verify it with zero recall regression.
pub(super) struct FtsBodyFilter {
    token_hits: HashMap<String, HashSet<String>>,
}

impl FtsBodyFilter {
    /// Reconciles missing or revision-mismatched `candidate_items` (and prunes
    /// rows removed from `live_ids`), then queries FTS5 for each `>= 3`-char token.
    ///
    /// Returns `None` when:
    /// - no token has length >= 3 chars (short-query fallback),
    /// - `candidate_items` is empty,
    /// - `cancelled()` fires, or
    /// - SQLite / FTS5 is unavailable even after auto-rebuild.
    pub(super) fn prepare(
        app: &dyn ChatDataRoot,
        live_ids: &HashSet<String>,
        candidate_items: &[&ConversationListItem],
        tokens: &[&str],
        cancelled: &dyn Fn() -> bool,
    ) -> Option<Self> {
        let eligible_tokens = fts_filter_tokens(tokens);
        if eligible_tokens.is_empty() || candidate_items.is_empty() || cancelled() {
            return None;
        }

        let result = with_search_index(app, |conn| {
            let indexed = load_indexed_revisions(conn)?;

            let mut to_delete: Vec<String> = indexed
                .keys()
                .filter(|id| !live_ids.contains(*id))
                .cloned()
                .collect();

            let mut loaded_docs: Vec<Conversation> = Vec::new();
            for item in candidate_items {
                if cancelled() {
                    return Ok(None);
                }
                let expected = expected_item_revision(item);
                let up_to_date = indexed
                    .get(&item.id)
                    .is_some_and(|&cached_rev| cached_rev == expected);
                if up_to_date {
                    continue;
                }
                let loaded = conversation_file_path(app, &item.id)
                    .ok()
                    .and_then(|path| read_conversation_file(&path, &item.id).ok());
                match loaded {
                    Some(conv) => loaded_docs.push(conv),
                    None => {
                        if indexed.contains_key(&item.id) {
                            to_delete.push(item.id.clone());
                        }
                    }
                }
            }

            if !to_delete.is_empty() || !loaded_docs.is_empty() {
                if cancelled() {
                    return Ok(None);
                }
                let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
                for id in &to_delete {
                    delete_conversation_row(&tx, id)?;
                }
                for conv in &loaded_docs {
                    upsert_conversation_row(&tx, conv)?;
                }
                tx.commit()?;
            }

            let mut token_hits = HashMap::with_capacity(eligible_tokens.len());
            for &tok in &eligible_tokens {
                if cancelled() {
                    return Ok(None);
                }
                let hits = query_body_token(conn, tok)?;
                token_hits.insert(tok.to_string(), hits);
            }
            Ok(Some(Self { token_hits }))
        });

        match result {
            Ok(filter) => filter,
            Err(err) => {
                eprintln!("search index unavailable, falling back to body scan: {err}");
                None
            }
        }
    }

    /// Returns `false` only when FTS5 proves the conversation's indexed body
    /// lacks at least one required `>= 3`-char token.
    pub(super) fn might_match_body(
        &self,
        conversation_id: &str,
        required_body_tokens: &[&str],
    ) -> bool {
        for tok in required_body_tokens {
            if let Some(hits) = self.token_hits.get(*tok) {
                if !hits.contains(conversation_id) {
                    return false;
                }
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::{
        conversation_file_ids_in_dir, conversations_dir, delete_conversation, save_index,
        search_conversations, write_conversation_file, ConversationIndex, ConversationSearchScope,
    };

    fn make_conv(
        id: &str,
        revision: u64,
        title: &str,
        content: &str,
        reasoning: Option<&str>,
    ) -> Conversation {
        let mut msg = serde_json::json!({
            "id": format!("msg_{id}"),
            "role": "assistant",
            "content": content,
            "timestamp": 100
        });
        if let Some(r) = reasoning {
            msg["reasoning"] = serde_json::json!(r);
        }
        // Include a trailing message so `ConversationListItem.preview` does not
        // contain `content` and searches genuinely exercise the FTS5 body path.
        let trailing = serde_json::json!({
            "id": format!("msg_{id}_tail"),
            "role": "user",
            "content": "closing acknowledgement",
            "timestamp": 101
        });
        serde_json::from_value(serde_json::json!({
            "id": id,
            "revision": revision,
            "title": title,
            "provider_id": "provider",
            "model": "model",
            "created_at": 100,
            "updated_at": 100 + revision as i64,
            "messages": [msg, trailing]
        }))
        .unwrap()
    }

    fn persist_with_index(root: &Path, convs: &[Conversation]) {
        let mut rows = Vec::new();
        for conv in convs {
            let persisted = write_conversation_file(&root, conv.clone()).unwrap();
            rows.push(ConversationListItem::from(&persisted));
        }
        save_index(
            &root,
            &ConversationIndex {
                conversations: rows,
            },
        )
        .unwrap();
    }

    fn assert_fts_integrity(root: &Path) {
        let path = search_index_path(&root).unwrap();
        let conn = open_verified_connection(&path).unwrap();
        conn.execute(
            "INSERT INTO conversation_docs_fts(conversation_docs_fts) VALUES('integrity-check')",
            [],
        )
        .expect("FTS5 integrity check must pass");
    }

    #[test]
    fn search_index_is_ignored_by_conversation_file_scanner() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let conv = make_conv("conv_scan", 1, "Scan Test", "searchable payload", None);
        persist_with_index(&root, &[conv]);

        let cache_path = search_index_path(&root).unwrap();
        assert!(cache_path.exists(), "search index cache should exist");
        let conv_dir = conversations_dir(&root).unwrap();
        assert!(
            !cache_path.starts_with(&conv_dir),
            "search index must live outside conversations/ so backups and scanners ignore it"
        );
        let ids = conversation_file_ids_in_dir(&conv_dir).unwrap();
        assert_eq!(ids, vec!["conv_scan"]);
    }

    #[test]
    fn fts_supports_ascii_cjk_case_folding_punctuation_and_short_query_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let c1 = make_conv(
            "conv_cjk",
            1,
            "普通标题",
            "这里讨论知识库检索与本地向量索引",
            Some("需要检查 WASM 加载和 ПРИВЕТ 文本"),
        );
        let c2 = make_conv(
            "conv_short",
            1,
            "另一个标题",
            "AI 配置在 C:\\Users\\alice 且提到 foo-bar:baz",
            None,
        );
        let c3 = make_conv(
            "conv_other",
            1,
            "无关会话",
            "completely unrelated body",
            None,
        );
        persist_with_index(&root, &[c1, c2, c3]);

        // 3+ char CJK substring via FTS5 trigram
        let hits =
            search_conversations(&root, "知识库", 10, &ConversationSearchScope::All, || false)
                .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].item.id, "conv_cjk");
        assert_eq!(hits[0].match_field, "content");

        // Mixed ASCII + <3 char CJK across reasoning
        let hits = search_conversations(
            &root,
            "wasm 加载",
            10,
            &ConversationSearchScope::All,
            || false,
        )
        .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].item.id, "conv_cjk");
        assert_eq!(hits[0].match_field, "reasoning");

        // Non-ASCII Unicode case folding (Cyrillic)
        let hits =
            search_conversations(&root, "привет", 10, &ConversationSearchScope::All, || false)
                .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].item.id, "conv_cjk");

        // FTS5 punctuation / operators safely quoted
        let hits = search_conversations(
            &root,
            "foo-bar:baz",
            10,
            &ConversationSearchScope::All,
            || false,
        )
        .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].item.id, "conv_short");

        let hits = search_conversations(
            &root,
            r"c:\users\alice",
            10,
            &ConversationSearchScope::All,
            || false,
        )
        .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].item.id, "conv_short");

        // Short (<3 char) ASCII and CJK queries fall back cleanly with zero recall loss
        let hits =
            search_conversations(&root, "ai", 10, &ConversationSearchScope::All, || false).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].item.id, "conv_short");

        let hits =
            search_conversations(&root, "配置", 10, &ConversationSearchScope::All, || false)
                .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].item.id, "conv_short");

        assert_fts_integrity(&root);
    }

    #[test]
    fn incremental_update_rename_and_delete_keep_fts_index_in_sync() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let mut conv = make_conv("conv_sync", 1, "Initial Title", "alpha_token_v1", None);
        persist_with_index(&root, &[conv.clone()]);

        // Verify initial row exists in FTS5
        let hits = search_conversations(
            &root,
            "alpha_token_v1",
            10,
            &ConversationSearchScope::All,
            || false,
        )
        .unwrap();
        assert_eq!(hits.len(), 1);

        // Update body + title (revision 2) via write_conversation_file
        conv.revision = 2;
        conv.title = "Renamed Title".into();
        conv.messages[0].content = "beta_token_v2".into();
        persist_with_index(&root, &[conv.clone()]);

        assert!(
            search_conversations(
                &root,
                "alpha_token_v1",
                10,
                &ConversationSearchScope::All,
                || false
            )
            .unwrap()
            .is_empty(),
            "old body text must be removed on incremental update"
        );
        let hits = search_conversations(
            &root,
            "beta_token_v2",
            10,
            &ConversationSearchScope::All,
            || false,
        )
        .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].item.id, "conv_sync");

        // Verify FTS5 directly has the updated title & no stale token
        {
            let conn = open_verified_connection(&search_index_path(&root).unwrap()).unwrap();
            let (rev, title): (i64, String) = conn
                .query_row(
                    "SELECT revision, title FROM conversation_docs WHERE conversation_id = ?1",
                    ["conv_sync"],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap();
            assert_eq!(rev, 2);
            assert_eq!(title, "renamed title");
        }
        assert_fts_integrity(&root);

        // Delete conversation and verify FTS5 row is removed immediately
        delete_conversation(&root, "conv_sync").unwrap();
        {
            let conn = open_verified_connection(&search_index_path(&root).unwrap()).unwrap();
            let count: i64 = conn
                .query_row("SELECT count(*) FROM conversation_docs", [], |r| r.get(0))
                .unwrap();
            assert_eq!(count, 0);
        }
        assert_fts_integrity(&root);
    }

    #[test]
    fn stale_revision_is_reconciled_transparently_on_search() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let mut conv = make_conv("conv_stale", 1, "Topic", "original_phrase_one", None);
        persist_with_index(&root, &[conv.clone()]);

        // Simulate an external/crash update that updated disk + index.json to revision 2
        // while the derived FTS5 cache still holds revision 1.
        conv.revision = 2;
        conv.messages[0].content = "refreshed_phrase_two".into();
        let conv_path = conversation_file_path(&root, &conv.id).unwrap();
        crate::storage::write_conversation_file_at_path(&conv_path, conv.clone()).unwrap();
        save_index(
            &root,
            &ConversationIndex {
                conversations: vec![ConversationListItem::from(&conv)],
            },
        )
        .unwrap();

        // Confirm FTS5 cache is currently stale (still at revision 1)
        {
            let conn = open_verified_connection(&search_index_path(&root).unwrap()).unwrap();
            let rev: i64 = conn
                .query_row(
                    "SELECT revision FROM conversation_docs WHERE conversation_id = 'conv_stale'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(rev, 1);
        }

        // Search must reconcile revision 1 -> 2 and find the new content
        let hits = search_conversations(
            &root,
            "refreshed_phrase_two",
            10,
            &ConversationSearchScope::All,
            || false,
        )
        .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].item.id, "conv_stale");

        // Old phrase no longer matches and DB is now at revision 2
        assert!(search_conversations(
            &root,
            "original_phrase_one",
            10,
            &ConversationSearchScope::All,
            || false
        )
        .unwrap()
        .is_empty());
        {
            let conn = open_verified_connection(&search_index_path(&root).unwrap()).unwrap();
            let rev: i64 = conn
                .query_row(
                    "SELECT revision FROM conversation_docs WHERE conversation_id = 'conv_stale'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(rev, 2);
        }
        assert_fts_integrity(&root);
    }

    #[test]
    fn corrupt_db_and_schema_mismatch_auto_discard_and_rebuild() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let conv = make_conv("conv_heal", 3, "Recovery", "phoenix_rebuilt_keyword", None);
        persist_with_index(&root, &[conv]);

        let cache_path = search_index_path(&root).unwrap();

        // 1. Corrupt the cache file with garbage bytes
        fs::write(&cache_path, b"not a valid sqlite database at all!").unwrap();
        let hits = search_conversations(
            &root,
            "phoenix_rebuilt_keyword",
            10,
            &ConversationSearchScope::All,
            || false,
        )
        .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].item.id, "conv_heal");
        assert_fts_integrity(&root);

        // 2. Bump PRAGMA user_version to an incompatible future version
        {
            let conn = open_verified_connection(&cache_path).unwrap();
            conn.execute_batch("PRAGMA user_version = 99;").unwrap();
        }
        let hits = search_conversations(
            &root,
            "phoenix_rebuilt_keyword",
            10,
            &ConversationSearchScope::All,
            || false,
        )
        .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].item.id, "conv_heal");
        {
            let conn = open_verified_connection(&cache_path).unwrap();
            let version: i64 = conn
                .query_row("PRAGMA user_version", [], |r| r.get(0))
                .unwrap();
            assert_eq!(version, SEARCH_INDEX_SCHEMA_VERSION);
        }
        assert_fts_integrity(&root);
    }

    #[test]
    fn query_conversations_uses_fts_with_multi_token_cross_field_and_short_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let c1 = make_conv(
            "conv_alpha",
            1,
            "Kivio 架构讨论",
            "这里分析知识库同步与本地检索",
            None,
        );
        let c2 = make_conv("conv_beta", 1, "日常记录", "Kivio 支持 AI 配置", None);
        persist_with_index(&root, &[c1, c2]);

        // Cross-field multi-token: "kivio" in title, "知识库" in body
        let page = crate::storage::query_conversations(
            &root,
            crate::storage::ConversationLibraryQuery {
                limit: 20,
                q: Some("kivio 知识库".into()),
                full_text: true,
                shelf: "all".into(),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(page.total, 1);
        assert_eq!(page.items[0].item.id, "conv_alpha");
        assert_eq!(page.items[0].match_field, "content");

        // full_text = false must NOT match body-only token
        let meta_only = crate::storage::query_conversations(
            &root,
            crate::storage::ConversationLibraryQuery {
                limit: 20,
                q: Some("知识库".into()),
                full_text: false,
                shelf: "all".into(),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(meta_only.total, 0);

        // Short (<3 char) query through query_conversations falls back cleanly
        let short_page = crate::storage::query_conversations(
            &root,
            crate::storage::ConversationLibraryQuery {
                limit: 20,
                q: Some("配置".into()),
                full_text: true,
                shelf: "all".into(),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(short_page.total, 1);
        assert_eq!(short_page.items[0].item.id, "conv_beta");
    }

    #[test]
    fn corrupt_conversation_file_does_not_block_fts_reconcile_or_other_hits() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let good = make_conv("conv_good", 1, "Good", "surviving_keyword_hit", None);
        let mut bad_row =
            ConversationListItem::from(&make_conv("conv_bad", 1, "Bad", "placeholder", None));
        bad_row.updated_at = 9999; // Ranked ahead of conv_good

        let persisted_good = write_conversation_file(&root, good).unwrap();
        let bad_path = conversations_dir(&root).unwrap().join("conv_bad.json");
        fs::write(
            &bad_path,
            r#"{"id":"conv_bad","messages":[{"content":"surviving_keyword_hit""#,
        )
        .unwrap();
        save_index(
            &root,
            &ConversationIndex {
                conversations: vec![bad_row, ConversationListItem::from(&persisted_good)],
            },
        )
        .unwrap();

        let hits = search_conversations(
            &root,
            "surviving_keyword_hit",
            10,
            &ConversationSearchScope::All,
            || false,
        )
        .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].item.id, "conv_good");
        assert_fts_integrity(&root);
    }

    #[test]
    fn search_index_uses_wal_and_page_cache_and_prunes_non_matching_candidates() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let c1 = make_conv("conv_hit", 1, "One", "unique_trigram_target", None);
        let c2 = make_conv("conv_miss", 1, "Two", "completely different words", None);
        persist_with_index(&root, &[c1.clone(), c2.clone()]);

        let cache_path = search_index_path(&root).unwrap();
        let conn = open_verified_connection(&cache_path).unwrap();
        let journal: String = conn
            .query_row("PRAGMA journal_mode", [], |r| r.get(0))
            .unwrap();
        let cache_size: i64 = conn
            .query_row("PRAGMA cache_size", [], |r| r.get(0))
            .unwrap();
        assert_eq!(journal.to_lowercase(), "wal");
        assert_eq!(cache_size, -i64::from(DEFAULT_WAL_CACHE_SIZE_KIB));
        drop(conn);

        let items = [
            ConversationListItem::from(&c1),
            ConversationListItem::from(&c2),
        ];
        let live_ids: HashSet<String> = items.iter().map(|i| i.id.clone()).collect();
        let refs: Vec<&ConversationListItem> = items.iter().collect();
        let filter =
            FtsBodyFilter::prepare(&root, &live_ids, &refs, &["unique_trigram_target"], &|| {
                false
            })
            .expect("FTS5 filter should activate for >=3 char token");
        assert!(filter.might_match_body("conv_hit", &["unique_trigram_target"]));
        assert!(!filter.might_match_body("conv_miss", &["unique_trigram_target"]));

        // Short token (<3 chars) must return None so caller falls back to full scan
        assert!(
            FtsBodyFilter::prepare(&root, &live_ids, &refs, &["ai"], &|| false).is_none(),
            "<3 char query must bypass FTS5 filter"
        );
    }
}
