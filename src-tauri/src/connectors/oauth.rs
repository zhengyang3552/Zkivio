//! 远程 MCP 的 OAuth 授权（PKCE + 已注册应用 / DCR + loopback 回调）。
//!
//! 流程：发现授权服务器 → 使用已注册应用或 DCR 注册 → 生成 PKCE → 起 loopback 监听并开浏览器
//! 授权 → 拿 code 换 token → 物化成带 Authorization header 的 ChatMcpServer。
//!
//! 设计原则：把"判断/构造"做成纯函数（可单测，不碰网络/时间/IO），IO 与时间只在
//! 薄薄一层 async 函数里。`StreamableHttpMcpClient` 不变（仍只发 header）；token 刷新
//! 的纯逻辑（是否需要刷新、刷新请求体）也放在这里供 manager 复用。

use std::collections::HashMap;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::{
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
    Engine as _,
};
use rand::Rng;
use sha2::{Digest, Sha256};
#[cfg(feature = "desktop")]
use tauri::AppHandle;
#[cfg(feature = "desktop")]
use tauri_plugin_shell::ShellExt;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::time::timeout;

use crate::settings::{ChatMcpServer, ConnectorAuth};

/// 发现 / DCR / token 单次请求的网络超时。
const DISCOVERY_TIMEOUT: Duration = Duration::from_secs(10);
/// 探测资源服务器 401 `WWW-Authenticate` 的超时（快速失败后回退 well-known）。
const CHALLENGE_PROBE_TIMEOUT: Duration = Duration::from_secs(4);
/// loopback 回调单个 TCP 连接的读超时（避免浏览器 speculative preconnect 死等）。
const CALLBACK_SOCKET_READ_TIMEOUT: Duration = Duration::from_secs(2);
/// 等待用户在浏览器完成授权的整体超时。
const CALLBACK_TIMEOUT: Duration = Duration::from_secs(300);
/// access_token 还剩多少秒内将过期就提前刷新（避免临界值连接失败）。
pub const REFRESH_LEEWAY_SECS: i64 = 60;
/// 授权服务器没给 `expires_in` 时的保守寿命。多数 OAuth access token 是 1h；
/// 写成绝对时间后 `needs_refresh` 才能在 401 之前换票，而不是等握手失败。
pub const DEFAULT_ACCESS_TOKEN_SECS: i64 = 3600;

/// 授权服务器元数据（从 well-known 发现得到）。
#[derive(Debug, Clone)]
pub struct AuthServerMetadata {
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    pub registration_endpoint: Option<String>,
    pub device_authorization_endpoint: Option<String>,
    pub scopes_supported: Vec<String>,
    /// OIDC userinfo 端点（若 metadata 提供）。token 响应缺账户信息时可用它兜底取 email/name。
    pub userinfo_endpoint: Option<String>,
    /// 服务器声明的 token 端点客户端认证方式（RFC 8414 `token_endpoint_auth_methods_supported`）。
    pub token_endpoint_auth_methods_supported: Vec<String>,
}

/// OAuth token endpoint 客户端认证方式（RFC 7591 / RFC 8414 / OAuth 2.1）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenEndpointAuthMethod {
    None,
    ClientSecretPost,
    ClientSecretBasic,
}

impl TokenEndpointAuthMethod {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::ClientSecretPost => "client_secret_post",
            Self::ClientSecretBasic => "client_secret_basic",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "none" => Some(Self::None),
            "client_secret_post" => Some(Self::ClientSecretPost),
            "client_secret_basic" => Some(Self::ClientSecretBasic),
            _ => None,
        }
    }
}

/// 解析后的 OAuth 客户端身份（来自预注册应用或 RFC 7591 动态注册）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedOAuthClient {
    pub client_id: String,
    pub client_secret: Option<String>,
    pub token_endpoint_auth_method: TokenEndpointAuthMethod,
    /// `true` 表示来自本次 RFC 7591 动态注册，重新授权时不应作为静态应用复用。
    pub dynamically_registered: bool,
}

/// Optional application registered with the authorization server out of band.
#[derive(Clone, Default, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct OAuthClientConfig {
    pub client_id: String,
    pub client_secret: Option<String>,
    pub scopes: Option<Vec<String>>,
    pub redirect_uri: Option<String>,
}

/// PKCE 一对：verifier 发往 token 端点，challenge 发往 authorize 端点。
#[derive(Debug, Clone)]
pub struct PkcePair {
    pub verifier: String,
    pub challenge: String,
}

// ============================ 纯函数（可单测，无 IO） ============================

/// 生成 PKCE：code_verifier 为 43–128 个 unreserved 字符；
/// code_challenge = base64url-nopad(SHA256(verifier))，method S256。
pub fn generate_pkce() -> PkcePair {
    const UNRESERVED: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-._~";
    let mut rng = rand::thread_rng();
    // 取 64 字符（落在 43–128 区间）。
    let verifier: String = (0..64)
        .map(|_| {
            let idx = rng.gen_range(0..UNRESERVED.len());
            UNRESERVED[idx] as char
        })
        .collect();
    let challenge = pkce_challenge(&verifier);
    PkcePair {
        verifier,
        challenge,
    }
}

/// 由 verifier 算 S256 challenge（独立纯函数，便于断言已知向量）。
pub fn pkce_challenge(verifier: &str) -> String {
    let digest = Sha256::digest(verifier.as_bytes());
    URL_SAFE_NO_PAD.encode(digest)
}

/// 从 401 `WWW-Authenticate: Bearer ...` 提取的挑战参数（RFC 9728）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WwwAuthenticateChallenge {
    pub resource_metadata: Option<String>,
    pub scopes: Vec<String>,
}

/// 解析后的 Protected Resource Metadata（RFC 9728）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProtectedResourceMetadata {
    pub authorization_server: String,
    pub scopes_supported: Vec<String>,
}

/// 判断 URL 是否是合法的 `http://` 或 `https://` URL（阻断 `file://`、`javascript:`、自定义协议）。
pub fn is_valid_http_url(raw: &str) -> bool {
    url::Url::parse(raw.trim())
        .ok()
        .is_some_and(|url| matches!(url.scheme(), "https" | "http") && url.host_str().is_some())
}

/// 判断 URL 是否是 loopback `http://`（`127.0.0.1` / `localhost` / `[::1]`）。
fn is_loopback_http(url: &url::Url) -> bool {
    url.scheme() == "http"
        && matches!(
            url.host_str()
                .map(|host| host.to_ascii_lowercase())
                .as_deref(),
            Some("127.0.0.1" | "localhost" | "::1" | "[::1]")
        )
}

/// 敏感 OAuth 端点（token / registration / userinfo / protected-resource）仅允许 HTTPS 或本机回环 HTTP。
pub fn is_valid_secure_oauth_endpoint(raw: &str) -> bool {
    url::Url::parse(raw.trim()).ok().is_some_and(|url| {
        url.host_str().is_some() && (url.scheme() == "https" || is_loopback_http(&url))
    })
}

/// 解析 `WWW-Authenticate` 响应头里的 Bearer `resource_metadata` 与 `scope` 参数。
pub fn parse_www_authenticate(header: &str) -> Option<WwwAuthenticateChallenge> {
    let lower = header.to_ascii_lowercase();
    let bearer_pos = lower.find("bearer")?;
    let after_bearer = &header[bearer_pos + "bearer".len()..];
    if !after_bearer
        .chars()
        .next()
        .is_some_and(|ch| ch.is_ascii_whitespace())
    {
        return None;
    }

    let mut out = WwwAuthenticateChallenge::default();
    let bytes = after_bearer.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && (bytes[i].is_ascii_whitespace() || bytes[i] == b',') {
            i += 1;
        }
        let key_start = i;
        while i < bytes.len() && !matches!(bytes[i], b'=' | b',' | b' ' | b'\t') {
            i += 1;
        }
        let key = after_bearer[key_start..i].trim();
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if key.is_empty() || i >= bytes.len() || bytes[i] != b'=' {
            // Skip past next comma or whitespace (e.g. a subsequent auth scheme challenge).
            while i < bytes.len() && bytes[i] != b',' {
                i += 1;
            }
            continue;
        }
        i += 1; // consume '='
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let value = if i < bytes.len() && bytes[i] == b'"' {
            i += 1;
            let mut buf = String::new();
            while i < bytes.len() {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    buf.push(bytes[i + 1] as char);
                    i += 2;
                } else if bytes[i] == b'"' {
                    i += 1;
                    break;
                } else {
                    buf.push(bytes[i] as char);
                    i += 1;
                }
            }
            buf
        } else {
            let val_start = i;
            while i < bytes.len() && !matches!(bytes[i], b',' | b' ' | b'\t') {
                i += 1;
            }
            after_bearer[val_start..i].to_string()
        };

        if key.eq_ignore_ascii_case("resource_metadata") {
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                out.resource_metadata = Some(trimmed.to_string());
            }
        } else if key.eq_ignore_ascii_case("scope") {
            out.scopes = value
                .split_whitespace()
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect();
        }
    }

    if out.resource_metadata.is_some() || !out.scopes.is_empty() {
        Some(out)
    } else {
        None
    }
}

/// 校验 RFC 9728 `resource` 字段是否匹配目标资源 URL（同 origin 且路径匹配或为前缀）。
fn protected_resource_matches(claimed_resource: &str, target_resource_url: &str) -> bool {
    let (Ok(claimed), Ok(target)) = (
        url::Url::parse(claimed_resource.trim()),
        url::Url::parse(target_resource_url.trim()),
    ) else {
        return false;
    };
    if claimed.scheme() != target.scheme()
        || claimed.host_str().map(str::to_ascii_lowercase)
            != target.host_str().map(str::to_ascii_lowercase)
        || claimed.port_or_known_default() != target.port_or_known_default()
    {
        return false;
    }
    let claimed_path = claimed.path().trim_end_matches('/');
    let target_path = target.path().trim_end_matches('/');
    if claimed_path.is_empty() || claimed_path == target_path {
        return true;
    }
    target_path
        .strip_prefix(claimed_path)
        .is_some_and(|rest| rest.starts_with('/'))
}

/// 解析 protected-resource metadata，取第一个合法的 authorization server URL 与资源 scopes。
pub fn parse_protected_resource_metadata(
    value: &serde_json::Value,
    resource_url: &str,
) -> Option<ProtectedResourceMetadata> {
    if let Some(claimed_resource) = value.get("resource").and_then(|v| v.as_str()) {
        if !protected_resource_matches(claimed_resource, resource_url) {
            return None;
        }
    }
    let authorization_server = parse_authorization_server(value)?;
    if !is_valid_secure_oauth_endpoint(&authorization_server) {
        return None;
    }
    let scopes_supported = value
        .get("scopes_supported")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(|s| s.trim().to_string()))
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    Some(ProtectedResourceMetadata {
        authorization_server,
        scopes_supported,
    })
}

/// 解析 protected-resource metadata，取第一个 authorization server URL。
pub fn parse_authorization_server(value: &serde_json::Value) -> Option<String> {
    value
        .get("authorization_servers")
        .and_then(|v| v.as_array())
        .and_then(|arr| arr.first())
        .and_then(|v| v.as_str())
        .map(|s| s.trim().trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty())
}

/// 解析 authorization-server / openid-configuration metadata。
pub fn parse_auth_server_metadata(value: &serde_json::Value) -> Option<AuthServerMetadata> {
    let authorization_endpoint = value
        .get("authorization_endpoint")
        .and_then(|v| v.as_str())?
        .trim()
        .to_string();
    let token_endpoint = value
        .get("token_endpoint")
        .and_then(|v| v.as_str())?
        .trim()
        .to_string();
    if !is_valid_http_url(&authorization_endpoint)
        || !is_valid_secure_oauth_endpoint(&token_endpoint)
    {
        return None;
    }
    if let Some(methods) = value
        .get("code_challenge_methods_supported")
        .and_then(|v| v.as_array())
    {
        let parsed: Vec<&str> = methods.iter().filter_map(|v| v.as_str()).collect();
        if !parsed.is_empty() && !parsed.iter().any(|m| *m == "S256") {
            return None;
        }
    }
    let registration_endpoint = value
        .get("registration_endpoint")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| is_valid_secure_oauth_endpoint(s));
    let scopes_supported = value
        .get("scopes_supported")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(|s| s.trim().to_string()))
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let token_endpoint_auth_methods_supported = value
        .get("token_endpoint_auth_methods_supported")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(|s| s.trim().to_string()))
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    Some(AuthServerMetadata {
        authorization_endpoint,
        token_endpoint,
        registration_endpoint,
        device_authorization_endpoint: value
            .get("device_authorization_endpoint")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| is_valid_secure_oauth_endpoint(s)),
        scopes_supported,
        userinfo_endpoint: value
            .get("userinfo_endpoint")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| is_valid_secure_oauth_endpoint(s)),
        token_endpoint_auth_methods_supported,
    })
}

/// 按授权服务器元数据选择 DCR 请求里的 `token_endpoint_auth_method`。
///
/// 原生桌面客户端默认优先走公有客户端（`none` + PKCE）；当服务器显式声明
/// `token_endpoint_auth_methods_supported` 且不包含 `none`（例如 Supabase / Figma 仅支持
/// `client_secret_basic` / `client_secret_post`）时，改为请求受支持的机密客户端认证方式。
pub fn choose_dcr_auth_method(supported_methods: &[String]) -> TokenEndpointAuthMethod {
    if supported_methods.is_empty() || supported_methods.iter().any(|m| m == "none") {
        return TokenEndpointAuthMethod::None;
    }
    if supported_methods.iter().any(|m| m == "client_secret_post") {
        return TokenEndpointAuthMethod::ClientSecretPost;
    }
    if supported_methods.iter().any(|m| m == "client_secret_basic") {
        return TokenEndpointAuthMethod::ClientSecretBasic;
    }
    TokenEndpointAuthMethod::None
}

/// 根据是否持有 `client_secret`、DCR 响应返回的认证方式及服务器支持列表，
/// 决定向 token 端点交换 / 刷新令牌时采用的客户端认证方式。
pub fn select_token_endpoint_auth_method(
    has_client_secret: bool,
    registered_method: Option<TokenEndpointAuthMethod>,
    supported_methods: &[String],
) -> TokenEndpointAuthMethod {
    if !has_client_secret {
        return TokenEndpointAuthMethod::None;
    }
    match registered_method {
        Some(TokenEndpointAuthMethod::ClientSecretBasic) => {
            TokenEndpointAuthMethod::ClientSecretBasic
        }
        Some(TokenEndpointAuthMethod::ClientSecretPost) => {
            TokenEndpointAuthMethod::ClientSecretPost
        }
        Some(TokenEndpointAuthMethod::None) | None => {
            if supported_methods.iter().any(|m| m == "client_secret_post") {
                TokenEndpointAuthMethod::ClientSecretPost
            } else if supported_methods.iter().any(|m| m == "client_secret_basic") {
                TokenEndpointAuthMethod::ClientSecretBasic
            } else {
                TokenEndpointAuthMethod::ClientSecretPost
            }
        }
    }
}

/// 刷新令牌时由持久化记录还原认证方式；旧配置未记录 `token_endpoint_auth_method` 时，
/// 有 `client_secret` 默认沿用 `client_secret_post` 以保持向后兼容。
pub fn resolve_stored_auth_method(
    has_client_secret: bool,
    stored_method: Option<&str>,
) -> TokenEndpointAuthMethod {
    if !has_client_secret {
        return TokenEndpointAuthMethod::None;
    }
    match stored_method.and_then(TokenEndpointAuthMethod::parse) {
        Some(TokenEndpointAuthMethod::ClientSecretBasic) => {
            TokenEndpointAuthMethod::ClientSecretBasic
        }
        Some(TokenEndpointAuthMethod::ClientSecretPost)
        | Some(TokenEndpointAuthMethod::None)
        | None => TokenEndpointAuthMethod::ClientSecretPost,
    }
}

/// 解析 RFC 7591 动态客户端注册响应，保留服务端下发的 `client_secret` 与
/// `token_endpoint_auth_method`。
pub fn parse_dcr_response(
    value: &serde_json::Value,
    supported_methods: &[String],
) -> Result<ResolvedOAuthClient, String> {
    let client_id = non_empty(str_field(value, "client_id"))
        .ok_or_else(|| "DCR response missing client_id".to_string())?;
    let client_secret = value
        .get("client_secret")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string);
    let registered_method = value
        .get("token_endpoint_auth_method")
        .and_then(|v| v.as_str())
        .and_then(TokenEndpointAuthMethod::parse);
    let token_endpoint_auth_method = select_token_endpoint_auth_method(
        client_secret.is_some(),
        registered_method,
        supported_methods,
    );
    Ok(ResolvedOAuthClient {
        client_id,
        client_secret,
        token_endpoint_auth_method,
        dynamically_registered: true,
    })
}

/// 构造 RFC 6749 §2.3.1 的 HTTP Basic 认证头（先做 `application/x-www-form-urlencoded` 编码，
/// 再以 `:` 拼接做标准 Base64 编码）。
pub fn build_client_secret_basic_header(client_id: &str, client_secret: &str) -> String {
    let encoded_id: String = form_urlencoded::byte_serialize(client_id.as_bytes()).collect();
    let encoded_secret: String =
        form_urlencoded::byte_serialize(client_secret.as_bytes()).collect();
    let credentials = format!("{encoded_id}:{encoded_secret}");
    format!("Basic {}", STANDARD.encode(credentials.as_bytes()))
}

/// 将客户端认证凭据写入 token 请求（表单字段与可选 `Authorization: Basic` 头）。
/// 遵循 RFC 6749 §2.3：采用 `client_secret_basic` 时只在请求头传凭据，不在表单体重复写入。
pub fn apply_token_client_auth(
    form: &mut Vec<(String, String)>,
    client_id: Option<&str>,
    client_secret: Option<&str>,
    auth_method: TokenEndpointAuthMethod,
) -> Option<String> {
    let client_id = client_id.map(str::trim).filter(|v| !v.is_empty());
    let client_secret = client_secret.filter(|v| !v.trim().is_empty());

    match (auth_method, client_id, client_secret) {
        (TokenEndpointAuthMethod::ClientSecretBasic, Some(id), Some(secret)) => {
            Some(build_client_secret_basic_header(id, secret))
        }
        (
            TokenEndpointAuthMethod::ClientSecretPost | TokenEndpointAuthMethod::ClientSecretBasic,
            id,
            Some(secret),
        ) => {
            if let Some(id) = id {
                form.push(("client_id".to_string(), id.to_string()));
            }
            form.push(("client_secret".to_string(), secret.to_string()));
            None
        }
        (_, id, _) => {
            if let Some(id) = id {
                form.push(("client_id".to_string(), id.to_string()));
            }
            None
        }
    }
}

/// 将解析出的客户端凭据与认证方式写入 `ConnectorAuth`，供后续 token 刷新与重新授权使用。
pub fn apply_resolved_client_auth(
    auth: &mut ConnectorAuth,
    resolved: &ResolvedOAuthClient,
    registered_redirect: Option<&str>,
) {
    auth.client_secret = resolved.client_secret.clone();
    auth.token_endpoint_auth_method =
        Some(resolved.token_endpoint_auth_method.as_str().to_string());
    auth.dynamic_client = resolved.dynamically_registered;
    auth.redirect_uri = registered_redirect.map(str::to_string);
}

/// 由 resource URL 推导发现起点的 origin（scheme://host[:port]）与 path。
pub fn split_origin_and_path(resource_url: &str) -> Result<(String, String), String> {
    let parsed =
        url::Url::parse(resource_url).map_err(|err| format!("Invalid connector URL: {err}"))?;
    let scheme = parsed.scheme();
    let host = parsed
        .host_str()
        .ok_or_else(|| "Connector URL has no host".to_string())?;
    let origin = match parsed.port() {
        Some(port) => format!("{scheme}://{host}:{port}"),
        None => format!("{scheme}://{host}"),
    };
    let path = parsed.path().trim_end_matches('/').to_string();
    Ok((origin, path))
}

/// 候选的 protected-resource well-known URL 列表（带 path 变体优先，再回退根）。
pub fn protected_resource_well_known_urls(origin: &str, path: &str) -> Vec<String> {
    let mut urls = Vec::new();
    if !path.is_empty() {
        urls.push(format!(
            "{origin}/.well-known/oauth-protected-resource{path}"
        ));
    }
    urls.push(format!("{origin}/.well-known/oauth-protected-resource"));
    urls
}

/// 候选的 authorization-server metadata well-known URL（标准在前，OIDC 回退在后）。
pub fn auth_server_well_known_urls(auth_server: &str) -> Vec<String> {
    let base = auth_server.trim_end_matches('/');
    let Ok((origin, path)) = split_origin_and_path(base) else {
        return Vec::new();
    };
    let mut urls = vec![format!(
        "{origin}/.well-known/oauth-authorization-server{path}"
    )];
    if !path.is_empty() {
        urls.push(format!("{origin}/.well-known/openid-configuration{path}"));
    }
    urls.push(format!("{base}/.well-known/openid-configuration"));
    if !path.is_empty() {
        // Retain the old non-standard discovery location as a last fallback.
        urls.push(format!("{base}/.well-known/oauth-authorization-server"));
    }
    urls
}

/// RFC 8707 的 resource indicator：这次授权/这枚 token 是**给哪个 MCP 服务器**用的。
///
/// MCP 规范（2025-06-18 起）原文是 MUST，而且是「不管授权服务器支持不支持都必须发」：
/// > MCP clients MUST implement Resource Indicators for OAuth 2.0 as defined in RFC 8707 …
/// > MUST be included in both authorization requests and token requests … MCP clients MUST send
/// > this parameter regardless of whether authorization servers support it.
///
/// 不发的代价不只是「不合规」：拿到的 token 没有 audience 绑定，规范专门有一节
/// *Access Token Privilege Restriction* 讲这正是跨服务重用 token 的攻击面。
///
/// 规范化：**显式**去掉 fragment（RFC 9728 明确禁止）并把 host 转小写，其余原样保留。
/// host 小写其实 `url` crate 解析时就顺手做了，这里再做一次是为了**不依赖那个顺带行为**
/// —— 哪天有人把这里换成纯字符串处理，规范化就会静默丢掉。
pub fn canonical_resource_indicator(resource_url: &str) -> Result<String, String> {
    let mut url = url::Url::parse(resource_url.trim())
        .map_err(|err| format!("Invalid MCP resource URL: {err}"))?;
    url.set_fragment(None);
    if let Some(host) = url.host_str().map(str::to_ascii_lowercase) {
        url.set_host(Some(&host))
            .map_err(|err| format!("Invalid MCP resource host: {err}"))?;
    }
    Ok(url.to_string())
}

/// 构造 authorize URL（含 PKCE / state / scope / RFC 8707 resource）。
pub fn build_authorize_url(
    authorization_endpoint: &str,
    client_id: &str,
    redirect_uri: &str,
    state: &str,
    challenge: &str,
    scopes: &[String],
    resource: &str,
) -> Result<String, String> {
    let mut url = url::Url::parse(authorization_endpoint.trim())
        .map_err(|err| format!("Invalid authorization endpoint: {err}"))?;
    if !matches!(url.scheme(), "https" | "http") || url.host_str().is_none() {
        return Err(
            "Invalid authorization endpoint: only http:// and https:// URLs are allowed".into(),
        );
    }
    {
        let mut query = url.query_pairs_mut();
        query.append_pair("response_type", "code");
        query.append_pair("client_id", client_id);
        query.append_pair("redirect_uri", redirect_uri);
        query.append_pair("state", state);
        query.append_pair("code_challenge", challenge);
        query.append_pair("code_challenge_method", "S256");
        if !scopes.is_empty() {
            query.append_pair("scope", &scopes.join(" "));
        }
        // 见 `canonical_resource_indicator`：规范要求无条件带上。
        query.append_pair("resource", resource);
    }
    Ok(url.to_string())
}

/// 从 loopback 回调请求行（`GET /callback?... HTTP/1.1`）解析 query 参数。
pub fn parse_callback_query(request_line: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    // 取第二个 token（请求目标），如 `/callback?code=x&state=y`。
    let target = request_line.split_whitespace().nth(1).unwrap_or_default();
    let query = match target.split_once('?') {
        Some((_, q)) => q,
        None => return out,
    };
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = match pair.split_once('=') {
            Some((k, v)) => (k, v),
            None => (pair, ""),
        };
        let key = url_decode(k);
        let value = url_decode(v);
        out.insert(key, value);
    }
    out
}

/// 极简 application/x-www-form-urlencoded 解码（`+`→空格，`%XX`→字节）。
fn url_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                let hi = hex_val(bytes[i + 1]);
                let lo = hex_val(bytes[i + 2]);
                if let (Some(hi), Some(lo)) = (hi, lo) {
                    out.push(hi * 16 + lo);
                    i += 3;
                } else {
                    out.push(bytes[i]);
                    i += 1;
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// 计算 access_token 的绝对过期时间戳（unix 秒）。`expires_in` 为相对秒数。
/// 服务端没给或给了非正数时，按 [`DEFAULT_ACCESS_TOKEN_SECS`] 记一笔，这样所有
/// OAuth MCP 都能走预刷新，而不是只有返回 `expires_in` 的那几家。
pub fn compute_expires_at(now_unix: i64, expires_in: Option<i64>) -> Option<i64> {
    let secs = expires_in
        .filter(|secs| *secs > 0)
        .unwrap_or(DEFAULT_ACCESS_TOKEN_SECS);
    Some(now_unix + secs)
}

/// 是否具备刷新条件（oauth + 非空 refresh_token + token_endpoint）。
/// 与是否已经过期无关：401 后的强制刷新用这个，不能只靠 `needs_refresh`。
pub fn can_refresh(auth: &ConnectorAuth) -> bool {
    auth.kind == "oauth"
        && auth
            .refresh_token
            .as_deref()
            .map(|token| !token.trim().is_empty())
            .unwrap_or(false)
        && auth
            .token_endpoint
            .as_deref()
            .map(|endpoint| !endpoint.trim().is_empty())
            .unwrap_or(false)
}

/// Incoming `None` means the user cleared the slot. If both sides have oauth
/// tokens and they differ, keep whichever expires later (a backend refresh
/// usually wins over a stale settings draft; a just-completed re-auth in the
/// UI usually has the newer `expires_at` and wins).
pub fn prefer_live_oauth_auth(
    incoming: Option<&ConnectorAuth>,
    live: Option<&ConnectorAuth>,
) -> Option<ConnectorAuth> {
    match (incoming, live) {
        (None, _) => None,
        (Some(incoming), None) => Some(incoming.clone()),
        (Some(incoming), Some(_)) if incoming.kind != "oauth" => Some(incoming.clone()),
        (Some(incoming), Some(live)) => {
            if incoming.access_token.trim() == live.access_token.trim() {
                Some(incoming.clone())
            } else if live.expires_at.unwrap_or(0) > incoming.expires_at.unwrap_or(0) {
                Some(live.clone())
            } else {
                Some(incoming.clone())
            }
        }
    }
}

/// 是否需要刷新：oauth 类型、有 refresh_token，且 expires_at 已过期或将在 leeway 内过期。
/// 无 expires_at（旧设置 / 服务端当时没给）也预刷新——否则永远要等 401。
pub fn needs_refresh(auth: &ConnectorAuth, now_unix: i64, leeway_secs: i64) -> bool {
    if !can_refresh(auth) {
        return false;
    }
    match auth.expires_at {
        Some(expires_at) => now_unix + leeway_secs >= expires_at,
        None => true,
    }
}

/// 把 token 端点的刷新结果写回 `ConnectorAuth`。多数实现 refresh 不回新的
/// refresh_token；只在确实下发非空值时替换（轮换场景）。
pub fn apply_refreshed_token(auth: &mut ConnectorAuth, token: &TokenResponse, now_unix: i64) {
    auth.access_token = token.access_token.clone();
    if let Some(refresh) = token
        .refresh_token
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        auth.refresh_token = Some(refresh.to_string());
    }
    auth.expires_at = compute_expires_at(now_unix, token.expires_in);
}

/// 把 access_token 写成 Authorization: Bearer，供 MCP HTTP 传输使用。
pub fn apply_auth_header(server: &mut ChatMcpServer, access_token: &str) {
    let token = access_token.trim();
    if token.is_empty() {
        return;
    }
    let value = if token.len() >= 7 && token[..7].eq_ignore_ascii_case("bearer ") {
        token.to_string()
    } else {
        format!("Bearer {token}")
    };
    server
        .headers
        .retain(|key, _| !key.trim().eq_ignore_ascii_case("authorization"));
    server.headers.insert("Authorization".to_string(), value);
}

/// 构造 refresh_token 授权的表单字段（application/x-www-form-urlencoded 的键值）。
pub fn build_refresh_form(
    refresh_token: &str,
    client_id: Option<&str>,
    resource: Option<&str>,
) -> Vec<(String, String)> {
    let mut form = vec![
        ("grant_type".to_string(), "refresh_token".to_string()),
        ("refresh_token".to_string(), refresh_token.to_string()),
    ];
    if let Some(client_id) = client_id.filter(|c| !c.trim().is_empty()) {
        form.push(("client_id".to_string(), client_id.to_string()));
    }
    // 刷新同样要带 resource —— 否则换回来的新 token 又丢了 audience 绑定
    // （见 `canonical_resource_indicator`）。
    if let Some(resource) = resource.filter(|r| !r.trim().is_empty()) {
        form.push(("resource".to_string(), resource.to_string()));
    }
    form
}

/// token 端点返回解析结果。
#[derive(Debug, Clone)]
pub struct TokenResponse {
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub expires_in: Option<i64>,
    pub scope: Option<String>,
    /// 从 token 响应里尽力提取的真实账户标识（邮箱 > 工作区名 > 用户名），拿不到为 None。
    pub account: Option<String>,
}

/// 解析 token 端点 JSON 响应。
pub fn parse_token_response(value: &serde_json::Value) -> Result<TokenResponse, String> {
    let access_token = value
        .get("access_token")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .ok_or_else(|| {
            let err = value
                .get("error")
                .and_then(|v| v.as_str())
                .unwrap_or("token response missing access_token");
            format!("OAuth token error: {err}")
        })?;
    let refresh_token = value
        .get("refresh_token")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let expires_in = value.get("expires_in").and_then(|v| {
        v.as_i64()
            .or_else(|| v.as_str().and_then(|s| s.trim().parse::<i64>().ok()))
    });
    let scope = value
        .get("scope")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    Ok(TokenResponse {
        access_token,
        refresh_token,
        expires_in,
        scope,
        account: extract_account(value),
    })
}

/// 从 token 响应 JSON 里尽力提取真实账户标识。
///
/// 优先级：邮箱 > 工作区名 > 用户名。覆盖 Notion OAuth 形态（顶层 `workspace_name` /
/// `owner.user.person.email` / `owner.user.name`）与扁平 `email` / `name` / `account`。
/// 一个都没有返回 None（绝不回退成端点 URL）。
pub fn extract_account(value: &serde_json::Value) -> Option<String> {
    // 1) 邮箱优先：顶层 email，或 Notion owner.user.person.email。
    let email = str_field(value, "email").or_else(|| {
        value
            .pointer("/owner/user/person/email")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
    });
    if let Some(email) = non_empty(email) {
        return Some(email);
    }
    // 2) 工作区名（Notion 常带）。
    if let Some(ws) = non_empty(str_field(value, "workspace_name")) {
        return Some(ws);
    }
    // 3) 用户名：Notion owner.user.name，或顶层 name / account。
    let name = value
        .pointer("/owner/user/name")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .or_else(|| str_field(value, "name"))
        .or_else(|| str_field(value, "account"));
    non_empty(name)
}

/// 取 JSON 顶层字符串字段。
fn str_field(value: &serde_json::Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
}

/// 去除首尾空白后非空才保留。
fn non_empty(value: Option<String>) -> Option<String> {
    value
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// 由换 token 结果与连接器元信息物化成 ChatMcpServer。
pub fn materialize_server(
    connector_id: &str,
    name: &str,
    resource_url: &str,
    token: &TokenResponse,
    token_endpoint: &str,
    client_id: &str,
    requested_scopes: &[String],
    now_unix: i64,
) -> ChatMcpServer {
    let mut headers = HashMap::new();
    headers.insert(
        "Authorization".to_string(),
        format!("Bearer {}", token.access_token),
    );
    let scopes = match &token.scope {
        Some(scope) if !scope.trim().is_empty() => scope
            .split(|c: char| c.is_whitespace() || c == ',')
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect(),
        _ => requested_scopes.to_vec(),
    };
    let auth = ConnectorAuth {
        kind: "oauth".to_string(),
        access_token: token.access_token.clone(),
        refresh_token: token.refresh_token.clone(),
        expires_at: compute_expires_at(now_unix, token.expires_in),
        token_endpoint: Some(token_endpoint.to_string()),
        client_id: Some(client_id.to_string()),
        client_secret: None,
        token_endpoint_auth_method: None,
        dynamic_client: false,
        scopes,
        redirect_uri: None,
        account: token.account.clone(),
    };
    ChatMcpServer {
        id: format!("connector-{connector_id}"),
        name: name.to_string(),
        enabled: true,
        transport: "streamable_http".to_string(),
        url: resource_url.to_string(),
        command: String::new(),
        args: Vec::new(),
        env: HashMap::new(),
        headers,
        cwd: None,
        enabled_tools: Vec::new(),
        connector_id: Some(connector_id.to_string()),
        auth: Some(auth),
    }
}

/// 当前 unix 时间戳（秒）。
pub(super) fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

// ============================ IO 层（网络 / 浏览器 / loopback） ============================

/// 跑完整 OAuth 流程，返回物化好的 ChatMcpServer（不写 settings，由前端保存）。
#[cfg(feature = "desktop")]
pub async fn run_oauth_connect(
    app: &AppHandle,
    http: &reqwest::Client,
    connector_id: &str,
    name: &str,
    resource_url: &str,
    client: Option<&OAuthClientConfig>,
) -> Result<ChatMcpServer, String> {
    let registered_redirect = client.and_then(|client| client.redirect_uri.as_deref());
    let (listener, redirect) = bind_oauth_callback(registered_redirect).await?;
    let redirect_uri = redirect.as_str();

    // 2. 发现授权服务器与端点。
    let mut metadata = discover_auth_server(http, resource_url).await?;
    if let Some(scopes) = client.and_then(|client| client.scopes.as_ref()) {
        metadata.scopes_supported = scopes
            .iter()
            .map(|scope| scope.trim().to_string())
            .filter(|scope| !scope.is_empty())
            .collect();
    }
    let resolved = resolve_client(http, &metadata, redirect_uri, client).await?;

    // 4. PKCE + state + RFC 8707 resource。
    let pkce = generate_pkce();
    let state = uuid::Uuid::new_v4().to_string();
    let resource = canonical_resource_indicator(resource_url)?;
    let authorize_url = build_authorize_url(
        &metadata.authorization_endpoint,
        &resolved.client_id,
        redirect_uri,
        &state,
        &pkce.challenge,
        &metadata.scopes_supported,
        &resource,
    )?;

    // 5. 开浏览器，等 loopback 回调拿 code（校验 state，带整体超时）。
    #[allow(deprecated)]
    app.shell()
        .open(authorize_url, None)
        .map_err(|err| format!("Failed to open browser for authorization: {err}"))?;
    let code = wait_for_callback(listener, redirect.path(), &state).await?;

    // 6. 换 token。
    let mut token = exchange_code(
        http,
        &metadata.token_endpoint,
        &code,
        redirect_uri,
        &resolved.client_id,
        &pkce.verifier,
        &resource,
        resolved.client_secret.as_deref(),
        resolved.token_endpoint_auth_method,
    )
    .await?;

    // 6b. token 响应没带账户信息且服务器声明了 OIDC userinfo 端点时，尽力 GET 一次兜底
    //     （加超时、失败忽略，不影响连接成功）。
    if token.account.is_none() {
        if let Some(userinfo_endpoint) = metadata.userinfo_endpoint.as_deref() {
            if let Some(account) =
                fetch_userinfo_account(http, userinfo_endpoint, &token.access_token).await
            {
                token.account = Some(account);
            }
        }
    }

    let mut server = materialize_server(
        connector_id,
        name,
        resource_url,
        &token,
        &metadata.token_endpoint,
        &resolved.client_id,
        &metadata.scopes_supported,
        now_unix(),
    );
    if let Some(auth) = server.auth.as_mut() {
        apply_resolved_client_auth(auth, &resolved, registered_redirect);
    }
    Ok(server)
}

async fn bind_oauth_callback(registered: Option<&str>) -> Result<(TcpListener, url::Url), String> {
    let mut redirect = url::Url::parse(registered.unwrap_or("http://127.0.0.1:0/callback"))
        .map_err(|error| format!("Invalid OAuth redirect URL: {error}"))?;
    let port = redirect
        .port()
        .filter(|port| registered.is_none() || *port > 0)
        .ok_or("OAuth redirect URL requires an explicit port")?;
    if redirect.scheme() != "http"
        || !matches!(redirect.host_str(), Some("127.0.0.1" | "localhost"))
        || !redirect.username().is_empty()
        || redirect.password().is_some()
        || redirect.query().is_some()
        || redirect.fragment().is_some()
    {
        return Err("OAuth redirect URL must be a local HTTP loopback URL".into());
    }
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, port))
        .await
        .map_err(|error| format!("Failed to bind OAuth callback on port {port}: {error}"))?;
    if registered.is_none() {
        let local = listener.local_addr().map_err(|error| error.to_string())?;
        redirect
            .set_port(Some(local.port()))
            .map_err(|_| "Invalid OAuth callback port")?;
    }
    Ok((listener, redirect))
}

async fn resolve_client(
    http: &reqwest::Client,
    metadata: &AuthServerMetadata,
    redirect_uri: &str,
    client: Option<&OAuthClientConfig>,
) -> Result<ResolvedOAuthClient, String> {
    if let Some(client) = client {
        let client_id = client.client_id.trim();
        let client_secret = client
            .client_secret
            .as_deref()
            .filter(|secret| !secret.trim().is_empty())
            .map(str::to_string);
        if !client_id.is_empty() {
            let token_endpoint_auth_method = select_token_endpoint_auth_method(
                client_secret.is_some(),
                None,
                &metadata.token_endpoint_auth_methods_supported,
            );
            return Ok(ResolvedOAuthClient {
                client_id: client_id.to_string(),
                client_secret,
                token_endpoint_auth_method,
                dynamically_registered: false,
            });
        }
        if client_secret.is_some() {
            return Err(
                "OAUTH_CLIENT_REQUIRED: A Client ID is required when using a Client Secret.".into(),
            );
        }
    }
    let registration_endpoint = metadata.registration_endpoint.as_deref().ok_or_else(|| {
        "OAUTH_CLIENT_REQUIRED: This service requires a registered OAuth application. Configure its Client ID and, if required, Client Secret before authorizing.".to_string()
    })?;
    register_client(
        http,
        registration_endpoint,
        redirect_uri,
        &metadata.scopes_supported,
        &metadata.token_endpoint_auth_methods_supported,
    )
    .await
}

/// 探测未认证的 MCP 端点是否返回 `401 Unauthorized` 与 `WWW-Authenticate` 挑战头。
async fn probe_www_authenticate(
    http: &reqwest::Client,
    resource_url: &str,
) -> Option<WwwAuthenticateChallenge> {
    if !is_valid_secure_oauth_endpoint(resource_url) {
        return None;
    }
    let response = timeout(
        CHALLENGE_PROBE_TIMEOUT,
        http.post(resource_url)
            .header(
                reqwest::header::ACCEPT,
                "application/json, text/event-stream",
            )
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#)
            .send(),
    )
    .await
    .ok()?
    .ok()?;
    if response.status() != reqwest::StatusCode::UNAUTHORIZED {
        return None;
    }
    for value in response
        .headers()
        .get_all(reqwest::header::WWW_AUTHENTICATE)
    {
        if let Ok(text) = value.to_str() {
            if let Some(challenge) = parse_www_authenticate(text) {
                return Some(challenge);
            }
        }
    }
    None
}

/// 发现授权服务器元数据。失败给出清晰错误（不硬编码任何厂商端点）。
///
/// 按 RFC 9728 / MCP OAuth 2.1 规范：
/// 1) 优先探测资源服务器 401 `WWW-Authenticate` 里的 `resource_metadata` 与 `scope`；
/// 2) 依次请求 `resource_metadata` URL 与 well-known protected-resource 端点，校验 `resource` 归属；
/// 3) 从授权服务器元数据解析端点，并按 `WWW-Authenticate scope` > `PRM scopes_supported` > `AS scopes_supported` 选定作用域。
pub(super) async fn discover_auth_server(
    http: &reqwest::Client,
    resource_url: &str,
) -> Result<AuthServerMetadata, String> {
    let (origin, path) = split_origin_and_path(resource_url)?;

    let challenge = probe_www_authenticate(http, resource_url).await;
    let mut prm_candidates = Vec::new();
    if let Some(url) = challenge
        .as_ref()
        .and_then(|c| c.resource_metadata.as_deref())
        .filter(|url| is_valid_secure_oauth_endpoint(url))
    {
        prm_candidates.push(url.to_string());
    }
    for url in protected_resource_well_known_urls(&origin, &path) {
        if !prm_candidates.contains(&url) {
            prm_candidates.push(url);
        }
    }

    // 1) protected-resource → authorization server + resource scopes。
    let mut protected_resource: Option<ProtectedResourceMetadata> = None;
    for url in prm_candidates {
        if let Some(value) = fetch_json(http, &url).await {
            if let Some(parsed) = parse_protected_resource_metadata(&value, resource_url) {
                protected_resource = Some(parsed);
                break;
            }
        }
    }
    // 回退：没有 protected-resource metadata 时，把 origin 直接当授权服务器试。
    let auth_server = protected_resource
        .as_ref()
        .map(|prm| prm.authorization_server.clone())
        .unwrap_or_else(|| origin.clone());

    // 2) authorization-server / openid-configuration metadata。
    for url in auth_server_well_known_urls(&auth_server) {
        if let Some(value) = fetch_json(http, &url).await {
            if let Some(mut metadata) = parse_auth_server_metadata(&value) {
                if let Some(challenge_scopes) = challenge
                    .as_ref()
                    .map(|c| &c.scopes)
                    .filter(|s| !s.is_empty())
                {
                    metadata.scopes_supported = challenge_scopes.clone();
                } else if let Some(prm_scopes) = protected_resource
                    .as_ref()
                    .map(|prm| &prm.scopes_supported)
                    .filter(|s| !s.is_empty())
                {
                    metadata.scopes_supported = prm_scopes.clone();
                }
                return Ok(metadata);
            }
        }
    }

    Err(format!(
        "OAuth discovery failed: could not resolve authorization-server metadata for {auth_server}. \
         The server may not support OAuth 2.1 discovery."
    ))
}

/// 读取 OAuth 端点 JSON 响应；带超时，且非 2xx 时保留原始文本/JSON 错误（即使服务端返回 HTML 或纯文本）。
async fn read_oauth_json_response(
    response: reqwest::Response,
    label: &str,
) -> Result<serde_json::Value, String> {
    let status = response.status();
    let body = timeout(DISCOVERY_TIMEOUT, response.text())
        .await
        .map_err(|_| format!("{label} response timed out"))?
        .map_err(|err| format!("Failed to read {label} response: {err}"))?;
    if !status.is_success() {
        let trimmed = body.trim();
        let snippet: String = trimmed.chars().take(500).collect();
        let suffix = if trimmed.chars().count() > 500 {
            "…"
        } else {
            ""
        };
        return Err(format!(
            "{label} rejected ({}): {snippet}{suffix}",
            status.as_u16()
        ));
    }
    serde_json::from_str::<serde_json::Value>(&body)
        .map_err(|err| format!("Failed to parse {label} response: {err}"))
}

/// GET 一个 well-known URL 并尝试解析 JSON；失败返回 None（让上层试下一个候选）。
async fn fetch_json(http: &reqwest::Client, url: &str) -> Option<serde_json::Value> {
    if !is_valid_secure_oauth_endpoint(url) {
        return None;
    }
    let response = timeout(DISCOVERY_TIMEOUT, http.get(url).send())
        .await
        .ok()?
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    let value = timeout(DISCOVERY_TIMEOUT, response.json::<serde_json::Value>())
        .await
        .ok()?
        .ok()?;
    Some(value)
}

/// RFC 7591 动态客户端注册（按服务器声明的支持方式协商认证方法，并保留服务端返回的 secret）。
async fn register_client(
    http: &reqwest::Client,
    registration_endpoint: &str,
    redirect_uri: &str,
    scopes: &[String],
    supported_auth_methods: &[String],
) -> Result<ResolvedOAuthClient, String> {
    if !is_valid_secure_oauth_endpoint(registration_endpoint) {
        return Err("Dynamic client registration endpoint must use HTTPS or loopback HTTP".into());
    }
    let requested_method = choose_dcr_auth_method(supported_auth_methods);
    let mut body = serde_json::json!({
        "client_name": "Kivio",
        "redirect_uris": [redirect_uri],
        "grant_types": ["authorization_code", "refresh_token"],
        "response_types": ["code"],
        "token_endpoint_auth_method": requested_method.as_str(),
    });
    if url::Url::parse(redirect_uri)
        .ok()
        .is_some_and(|url| is_loopback_http(&url))
    {
        body["application_type"] = serde_json::Value::String("native".to_string());
    }
    if !scopes.is_empty() {
        body["scope"] = serde_json::Value::String(scopes.join(" "));
    }
    let response = timeout(
        DISCOVERY_TIMEOUT,
        http.post(registration_endpoint).json(&body).send(),
    )
    .await
    .map_err(|_| "Dynamic client registration timed out".to_string())?
    .map_err(|err| format!("Dynamic client registration failed: {err}"))?;
    let value = read_oauth_json_response(response, "Dynamic client registration").await?;
    parse_dcr_response(&value, supported_auth_methods)
}

/// 等 loopback 回调请求，解析 code 并校验 state；给浏览器回简短 HTML。带整体超时。
async fn wait_for_callback(
    listener: TcpListener,
    callback_path: &str,
    expected_state: &str,
) -> Result<String, String> {
    let result = timeout(CALLBACK_TIMEOUT, async {
        loop {
            let (mut stream, _) = listener
                .accept()
                .await
                .map_err(|err| format!("Loopback accept failed: {err}"))?;

            // 读到请求行结束（GET 回调没有 body）；单个 socket 加短超时以忽略浏览器预连接空 socket。
            let mut buffer = vec![0_u8; 8192];
            let mut read = 0_usize;
            let request_line = match timeout(CALLBACK_SOCKET_READ_TIMEOUT, async {
                loop {
                    let n = match stream.read(&mut buffer[read..]).await {
                        Ok(n) => n,
                        Err(_) => return None,
                    };
                    if n == 0 {
                        return None;
                    }
                    read += n;
                    let text = String::from_utf8_lossy(&buffer[..read]);
                    if let Some(end) = text.find("\r\n") {
                        return Some(text[..end].to_string());
                    }
                    if read >= buffer.len() {
                        return None;
                    }
                }
            })
            .await
            {
                Ok(Some(line)) if !line.trim().is_empty() => line,
                _ => {
                    let _ = stream.shutdown().await;
                    continue;
                }
            };

            // 非回调路径（如浏览器探测 /favicon.ico）：回 404 继续等。
            let target = request_line.split_whitespace().nth(1).unwrap_or_default();
            if target.split('?').next() != Some(callback_path) {
                let _ = stream
                    .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                    .await;
                let _ = stream.shutdown().await;
                continue;
            }

            let params = parse_callback_query(&request_line);
            let (status, body) = if params.get("state").map(String::as_str) != Some(expected_state) {
                (
                    "400 Bad Request",
                    "<html><body><p>授权失败：state 校验未通过，可关闭此窗口。</p></body></html>",
                )
            } else if let Some(error) = params.get("error") {
                eprintln!("OAuth callback error: {error}");
                (
                    "400 Bad Request",
                    "<html><body><p>授权被拒绝，可关闭此窗口。</p></body></html>",
                )
            } else if params.get("code").is_some() {
                (
                    "200 OK",
                    "<html><body><p>授权完成，可关闭此窗口返回 Kivio。</p></body></html>",
                )
            } else {
                (
                    "400 Bad Request",
                    "<html><body><p>授权失败：未收到授权码，可关闭此窗口。</p></body></html>",
                )
            };
            let response = format!(
                "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes()).await;
            let _ = stream.shutdown().await;

            if params.get("state").map(String::as_str) != Some(expected_state) {
                return Err("OAuth callback state mismatch".to_string());
            }
            if let Some(error) = params.get("error") {
                return Err(format!("OAuth authorization denied: {error}"));
            }
            match params.get("code") {
                Some(code) if !code.is_empty() => return Ok(code.clone()),
                _ => return Err("OAuth callback missing authorization code".to_string()),
            }
        }
    })
    .await;
    match result {
        Ok(inner) => inner,
        Err(_) => Err("Timed out waiting for OAuth authorization in the browser".to_string()),
    }
}

/// authorization_code 换 token。
#[allow(clippy::too_many_arguments)]
async fn exchange_code(
    http: &reqwest::Client,
    token_endpoint: &str,
    code: &str,
    redirect_uri: &str,
    client_id: &str,
    code_verifier: &str,
    resource: &str,
    client_secret: Option<&str>,
    auth_method: TokenEndpointAuthMethod,
) -> Result<TokenResponse, String> {
    if !is_valid_secure_oauth_endpoint(token_endpoint) {
        return Err("Token endpoint must use HTTPS or loopback HTTP".into());
    }
    let mut form = vec![
        ("grant_type".to_string(), "authorization_code".to_string()),
        ("code".to_string(), code.to_string()),
        ("redirect_uri".to_string(), redirect_uri.to_string()),
        ("code_verifier".to_string(), code_verifier.to_string()),
        // 见 `canonical_resource_indicator`：授权请求与 token 请求**两处都**要带。
        ("resource".to_string(), resource.to_string()),
    ];
    let basic_auth =
        apply_token_client_auth(&mut form, Some(client_id), client_secret, auth_method);
    let mut request = http
        .post(token_endpoint)
        .header(reqwest::header::ACCEPT, "application/json");
    if let Some(auth_header) = basic_auth {
        request = request.header(reqwest::header::AUTHORIZATION, auth_header);
    }
    let response = timeout(DISCOVERY_TIMEOUT, request.form(&form).send())
        .await
        .map_err(|_| "Token exchange timed out".to_string())?
        .map_err(|err| format!("Token exchange failed: {err}"))?;
    let value = read_oauth_json_response(response, "Token exchange").await?;
    parse_token_response(&value)
}

/// 用 bearer token GET OIDC userinfo，尽力取 email/name 当账户标识。
/// 带超时；任何失败（网络/非 2xx/无字段）都返回 None，绝不影响连接流程。
async fn fetch_userinfo_account(
    http: &reqwest::Client,
    userinfo_endpoint: &str,
    access_token: &str,
) -> Option<String> {
    if !is_valid_secure_oauth_endpoint(userinfo_endpoint) {
        return None;
    }
    let response = timeout(
        DISCOVERY_TIMEOUT,
        http.get(userinfo_endpoint).bearer_auth(access_token).send(),
    )
    .await
    .ok()?
    .ok()?;
    if !response.status().is_success() {
        return None;
    }
    let value = timeout(DISCOVERY_TIMEOUT, response.json::<serde_json::Value>())
        .await
        .ok()?
        .ok()?;
    extract_account(&value)
}
#[allow(clippy::too_many_arguments)]
pub async fn refresh_access_token(
    http: &reqwest::Client,
    token_endpoint: &str,
    refresh_token: &str,
    client_id: Option<&str>,
    // 该 MCP 服务器的 URL（RFC 8707 resource indicator）。拿不到时传 `None`，
    // 但正常路径上应该总是有 —— 见 `canonical_resource_indicator`。
    resource_url: Option<&str>,
    client_secret: Option<&str>,
    token_endpoint_auth_method: Option<&str>,
) -> Result<TokenResponse, String> {
    if !is_valid_secure_oauth_endpoint(token_endpoint) {
        return Err("Token endpoint must use HTTPS or loopback HTTP".into());
    }
    let resource = resource_url.and_then(|url| canonical_resource_indicator(url).ok());
    let auth_method = resolve_stored_auth_method(
        client_secret.is_some_and(|secret| !secret.trim().is_empty()),
        token_endpoint_auth_method,
    );
    let mut form = build_refresh_form(refresh_token, None, resource.as_deref());
    let basic_auth = apply_token_client_auth(&mut form, client_id, client_secret, auth_method);
    let mut request = http
        .post(token_endpoint)
        .header(reqwest::header::ACCEPT, "application/json");
    if let Some(auth_header) = basic_auth {
        request = request.header(reqwest::header::AUTHORIZATION, auth_header);
    }
    let response = timeout(DISCOVERY_TIMEOUT, request.form(&form).send())
        .await
        .map_err(|_| "Token refresh timed out".to_string())?
        .map_err(|err| format!("Token refresh failed: {err}"))?;
    let value = read_oauth_json_response(response, "Token refresh").await?;
    parse_token_response(&value)
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn oauth_endpoint(body: &'static str) -> (String, tokio::task::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/token", listener.local_addr().unwrap());
        let request = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut bytes = Vec::new();
            let mut buf = [0; 4096];
            loop {
                let count = stream.read(&mut buf).await.unwrap();
                assert!(count > 0);
                bytes.extend_from_slice(&buf[..count]);
                if let Some(end) = bytes.windows(4).position(|v| v == b"\r\n\r\n") {
                    let headers = String::from_utf8_lossy(&bytes[..end]);
                    let length: usize = headers
                        .lines()
                        .find_map(|line| {
                            let (key, value) = line.split_once(':')?;
                            key.eq_ignore_ascii_case("content-length")
                                .then(|| value.trim().parse().unwrap())
                        })
                        .unwrap_or(0);
                    if bytes.len() >= end + 4 + length {
                        break;
                    }
                }
            }
            stream.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
            String::from_utf8(bytes).unwrap()
        });
        (url, request)
    }

    #[tokio::test]
    async fn registered_oauth_callback_accepts_only_its_configured_path() {
        let (initial, address) = bind_oauth_callback(None).await.unwrap();
        let redirect = format!(
            "http://127.0.0.1:{}/oauth/callback",
            address.port().unwrap()
        );
        drop(initial);
        let (listener, bound) = bind_oauth_callback(Some(&redirect)).await.unwrap();
        assert_eq!(bound.as_str(), redirect);
        let callback =
            tokio::spawn(
                async move { wait_for_callback(listener, bound.path(), "test-state").await },
            );
        let http = reqwest::Client::new();
        let wrong = http
            .get(format!("{redirect}-wrong?code=invalid&state=test-state"))
            .send()
            .await
            .unwrap();
        assert_eq!(wrong.status(), 404);
        let valid = http
            .get(format!("{redirect}?code=valid&state=test-state"))
            .send()
            .await
            .unwrap();
        assert!(valid.status().is_success());
        assert_eq!(callback.await.unwrap().unwrap(), "valid");
    }

    #[tokio::test]
    async fn token_exchange_requests_json_for_github() {
        let (url, request) = oauth_endpoint(r#"{"access_token":"test-access","token_type":"bearer","refresh_token":"test-refresh"}"#).await;
        let token = exchange_code(
            &reqwest::Client::new(),
            &url,
            "test-code",
            "http://127.0.0.1:12345/callback",
            "test-client",
            "test-verifier",
            "https://mcp.example/mcp",
            Some("test-secret"),
            TokenEndpointAuthMethod::ClientSecretPost,
        )
        .await
        .unwrap();
        assert_eq!(token.access_token, "test-access");
        let request = request.await.unwrap();
        assert!(request.to_lowercase().contains("accept: application/json"));
        assert!(request.contains("client_secret=test-secret"));
        assert!(request.contains("code_verifier=test-verifier"));
        assert!(request.contains("resource=https%3A%2F%2Fmcp.example%2Fmcp"));
    }

    #[tokio::test]
    async fn preregistered_oauth_client_does_not_require_dcr() {
        let metadata = parse_auth_server_metadata(&serde_json::json!({
            "authorization_endpoint": "https://github.com/login/oauth/authorize",
            "token_endpoint": "https://github.com/login/oauth/access_token"
        }))
        .unwrap();
        let client = OAuthClientConfig {
            client_id: "kivio-app".into(),
            ..Default::default()
        };
        let resolved = resolve_client(
            &reqwest::Client::new(),
            &metadata,
            "http://127.0.0.1:12345/callback",
            Some(&client),
        )
        .await
        .unwrap();
        assert_eq!(resolved.client_id, "kivio-app");
        assert!(resolved.client_secret.is_none());
        assert_eq!(
            resolved.token_endpoint_auth_method,
            TokenEndpointAuthMethod::None
        );
        assert!(!resolved.dynamically_registered);
    }

    #[tokio::test]
    async fn dcr_remains_available_without_a_preregistered_client() {
        let (url, request) = oauth_endpoint(r#"{"client_id":"registered-client"}"#).await;
        let metadata = parse_auth_server_metadata(&serde_json::json!({
            "authorization_endpoint": "https://auth.example/authorize",
            "token_endpoint": "https://auth.example/token",
            "registration_endpoint": url,
            "scopes_supported": ["read"]
        }))
        .unwrap();
        let resolved = resolve_client(
            &reqwest::Client::new(),
            &metadata,
            "http://127.0.0.1:12345/callback",
            None,
        )
        .await
        .unwrap();
        assert_eq!(resolved.client_id, "registered-client");
        assert!(resolved.client_secret.is_none());
        assert_eq!(
            resolved.token_endpoint_auth_method,
            TokenEndpointAuthMethod::None
        );
        assert!(resolved.dynamically_registered);
        let raw = request.await.unwrap();
        let body: serde_json::Value =
            serde_json::from_str(raw.split_once("\r\n\r\n").unwrap().1).unwrap();
        assert_eq!(body["redirect_uris"][0], "http://127.0.0.1:12345/callback");
        assert_eq!(body["token_endpoint_auth_method"], "none");
        assert_eq!(body["scope"], "read");
    }

    #[tokio::test]
    async fn supabase_style_dcr_negotiates_supported_auth_method() {
        let (dcr_url, dcr_request) = oauth_endpoint(
            r#"{"client_id":"supa-client","client_secret":"supa-secret","token_endpoint_auth_method":"client_secret_post"}"#,
        )
        .await;
        let (token_url, token_request) = oauth_endpoint(
            r#"{"access_token":"supa-access","refresh_token":"supa-refresh","expires_in":3600}"#,
        )
        .await;
        let (refresh_url, refresh_request) =
            oauth_endpoint(r#"{"access_token":"supa-access-2","expires_in":3600}"#).await;
        let metadata = parse_auth_server_metadata(&serde_json::json!({
            "authorization_endpoint": "https://api.supabase.com/v1/oauth/authorize",
            "token_endpoint": token_url,
            "registration_endpoint": dcr_url,
            "token_endpoint_auth_methods_supported": ["client_secret_basic", "client_secret_post"],
            "scopes_supported": ["projects:read"]
        }))
        .unwrap();
        let resolved = resolve_client(
            &reqwest::Client::new(),
            &metadata,
            "http://127.0.0.1:12345/callback",
            None,
        )
        .await
        .unwrap();
        assert_eq!(resolved.client_id, "supa-client");
        assert_eq!(resolved.client_secret.as_deref(), Some("supa-secret"));
        assert_eq!(
            resolved.token_endpoint_auth_method,
            TokenEndpointAuthMethod::ClientSecretPost
        );
        assert!(resolved.dynamically_registered);
        let dcr_raw = dcr_request.await.unwrap();
        let dcr_body: serde_json::Value =
            serde_json::from_str(dcr_raw.split_once("\r\n\r\n").unwrap().1).unwrap();
        assert_eq!(dcr_body["token_endpoint_auth_method"], "client_secret_post");

        let token = exchange_code(
            &reqwest::Client::new(),
            &metadata.token_endpoint,
            "supa-code",
            "http://127.0.0.1:12345/callback",
            &resolved.client_id,
            "supa-verifier",
            "https://mcp.supabase.com/mcp",
            resolved.client_secret.as_deref(),
            resolved.token_endpoint_auth_method,
        )
        .await
        .unwrap();
        let token_raw = token_request.await.unwrap();
        assert!(token_raw.contains("client_id=supa-client"));
        assert!(token_raw.contains("client_secret=supa-secret"));
        assert!(!token_raw.to_lowercase().contains("authorization: basic"));

        let mut server = materialize_server(
            "custom-supabase",
            "Supabase",
            "https://mcp.supabase.com/mcp",
            &token,
            &refresh_url,
            &resolved.client_id,
            &metadata.scopes_supported,
            1000,
        );
        apply_resolved_client_auth(server.auth.as_mut().unwrap(), &resolved, None);
        let auth = server.auth.as_ref().unwrap();
        assert_eq!(auth.client_secret.as_deref(), Some("supa-secret"));
        assert_eq!(
            auth.token_endpoint_auth_method.as_deref(),
            Some("client_secret_post")
        );
        assert!(auth.dynamic_client);

        let refreshed = refresh_access_token(
            &reqwest::Client::new(),
            auth.token_endpoint.as_deref().unwrap(),
            auth.refresh_token.as_deref().unwrap(),
            auth.client_id.as_deref(),
            Some(&server.url),
            auth.client_secret.as_deref(),
            auth.token_endpoint_auth_method.as_deref(),
        )
        .await
        .unwrap();
        assert_eq!(refreshed.access_token, "supa-access-2");
        let refresh_raw = refresh_request.await.unwrap();
        assert!(refresh_raw.contains("client_id=supa-client"));
        assert!(refresh_raw.contains("client_secret=supa-secret"));
    }

    #[tokio::test]
    async fn dcr_supports_client_secret_basic_for_exchange_and_refresh() {
        let (dcr_url, dcr_request) = oauth_endpoint(
            r#"{"client_id":"basic:id","client_secret":"sec+ret/1","token_endpoint_auth_method":"client_secret_basic"}"#,
        )
        .await;
        let (token_url, token_request) =
            oauth_endpoint(r#"{"access_token":"basic-access","refresh_token":"basic-refresh"}"#)
                .await;
        let (refresh_url, refresh_request) =
            oauth_endpoint(r#"{"access_token":"basic-access-2"}"#).await;
        let metadata = parse_auth_server_metadata(&serde_json::json!({
            "authorization_endpoint": "https://auth.example/authorize",
            "token_endpoint": token_url,
            "registration_endpoint": dcr_url,
            "token_endpoint_auth_methods_supported": ["client_secret_basic"]
        }))
        .unwrap();
        let resolved = resolve_client(
            &reqwest::Client::new(),
            &metadata,
            "http://127.0.0.1:12345/callback",
            None,
        )
        .await
        .unwrap();
        assert_eq!(
            resolved.token_endpoint_auth_method,
            TokenEndpointAuthMethod::ClientSecretBasic
        );
        let dcr_raw = dcr_request.await.unwrap();
        let dcr_body: serde_json::Value =
            serde_json::from_str(dcr_raw.split_once("\r\n\r\n").unwrap().1).unwrap();
        assert_eq!(
            dcr_body["token_endpoint_auth_method"],
            "client_secret_basic"
        );

        let expected_auth = build_client_secret_basic_header("basic:id", "sec+ret/1");
        // RFC 6749 §2.3.1: `basic%3Aid:sec%2Bret%2F1` -> base64.
        assert_eq!(
            expected_auth,
            format!("Basic {}", STANDARD.encode("basic%3Aid:sec%2Bret%2F1"))
        );

        let token = exchange_code(
            &reqwest::Client::new(),
            &metadata.token_endpoint,
            "code-1",
            "http://127.0.0.1:12345/callback",
            &resolved.client_id,
            "verifier-1",
            "https://mcp.example/mcp",
            resolved.client_secret.as_deref(),
            resolved.token_endpoint_auth_method,
        )
        .await
        .unwrap();
        assert_eq!(token.access_token, "basic-access");
        let token_raw = token_request.await.unwrap();
        let (token_headers, token_body) = token_raw.split_once("\r\n\r\n").unwrap();
        assert!(token_headers
            .to_lowercase()
            .contains(&format!("authorization: {}", expected_auth.to_lowercase())));
        assert!(!token_body.contains("client_id="));
        assert!(!token_body.contains("client_secret="));

        let refreshed = refresh_access_token(
            &reqwest::Client::new(),
            &refresh_url,
            "basic-refresh",
            Some(&resolved.client_id),
            Some("https://mcp.example/mcp"),
            resolved.client_secret.as_deref(),
            Some(resolved.token_endpoint_auth_method.as_str()),
        )
        .await
        .unwrap();
        assert_eq!(refreshed.access_token, "basic-access-2");
        let refresh_raw = refresh_request.await.unwrap();
        let (refresh_headers, refresh_body) = refresh_raw.split_once("\r\n\r\n").unwrap();
        assert!(refresh_headers
            .to_lowercase()
            .contains(&format!("authorization: {}", expected_auth.to_lowercase())));
        assert!(!refresh_body.contains("client_id="));
        assert!(!refresh_body.contains("client_secret="));
    }

    #[tokio::test]
    async fn dcr_preserves_secret_even_when_server_omits_supported_auth_methods() {
        let (dcr_url, dcr_request) =
            oauth_endpoint(r#"{"client_id":"opaque-client","client_secret":"opaque-secret"}"#)
                .await;
        let metadata = parse_auth_server_metadata(&serde_json::json!({
            "authorization_endpoint": "https://auth.example/authorize",
            "token_endpoint": "https://auth.example/token",
            "registration_endpoint": dcr_url
        }))
        .unwrap();
        let resolved = resolve_client(
            &reqwest::Client::new(),
            &metadata,
            "http://127.0.0.1:12345/callback",
            None,
        )
        .await
        .unwrap();
        let dcr_raw = dcr_request.await.unwrap();
        let dcr_body: serde_json::Value =
            serde_json::from_str(dcr_raw.split_once("\r\n\r\n").unwrap().1).unwrap();
        assert_eq!(dcr_body["token_endpoint_auth_method"], "none");
        assert_eq!(resolved.client_id, "opaque-client");
        assert_eq!(resolved.client_secret.as_deref(), Some("opaque-secret"));
        assert_eq!(
            resolved.token_endpoint_auth_method,
            TokenEndpointAuthMethod::ClientSecretPost
        );
    }

    #[tokio::test]
    async fn missing_dcr_and_client_returns_actionable_error() {
        let metadata = parse_auth_server_metadata(&serde_json::json!({
            "authorization_endpoint": "https://github.com/login/oauth/authorize",
            "token_endpoint": "https://github.com/login/oauth/access_token"
        }))
        .unwrap();
        let error = resolve_client(
            &reqwest::Client::new(),
            &metadata,
            "http://127.0.0.1:12345/callback",
            None,
        )
        .await
        .unwrap_err();
        assert!(error.starts_with("OAUTH_CLIENT_REQUIRED:"));
        assert!(!error.contains("Phase B"));
    }

    #[tokio::test]
    async fn refresh_sends_preregistered_secret_and_requests_json() {
        let (url, request) = oauth_endpoint(r#"{"access_token":"new-token"}"#).await;
        let token = refresh_access_token(
            &reqwest::Client::new(),
            &url,
            "test-refresh",
            Some("test-client"),
            Some("https://mcp.example/mcp"),
            Some("test-secret"),
            None,
        )
        .await
        .unwrap();
        assert_eq!(token.access_token, "new-token");
        let request = request.await.unwrap();
        assert!(request.to_lowercase().contains("accept: application/json"));
        assert!(request.contains("client_secret=test-secret"));
        assert!(request.contains("grant_type=refresh_token"));
        assert!(request.contains("resource=https%3A%2F%2Fmcp.example%2Fmcp"));
    }

    #[test]
    fn client_secret_persistence_is_backward_compatible() {
        let mut auth: ConnectorAuth = serde_json::from_value(serde_json::json!({
            "kind":"oauth", "accessToken":"test-token", "clientId":"test-client"
        }))
        .unwrap();
        assert!(auth.client_secret.is_none());
        assert!(auth.token_endpoint_auth_method.is_none());
        assert!(!auth.dynamic_client);
        auth.client_secret = Some("test-secret".into());
        auth.token_endpoint_auth_method = Some("client_secret_basic".into());
        auth.dynamic_client = true;
        let restored: ConnectorAuth =
            serde_json::from_value(serde_json::to_value(auth).unwrap()).unwrap();
        assert_eq!(restored.client_secret.as_deref(), Some("test-secret"));
        assert_eq!(
            restored.token_endpoint_auth_method.as_deref(),
            Some("client_secret_basic")
        );
        assert!(restored.dynamic_client);
    }

    #[test]
    fn authorization_discovery_inserts_well_known_before_issuer_path() {
        let urls = auth_server_well_known_urls("https://github.com/login/oauth");
        assert_eq!(
            urls[0],
            "https://github.com/.well-known/oauth-authorization-server/login/oauth"
        );
        assert!(urls.contains(
            &"https://github.com/login/oauth/.well-known/openid-configuration".to_string()
        ));
    }

    #[test]
    fn pkce_challenge_matches_rfc7636_test_vector() {
        // RFC 7636 Appendix B 的官方测试向量。
        let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        let expected = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";
        assert_eq!(pkce_challenge(verifier), expected);
    }

    #[test]
    fn generated_verifier_is_within_length_and_charset() {
        let pair = generate_pkce();
        assert!(pair.verifier.len() >= 43 && pair.verifier.len() <= 128);
        assert!(pair
            .verifier
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_' | '~')));
        assert_eq!(pkce_challenge(&pair.verifier), pair.challenge);
    }

    #[test]
    fn parses_authorization_server_from_metadata() {
        let value = serde_json::json!({
            "authorization_servers": ["https://auth.example.com/"]
        });
        assert_eq!(
            parse_authorization_server(&value),
            Some("https://auth.example.com".to_string())
        );
        assert_eq!(parse_authorization_server(&serde_json::json!({})), None);
    }

    #[test]
    fn parses_auth_server_metadata() {
        let value = serde_json::json!({
            "authorization_endpoint": "https://auth.example.com/authorize",
            "token_endpoint": "https://auth.example.com/token",
            "registration_endpoint": "https://auth.example.com/register",
            "scopes_supported": ["read", "write"],
            "token_endpoint_auth_methods_supported": ["client_secret_basic", "client_secret_post"],
        });
        let meta = parse_auth_server_metadata(&value).expect("metadata");
        assert_eq!(
            meta.authorization_endpoint,
            "https://auth.example.com/authorize"
        );
        assert_eq!(meta.token_endpoint, "https://auth.example.com/token");
        assert_eq!(
            meta.registration_endpoint.as_deref(),
            Some("https://auth.example.com/register")
        );
        assert_eq!(meta.scopes_supported, vec!["read", "write"]);
        assert_eq!(
            meta.token_endpoint_auth_methods_supported,
            vec!["client_secret_basic", "client_secret_post"]
        );
        // 缺 token_endpoint → None。
        assert!(parse_auth_server_metadata(&serde_json::json!({
            "authorization_endpoint": "https://x/authorize"
        }))
        .is_none());
    }

    #[test]
    fn splits_origin_and_path() {
        assert_eq!(
            split_origin_and_path("https://mcp.notion.com/mcp").unwrap(),
            ("https://mcp.notion.com".to_string(), "/mcp".to_string())
        );
        assert_eq!(
            split_origin_and_path("https://example.com:8443/a/b/").unwrap(),
            ("https://example.com:8443".to_string(), "/a/b".to_string())
        );
        assert!(split_origin_and_path("not a url").is_err());
    }

    #[test]
    fn protected_resource_urls_prefer_path_variant() {
        let urls = protected_resource_well_known_urls("https://mcp.notion.com", "/mcp");
        assert_eq!(
            urls,
            vec![
                "https://mcp.notion.com/.well-known/oauth-protected-resource/mcp".to_string(),
                "https://mcp.notion.com/.well-known/oauth-protected-resource".to_string(),
            ]
        );
        // 无 path 时只返回根候选。
        let urls = protected_resource_well_known_urls("https://x.com", "");
        assert_eq!(urls.len(), 1);
    }

    #[test]
    fn builds_authorize_url_with_pkce_and_scope() {
        let url = build_authorize_url(
            "https://auth.example.com/authorize",
            "client-123",
            "http://127.0.0.1:5555/callback",
            "state-xyz",
            "challenge-abc",
            &["read".to_string(), "write".to_string()],
            "https://mcp.example.com/mcp",
        )
        .unwrap();
        assert!(url.contains("response_type=code"));
        // RFC 8707：规范要求无条件带 resource，缺了它 token 就没有 audience 绑定。
        assert!(
            url.contains("resource=https%3A%2F%2Fmcp.example.com%2Fmcp"),
            "{url}"
        );
        assert!(url.contains("client_id=client-123"));
        assert!(url.contains("code_challenge=challenge-abc"));
        assert!(url.contains("code_challenge_method=S256"));
        assert!(url.contains("state=state-xyz"));
        // scope 空格用 %20 或 + 编码。
        assert!(url.contains("scope=read"));
    }

    #[test]
    fn parses_callback_query() {
        let params = parse_callback_query("GET /callback?code=abc123&state=xyz HTTP/1.1");
        assert_eq!(params.get("code").map(String::as_str), Some("abc123"));
        assert_eq!(params.get("state").map(String::as_str), Some("xyz"));
        // url 编码解码。
        let params = parse_callback_query("GET /callback?code=a%2Bb%20c&state=s HTTP/1.1");
        assert_eq!(params.get("code").map(String::as_str), Some("a+b c"));
        // 无 query。
        assert!(parse_callback_query("GET /callback HTTP/1.1").is_empty());
    }

    #[test]
    fn computes_expires_at() {
        assert_eq!(compute_expires_at(1000, Some(3600)), Some(4600));
        assert_eq!(compute_expires_at(1000, None), Some(4600));
    }

    fn oauth_auth(refresh: Option<&str>, expires_at: Option<i64>) -> ConnectorAuth {
        ConnectorAuth {
            kind: "oauth".to_string(),
            access_token: "at".to_string(),
            refresh_token: refresh.map(|s| s.to_string()),
            expires_at,
            token_endpoint: Some("https://auth.example.com/token".to_string()),
            client_id: Some("client-1".to_string()),
            ..ConnectorAuth::default()
        }
    }

    #[test]
    fn needs_refresh_only_when_expiring_with_refresh_token() {
        let now = 1000;
        // 已过期 → 需要刷新。
        assert!(needs_refresh(
            &oauth_auth(Some("rt"), Some(900)),
            now,
            REFRESH_LEEWAY_SECS
        ));
        // leeway 内将过期 → 需要刷新。
        assert!(needs_refresh(
            &oauth_auth(Some("rt"), Some(1030)),
            now,
            REFRESH_LEEWAY_SECS
        ));
        // 远未过期 → 不刷新。
        assert!(!needs_refresh(
            &oauth_auth(Some("rt"), Some(99999)),
            now,
            REFRESH_LEEWAY_SECS
        ));
        // 无 refresh_token → 不刷新。
        assert!(!needs_refresh(
            &oauth_auth(None, Some(900)),
            now,
            REFRESH_LEEWAY_SECS
        ));
        // 无 expires_at → 预刷新（很多 OAuth MCP 不回 expires_in）。
        let no_expiry = oauth_auth(Some("rt"), None);
        assert!(needs_refresh(&no_expiry, now, REFRESH_LEEWAY_SECS));
        assert!(can_refresh(&no_expiry));
        // token 类（非 oauth）→ 不刷新。
        let mut token = oauth_auth(Some("rt"), Some(900));
        token.kind = "token".to_string();
        assert!(!needs_refresh(&token, now, REFRESH_LEEWAY_SECS));
        assert!(!can_refresh(&token));
    }

    #[test]
    fn prefer_live_oauth_auth_keeps_newer_token_and_honors_clear() {
        let mut stale = oauth_auth(Some("rt"), Some(1000));
        stale.access_token = "old".to_string();
        let mut fresh = oauth_auth(Some("rt"), Some(9000));
        fresh.access_token = "new".to_string();
        let picked = prefer_live_oauth_auth(Some(&stale), Some(&fresh)).expect("auth");
        assert_eq!(picked.access_token, "new");
        assert!(prefer_live_oauth_auth(None, Some(&fresh)).is_none());
        let manual = ConnectorAuth::default();
        let picked = prefer_live_oauth_auth(Some(&manual), Some(&fresh)).expect("auth");
        assert!(picked.access_token.is_empty());
        let mut reauth = oauth_auth(Some("rt"), Some(12_000));
        reauth.access_token = "reauth".to_string();
        let picked = prefer_live_oauth_auth(Some(&reauth), Some(&fresh)).expect("auth");
        assert_eq!(picked.access_token, "reauth");
    }

    #[test]
    fn apply_refreshed_token_keeps_old_refresh_when_omitted() {
        let mut auth = oauth_auth(Some("rt-old"), Some(1000));
        apply_refreshed_token(
            &mut auth,
            &TokenResponse {
                access_token: "at-new".to_string(),
                refresh_token: None,
                expires_in: Some(3600),
                scope: None,
                account: None,
            },
            2000,
        );
        assert_eq!(auth.access_token, "at-new");
        assert_eq!(auth.refresh_token.as_deref(), Some("rt-old"));
        assert_eq!(auth.expires_at, Some(5600));
    }

    #[test]
    fn builds_refresh_form() {
        let form = build_refresh_form(
            "rt-1",
            Some("client-1"),
            Some("https://mcp.example.com/mcp"),
        );
        assert!(form.contains(&("grant_type".to_string(), "refresh_token".to_string())));
        assert!(form.contains(&("refresh_token".to_string(), "rt-1".to_string())));
        assert!(form.contains(&("client_id".to_string(), "client-1".to_string())));
        // 刷新同样要带 resource，否则新 token 又丢了 audience 绑定。
        assert!(form.contains(&(
            "resource".to_string(),
            "https://mcp.example.com/mcp".to_string()
        )));
        // 无 client_id / 无 resource 时省略对应字段。
        let form = build_refresh_form("rt-1", None, None);
        assert!(!form.iter().any(|(k, _)| k == "client_id"));
        assert!(!form.iter().any(|(k, _)| k == "resource"));
    }

    #[test]
    fn resource_indicator_drops_fragment() {
        // RFC 9728 明确禁止 fragment。
        assert_eq!(
            canonical_resource_indicator("https://mcp.example.com/mcp#frag").unwrap(),
            "https://mcp.example.com/mcp"
        );
        // host 小写是**显式**做的，不靠 url crate 顺带（注释与实现必须对得上）。
        assert_eq!(
            canonical_resource_indicator("https://MCP.Example.COM/MCP").unwrap(),
            "https://mcp.example.com/MCP",
            "host 要小写，path 不能动"
        );
        assert!(canonical_resource_indicator("not a url").is_err());
    }

    #[test]
    fn parses_token_response() {
        let value = serde_json::json!({
            "access_token": "at-1",
            "refresh_token": "rt-1",
            "expires_in": 3600,
            "scope": "read write",
        });
        let token = parse_token_response(&value).expect("token");
        assert_eq!(token.access_token, "at-1");
        assert_eq!(token.refresh_token.as_deref(), Some("rt-1"));
        assert_eq!(token.expires_in, Some(3600));
        assert_eq!(token.scope.as_deref(), Some("read write"));
        // 缺 access_token → Err（带 error 字段）。
        let err = parse_token_response(&serde_json::json!({ "error": "invalid_grant" }))
            .expect_err("should error");
        assert!(err.contains("invalid_grant"));
    }

    #[test]
    fn materializes_server_with_oauth_auth() {
        let token = TokenResponse {
            access_token: "at-1".to_string(),
            refresh_token: Some("rt-1".to_string()),
            expires_in: Some(3600),
            scope: None,
            account: Some("acme-workspace".to_string()),
        };
        let server = materialize_server(
            "notion",
            "Notion",
            "https://mcp.notion.com/mcp",
            &token,
            "https://auth.example.com/token",
            "client-1",
            &["read".to_string()],
            1000,
        );
        assert_eq!(server.id, "connector-notion");
        assert_eq!(server.connector_id.as_deref(), Some("notion"));
        assert_eq!(server.transport, "streamable_http");
        assert_eq!(
            server.headers.get("Authorization").map(String::as_str),
            Some("Bearer at-1")
        );
        let auth = server.auth.expect("auth");
        assert_eq!(auth.kind, "oauth");
        assert_eq!(auth.refresh_token.as_deref(), Some("rt-1"));
        assert_eq!(auth.expires_at, Some(4600));
        assert_eq!(
            auth.token_endpoint.as_deref(),
            Some("https://auth.example.com/token")
        );
        // scope 缺省时回退到请求的 scopes。
        assert_eq!(auth.scopes, vec!["read"]);
        // account 从 token 响应透传。
        assert_eq!(auth.account.as_deref(), Some("acme-workspace"));
    }

    #[test]
    fn extracts_account_from_notion_owner_shape() {
        // Notion OAuth：owner.user.person.email 优先于工作区名。
        let value = serde_json::json!({
            "access_token": "at",
            "workspace_name": "Acme Workspace",
            "owner": {
                "user": {
                    "name": "Jane Doe",
                    "person": { "email": "jane@acme.com" }
                }
            }
        });
        assert_eq!(extract_account(&value).as_deref(), Some("jane@acme.com"));

        // 无 email 时回退到工作区名。
        let value = serde_json::json!({
            "workspace_name": "Acme Workspace",
            "owner": { "user": { "name": "Jane Doe" } }
        });
        assert_eq!(extract_account(&value).as_deref(), Some("Acme Workspace"));

        // 无 email、无工作区名时回退到用户名。
        let value = serde_json::json!({
            "owner": { "user": { "name": "Jane Doe" } }
        });
        assert_eq!(extract_account(&value).as_deref(), Some("Jane Doe"));
    }

    #[test]
    fn extracts_account_from_flat_email() {
        // 扁平 OIDC userinfo 形态：顶层 email。
        let value = serde_json::json!({ "email": "bob@example.com", "name": "Bob" });
        assert_eq!(extract_account(&value).as_deref(), Some("bob@example.com"));
        // 仅 name。
        let value = serde_json::json!({ "name": "Bob" });
        assert_eq!(extract_account(&value).as_deref(), Some("Bob"));
        // 仅 account 字段。
        let value = serde_json::json!({ "account": "team-x" });
        assert_eq!(extract_account(&value).as_deref(), Some("team-x"));
    }

    #[test]
    fn extracts_account_missing_returns_none() {
        // 无任何账户线索 → None（绝不回退成端点 URL）。
        let value = serde_json::json!({ "access_token": "at", "expires_in": 3600 });
        assert_eq!(extract_account(&value), None);
        // 空字符串视为缺失。
        let value = serde_json::json!({ "email": "  ", "workspace_name": "" });
        assert_eq!(extract_account(&value), None);
    }

    #[test]
    fn parse_token_response_includes_account() {
        let value = serde_json::json!({
            "access_token": "at-1",
            "workspace_name": "Acme",
            "expires_in": "1800",
        });
        let token = parse_token_response(&value).expect("token");
        assert_eq!(token.account.as_deref(), Some("Acme"));
        assert_eq!(token.expires_in, Some(1800));
    }

    #[test]
    fn rejects_unsafe_oauth_endpoint_schemes_and_non_s256_pkce() {
        assert!(parse_auth_server_metadata(&serde_json::json!({
            "authorization_endpoint": "file:///System/Applications/Calculator.app",
            "token_endpoint": "https://auth.example/token"
        }))
        .is_none());
        assert!(parse_auth_server_metadata(&serde_json::json!({
            "authorization_endpoint": "https://auth.example/authorize",
            "token_endpoint": "http://remote.example/token"
        }))
        .is_none());
        assert!(parse_auth_server_metadata(&serde_json::json!({
            "authorization_endpoint": "https://auth.example/authorize",
            "token_endpoint": "https://auth.example/token",
            "code_challenge_methods_supported": ["plain"]
        }))
        .is_none());
        let meta = parse_auth_server_metadata(&serde_json::json!({
            "authorization_endpoint": "https://auth.example/authorize",
            "token_endpoint": "https://auth.example/token",
            "registration_endpoint": "http://insecure.example/register",
            "userinfo_endpoint": "file:///etc/passwd",
            "code_challenge_methods_supported": ["plain", "S256"]
        }))
        .expect("S256 supported should parse");
        assert!(meta.registration_endpoint.is_none());
        assert!(meta.userinfo_endpoint.is_none());
        assert!(build_authorize_url(
            "javascript:alert(1)",
            "c",
            "http://127.0.0.1:9999/cb",
            "s",
            "ch",
            &[],
            "https://mcp.example/mcp"
        )
        .is_err());
    }

    #[test]
    fn parses_www_authenticate_bearer_challenge() {
        let parsed = parse_www_authenticate(
            r#"Bearer realm="mcp", resource_metadata="https://mcp.example/.well-known/custom-prm", scope="read:docs write:docs""#,
        )
        .expect("challenge");
        assert_eq!(
            parsed.resource_metadata.as_deref(),
            Some("https://mcp.example/.well-known/custom-prm")
        );
        assert_eq!(parsed.scopes, vec!["read:docs", "write:docs"]);
        assert!(parse_www_authenticate("Basic realm=\"x\"").is_none());
    }

    #[test]
    fn parse_protected_resource_metadata_validates_resource_and_extracts_scopes() {
        let valid = serde_json::json!({
            "resource": "https://mcp.example/v1",
            "authorization_servers": ["https://auth.example"],
            "scopes_supported": ["mcp:read"]
        });
        let prm = parse_protected_resource_metadata(&valid, "https://mcp.example/v1/tools")
            .expect("matching prefix resource");
        assert_eq!(prm.authorization_server, "https://auth.example");
        assert_eq!(prm.scopes_supported, vec!["mcp:read"]);

        let mismatched = serde_json::json!({
            "resource": "https://other.example/v1",
            "authorization_servers": ["https://auth.example"]
        });
        assert!(parse_protected_resource_metadata(&mismatched, "https://mcp.example/v1").is_none());
    }

    #[tokio::test]
    async fn discover_auth_server_prefers_www_authenticate_and_prm_scopes() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base = format!("http://{addr}");
        let base_srv = base.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let base_srv = base_srv.clone();
                tokio::spawn(async move {
                    let mut buf = [0_u8; 4096];
                    let Ok(n) = stream.read(&mut buf).await else {
                        return;
                    };
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let target = req
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .unwrap_or_default();
                    let raw = if target == "/mcp" {
                        format!(
                            "HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Bearer resource_metadata=\"{base_srv}/custom-prm\"\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        )
                    } else if target == "/custom-prm" {
                        let body = serde_json::json!({
                            "resource": format!("{base_srv}/mcp"),
                            "authorization_servers": [base_srv],
                            "scopes_supported": ["mcp:tools"]
                        })
                        .to_string();
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        )
                    } else if target == "/.well-known/oauth-authorization-server" {
                        let body = serde_json::json!({
                            "authorization_endpoint": format!("{base_srv}/authorize"),
                            "token_endpoint": format!("{base_srv}/token"),
                            "scopes_supported": ["admin:everything", "ema_issuer:manage"]
                        })
                        .to_string();
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        )
                    } else {
                        "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                            .to_string()
                    };
                    let _ = stream.write_all(raw.as_bytes()).await;
                    let _ = stream.shutdown().await;
                });
            }
        });

        let meta = discover_auth_server(&reqwest::Client::new(), &format!("{base}/mcp"))
            .await
            .expect("discovery via 401 WWW-Authenticate + PRM");
        assert_eq!(meta.scopes_supported, vec!["mcp:tools"]);
    }

    #[tokio::test]
    async fn wait_for_callback_ignores_idle_preconnect_socket() {
        let (listener, bound) = bind_oauth_callback(None).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let callback_path = bound.path().to_string();
        let callback =
            tokio::spawn(
                async move { wait_for_callback(listener, &callback_path, "state-1").await },
            );

        // Open and immediately close an idle speculative preconnect socket.
        let idle = tokio::net::TcpStream::connect(addr).await.unwrap();
        drop(idle);

        let resp = reqwest::Client::new()
            .get(format!("{}?code=ok-code&state=state-1", bound.as_str()))
            .send()
            .await
            .unwrap();
        assert!(resp.status().is_success());
        assert_eq!(callback.await.unwrap().unwrap(), "ok-code");
    }

    #[test]
    fn apply_auth_header_replaces_case_variant_and_same_second_reauth_wins() {
        let mut server = ChatMcpServer::default();
        server
            .headers
            .insert("authorization".to_string(), "Bearer old".to_string());
        apply_auth_header(&mut server, "new-token");
        assert_eq!(server.headers.len(), 1);
        assert_eq!(
            server.headers.get("Authorization").map(String::as_str),
            Some("Bearer new-token")
        );

        let mut incoming = oauth_auth(Some("rt"), Some(5000));
        incoming.access_token = "reauth-same-sec".to_string();
        let mut live = oauth_auth(Some("rt"), Some(5000));
        live.access_token = "old-same-sec".to_string();
        let picked = prefer_live_oauth_auth(Some(&incoming), Some(&live)).unwrap();
        assert_eq!(picked.access_token, "reauth-same-sec");
    }

    #[tokio::test]
    async fn dcr_includes_native_application_type_and_surfaces_plain_text_errors() {
        let (dcr_url, dcr_request) = oauth_endpoint(r#"{"client_id":"native-client"}"#).await;
        let _ = register_client(
            &reqwest::Client::new(),
            &dcr_url,
            "http://127.0.0.1:12345/callback",
            &[],
            &[],
        )
        .await
        .unwrap();
        let raw = dcr_request.await.unwrap();
        let body: serde_json::Value =
            serde_json::from_str(raw.split_once("\r\n\r\n").unwrap().1).unwrap();
        assert_eq!(body["application_type"], "native");

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let err_url = format!("http://{}/token", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buf = [0_u8; 4096];
            let _ = stream.read(&mut buf).await;
            let body = "<html>502 Bad Gateway</html>";
            let raw = format!(
                "HTTP/1.1 502 Bad Gateway\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(raw.as_bytes()).await;
        });
        let err = refresh_access_token(
            &reqwest::Client::new(),
            &err_url,
            "rt",
            Some("cid"),
            None,
            None,
            None,
        )
        .await
        .expect_err("502 HTML should surface status and body");
        assert!(err.contains("502"), "{err}");
        assert!(err.contains("502 Bad Gateway"), "{err}");
    }
}
