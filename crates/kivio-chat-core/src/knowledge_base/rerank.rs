//! Pure rerank wire-format response parsing.
//! HTTP transport & failover live in the host crate.

use serde_json::Value;

/// Parse a Cohere/Jina-compatible `/rerank` response body into `(index, relevance_score)` pairs.
pub fn parse_rerank_response(
    value: &Value,
    document_count: usize,
) -> Result<Vec<(usize, f32)>, String> {
    let results = value
        .get("results")
        .and_then(|r| r.as_array())
        .ok_or_else(|| {
            let msg = value
                .get("error")
                .and_then(|e| e.get("message").or(Some(e)))
                .and_then(|m| m.as_str())
                .unwrap_or("missing `results` array");
            format!("rerank API error: {msg}")
        })?;

    let order: Vec<(usize, f32)> = results
        .iter()
        .filter_map(|r| {
            let idx = r.get("index").and_then(|i| i.as_u64())? as usize;
            if idx >= document_count {
                return None;
            }
            let score = r.get("relevance_score")?.as_f64()? as f32;
            if !score.is_finite() {
                return None;
            }
            Some((idx, score))
        })
        .collect();
    Ok(order)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_rerank_results_and_filters_out_of_bounds_or_non_finite() {
        let body = serde_json::json!({
            "results": [
                { "index": 1, "relevance_score": 0.92 },
                { "index": 99, "relevance_score": 0.99 },
                { "index": 0, "relevance_score": 0.45 }
            ]
        });
        assert_eq!(
            parse_rerank_response(&body, 2).unwrap(),
            vec![(1, 0.92), (0, 0.45)]
        );
    }

    #[test]
    fn surfaces_rerank_error_message() {
        let body = serde_json::json!({ "error": { "message": "quota exceeded" } });
        let err = parse_rerank_response(&body, 2).unwrap_err();
        assert!(err.contains("quota exceeded"), "got: {err}");
    }
}
