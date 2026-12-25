use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContextUsageSegment {
    pub id: String,
    pub label: String,
    pub estimated_tokens: usize,
    /// Serialized/content UTF-16 length; independent of provider token usage.
    #[serde(default)]
    pub chars: usize,
    #[serde(default)]
    pub color: Option<String>,
}

/// Display measurement taken from one prepared main request.
/// Sequence and lifecycle decide whether it may replace an older snapshot.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ContextRequestMeasurement {
    #[serde(default)]
    pub seq: u64,
    #[serde(default)]
    pub lifecycle_id: u64,
    #[serde(default)]
    pub request_id: String,
    #[serde(default)]
    pub provider_id: String,
    #[serde(default)]
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reported_tokens: Option<u64>,
    #[serde(default)]
    pub segments: Vec<ContextUsageSegment>,
}

/// In-process measurement. Higher `seq` wins over anything already on disk.
#[derive(Debug, Clone, Default)]
pub struct LiveContextMeasurement {
    pub seq: u64,
    pub lifecycle_id: u64,
    pub request_id: String,
    pub message_id: String,
    pub provider_id: String,
    pub model: String,
    pub reported_tokens: Option<u64>,
    pub segments: Vec<ContextUsageSegment>,
    /// Last coherent report while the bound request is waiting for its own usage.
    /// Pending categories must never be paired with the previous request's total.
    pub last_reported: Option<ContextRequestMeasurement>,
    /// Complete cache pairs produced by the in-flight reply, not the conversation total.
    pub run_cache: Option<(u64, u64)>,
    /// Categories for this request were already attached to one usage report.
    pub categories_published: bool,
    /// This bind has received its own provider report.
    pub report_received: bool,
}

impl LiveContextMeasurement {
    pub fn stored(&self) -> ContextRequestMeasurement {
        if self.reported_tokens.is_none() {
            if let Some(previous) = self.last_reported.as_ref().filter(|previous| {
                previous.lifecycle_id == self.lifecycle_id
                    && previous.provider_id == self.provider_id
                    && previous.model == self.model
            }) {
                return ContextRequestMeasurement {
                    seq: self.seq,
                    ..previous.clone()
                };
            }
        }
        ContextRequestMeasurement {
            seq: self.seq,
            lifecycle_id: self.lifecycle_id,
            request_id: self.request_id.clone(),
            provider_id: self.provider_id.clone(),
            model: self.model.clone(),
            reported_tokens: self.reported_tokens,
            segments: self.segments.clone(),
        }
    }
}
