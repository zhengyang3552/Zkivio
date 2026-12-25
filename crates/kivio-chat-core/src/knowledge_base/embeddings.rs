//! Pure embedding wire-format helpers (retrieval role mapping + response parsing).
//! HTTP transport, multi-key failover, and usage metering live in the host crate.

use serde_json::Value;

/// Retrieval role of an embedding request (D3). Query and document sides need
/// asymmetric encoding on many modern models (Voyage `input_type`, Jina `task`,
/// E5 `query:`/`passage:` prefixes).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmbeddingRole {
    Query,
    Document,
}

/// Apply the provider/model retrieval role: prefix inputs and/or contribute
/// extra top-level request-body fields. Unknown models return the inputs
/// unchanged with no extra body — the symmetric legacy behavior, which is also
/// what Gemini/OpenAI need (they 400 on unknown body fields). Pure + tested.
pub fn apply_retrieval_role(
    base_url: &str,
    model: &str,
    role: EmbeddingRole,
    inputs: &[String],
) -> (Vec<String>, serde_json::Map<String, Value>) {
    let m = model.to_lowercase();
    let u = base_url.to_lowercase();
    let is_query = role == EmbeddingRole::Query;
    let mut extra = serde_json::Map::new();
    let mut prefix = "";
    if m.contains("voyage") || u.contains("voyage") {
        extra.insert(
            "input_type".into(),
            Value::String(if is_query { "query" } else { "document" }.into()),
        );
    } else if m.contains("jina") {
        extra.insert(
            "task".into(),
            Value::String(
                if is_query {
                    "retrieval.query"
                } else {
                    "retrieval.passage"
                }
                .into(),
            ),
        );
    } else if m.contains("e5") {
        prefix = if is_query { "query: " } else { "passage: " };
    }
    let mapped = if prefix.is_empty() {
        inputs.to_vec()
    } else {
        inputs.iter().map(|s| format!("{prefix}{s}")).collect()
    };
    (mapped, extra)
}

/// Parse the OpenAI-compatible `/embeddings` response body into row-ordered
/// vectors. Pure (no I/O) so the wire-format contract is unit-testable.
pub fn parse_embeddings_response(value: &Value) -> Result<Vec<Vec<f32>>, String> {
    let data = value
        .get("data")
        .and_then(|d| d.as_array())
        .ok_or_else(|| {
            let msg = value
                .get("error")
                .and_then(|e| e.get("message"))
                .and_then(|m| m.as_str())
                .unwrap_or("missing `data` array");
            format!("embeddings API error: {msg}")
        })?;

    let mut indexed: Vec<(usize, Vec<f32>)> = Vec::with_capacity(data.len());
    for item in data {
        let idx = item.get("index").and_then(|i| i.as_u64()).unwrap_or(0) as usize;
        let emb = item
            .get("embedding")
            .and_then(|e| e.as_array())
            .ok_or("embeddings: item missing `embedding`")?
            .iter()
            .map(|v| v.as_f64().unwrap_or(0.0) as f32)
            .collect::<Vec<f32>>();
        indexed.push((idx, emb));
    }
    indexed.sort_by_key(|(i, _)| *i);
    Ok(indexed.into_iter().map(|(_, e)| e).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_reorders_by_index() {
        let body = serde_json::json!({
            "data": [
                { "index": 1, "embedding": [0.0, 1.0] },
                { "index": 0, "embedding": [1.0, 0.0] },
            ],
            "usage": { "prompt_tokens": 4 }
        });
        let vectors = parse_embeddings_response(&body).unwrap();
        assert_eq!(vectors, vec![vec![1.0, 0.0], vec![0.0, 1.0]]);
    }

    #[test]
    fn surfaces_provider_error_message() {
        let body = serde_json::json!({ "error": { "message": "invalid api key" } });
        let err = parse_embeddings_response(&body).unwrap_err();
        assert!(err.contains("invalid api key"), "got: {err}");
    }

    #[test]
    fn rejects_item_without_embedding() {
        let body = serde_json::json!({ "data": [{ "index": 0 }] });
        assert!(parse_embeddings_response(&body).is_err());
    }

    #[test]
    fn voyage_gets_asymmetric_input_type() {
        let inp = vec!["hello".to_string()];
        let (q_in, q_extra) = apply_retrieval_role(
            "https://api.voyageai.com/v1",
            "voyage-3",
            EmbeddingRole::Query,
            &inp,
        );
        assert_eq!(q_in, inp);
        assert_eq!(q_extra.get("input_type").unwrap(), "query");
        let (_, d_extra) = apply_retrieval_role(
            "https://api.voyageai.com/v1",
            "voyage-3",
            EmbeddingRole::Document,
            &inp,
        );
        assert_eq!(d_extra.get("input_type").unwrap(), "document");
    }

    #[test]
    fn jina_uses_task_and_e5_uses_prefix() {
        let inp = vec!["x".to_string()];
        let (_, jina) = apply_retrieval_role(
            "https://api.jina.ai/v1",
            "jina-embeddings-v3",
            EmbeddingRole::Query,
            &inp,
        );
        assert_eq!(jina.get("task").unwrap(), "retrieval.query");
        let (e5_in, e5_extra) = apply_retrieval_role(
            "http://localhost:1234/v1",
            "multilingual-e5-large",
            EmbeddingRole::Document,
            &inp,
        );
        assert_eq!(e5_in, vec!["passage: x".to_string()]);
        assert!(e5_extra.is_empty());
    }

    #[test]
    fn unknown_model_stays_symmetric_and_bodyless() {
        let inp = vec!["hello".to_string()];
        for model in [
            "text-embedding-3-small",
            "bge-m3",
            "gemini-embedding-001",
            "nomic-embed",
        ] {
            let (q_in, q_extra) = apply_retrieval_role(
                "https://api.openai.com/v1",
                model,
                EmbeddingRole::Query,
                &inp,
            );
            let (d_in, d_extra) = apply_retrieval_role(
                "https://api.openai.com/v1",
                model,
                EmbeddingRole::Document,
                &inp,
            );
            assert_eq!(q_in, inp, "{model} query prefixed");
            assert_eq!(d_in, inp, "{model} doc prefixed");
            assert!(
                q_extra.is_empty() && d_extra.is_empty(),
                "{model} added body fields"
            );
        }
    }
}
