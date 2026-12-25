//! Thin Tauri commands & background indexing orchestration over
//! `kivio_chat_core::knowledge_base::ingest`.

use std::fs;
use std::path::PathBuf;

use crate::api::effective_retry_attempts;
use crate::host::{AppHandle, Emitter, Manager};
use crate::state::AppState;

pub use kivio_chat_core::knowledge_base::ingest::*;

use super::{
    embeddings, parse, refresh_library_counts, sources_dir, DocStatus, KnowledgeChunk,
    KnowledgeDocument,
};

#[derive(serde::Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct KbIndexEvent {
    kb_id: String,
    doc_id: String,
    status: String,
    indexed: usize,
    total: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

fn emit_index(
    app: &AppHandle,
    kb_id: &str,
    doc_id: &str,
    status: &str,
    indexed: usize,
    total: usize,
    error: Option<String>,
) {
    let _ = app.emit(
        "kb-index",
        KbIndexEvent {
            kb_id: kb_id.to_string(),
            doc_id: doc_id.to_string(),
            status: status.to_string(),
            indexed,
            total,
            error,
        },
    );
}

/// Prepare the replacement without touching the searchable index.
async fn build_doc_index(
    app: &AppHandle,
    lib: &super::KnowledgeLibrary,
    doc: &KnowledgeDocument,
) -> Result<Vec<KnowledgeChunk>, String> {
    let _slot = INDEX_SLOTS.acquire().await.map_err(|e| e.to_string())?;
    let kb_id = &lib.id;
    let doc_id = &doc.id;
    let path = find_source(app, kb_id, doc_id)?;

    let state = app.state::<AppState>();
    let state: &AppState = &state;

    let (provider, attempts, doc_cfg, chunk_target) = {
        let settings = state.settings_read();
        let provider = settings
            .get_provider(&lib.embedding_provider_id)
            .cloned()
            .ok_or_else(|| {
                format!(
                    "Embedding provider '{}' not found",
                    lib.embedding_provider_id
                )
            })?;
        (
            provider,
            effective_retry_attempts(&settings),
            settings.document_processing.clone(),
            (settings.knowledge_base.chunk_tokens as usize).clamp(256, 8192),
        )
    };

    let parsed = super::process::process_document(state, &doc_cfg, &path).await?;
    let pieces =
        crate::host::async_runtime::spawn_blocking(move || chunk_parsed_doc(parsed, chunk_target))
            .await
            .map_err(|e| e.to_string())?;

    let total = pieces.len();
    emit_index(app, kb_id, doc_id, "indexing", 0, total, None);

    if pieces.is_empty() {
        return Err("No indexable text was extracted from this document.".into());
    }

    let texts: Vec<String> = pieces.iter().map(|(piece, _)| piece.text.clone()).collect();
    let batch = if lib.embed_batch_size == 0 {
        DEFAULT_EMBED_BATCH
    } else {
        lib.embed_batch_size.clamp(1, 128)
    };
    let mut vectors: Vec<Vec<f32>> = Vec::with_capacity(texts.len());
    for batch in texts.chunks(batch) {
        let mut got = embeddings::embed_batch(
            state,
            &provider,
            &lib.embedding_model,
            batch,
            embeddings::EmbeddingRole::Document,
            attempts,
        )
        .await?;
        vectors.append(&mut got);
        emit_index(app, kb_id, doc_id, "indexing", vectors.len(), total, None);
    }

    assemble_embedded_chunks(doc_id, &doc.name, pieces, vectors)
}

async fn index_document(
    app: &AppHandle,
    lib: &super::KnowledgeLibrary,
    doc: &KnowledgeDocument,
) -> Result<(), String> {
    let result = async {
        super::set_doc_status(
            app,
            &lib.id,
            &doc.id,
            DocStatus::Indexing,
            doc.chunk_count,
            None,
        )?;
        emit_index(app, &lib.id, &doc.id, "indexing", 0, 0, None);
        let chunks = build_doc_index(app, lib, doc).await?;
        let dim = chunks[0].embedding.len();
        let root = super::kb_root(app)?;
        super::store::commit_doc_index(
            &super::open_library_index(&root, lib)?,
            &doc.id,
            dim,
            &chunks,
        )?;
        Ok::<_, String>((dim, chunks.len()))
    }
    .await;
    match result {
        Ok((dim, count)) => {
            let metadata = super::set_library_dim(app, &lib.id, dim)
                .and_then(|()| refresh_library_counts(app, &lib.id));
            emit_index(app, &lib.id, &doc.id, "ready", count, count, None);
            metadata
        }
        Err(error) => {
            super::set_doc_status(
                app,
                &lib.id,
                &doc.id,
                DocStatus::Error,
                doc.chunk_count,
                Some(&error),
            )?;
            emit_index(app, &lib.id, &doc.id, "error", 0, 0, Some(error.clone()));
            Err(error)
        }
    }
}

async fn run_index(
    app: AppHandle,
    kb_id: String,
    doc_id: String,
    _op: tokio::sync::RwLockReadGuard<'static, ()>,
) {
    let lock = kb_lock_for(&kb_id);
    {
        let _guard = lock.lock().await;
        let result = async {
            let lib = super::get_library(&app, &kb_id)?;
            let doc = super::load_docs(&app, &kb_id)?
                .into_iter()
                .find(|doc| doc.id == doc_id)
                .ok_or_else(|| format!("Document {doc_id} no longer exists"))?;
            if doc.status != DocStatus::Ready {
                index_document(&app, &lib, &doc).await?;
            }
            Ok::<_, String>(())
        }
        .await;
        if let Err(error) = result {
            eprintln!("Index {kb_id}/{doc_id}: {error}");
        }
    }
    drop(lock);
    prune_kb_locks();
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub(crate) async fn kb_upload_document(
    app: AppHandle,
    kb_id: String,
    file_path: String,
) -> Result<KnowledgeDocument, String> {
    let op = super::operation_guard().await;
    super::heal_stale_indexing_once(&app);
    let _slot = UPLOAD_SLOTS.acquire().await.map_err(|e| e.to_string())?;
    crate::host::async_runtime::spawn_blocking(move || {
        let _slot = _slot;
        let src = PathBuf::from(&file_path);
        if !parse::is_supported_ext(&src) {
            return Err(format!(
                "Unsupported file type: {}",
                src.file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default()
            ));
        }
        let bytes = read_source(&src)?;
        let hash = sha256_hex(&bytes);

        let file_name = src
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "untitled".to_string());

        let write = super::LIBRARY_WRITES
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        super::get_library(&app, &kb_id)?;
        if let Some(existing) = super::doc_by_hash(&app, &kb_id, &hash)? {
            if existing.status == DocStatus::Error {
                let app2 = app.clone();
                let doc_id = existing.id.clone();
                drop(write);
                crate::host::async_runtime::spawn(run_index(app2, kb_id, doc_id, op));
            }
            return Ok(existing);
        }

        let doc_id = super::gen_id("doc");
        let dest =
            sources_dir(&app, &kb_id)?.join(format!("{doc_id}__{}", sanitize_filename(&file_name)));
        fs::write(&dest, &bytes).map_err(|e| format!("write source snapshot: {e}"))?;

        let doc = KnowledgeDocument {
            id: doc_id.clone(),
            name: file_name,
            size_bytes: bytes.len() as u64,
            hash,
            chunk_count: 0,
            status: DocStatus::Indexing,
            error: None,
            created_at: chrono::Local::now().timestamp(),
            source_url: None,
        };
        if let Err(e) = super::insert_doc(&app, &kb_id, &doc) {
            let _ = fs::remove_file(&dest);
            return Err(e);
        }
        drop(write);
        let _ = refresh_library_counts(&app, &kb_id);

        let app2 = app.clone();
        crate::host::async_runtime::spawn(async move {
            run_index(app2, kb_id, doc_id, op).await;
        });

        Ok(doc)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub(crate) async fn kb_import_url(
    app: AppHandle,
    kb_id: String,
    url: String,
    doc_id: Option<String>,
) -> Result<KnowledgeDocument, String> {
    {
        let _op = super::operation_guard().await;
        super::heal_stale_indexing_once(&app);
        let _lib = super::get_library(&app, &kb_id)?;
    }
    let mut url = reqwest::Url::parse(url.trim()).map_err(|e| format!("Invalid URL: {e}"))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err("Only http(s) URLs are supported".to_string());
    }
    url.set_fragment(None);
    let url = url.to_string();
    let text = fetch_web_text(&app, &url).await?;
    let title = truncate_name(
        text.lines()
            .find_map(|line| {
                line.strip_prefix("# ")
                    .map(str::trim)
                    .filter(|title| !title.is_empty())
            })
            .unwrap_or(&url),
    );
    let op = super::operation_guard().await;
    let lock = kb_lock_for(&kb_id);
    let _guard = lock.lock().await;
    let lib = super::get_library(&app, &kb_id)?;
    let docs = super::load_docs(&app, &kb_id)?;
    let prior = docs
        .iter()
        .find(|doc| doc.source_url.as_deref() == Some(&url));
    if doc_id
        .as_ref()
        .is_some_and(|id| prior.is_none_or(|doc| &doc.id != id))
    {
        return Err("The web source changed. Refresh the list and try again.".into());
    }

    let hash = sha256_hex(text.as_bytes());
    if let Some(doc) = prior.filter(|doc| doc.hash == hash) {
        if doc.status == DocStatus::Error {
            index_document(&app, &lib, doc).await?;
            return super::load_docs(&app, &kb_id)?
                .into_iter()
                .find(|indexed| indexed.id == doc.id)
                .ok_or_else(|| "Document not found".into());
        }
        return Ok(doc.clone());
    }

    let mut doc = KnowledgeDocument {
        id: super::gen_id("doc"),
        name: title,
        size_bytes: text.len() as u64,
        hash,
        chunk_count: 0,
        status: DocStatus::Indexing,
        error: None,
        created_at: chrono::Local::now().timestamp(),
        source_url: Some(url),
    };
    let dest =
        sources_dir(&app, &kb_id)?.join(format!("{}__{}.md", doc.id, sanitize_filename(&doc.name)));
    fs::write(&dest, text.as_bytes()).map_err(|e| format!("write source snapshot: {e}"))?;

    if let Some(prior) = prior {
        let result = async {
            let chunks = build_doc_index(&app, &lib, &doc).await?;
            let dim = chunks.first().map(|c| c.embedding.len());
            doc.status = DocStatus::Ready;
            doc.chunk_count = chunks.len();
            let root = super::kb_root(&app)?;
            super::store::commit_web_revision(
                &super::open_library_index(&root, &lib)?,
                &prior.id,
                &doc,
                &chunks,
            )?;
            Ok::<_, String>(dim)
        }
        .await;
        let dim = match result {
            Ok(dim) => dim,
            Err(error) => {
                let _ = fs::remove_file(dest);
                emit_index(&app, &kb_id, &doc.id, "error", 0, 0, Some(error.clone()));
                return Err(error);
            }
        };
        if let Some(dim) = dim {
            let _ = super::set_library_dim(&app, &kb_id, dim);
        }
        emit_index(
            &app,
            &kb_id,
            &doc.id,
            "ready",
            doc.chunk_count,
            doc.chunk_count,
            None,
        );
        refresh_library_counts(&app, &kb_id)?;
    } else {
        if let Err(error) = super::insert_doc(&app, &kb_id, &doc) {
            let _ = fs::remove_file(dest);
            return Err(error);
        }
        let _ = refresh_library_counts(&app, &kb_id);
        crate::host::async_runtime::spawn(run_index(app, kb_id, doc.id.clone(), op));
    }
    Ok(doc)
}

async fn fetch_web_text(app: &AppHandle, url: &str) -> Result<String, String> {
    let (body, is_html) = {
        let state = app.state::<AppState>();
        let resp = crate::api::with_standard_request_timeout(
            state
                .http()
                .get(url)
                .header("User-Agent", "Mozilla/5.0 (compatible; KivioBot/1.0)"),
        )
        .send()
        .await
        .map_err(|e| format!("fetch {url}: {e}"))?
        .error_for_status()
        .map_err(|e| format!("fetch {url}: {e}"))?;
        let is_html = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .map(|v| v.to_ascii_lowercase().contains("html"))
            .unwrap_or(false);
        if resp
            .content_length()
            .is_some_and(|size| size > parse::MAX_DOC_BYTES)
        {
            return Err("Web source exceeds the 20 MiB limit.".into());
        }
        let body = resp.text().await.map_err(|e| format!("read body: {e}"))?;
        if body.len() as u64 > parse::MAX_DOC_BYTES {
            return Err("Web source exceeds the 20 MiB limit.".into());
        }
        (body, is_html)
    };

    let text = if is_html || body.trim_start().starts_with('<') {
        crate::native_tools::html_to_text(&body)
    } else {
        body
    };
    if text.trim().is_empty() {
        return Err("No extractable text at that URL".to_string());
    }

    Ok(text)
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub(crate) async fn kb_reindex_library(
    app: AppHandle,
    kb_id: String,
    doc_id: Option<String>,
) -> Result<(), String> {
    let _op = super::operation_guard().await;
    super::heal_stale_indexing_once(&app);
    let lock = kb_lock_for(&kb_id);
    let _guard = lock.lock().await;
    let lib = super::get_library(&app, &kb_id)?;
    let docs = super::load_docs(&app, &kb_id)?;
    let mut failures = Vec::new();
    let mut matched = false;
    for doc in docs
        .into_iter()
        .filter(|doc| doc_id.as_ref().is_none_or(|id| id == &doc.id))
    {
        matched = true;
        if let Err(error) = index_document(&app, &lib, &doc).await {
            failures.push(format!("{}: {error}", doc.name));
        }
    }
    if !matched && doc_id.is_some() {
        return Err("Document not found".to_string());
    }
    if failures.is_empty() {
        Ok(())
    } else {
        Err(failures.join("\n"))
    }
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub(crate) async fn kb_update_embedding(
    app: AppHandle,
    kb_id: String,
    provider_id: String,
    model: String,
) -> Result<(), String> {
    let provider_id = provider_id.trim().to_string();
    let model = model.trim().to_string();
    if provider_id.is_empty() || model.is_empty() {
        return Err("Embedding provider and model are required".to_string());
    }
    if app
        .state::<AppState>()
        .settings_read()
        .get_provider(&provider_id)
        .is_none()
    {
        return Err("Embedding provider is unavailable".to_string());
    }
    let _op = super::operation_guard().await;
    super::heal_stale_indexing_once(&app);
    let lock = kb_lock_for(&kb_id);
    let _guard = lock.lock().await;
    let root = super::kb_root(&app)?;
    let mut next = super::get_library_at(&root, &kb_id)?;
    if next.embedding_provider_id == provider_id && next.embedding_model == model {
        return Ok(());
    }
    let (docs, web_versions) = {
        let conn = super::open_library_index(&root, &next)?;
        let docs = super::store::load_docs(&conn)?;
        let mut versions = Vec::new();
        for doc in &docs {
            if let Some(url) = &doc.source_url {
                for id in super::store::web_snapshots(&conn, url)? {
                    if id != doc.id {
                        versions.push((id, url.clone()));
                    }
                }
            }
        }
        (docs, versions)
    };
    next.embedding_provider_id = provider_id;
    next.embedding_model = model;
    next.embedding_dim = 0;
    next.index_generation = Some(uuid::Uuid::new_v4());
    let path = super::kb_db_path(&root, &next)?;
    let result = async {
        {
            let conn = super::store::open_db(&path)?;
            for (id, url) in web_versions {
                conn.execute(
                    "INSERT INTO web_sources VALUES (?1, ?2)",
                    rusqlite::params![id, url],
                )
                .map_err(|e| e.to_string())?;
            }
        }
        for doc in &docs {
            let chunks = build_doc_index(&app, &next, doc)
                .await
                .map_err(|error| format!("{}: {error}", doc.name))?;
            let dim = chunks[0].embedding.len();
            let conn = super::store::open_db(&path)?;
            super::store::insert_doc(&conn, doc)?;
            super::store::commit_doc_index(&conn, &doc.id, dim, &chunks)?;
            next.embedding_dim = dim;
        }
        super::publish_library_index(&root, &next)
    }
    .await;
    if result.is_err() {
        remove_index_files(&path);
    }
    let error = result.as_ref().err().cloned();
    emit_index(
        &app,
        &kb_id,
        "",
        if error.is_some() { "error" } else { "ready" },
        0,
        0,
        error,
    );
    result
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub(crate) async fn kb_set_embed_batch_size(
    app: AppHandle,
    kb_id: String,
    size: usize,
) -> Result<(), String> {
    let _op = super::operation_guard().await;
    {
        let _write = super::LIBRARY_WRITES
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut libs = super::load_libraries(&app)?;
        let lib = libs
            .iter_mut()
            .find(|l| l.id == kb_id)
            .ok_or_else(|| format!("Knowledge base not found: {kb_id}"))?;
        lib.embed_batch_size = if size == 0 { 0 } else { size.clamp(1, 128) };
        lib.updated_at = chrono::Local::now().timestamp();
        super::save_libraries(&app, &libs)?;
    }
    Ok(())
}
