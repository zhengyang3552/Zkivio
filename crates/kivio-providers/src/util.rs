//! Pure provider/endpoint helper utilities shared inside `kivio-providers`.

/// 判断 provider 是否支持 `thinking` 字段。
/// DeepSeek、Kimi 和智谱官方 API 支持该字段；
/// 第三方代理（OpenRouter / 反代）做严格校验时会以 400 拒绝整个请求。
pub fn provider_supports_thinking_field(base_url: &str) -> bool {
    reqwest::Url::parse(base_url).ok().is_some_and(|url| {
        matches!(
            url.host_str(),
            Some(
                "api.deepseek.com"
                    | "api.moonshot.cn"
                    | "api.moonshot.ai"
                    | "api.z.ai"
                    | "open.bigmodel.cn"
            )
        )
    })
}

/// 是否官方 DeepSeek API 主机（`api.deepseek.com`）。
/// 中转 / 文档站不算：hosted `web_search` 只在这条线上可靠。
pub fn is_official_deepseek_api(base_url: &str) -> bool {
    let lower = base_url.trim().to_ascii_lowercase();
    let host = lower
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or(lower.as_str());
    let host = host.split('/').next().unwrap_or(host);
    let host = host.rsplit('@').next().unwrap_or(host);
    let host = host.split(':').next().unwrap_or(host);
    host == "api.deepseek.com"
}

/// 官方 DeepSeek 的 Anthropic / Claude 协议端点（`https://api.deepseek.com/anthropic`）。
pub fn is_official_deepseek_anthropic_api(base_url: &str) -> bool {
    if !is_official_deepseek_api(base_url) {
        return false;
    }
    let lower = base_url.trim().to_ascii_lowercase();
    let rest = lower
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or(lower.as_str());
    let path = rest.split_once('/').map(|(_, path)| path).unwrap_or("");
    path == "anthropic" || path.starts_with("anthropic/")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn official_deepseek_api_matches_host_only() {
        assert!(is_official_deepseek_api("https://api.deepseek.com"));
        assert!(is_official_deepseek_api("https://api.deepseek.com/v1"));
        assert!(is_official_deepseek_api(
            "https://api.deepseek.com/anthropic"
        ));
        assert!(!is_official_deepseek_api("https://docs.deepseek.com"));
        assert!(!is_official_deepseek_api(
            "https://relay.example/deepseek.com/v1"
        ));
        assert!(!is_official_deepseek_api("https://api.openai.com/v1"));
    }

    #[test]
    fn official_deepseek_anthropic_api_matches_path() {
        assert!(is_official_deepseek_anthropic_api(
            "https://api.deepseek.com/anthropic"
        ));
        assert!(is_official_deepseek_anthropic_api(
            "https://api.deepseek.com/anthropic/v1"
        ));
        assert!(!is_official_deepseek_anthropic_api(
            "https://api.deepseek.com/v1"
        ));
        assert!(!is_official_deepseek_anthropic_api(
            "https://api.anthropic.com"
        ));
    }
}
