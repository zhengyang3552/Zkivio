//! Thin HTTP/failover adapter over `kivio_chat_core::knowledge_base::rerank`.

use serde_json::Value;

use crate::api::{send_with_failover, with_standard_request_timeout};
use crate::settings::ModelProvider;
use crate::state::AppState;

pub use kivio_chat_core::knowledge_base::rerank::parse_rerank_response;

pub async fn rerank(
    state: &AppState,
    provider: &ModelProvider,
    model: &str,
    query: &str,
    documents: &[String],
    top_n: usize,
    attempts: usize,
) -> Result<Vec<(usize, f32)>, String> {
    if documents.is_empty() {
        return Ok(Vec::new());
    }
    if model.trim().is_empty() {
        return Err("Rerank model is not set".to_string());
    }
    provider.require_authentication(|| format!("Please log in to provider '{}'", provider.name))?;
    let url = format!("{}/rerank", provider.base_url.trim_end_matches('/'));
    let body = serde_json::json!({
        "model": model,
        "query": query,
        "documents": documents,
        "top_n": top_n,
    });

    let response = send_with_failover(
        state,
        "Rerank API",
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
    .await?;

    let value: Value = response
        .json()
        .await
        .map_err(|e| format!("rerank response not JSON: {e}"))?;

    parse_rerank_response(&value, documents.len())
}
