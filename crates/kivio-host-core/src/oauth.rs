use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OAuthConfig {
    pub provider: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_id: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub requires_reauthorization: bool,
    /// Runtime-only account project, loaded from the local JSON credential store.
    #[serde(skip)]
    pub project_id: Option<String>,
}

pub fn is_antigravity_oauth_provider(oauth: Option<&OAuthConfig>) -> bool {
    oauth.is_some_and(|cfg| cfg.provider == "antigravity")
}

pub fn antigravity_model_includes_effort(model: &str) -> bool {
    model.trim().rsplit_once('-').is_some_and(|(_, suffix)| {
        matches!(
            suffix.to_ascii_lowercase().as_str(),
            "low" | "medium" | "high" | "xhigh"
        )
    })
}
