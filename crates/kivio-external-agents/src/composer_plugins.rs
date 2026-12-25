//! Pure composer plugin item types and local icon resolution helpers shared by
//! CLI discovery caching, Codex app-server probing, and host composer plugin aggregation.

use std::fs;
use std::path::Path;
use std::time::Duration;

use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const COMPOSER_PLUGINS_CACHE_TTL: Duration = Duration::from_secs(120);
pub const COMPOSER_PLUGINS_EMPTY_TTL: Duration = Duration::from_secs(20);
const MAX_LOCAL_ICON_BYTES: u64 = 2 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ComposerPluginItem {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slug: Option<String>,
    /// `"plugin"` or `"mcp"`
    pub kind: String,
    /// `"connected"`, `"needs_auth"`, or `"disabled"`
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_dark_url: Option<String>,
    /// Optional structured mention URI (e.g. `plugin://<id>` or `app://<id>` for Codex).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mention_uri: Option<String>,
    /// `"plugins"`, `"mcp"`, or `"cli"`
    pub settings_target: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings_plugin_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_ref_id: Option<String>,
}

pub fn encode_local_icon_file(path: &Path) -> Option<String> {
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_LOCAL_ICON_BYTES {
        return None;
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let mime = match ext.as_str() {
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        _ => return None,
    };
    let bytes = fs::read(path).ok()?;
    Some(format!("data:{mime};base64,{}", STANDARD.encode(bytes)))
}

pub fn resolve_icon_candidate(raw: Option<&str>) -> Option<String> {
    let raw = raw?.trim();
    if raw.is_empty() {
        return None;
    }
    if raw.starts_with("data:image/") || raw.starts_with("https://") {
        return Some(raw.to_string());
    }
    let path = Path::new(raw);
    if path.is_absolute() {
        return encode_local_icon_file(path);
    }
    None
}

fn resolve_relative_or_abs_icon(base_dir: &Path, raw: Option<&str>) -> Option<String> {
    let raw = raw?.trim();
    if raw.is_empty() {
        return None;
    }
    if raw.starts_with("data:image/") || raw.starts_with("https://") {
        return Some(raw.to_string());
    }
    let rel = raw.strip_prefix("./").unwrap_or(raw);
    let candidate = Path::new(rel);
    if candidate.is_absolute() {
        return encode_local_icon_file(candidate);
    }
    encode_local_icon_file(&base_dir.join(candidate))
}

/// Inspects a local plugin package directory (`plugin.json` manifests + standard `assets/` paths)
/// and returns `(light_icon_data_url, dark_icon_data_url)` when found.
pub fn resolve_plugin_dir_icons(dir: &Path) -> (Option<String>, Option<String>) {
    if !dir.is_dir() {
        return (None, None);
    }
    for manifest_rel in [
        ".codex-plugin/plugin.json",
        ".claude-plugin/plugin.json",
        ".cursor-plugin/plugin.json",
        "plugin.json",
    ] {
        let manifest_path = dir.join(manifest_rel);
        if let Ok(raw) = fs::read_to_string(&manifest_path) {
            if let Ok(json) = serde_json::from_str::<Value>(&raw) {
                let iface = json.get("interface").unwrap_or(&json);
                let light = resolve_relative_or_abs_icon(
                    dir,
                    iface.get("composerIcon").and_then(Value::as_str),
                )
                .or_else(|| {
                    resolve_relative_or_abs_icon(dir, iface.get("logo").and_then(Value::as_str))
                })
                .or_else(|| {
                    resolve_relative_or_abs_icon(dir, json.get("icon").and_then(Value::as_str))
                })
                .or_else(|| {
                    resolve_relative_or_abs_icon(dir, json.get("logo").and_then(Value::as_str))
                });
                let dark = resolve_relative_or_abs_icon(
                    dir,
                    iface.get("logoDark").and_then(Value::as_str),
                )
                .or_else(|| {
                    resolve_relative_or_abs_icon(dir, json.get("logoDark").and_then(Value::as_str))
                });
                if light.is_some() {
                    return (light, dark);
                }
            }
        }
    }

    let light = [
        "assets/composerIcon.svg",
        "assets/composer-icon.svg",
        "assets/composer-icon.png",
        "assets/icon.svg",
        "assets/icon.png",
        "assets/logo.svg",
        "assets/logo.png",
        "assets/app-icon.png",
        "icon.svg",
        "icon.png",
        "logo.svg",
        "logo.png",
    ]
    .iter()
    .find_map(|rel| encode_local_icon_file(&dir.join(rel)))
    .or_else(|| {
        let sub_root = dir.join("plugins");
        let entries = fs::read_dir(sub_root).ok()?;
        for entry in entries.flatten() {
            let sub = entry.path();
            if !sub.is_dir() {
                continue;
            }
            for rel in [
                "assets/composerIcon.svg",
                "assets/composer-icon.svg",
                "assets/icon.svg",
                "assets/icon.png",
                "assets/logo.svg",
                "assets/logo.png",
            ] {
                if let Some(encoded) = encode_local_icon_file(&sub.join(rel)) {
                    return Some(encoded);
                }
            }
            if let Ok(files) = fs::read_dir(sub.join("assets")) {
                for f in files.flatten() {
                    if let Some(encoded) = encode_local_icon_file(&f.path()) {
                        return Some(encoded);
                    }
                }
            }
        }
        None
    });
    let dark = [
        "assets/logo-dark.svg",
        "assets/logo-dark.png",
        "assets/logoDark.svg",
        "assets/logoDark.png",
    ]
    .iter()
    .find_map(|rel| encode_local_icon_file(&dir.join(rel)));
    (light, dark)
}
