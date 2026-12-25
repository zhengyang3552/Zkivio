use serde::{Deserialize, Serialize};

pub const MODE_SYSTEM: &str = "system";
pub const MODE_NONE: &str = "none";
pub const MODE_CUSTOM: &str = "custom";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct NetworkProxySettings {
    /// `system` | `none` | `custom`.
    pub mode: String,
    /// Custom proxy URL, e.g. `http://127.0.0.1:7890` or `socks5://user:pass@host:1080`.
    /// Kept while another mode is selected so switching back does not lose it.
    pub url: String,
    /// Extra hosts that skip the custom proxy (comma, semicolon or newline separated).
    pub bypass: String,
}

impl Default for NetworkProxySettings {
    fn default() -> Self {
        Self {
            mode: MODE_SYSTEM.to_string(),
            url: String::new(),
            bypass: String::new(),
        }
    }
}

/// Backend normalization for loaded or submitted settings. A hand-edited file with an unusable
/// custom URL falls back to the system route instead of silently connecting through nothing.
pub fn sanitize(settings: &mut NetworkProxySettings) {
    settings.url = settings.url.trim().to_string();
    settings.bypass = bypass_entries(&settings.bypass).join(", ");
    if ![MODE_SYSTEM, MODE_NONE, MODE_CUSTOM].contains(&settings.mode.as_str()) {
        settings.mode = MODE_SYSTEM.to_string();
    }
    if settings.mode == MODE_CUSTOM && parse_url(&settings.url).is_err() {
        settings.mode = MODE_SYSTEM.to_string();
    }
}

/// Save-time check so an invalid custom proxy is reported instead of normalized away.
pub fn validate(settings: &NetworkProxySettings) -> Result<(), String> {
    if settings.mode.trim() == MODE_CUSTOM {
        parse_url(settings.url.trim())?;
        for entry in settings
            .bypass
            .split([',', ';', '\n', '\r', ' ', '\t'])
            .map(str::trim)
            .filter(|entry| !entry.is_empty())
        {
            if !is_safe_bypass_entry(entry) {
                return Err(format!("Invalid proxy bypass entry \"{entry}\""));
            }
        }
    }
    Ok(())
}

pub fn is_safe_bypass_entry(entry: &str) -> bool {
    !entry.starts_with("--")
        && !entry
            .chars()
            .any(|c| c.is_control() || matches!(c, '"' | '\'' | '\\' | '<' | '>' | ' ' | '\t'))
}

pub fn parse_url(raw: &str) -> Result<url::Url, String> {
    if raw.is_empty() {
        return Err("Enter a proxy address, e.g. http://127.0.0.1:7890".into());
    }
    let url = url::Url::parse(raw)
        .map_err(|_| "Invalid proxy address (expected scheme://host:port)".to_string())?;
    if !matches!(url.scheme(), "http" | "https" | "socks5" | "socks5h") {
        return Err(format!(
            "Unsupported proxy protocol \"{}\"; use http, https, socks5 or socks5h",
            url.scheme()
        ));
    }
    if url.host_str().is_none_or(str::is_empty) {
        return Err("The proxy address is missing a host".into());
    }
    if !matches!(url.path(), "" | "/") || url.query().is_some() || url.fragment().is_some() {
        return Err("A proxy address cannot contain a path or query".into());
    }
    Ok(url)
}

pub fn bypass_entries(raw: &str) -> Vec<String> {
    let mut entries: Vec<String> = Vec::new();
    for entry in raw.split([',', ';', '\n', '\r', ' ', '\t']) {
        let entry = entry.trim();
        if !entry.is_empty()
            && is_safe_bypass_entry(entry)
            && !entries.iter().any(|e| e.eq_ignore_ascii_case(entry))
        {
            entries.push(entry.to_string());
        }
    }
    entries
}
