//! Pure knowledge-base ingest utilities, per-library locking, and chunk assembly.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use crate::storage::ChatDataRoot;
use sha2::{Digest, Sha256};

use super::{chunking, parse, sources_dir, KnowledgeChunk};

/// Default embedding-request batch size when a library doesn't override it.
pub const DEFAULT_EMBED_BATCH: usize = 64;
pub static UPLOAD_SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
pub static INDEX_SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);

pub fn read_source(path: &Path) -> Result<Vec<u8>, String> {
    let file = fs::File::open(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    let size = file.metadata().map_err(|e| e.to_string())?.len();
    if size > parse::MAX_DOC_BYTES {
        return Err(format!(
            "file too large: {size} bytes (max {})",
            parse::MAX_DOC_BYTES
        ));
    }
    let mut bytes = Vec::new();
    file.take(parse::MAX_DOC_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() as u64 > parse::MAX_DOC_BYTES {
        return Err("file grew beyond the document size limit".into());
    }
    Ok(bytes)
}

/// Lowercase hex SHA256 of `bytes` — content hash used for upload/import dedup.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("{:x}", hasher.finalize())
}

pub fn sanitize_filename(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if cleaned.is_empty() {
        "file".to_string()
    } else {
        cleaned
    }
}

pub fn truncate_name(s: &str) -> String {
    s.trim().chars().take(120).collect()
}

pub fn find_source(app: &dyn ChatDataRoot, kb_id: &str, doc_id: &str) -> Result<PathBuf, String> {
    let dir = sources_dir(app, kb_id)?;
    let prefix = format!("{doc_id}__");
    for entry in fs::read_dir(&dir).map_err(|e| format!("read sources dir: {e}"))? {
        let entry = entry.map_err(|e| format!("read sources entry: {e}"))?;
        if entry.file_name().to_string_lossy().starts_with(&prefix)
            && entry.file_type().map_err(|e| e.to_string())?.is_file()
        {
            return Ok(entry.path());
        }
    }
    Err(format!("source snapshot missing for {doc_id}"))
}

pub fn chunk_parsed_doc(
    parsed: parse::ParsedDoc,
    chunk_target: usize,
) -> Vec<(chunking::ChunkPiece, Option<usize>)> {
    let split = |text: &str| {
        chunking::chunk_with(
            text,
            parsed.markdown,
            chunk_target,
            chunking::OVERLAP_TOKENS,
            chunking::MIN_TOKENS,
        )
    };
    if parsed.page_ranges.is_empty() {
        return split(&parsed.text)
            .into_iter()
            .map(|piece| (piece, None))
            .collect::<Vec<_>>();
    }
    let mut pieces = Vec::new();
    let mut char_offset = 0;
    for (index, range) in parsed.page_ranges.into_iter().enumerate() {
        let page = &parsed.text[range];
        pieces.extend(split(page).into_iter().map(|mut piece| {
            piece.char_start += char_offset;
            piece.char_end += char_offset;
            (piece, Some(index + 1))
        }));
        char_offset += page.chars().count() + 1;
    }
    pieces
}

pub fn assemble_embedded_chunks(
    doc_id: &str,
    doc_name: &str,
    pieces: Vec<(chunking::ChunkPiece, Option<usize>)>,
    vectors: Vec<Vec<f32>>,
) -> Result<Vec<KnowledgeChunk>, String> {
    if pieces.is_empty() {
        return Err("No indexable text was extracted from this document.".into());
    }
    let chunks: Vec<KnowledgeChunk> = pieces
        .into_iter()
        .zip(vectors)
        .enumerate()
        .map(|(order, ((piece, page), embedding))| KnowledgeChunk {
            id: super::gen_id("chunk"),
            doc_id: doc_id.to_string(),
            doc_name: doc_name.to_string(),
            text: piece.text,
            heading_path: piece.heading_path,
            page,
            char_start: piece.char_start,
            char_end: piece.char_end,
            order_index: order,
            embedding,
        })
        .collect();

    let dim = chunks.first().map_or(0, |c| c.embedding.len());
    if dim == 0
        || chunks.iter().any(|chunk| {
            chunk.embedding.len() != dim || chunk.embedding.iter().any(|value| !value.is_finite())
        })
    {
        return Err("Embedding service returned invalid or inconsistent vectors.".into());
    }
    Ok(chunks)
}

/// Serialize operations that change a library's sources or published index.
fn kb_lock_registry() -> &'static std::sync::Mutex<
    std::collections::HashMap<String, std::sync::Weak<tokio::sync::Mutex<()>>>,
> {
    use std::sync::{Mutex, OnceLock};
    static LOCKS: OnceLock<
        Mutex<std::collections::HashMap<String, std::sync::Weak<tokio::sync::Mutex<()>>>>,
    > = OnceLock::new();
    LOCKS.get_or_init(|| Mutex::new(std::collections::HashMap::new()))
}

pub fn kb_lock_for(kb_id: &str) -> std::sync::Arc<tokio::sync::Mutex<()>> {
    let mut guard = kb_lock_registry().lock().unwrap_or_else(|e| e.into_inner());
    guard.retain(|_, lock| lock.strong_count() > 0);
    if let Some(lock) = guard.get(kb_id).and_then(std::sync::Weak::upgrade) {
        return lock;
    }
    let lock = std::sync::Arc::new(tokio::sync::Mutex::new(()));
    guard.insert(kb_id.to_string(), std::sync::Arc::downgrade(&lock));
    lock
}

pub fn prune_kb_locks() {
    kb_lock_registry()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .retain(|_, lock| lock.strong_count() > 0);
}

pub fn remove_index_files(path: &Path) {
    for file in [
        path.to_owned(),
        path.with_extension("db-wal"),
        path.with_extension("db-shm"),
    ] {
        if let Err(error) = fs::remove_file(&file) {
            if error.kind() != std::io::ErrorKind::NotFound {
                eprintln!("Remove index file {}: {error}", file.display());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filename_sanitization() {
        assert_eq!(sanitize_filename("a b/c.txt"), "a_b_c.txt");
        assert_eq!(sanitize_filename("报告.pdf"), "报告.pdf"); // CJK is alphanumeric
        assert_eq!(sanitize_filename(""), "file");
        assert_eq!(sanitize_filename("../etc/passwd"), ".._etc_passwd");
    }

    #[test]
    fn kb_lock_registry_reuses_live_lock_and_reclaims_dead_lock() {
        let kb_id = format!("kb-lock-test-{}", uuid::Uuid::new_v4());
        let first = kb_lock_for(&kb_id);
        let first_weak = std::sync::Arc::downgrade(&first);
        let second = kb_lock_for(&kb_id);
        assert!(std::sync::Arc::ptr_eq(&first, &second));

        drop(first);
        drop(second);
        assert!(first_weak.upgrade().is_none());
        prune_kb_locks();
        assert!(!kb_lock_registry()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(&kb_id));
    }

    #[test]
    fn concurrent_kb_lock_lookup_returns_one_live_lock() {
        let kb_id = format!("kb-lock-concurrent-{}", uuid::Uuid::new_v4());
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(8));
        let threads: Vec<_> = (0..8)
            .map(|_| {
                let kb_id = kb_id.clone();
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    kb_lock_for(&kb_id)
                })
            })
            .collect();
        let locks: Vec<_> = threads
            .into_iter()
            .map(|thread| thread.join().unwrap())
            .collect();
        assert!(locks
            .iter()
            .skip(1)
            .all(|lock| std::sync::Arc::ptr_eq(&locks[0], lock)));
        drop(locks);
        prune_kb_locks();
    }

    #[tokio::test]
    async fn different_kb_locks_do_not_block_each_other() {
        let first = kb_lock_for(&format!("kb-lock-a-{}", uuid::Uuid::new_v4()));
        let second = kb_lock_for(&format!("kb-lock-b-{}", uuid::Uuid::new_v4()));
        let _first_guard = first.lock().await;

        let second_guard =
            tokio::time::timeout(std::time::Duration::from_millis(100), second.lock())
                .await
                .expect("different knowledge bases should lock independently");
        drop(second_guard);
    }
}
