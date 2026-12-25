//! Thin Tauri/provider host glue & re-exports for `kivio_chat_core::knowledge_base`.

pub use kivio_chat_core::knowledge_base::{
    checkpoint_for_backup, chunking, create_library, delete_document, delete_library, doc_by_hash,
    gen_id, get_library, get_library_at, heal_stale_indexing, heal_stale_indexing_once, insert_doc,
    is_backup_sidecar, kb_db_path, kb_root, load_docs, load_libraries, lock_storage,
    mount_system_prompt, open_kb_at, open_library_index, operation_guard, parse,
    publish_library_index, refresh_library_counts, rename_library, save_libraries, set_doc_status,
    set_library_dim, sources_dir, store, try_lock_for_backup, try_lock_for_restore, validate_kb_id,
    DocStatus, KnowledgeChunk, KnowledgeDocument, KnowledgeLibrary, ScoredChunk, DIRECTORY,
    LIBRARY_WRITES,
};

pub mod commands;
pub mod embeddings;
pub mod ingest;
pub mod process;
pub mod rerank;
pub mod retrieval;

#[cfg(test)]
mod live_e2e_tests;
