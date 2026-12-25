//! 连接器：目录化 + 一键授权的外部数据源接入。
//!
//! Token 连接沿用设置保存入口；OAuth 在这里负责发现、已注册应用 / DCR、
//! PKCE、浏览器回调与 token 刷新。没有自动注册的服务须提供自己的应用身份。

pub mod github_device;
pub mod oauth;

use std::{collections::HashMap, sync::Mutex};

use kivio_host_core::settings::ChatMcpServer;
use tokio::sync::watch;

/// One authorization per initiating window. Dropping an operation removes its handle.
#[derive(Default)]
pub struct OAuthFlows(Mutex<HashMap<String, (String, watch::Sender<bool>)>>);

struct OAuthFlow<'a> {
    owner: &'a OAuthFlows,
    window: String,
    request: String,
}

impl OAuthFlows {
    pub fn cancel_window(&self, window: &str) {
        if let Some((_, sender)) = self.0.lock().unwrap().remove(window) {
            let _ = sender.send(true);
        }
    }

    fn begin(&self, window: &str, request: &str) -> (OAuthFlow<'_>, watch::Receiver<bool>) {
        let (sender, receiver) = watch::channel(false);
        if let Some((_, previous)) = self
            .0
            .lock()
            .unwrap()
            .insert(window.into(), (request.into(), sender))
        {
            let _ = previous.send(true);
        }
        (
            OAuthFlow {
                owner: self,
                window: window.into(),
                request: request.into(),
            },
            receiver,
        )
    }

    pub fn cancel(&self, window: &str, request: &str) {
        if let Some((current, sender)) = self.0.lock().unwrap().get(window) {
            if current == request {
                let _ = sender.send(true);
            }
        }
    }
}

impl Drop for OAuthFlow<'_> {
    fn drop(&mut self) {
        let mut flows = self.owner.0.lock().unwrap();
        if flows
            .get(&self.window)
            .is_some_and(|(request, _)| request == &self.request)
        {
            flows.remove(&self.window);
        }
    }
}

/// 内置 OAuth 连接器目录：catalog_id → (展示名, MCP resource URL)。
/// 与前端 `connectorCatalog.ts` 中 authKind:'oauth' 的项保持一致。
pub fn builtin_oauth_url(catalog_id: &str) -> Option<(&'static str, &'static str)> {
    match catalog_id {
        "notion" => Some(("Notion", "https://mcp.notion.com/mcp")),
        "github" => Some(("GitHub", github_device::RESOURCE)),
        _ => None,
    }
}

/// 跑一次完整 OAuth 流程，返回物化好的 ChatMcpServer。
#[allow(clippy::too_many_arguments)]
pub async fn connect_oauth_connector(
    http: &reqwest::Client,
    flows: &OAuthFlows,
    window_label: &str,
    catalog_id: Option<String>,
    url: Option<String>,
    name: Option<String>,
    client: Option<oauth::OAuthClientConfig>,
    request_id: String,
    on_device_prompt: impl FnOnce(github_device::DevicePrompt) -> Result<(), String>,
    open_url: impl FnOnce(String) -> Result<(), String>,
) -> Result<ChatMcpServer, String> {
    if request_id.is_empty() || request_id.len() > 128 {
        return Err("Invalid OAuth request id".into());
    }
    let catalog_id = catalog_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let builtin = catalog_id.and_then(builtin_oauth_url);
    let resource_url = builtin
        .map(|(_, url)| url)
        .or_else(|| url.as_deref().map(str::trim).filter(|s| !s.is_empty()))
        .ok_or_else(|| "OAuth connector requires a catalog id or URL".to_string())?;
    let display_name = builtin
        .map(|(name, _)| name)
        .or_else(|| name.as_deref().map(str::trim).filter(|s| !s.is_empty()))
        .or(catalog_id)
        .unwrap_or("Custom Connector");
    let connector_id = catalog_id
        .map(str::to_string)
        .unwrap_or_else(|| format!("custom-{}", slugify(display_name)));
    let (_flow, mut cancelled) = flows.begin(window_label, &request_id);
    let operation = async {
        if github_device::is_resource(resource_url)
            && client
                .as_ref()
                .is_none_or(|c| c.client_id.trim().is_empty())
        {
            github_device::connect(http, &connector_id, display_name, resource_url, |prompt| {
                let uri = prompt.verification_uri.clone();
                on_device_prompt(prompt)?;
                open_url(uri)
            })
            .await
        } else {
            oauth::run_oauth_connect(
                http,
                &connector_id,
                display_name,
                resource_url,
                client.as_ref(),
                open_url,
            )
            .await
        }
    };
    tokio::select! {
        biased;
        _ = cancelled.changed() => Err("OAUTH_CANCELLED".into()),
        result = operation => result,
    }
}

/// 与前端 `slugify` 对齐：转小写、非字母数字折叠为连字符、去首尾连字符；空则 "custom"。
pub fn slugify(name: &str) -> String {
    let mut slug = String::new();
    let mut prev_dash = false;
    for ch in name.trim().to_lowercase().chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch);
            prev_dash = false;
        } else if !prev_dash {
            slug.push('-');
            prev_dash = true;
        }
    }
    let trimmed = slug.trim_matches('-').to_string();
    if trimmed.is_empty() {
        "custom".to_string()
    } else {
        trimmed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugify_matches_frontend() {
        assert_eq!(slugify("My Server"), "my-server");
        assert_eq!(slugify("  Acme!! Corp  "), "acme-corp");
        assert_eq!(slugify("***"), "custom");
        assert_eq!(slugify(""), "custom");
    }

    #[test]
    fn builtin_oauth_url_known_and_unknown() {
        assert!(builtin_oauth_url("notion").is_some());
        assert_eq!(
            builtin_oauth_url("github"),
            Some(("GitHub", github_device::RESOURCE))
        );
        assert!(builtin_oauth_url("unknown").is_none());
    }

    #[test]
    fn cancellation_is_scoped_and_old_cleanup_does_not_remove_a_new_flow() {
        let flows = OAuthFlows::default();
        let (old, old_cancelled) = flows.begin("chat", "old");
        let (current, current_cancelled) = flows.begin("chat", "current");
        assert!(*old_cancelled.borrow());
        drop(old);
        flows.cancel("other-window", "current");
        flows.cancel("chat", "old");
        assert!(!*current_cancelled.borrow());
        flows.cancel("chat", "current");
        assert!(*current_cancelled.borrow());
        drop(current);
        assert!(flows.0.lock().unwrap().is_empty());
    }

    #[test]
    fn closing_the_window_cancels_its_authorization() {
        let flows = OAuthFlows::default();
        let (_flow, cancelled) = flows.begin("chat", "request");
        flows.cancel_window("chat");
        assert!(*cancelled.borrow());
        assert!(flows.0.lock().unwrap().is_empty());
    }
}
