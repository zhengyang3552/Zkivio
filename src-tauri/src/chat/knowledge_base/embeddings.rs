//! Thin HTTP/failover/usage adapter over `kivio_chat_core::knowledge_base::embeddings`.

use serde_json::Value;

use crate::api::{send_with_failover, with_standard_request_timeout};
use crate::settings::ModelProvider;
use crate::state::AppState;
use crate::usage::{self, UsageRecordInput};

pub use kivio_chat_core::knowledge_base::embeddings::{
    apply_retrieval_role, parse_embeddings_response, EmbeddingRole,
};

const EMBED_USAGE_SOURCE: &str = "knowledge_base";

/// Embed a batch of inputs in one request, applying the retrieval `role`.
pub async fn embed_batch(
    state: &AppState,
    provider: &ModelProvider,
    model: &str,
    inputs: &[String],
    role: EmbeddingRole,
    attempts: usize,
) -> Result<Vec<Vec<f32>>, String> {
    if inputs.is_empty() {
        return Ok(Vec::new());
    }
    if model.trim().is_empty() {
        return Err("Embedding model is not set".to_string());
    }
    provider.require_authentication(|| format!("Please log in to provider '{}'", provider.name))?;
    let url = format!("{}/embeddings", provider.base_url.trim_end_matches('/'));
    let (inputs, extra) = apply_retrieval_role(&provider.base_url, model, role, inputs);
    let mut body = serde_json::json!({ "model": model, "input": inputs });
    if let Some(obj) = body.as_object_mut() {
        obj.extend(extra);
    }

    let started_at = chrono::Local::now().timestamp();
    let clock = std::time::Instant::now();
    let record = |status: &str,
                  status_code: Option<u16>,
                  usage: Option<crate::chat::model::ModelUsage>,
                  error_kind: Option<String>| {
        usage::record_model_call(
            state,
            UsageRecordInput {
                provider,
                model,
                source: EMBED_USAGE_SOURCE,
                operation: "embed",
                status,
                status_code,
                usage,
                usage_source: "provider_reported",
                started_at,
                duration_ms: clock.elapsed().as_millis() as u64,
                first_token_ms: None,
                reasoning_effort: None,
                conversation_id: None,
                message_id: None,
                error_kind,
            },
        );
    };

    let response = match send_with_failover(
        state,
        "Embeddings API",
        attempts,
        &provider.id,
        &provider.request_keys()?,
        |key| {
            with_standard_request_timeout(
                crate::provider_request::apply(
                    crate::provider_request::apply_api_key_auth(
                        state.client_for(provider).post(url.clone()),
                        crate::settings::ProviderApiFormat::OpenAiChat,
                        key,
                    ),
                    provider,
                    None,
                )
                .json(&body),
            )
            .send()
        },
    )
    .await
    {
        Ok(resp) => resp,
        Err(e) => {
            record(
                "error",
                crate::api::extract_status_code(&e),
                None,
                Some(usage::error_kind_from_message(&e)),
            );
            return Err(e);
        }
    };

    let value: Value = response
        .json()
        .await
        .map_err(|e| format!("embeddings response not JSON: {e}"))?;

    record(
        "success",
        Some(200),
        usage::model_usage_from_openai_value(&value),
        None,
    );

    let vectors = parse_embeddings_response(&value)?;
    if vectors.len() != inputs.len() {
        return Err(format!(
            "embeddings count mismatch: got {}, expected {}",
            vectors.len(),
            inputs.len()
        ));
    }
    Ok(vectors)
}

/// Embed a single query string (Query role).
pub async fn embed_query(
    state: &AppState,
    provider: &ModelProvider,
    model: &str,
    query: &str,
    attempts: usize,
) -> Result<Vec<f32>, String> {
    let mut v = embed_batch(
        state,
        provider,
        model,
        &[query.to_string()],
        EmbeddingRole::Query,
        attempts,
    )
    .await?;
    v.pop()
        .ok_or_else(|| "embeddings: empty result for query".to_string())
}
