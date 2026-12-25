//! Thin provider adapter over `kivio_chat_core::knowledge_base::retrieval`.

use std::future::Future;
use std::pin::Pin;

use crate::host::AppHandle;
use crate::settings::Settings;
use crate::state::AppState;

pub use kivio_chat_core::knowledge_base::retrieval::*;

struct AppRetrievalBackend<'a> {
    state: &'a AppState,
    settings: &'a Settings,
    attempts: usize,
}

impl RetrievalBackend for AppRetrievalBackend<'_> {
    fn embed_query<'a>(
        &'a self,
        provider_id: &'a str,
        model: &'a str,
        query: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<f32>, String>> + Send + 'a>> {
        Box::pin(async move {
            let Some(provider) = self.settings.get_provider(provider_id) else {
                return Err(format!("Embedding provider {provider_id} is unavailable"));
            };
            super::embeddings::embed_query(self.state, provider, model, query, self.attempts).await
        })
    }

    fn rerank<'a>(
        &'a self,
        provider_id: &'a str,
        model: &'a str,
        query: &'a str,
        documents: &'a [String],
        top_n: usize,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<(usize, f32)>, String>> + Send + 'a>> {
        Box::pin(async move {
            let Some(provider) = self.settings.get_provider(provider_id) else {
                return Err(format!("Rerank provider {provider_id} is unavailable"));
            };
            super::rerank::rerank(
                self.state,
                provider,
                model,
                query,
                documents,
                top_n,
                self.attempts,
            )
            .await
        })
    }
}

/// Run the full retrieval pipeline against `AppState` & `Settings`.
pub async fn retrieve(
    app: &AppHandle,
    state: &AppState,
    settings: &Settings,
    req: &RetrievalRequest,
) -> Result<RetrievalResponse, String> {
    let backend = AppRetrievalBackend {
        state,
        settings,
        attempts: crate::api::effective_retry_attempts(settings),
    };
    retrieve_with(app, &backend, req).await
}
