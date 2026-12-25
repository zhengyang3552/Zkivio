//! App-wide outbound proxy: the single owner of how Kivio reaches the network.
//!
//! `Settings.network_proxy` supplies the default for outbound HTTP clients, child processes
//! (CLI agents, MCP stdio servers, shells, installers, the HTML preview browser) and, on Windows,
//! the WebView2 windows. Individual providers can choose a direct HTTP client.
//!
//! - `system`: OS / inherited environment proxy (the behaviour before this setting existed).
//! - `none`: always connect directly.
//! - `custom`: route through one `http`/`https`/`socks5`/`socks5h` proxy URL.
//!
//! Loopback traffic always bypasses a custom proxy, so local IPC (Kivio-server, hooks, CLI
//! loopback servers) never leaks bearer credentials to a third party. Callers that talk only to
//! loopback keep building `no_proxy()` clients on purpose.
//!
//! Lifecycle: [`install`] runs once at startup and after every published settings change. It
//! bumps a generation counter; [`SharedHttp`] caches rebuild lazily on the next use, while
//! requests already in flight finish on the client they started with. WebView2 reads its
//! proxy only when the browser process starts, so [`webview_browser_args`] is frozen at the
//! first window and a change takes effect after restarting Kivio.

use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{OnceLock, RwLock};
use std::time::{Duration, Instant};

use base64::Engine as _;
use serde::Serialize;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::{
    handshake::client::Response as WsResponse, http::Request as WsRequest, Error as WsError,
};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

pub use kivio_host_core::network_proxy::{
    bypass_entries, is_safe_bypass_entry, parse_url, sanitize, validate, NetworkProxySettings,
    MODE_CUSTOM, MODE_NONE, MODE_SYSTEM,
};

/// Hosts that never go through a custom proxy, whatever the user's bypass list says.
const LOOPBACK_BYPASS: [&str; 3] = ["localhost", "127.0.0.1", "::1"];
/// Extra loopback/emulator host bypassed when deriving `NO_PROXY` from Windows system proxy.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
const WINDOWS_SYSTEM_EXTRA_BYPASS: &str = "10.0.2.2";
const PROXY_ENV: [&str; 3] = ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY"];
const TEST_URL: &str = "https://www.google.com/generate_204";
const TEST_TIMEOUT: Duration = Duration::from_secs(10);

/// User bypass list plus the mandatory loopback hosts.
fn full_bypass(settings: &NetworkProxySettings) -> Vec<String> {
    let mut entries = bypass_entries(&settings.bypass);
    for host in LOOPBACK_BYPASS {
        if !entries.iter().any(|e| e.eq_ignore_ascii_case(host)) {
            entries.push(host.to_string());
        }
    }
    entries
}

// ---------------------------------------------------------------------------
// Active configuration
// ---------------------------------------------------------------------------

static ACTIVE: RwLock<Option<NetworkProxySettings>> = RwLock::new(None);
static GENERATION: AtomicU64 = AtomicU64::new(1);

fn active() -> NetworkProxySettings {
    ACTIVE
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .unwrap_or_default()
}

pub fn generation() -> u64 {
    GENERATION.load(Ordering::Acquire)
}

/// Apply a canonical setting to the whole process. No-op when nothing changed.
pub fn install(settings: &NetworkProxySettings) {
    let mut settings = settings.clone();
    sanitize(&mut settings);
    {
        let mut slot = ACTIVE.write().unwrap_or_else(|e| e.into_inner());
        if slot.as_ref() == Some(&settings) {
            return;
        }
        // The first install also freezes the WebView proxy for this process.
        let _ = webview_browser_args_for(&settings);
        apply_child_env(&settings);
        *slot = Some(settings);
    }
    GENERATION.fetch_add(1, Ordering::AcqRel);
}

// ---------------------------------------------------------------------------
// HTTP clients
// ---------------------------------------------------------------------------

/// A `reqwest::Client::builder()` that follows the app-wide proxy.
pub fn client_builder() -> reqwest::ClientBuilder {
    apply(reqwest::Client::builder(), &active())
}

fn apply(
    builder: reqwest::ClientBuilder,
    settings: &NetworkProxySettings,
) -> reqwest::ClientBuilder {
    match settings.mode.as_str() {
        MODE_NONE => builder.no_proxy(),
        MODE_CUSTOM => match custom_proxy(settings) {
            Ok(proxy) => builder.no_proxy().proxy(proxy),
            Err(error) => {
                // Unreachable for sanitized settings; keep the system route rather than guess.
                eprintln!("[network-proxy] ignoring invalid custom proxy: {error}");
                builder
            }
        },
        _ => builder,
    }
}

fn custom_proxy(settings: &NetworkProxySettings) -> Result<reqwest::Proxy, String> {
    let url = parse_url(settings.url.trim())?;
    let proxy = reqwest::Proxy::all(url.as_str()).map_err(|e| e.to_string())?;
    Ok(proxy.no_proxy(reqwest::NoProxy::from_string(
        &full_bypass(settings).join(","),
    )))
}

/// A cached client that is rebuilt after the proxy setting changes. Clones handed out earlier
/// keep their connection pool, so streams in flight are never cut by a settings save.
pub struct SharedHttp {
    build: Option<fn() -> reqwest::Client>,
    slot: RwLock<Option<(u64, reqwest::Client)>>,
}

impl SharedHttp {
    /// Follows the app-wide proxy; `build` must start from [`client_builder`].
    pub const fn live(build: fn() -> reqwest::Client) -> Self {
        Self {
            build: Some(build),
            slot: RwLock::new(None),
        }
    }

    /// A fixed client (tests and fakes). Never rebuilt.
    pub fn fixed(client: reqwest::Client) -> Self {
        Self {
            build: None,
            slot: RwLock::new(Some((0, client))),
        }
    }

    pub fn get(&self) -> reqwest::Client {
        let Some(build) = self.build else {
            let slot = self.slot.read().unwrap_or_else(|e| e.into_inner());
            return slot.as_ref().map(|(_, c)| c.clone()).unwrap_or_default();
        };
        let current = generation();
        if let Some((built, client)) = &*self.slot.read().unwrap_or_else(|e| e.into_inner()) {
            if *built == current {
                return client.clone();
            }
        }
        let client = build();
        *self.slot.write().unwrap_or_else(|e| e.into_inner()) = Some((current, client.clone()));
        client
    }
}

impl From<reqwest::Client> for SharedHttp {
    fn from(client: reqwest::Client) -> Self {
        Self::fixed(client)
    }
}

// ---------------------------------------------------------------------------
// WebSocket clients (HTTP CONNECT & SOCKS5 proxy support)
// ---------------------------------------------------------------------------

pub type ProxiedWsStream = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// Connects an outbound WebSocket following the app-wide `NetworkProxySettings`
/// (`system` env + OS proxy, `none` direct, or `custom` HTTP CONNECT / SOCKS5 proxy).
/// Loopback hosts and bypass-list entries always connect directly.
pub async fn connect_websocket(
    request: WsRequest<()>,
) -> Result<(ProxiedWsStream, WsResponse), WsError> {
    let settings = active();
    connect_websocket_with_settings(request, &settings).await
}

pub async fn connect_websocket_with_settings(
    request: WsRequest<()>,
    settings: &NetworkProxySettings,
) -> Result<(ProxiedWsStream, WsResponse), WsError> {
    let target_host = request.uri().host().unwrap_or_default().to_string();
    let is_wss = request
        .uri()
        .scheme_str()
        .is_some_and(|s| s.eq_ignore_ascii_case("wss"));
    let target_port = request
        .uri()
        .port_u16()
        .unwrap_or(if is_wss { 443 } else { 80 });

    if target_host.is_empty() || is_loopback_host(&target_host) {
        return tokio_tungstenite::connect_async(request).await;
    }

    let Some(proxy_url) = resolve_ws_proxy_url(&target_host, is_wss, settings).await else {
        return tokio_tungstenite::connect_async(request).await;
    };

    let tcp = dial_tcp_via_proxy(&proxy_url, &target_host, target_port)
        .await
        .map_err(WsError::Io)?;
    tokio_tungstenite::client_async_tls(request, tcp).await
}

async fn resolve_ws_proxy_url(
    target_host: &str,
    is_wss: bool,
    settings: &NetworkProxySettings,
) -> Option<reqwest::Url> {
    match settings.mode.as_str() {
        MODE_NONE => None,
        MODE_CUSTOM => {
            if host_matches_bypass(target_host, &full_bypass(settings)) {
                return None;
            }
            parse_url(settings.url.trim()).ok()
        }
        _ => {
            let env_bypass = std::env::var("NO_PROXY")
                .or_else(|_| std::env::var("no_proxy"))
                .unwrap_or_default();
            let mut rules = bypass_entries(&env_bypass);
            for host in LOOPBACK_BYPASS {
                if !rules.iter().any(|e| e.eq_ignore_ascii_case(host)) {
                    rules.push(host.to_string());
                }
            }
            if host_matches_bypass(target_host, &rules) {
                return None;
            }
            let vars: &[&str] = if is_wss {
                &[
                    "HTTPS_PROXY",
                    "https_proxy",
                    "ALL_PROXY",
                    "all_proxy",
                    "HTTP_PROXY",
                    "http_proxy",
                ]
            } else {
                &[
                    "HTTP_PROXY",
                    "http_proxy",
                    "ALL_PROXY",
                    "all_proxy",
                    "HTTPS_PROXY",
                    "https_proxy",
                ]
            };
            for name in vars {
                if let Ok(raw) = std::env::var(name) {
                    if let Ok(url) = parse_url(raw.trim()) {
                        return Some(url);
                    }
                }
            }
            resolve_os_system_ws_proxy(target_host, is_wss).await
        }
    }
}

fn host_matches_os_bypass(raw_host: &str, rules: &[String]) -> bool {
    let host = raw_host
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']');
    if host.is_empty() {
        return false;
    }
    if rules
        .iter()
        .any(|rule| rule.eq_ignore_ascii_case("<local>"))
        && !host.contains('.')
        && !host.contains(':')
    {
        return true;
    }
    host_matches_bypass(host, rules)
}

fn build_proxy_url(scheme: &str, host: &str, port: &str) -> Option<reqwest::Url> {
    let host = host.trim().trim_start_matches('[').trim_end_matches(']');
    let port = port.trim().parse::<u16>().ok()?;
    if host.is_empty() || port == 0 {
        return None;
    }
    let formatted_host = if host.contains(':') {
        format!("[{host}]")
    } else {
        host.to_string()
    };
    parse_url(&format!("{scheme}://{formatted_host}:{port}")).ok()
}

/// 解析 macOS `scutil --proxy` 输出，在 `mode = "system"` 且未设环境变量时复用系统代理（如 Clash/Surge）。
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn parse_macos_scutil_proxy(stdout: &str, target_host: &str, is_wss: bool) -> Option<reqwest::Url> {
    let mut in_exceptions = false;
    let mut exceptions: Vec<String> = Vec::new();
    let mut exclude_simple_hostnames = false;
    let mut https_enable = false;
    let mut https_host = String::new();
    let mut https_port = String::new();
    let mut http_enable = false;
    let mut http_host = String::new();
    let mut http_port = String::new();
    let mut socks_enable = false;
    let mut socks_host = String::new();
    let mut socks_port = String::new();

    for raw_line in stdout.lines() {
        let line = raw_line.trim();
        if in_exceptions {
            if line == "}" {
                in_exceptions = false;
                continue;
            }
            if let Some((_, val)) = line.split_once(':') {
                let entry = val.trim();
                if !entry.is_empty() {
                    exceptions.push(entry.to_string());
                }
            }
            continue;
        }
        let Some((key, val)) = line.split_once(':') else {
            continue;
        };
        let key = key.trim();
        let val = val.trim();
        if key == "ExceptionsList" && val.contains('{') {
            in_exceptions = true;
            continue;
        }
        match key {
            "ExcludeSimpleHostnames" => exclude_simple_hostnames = val == "1",
            "HTTPSEnable" => https_enable = val == "1",
            "HTTPSProxy" => https_host = val.to_string(),
            "HTTPSPort" => https_port = val.to_string(),
            "HTTPEnable" => http_enable = val == "1",
            "HTTPProxy" => http_host = val.to_string(),
            "HTTPPort" => http_port = val.to_string(),
            "SOCKSEnable" => socks_enable = val == "1",
            "SOCKSProxy" => socks_host = val.to_string(),
            "SOCKSPort" => socks_port = val.to_string(),
            _ => {}
        }
    }

    if exclude_simple_hostnames {
        exceptions.push("<local>".to_string());
    }
    if host_matches_os_bypass(target_host, &exceptions) {
        return None;
    }

    let https_url = https_enable
        .then(|| build_proxy_url("http", &https_host, &https_port))
        .flatten();
    let http_url = http_enable
        .then(|| build_proxy_url("http", &http_host, &http_port))
        .flatten();
    let socks_url = socks_enable
        .then(|| build_proxy_url("socks5h", &socks_host, &socks_port))
        .flatten();

    if is_wss {
        https_url.or(socks_url).or(http_url)
    } else {
        http_url.or(socks_url).or(https_url)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
struct WindowsChildProxyEnv {
    http_proxy: Option<String>,
    https_proxy: Option<String>,
    all_proxy: Option<String>,
    no_proxy: String,
}

#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn format_env_proxy_url(url: &reqwest::Url) -> String {
    let raw = url.as_str();
    if url.path() == "/" && url.query().is_none() && url.fragment().is_none() {
        raw.trim_end_matches('/').to_string()
    } else {
        raw.to_string()
    }
}

#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn parse_windows_registry_proxy_entry(default_scheme: &str, raw: &str) -> Option<reqwest::Url> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.contains("://") {
        return parse_url(trimmed).ok();
    }
    parse_url(&format!("{default_scheme}://{trimmed}")).ok()
}

/// 将 Windows 注册表 `Internet Settings` 的代理配置转为子进程环境变量（`HTTP_PROXY` / `HTTPS_PROXY` / `ALL_PROXY` / `NO_PROXY`）。
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn windows_registry_child_proxy_env(
    proxy_enable: u32,
    proxy_server: &str,
    proxy_override: &str,
) -> Option<WindowsChildProxyEnv> {
    if proxy_enable == 0 {
        return None;
    }
    let server = proxy_server.trim();
    if server.is_empty() {
        return None;
    }

    let (http_url, https_url, socks_url) = if !server.contains('=') {
        let url = parse_windows_registry_proxy_entry("http", server)?;
        if url.scheme().starts_with("socks") {
            (Some(url.clone()), Some(url.clone()), Some(url))
        } else {
            (Some(url.clone()), Some(url), None)
        }
    } else {
        let mut http_url = None;
        let mut https_url = None;
        let mut socks_url = None;
        for part in server.split(';').map(str::trim).filter(|s| !s.is_empty()) {
            let Some((scheme, addr)) = part.split_once('=') else {
                continue;
            };
            match scheme.trim().to_ascii_lowercase().as_str() {
                "https" => https_url = parse_windows_registry_proxy_entry("http", addr),
                "http" => http_url = parse_windows_registry_proxy_entry("http", addr),
                "socks" | "socks5" | "socks5h" => {
                    socks_url = parse_windows_registry_proxy_entry("socks5h", addr)
                }
                _ => {}
            }
        }
        let resolved_http = http_url
            .clone()
            .or_else(|| https_url.clone())
            .or_else(|| socks_url.clone());
        let resolved_https = https_url.or(http_url).or_else(|| socks_url.clone());
        (resolved_http, resolved_https, socks_url)
    };

    if http_url.is_none() && https_url.is_none() && socks_url.is_none() {
        return None;
    }

    let mut no_proxy: Vec<String> = LOOPBACK_BYPASS
        .iter()
        .map(|h| (*h).to_string())
        .chain(std::iter::once(WINDOWS_SYSTEM_EXTRA_BYPASS.to_string()))
        .collect();
    for entry in proxy_override
        .split([';', ',', ' ', '\t'])
        .map(str::trim)
        .filter(|e| !e.is_empty() && !e.eq_ignore_ascii_case("<local>"))
    {
        if !no_proxy
            .iter()
            .any(|existing| existing.eq_ignore_ascii_case(entry))
        {
            no_proxy.push(entry.to_string());
        }
    }

    Some(WindowsChildProxyEnv {
        http_proxy: http_url.as_ref().map(format_env_proxy_url),
        https_proxy: https_url.as_ref().map(format_env_proxy_url),
        all_proxy: socks_url.as_ref().map(format_env_proxy_url),
        no_proxy: no_proxy.join(","),
    })
}

/// 解析 Windows 注册表 `Internet Settings` 的代理配置（`ProxyEnable` / `ProxyServer` / `ProxyOverride`）。
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn parse_windows_registry_proxy(
    proxy_enable: u32,
    proxy_server: &str,
    proxy_override: &str,
    target_host: &str,
    is_wss: bool,
) -> Option<reqwest::Url> {
    if proxy_enable == 0 {
        return None;
    }
    let server = proxy_server.trim();
    if server.is_empty() {
        return None;
    }
    let overrides: Vec<String> = proxy_override
        .split([';', ',', ' ', '\t'])
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .map(str::to_string)
        .collect();
    if host_matches_os_bypass(target_host, &overrides) {
        return None;
    }

    if !server.contains('=') {
        return parse_windows_registry_proxy_entry("http", server);
    }

    let mut https_url = None;
    let mut http_url = None;
    let mut socks_url = None;
    for part in server.split(';').map(str::trim).filter(|s| !s.is_empty()) {
        let Some((scheme, addr)) = part.split_once('=') else {
            continue;
        };
        match scheme.trim().to_ascii_lowercase().as_str() {
            "https" => https_url = parse_windows_registry_proxy_entry("http", addr),
            "http" => http_url = parse_windows_registry_proxy_entry("http", addr),
            "socks" | "socks5" | "socks5h" => {
                socks_url = parse_windows_registry_proxy_entry("socks5h", addr)
            }
            _ => {}
        }
    }

    if is_wss {
        https_url.or(socks_url).or(http_url)
    } else {
        http_url.or(socks_url).or(https_url)
    }
}

#[cfg(target_os = "macos")]
async fn resolve_os_system_ws_proxy(target_host: &str, is_wss: bool) -> Option<reqwest::Url> {
    let output = tokio::time::timeout(
        Duration::from_secs(2),
        tokio::process::Command::new("scutil")
            .arg("--proxy")
            .output(),
    )
    .await
    .ok()?
    .ok()?;
    if !output.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    parse_macos_scutil_proxy(&stdout, target_host, is_wss)
}

#[cfg(target_os = "windows")]
async fn resolve_os_system_ws_proxy(target_host: &str, is_wss: bool) -> Option<reqwest::Url> {
    let host = target_host.to_string();
    tokio::task::spawn_blocking(move || read_windows_system_ws_proxy(&host, is_wss))
        .await
        .ok()
        .flatten()
}

#[cfg(target_os = "windows")]
fn read_windows_registry_internet_settings() -> Option<(u32, String, String)> {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::ERROR_SUCCESS;
    use windows::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ,
        REG_VALUE_TYPE,
    };

    fn wide(s: &str) -> Vec<u16> {
        std::ffi::OsStr::new(s)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    unsafe fn read_dword(hkey: HKEY, name: &str) -> Option<u32> {
        let name_w = wide(name);
        let mut value_type = REG_VALUE_TYPE(0);
        let mut buf = [0u8; 4];
        let mut size = buf.len() as u32;
        let status = RegQueryValueExW(
            hkey,
            PCWSTR(name_w.as_ptr()),
            None,
            Some(&mut value_type),
            Some(buf.as_mut_ptr()),
            Some(&mut size),
        );
        (status == ERROR_SUCCESS && size == 4).then(|| u32::from_le_bytes(buf))
    }

    unsafe fn read_sz(hkey: HKEY, name: &str) -> Option<String> {
        let name_w = wide(name);
        let mut value_type = REG_VALUE_TYPE(0);
        let mut size: u32 = 0;
        let status = RegQueryValueExW(
            hkey,
            PCWSTR(name_w.as_ptr()),
            None,
            Some(&mut value_type),
            None,
            Some(&mut size),
        );
        if status != ERROR_SUCCESS || size == 0 {
            return None;
        }
        let mut buf = vec![0u8; size as usize];
        let mut sz = size;
        let status2 = RegQueryValueExW(
            hkey,
            PCWSTR(name_w.as_ptr()),
            None,
            Some(&mut value_type),
            Some(buf.as_mut_ptr()),
            Some(&mut sz),
        );
        if status2 != ERROR_SUCCESS {
            return None;
        }
        let u16s: Vec<u16> = buf
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        let mut s = String::from_utf16_lossy(&u16s);
        while s.ends_with('\0') {
            s.pop();
        }
        Some(s)
    }

    unsafe {
        let mut hkey = HKEY::default();
        let subkey_w = wide("Software\\Microsoft\\Windows\\CurrentVersion\\Internet Settings");
        let status = RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey_w.as_ptr()),
            None,
            KEY_READ,
            &mut hkey,
        );
        if status != ERROR_SUCCESS {
            return None;
        }
        let enable = read_dword(hkey, "ProxyEnable").unwrap_or(0);
        let server = read_sz(hkey, "ProxyServer").unwrap_or_default();
        let overrides = read_sz(hkey, "ProxyOverride").unwrap_or_default();
        let _ = RegCloseKey(hkey);
        Some((enable, server, overrides))
    }
}

#[cfg(target_os = "windows")]
fn read_windows_system_ws_proxy(target_host: &str, is_wss: bool) -> Option<reqwest::Url> {
    let (enable, server, overrides) = read_windows_registry_internet_settings()?;
    parse_windows_registry_proxy(enable, &server, &overrides, target_host, is_wss)
}

#[cfg(target_os = "windows")]
fn read_windows_system_child_proxy_env() -> Option<WindowsChildProxyEnv> {
    let (enable, server, overrides) = read_windows_registry_internet_settings()?;
    windows_registry_child_proxy_env(enable, &server, &overrides)
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
async fn resolve_os_system_ws_proxy(_target_host: &str, _is_wss: bool) -> Option<reqwest::Url> {
    None
}

fn is_loopback_host(raw: &str) -> bool {
    let host = raw.trim().trim_start_matches('[').trim_end_matches(']');
    if host.eq_ignore_ascii_case("localhost") || host.to_ascii_lowercase().ends_with(".localhost") {
        return true;
    }
    match host.parse::<IpAddr>() {
        Ok(IpAddr::V4(v4)) => v4.is_loopback(),
        Ok(IpAddr::V6(v6)) => {
            v6.is_loopback() || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
        }
        Err(_) => false,
    }
}

fn host_matches_bypass(raw_host: &str, rules: &[String]) -> bool {
    let host = raw_host
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase();
    if host.is_empty() {
        return false;
    }
    if is_loopback_host(&host) {
        return true;
    }
    let host_ip = host.parse::<IpAddr>().ok();
    for raw_rule in rules {
        let rule = raw_rule.trim().to_ascii_lowercase();
        if rule.is_empty() {
            continue;
        }
        if rule == "*" {
            return true;
        }
        if let Some((addr_str, prefix_str)) = rule.split_once('/') {
            if let (Some(ip), Ok(prefix)) = (host_ip, prefix_str.parse::<u8>()) {
                if matches_cidr(ip, addr_str, prefix) {
                    return true;
                }
            }
            continue;
        }
        let clean = if rule.starts_with('[') && rule.ends_with(']') {
            &rule[1..rule.len() - 1]
        } else if !rule.contains("::") {
            match rule.split_once(':') {
                Some((h, p)) if !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) => h,
                _ => rule.as_str(),
            }
        } else {
            rule.as_str()
        };
        if let Some(suffix) = clean.strip_prefix("*.") {
            if !suffix.is_empty() && host.ends_with(&format!(".{suffix}")) {
                return true;
            }
        } else if let Some(prefix) = clean.strip_suffix(".*") {
            // Windows WinINET ProxyOverride 常见写法：192.168.* / 10.* / 172.16.*
            if !prefix.is_empty() && host.starts_with(&format!("{prefix}.")) {
                return true;
            }
        } else if let Some(bare) = clean.strip_prefix('.') {
            if !bare.is_empty() && (host == bare || host.ends_with(clean)) {
                return true;
            }
        } else if host == clean || (host_ip.is_none() && host.ends_with(&format!(".{clean}"))) {
            return true;
        }
    }
    false
}

fn parse_cidr_base(base_str: &str) -> Option<IpAddr> {
    if let Ok(ip) = base_str.parse::<IpAddr>() {
        return Some(ip);
    }
    // macOS 默认 ExceptionsList 包含简写 IPv4 CIDR（如 169.254/16、10/8）。
    let parts: Vec<&str> = base_str.split('.').collect();
    if !(1..4).contains(&parts.len()) {
        return None;
    }
    let mut octets = [0u8; 4];
    for (idx, part) in parts.iter().enumerate() {
        octets[idx] = part.parse::<u8>().ok()?;
    }
    Some(IpAddr::V4(Ipv4Addr::from(octets)))
}

fn matches_cidr(ip: IpAddr, base_str: &str, prefix: u8) -> bool {
    match (ip, parse_cidr_base(base_str)) {
        (IpAddr::V4(v4), Some(IpAddr::V4(base))) if prefix <= 32 => {
            if prefix == 0 {
                return true;
            }
            let mask = u32::MAX << (32 - prefix);
            (u32::from(v4) & mask) == (u32::from(base) & mask)
        }
        (IpAddr::V6(v6), Some(IpAddr::V6(base))) if prefix <= 128 => {
            if prefix == 0 {
                return true;
            }
            let mask = u128::MAX << (128 - prefix);
            (u128::from(v6) & mask) == (u128::from(base) & mask)
        }
        _ => false,
    }
}

fn decoded_proxy_credentials(proxy_url: &reqwest::Url) -> Option<(String, String)> {
    let raw_user = proxy_url.username();
    let raw_pass = proxy_url.password();
    if raw_user.is_empty() && raw_pass.is_none() {
        return None;
    }
    let user = percent_encoding::percent_decode_str(raw_user)
        .decode_utf8_lossy()
        .into_owned();
    let pass = raw_pass
        .map(|p| {
            percent_encoding::percent_decode_str(p)
                .decode_utf8_lossy()
                .into_owned()
        })
        .unwrap_or_default();
    Some((user, pass))
}

async fn dial_tcp_via_proxy(
    proxy_url: &reqwest::Url,
    target_host: &str,
    target_port: u16,
) -> io::Result<TcpStream> {
    let proxy_host = proxy_url
        .host_str()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "proxy missing host"))?
        .trim_start_matches('[')
        .trim_end_matches(']');
    let scheme = proxy_url.scheme();
    let proxy_port = proxy_url.port_or_known_default().unwrap_or(match scheme {
        "https" => 443,
        "socks5" | "socks5h" => 1080,
        _ => 80,
    });
    let creds = decoded_proxy_credentials(proxy_url);

    match scheme {
        "http" => {
            let mut stream = TcpStream::connect((proxy_host, proxy_port)).await?;
            http_connect_handshake(&mut stream, target_host, target_port, creds.as_ref()).await?;
            Ok(stream)
        }
        "socks5" | "socks5h" => {
            let mut stream = TcpStream::connect((proxy_host, proxy_port)).await?;
            socks5_connect_handshake(&mut stream, target_host, target_port, creds.as_ref()).await?;
            Ok(stream)
        }
        "https" => Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "HTTPS proxy tunneling for WebSocket is not supported; use http:// or socks5:// proxy",
        )),
        other => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("unsupported WebSocket proxy scheme: {other}"),
        )),
    }
}

async fn http_connect_handshake(
    stream: &mut TcpStream,
    target_host: &str,
    target_port: u16,
    creds: Option<&(String, String)>,
) -> io::Result<()> {
    let host = target_host.trim_start_matches('[').trim_end_matches(']');
    let authority = if host.contains(':') {
        format!("[{host}]:{target_port}")
    } else {
        format!("{host}:{target_port}")
    };
    let mut req = format!("CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n");
    if let Some((user, pass)) = creds {
        let encoded =
            base64::engine::general_purpose::STANDARD.encode(format!("{user}:{pass}").as_bytes());
        req.push_str(&format!("Proxy-Authorization: Basic {encoded}\r\n"));
    }
    req.push_str("\r\n");
    stream.write_all(req.as_bytes()).await?;
    stream.flush().await?;

    // Read header block byte-by-byte so we never over-read into the tunneled TLS/WS stream.
    let mut header_bytes = Vec::with_capacity(256);
    let mut byte = [0u8; 1];
    while !header_bytes.ends_with(b"\r\n\r\n") {
        if header_bytes.len() >= 8192 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "HTTP proxy CONNECT response header too large",
            ));
        }
        let n = stream.read(&mut byte).await?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "HTTP proxy closed connection during CONNECT",
            ));
        }
        header_bytes.push(byte[0]);
    }
    let header_text = String::from_utf8_lossy(&header_bytes);
    let status_line = header_text.lines().next().unwrap_or_default();
    let code = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);
    if code == 407 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "HTTP proxy authentication required (407)",
        ));
    }
    if !(200..300).contains(&code) {
        return Err(io::Error::other(format!(
            "HTTP proxy CONNECT rejected with status: {status_line}"
        )));
    }
    Ok(())
}

async fn socks5_connect_handshake(
    stream: &mut TcpStream,
    target_host: &str,
    target_port: u16,
    creds: Option<&(String, String)>,
) -> io::Result<()> {
    // 1. Method negotiation (RFC 1928)
    let methods: &[u8] = if creds.is_some() {
        &[0x05, 0x02, 0x00, 0x02]
    } else {
        &[0x05, 0x01, 0x00]
    };
    stream.write_all(methods).await?;
    let mut reply = [0u8; 2];
    stream.read_exact(&mut reply).await?;
    if reply[0] != 0x05 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid SOCKS5 greeting version",
        ));
    }
    match reply[1] {
        0x00 => {}
        0x02 => {
            // Username/password subnegotiation (RFC 1929)
            let (user, pass) = creds.ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "SOCKS5 proxy requires authentication",
                )
            })?;
            if user.len() > 255 || pass.len() > 255 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "SOCKS5 credentials exceed 255 bytes",
                ));
            }
            let mut auth = Vec::with_capacity(3 + user.len() + pass.len());
            auth.push(0x01);
            auth.push(user.len() as u8);
            auth.extend_from_slice(user.as_bytes());
            auth.push(pass.len() as u8);
            auth.extend_from_slice(pass.as_bytes());
            stream.write_all(&auth).await?;
            let mut auth_reply = [0u8; 2];
            stream.read_exact(&mut auth_reply).await?;
            if auth_reply[1] != 0x00 {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "SOCKS5 proxy authentication failed",
                ));
            }
        }
        0xff => {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "SOCKS5 proxy rejected authentication methods",
            ));
        }
        other => {
            return Err(io::Error::other(format!(
                "unsupported SOCKS5 authentication method: {other}"
            )));
        }
    }

    // 2. CONNECT request
    let clean_host = target_host.trim_start_matches('[').trim_end_matches(']');
    let mut req = Vec::with_capacity(7 + clean_host.len());
    req.extend_from_slice(&[0x05, 0x01, 0x00]);
    if let Ok(v4) = clean_host.parse::<Ipv4Addr>() {
        req.push(0x01);
        req.extend_from_slice(&v4.octets());
    } else if let Ok(v6) = clean_host.parse::<Ipv6Addr>() {
        req.push(0x04);
        req.extend_from_slice(&v6.octets());
    } else {
        if clean_host.len() > 255 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "target hostname exceeds 255 bytes",
            ));
        }
        req.push(0x03);
        req.push(clean_host.len() as u8);
        req.extend_from_slice(clean_host.as_bytes());
    }
    req.extend_from_slice(&target_port.to_be_bytes());
    stream.write_all(&req).await?;
    stream.flush().await?;

    // 3. CONNECT reply
    let mut head = [0u8; 4];
    stream.read_exact(&mut head).await?;
    if head[0] != 0x05 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid SOCKS5 reply version",
        ));
    }
    if head[1] != 0x00 {
        return Err(io::Error::other(format!(
            "SOCKS5 CONNECT failed with reply code 0x{:02x}",
            head[1]
        )));
    }
    match head[3] {
        0x01 => {
            let mut sink = [0u8; 6];
            stream.read_exact(&mut sink).await?;
        }
        0x04 => {
            let mut sink = [0u8; 18];
            stream.read_exact(&mut sink).await?;
        }
        0x03 => {
            let mut len = [0u8; 1];
            stream.read_exact(&mut len).await?;
            let mut sink = vec![0u8; len[0] as usize + 2];
            stream.read_exact(&mut sink).await?;
        }
        other => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unknown SOCKS5 ATYP: {other}"),
            ));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Child processes
// ---------------------------------------------------------------------------

/// The inherited proxy environment, captured before the first change so `system` restores it.
static ORIGINAL_ENV: OnceLock<Vec<(String, Option<std::ffi::OsString>)>> = OnceLock::new();

fn env_names() -> Vec<String> {
    let mut names: Vec<String> = PROXY_ENV.iter().map(|n| n.to_string()).collect();
    names.push("NO_PROXY".into());
    // Windows environment names are case-insensitive; Unix tools read both spellings.
    if !cfg!(windows) {
        let lower: Vec<String> = names.iter().map(|n| n.to_ascii_lowercase()).collect();
        names.extend(lower);
    }
    names
}

/// Children inherit the process environment (the same pattern as PATH and LANG in `path_env`),
/// so one write covers CLI agents, MCP stdio servers, shell tools, the terminal and installers.
fn apply_child_env(settings: &NetworkProxySettings) {
    let original = ORIGINAL_ENV.get_or_init(|| {
        env_names()
            .into_iter()
            .map(|name| {
                let value = std::env::var_os(&name);
                (name, value)
            })
            .collect()
    });
    let set = |name: &str, value: Option<&str>| {
        let names = if cfg!(windows) {
            vec![name.to_string()]
        } else {
            vec![name.to_string(), name.to_ascii_lowercase()]
        };
        for name in names {
            match value {
                Some(value) => std::env::set_var(&name, value),
                None => std::env::remove_var(&name),
            }
        }
    };
    match settings.mode.as_str() {
        MODE_CUSTOM => {
            // Set NO_PROXY before proxy URLs so concurrent readers never observe a proxy without loopback bypass.
            set("NO_PROXY", Some(&full_bypass(settings).join(",")));
            for name in PROXY_ENV {
                set(name, Some(&settings.url));
            }
        }
        MODE_NONE => {
            for name in PROXY_ENV {
                set(name, None);
            }
            restore(original, |name| name.eq_ignore_ascii_case("NO_PROXY"));
        }
        _ => {
            restore(original, |_| true);
            #[cfg(target_os = "windows")]
            {
                let has_original_proxy = original.iter().any(|(name, value)| {
                    PROXY_ENV.iter().any(|p| p.eq_ignore_ascii_case(name))
                        && value
                            .as_deref()
                            .and_then(|v| v.to_str())
                            .is_some_and(|v| !v.trim().is_empty())
                });
                if !has_original_proxy {
                    if let Some(win_env) = read_windows_system_child_proxy_env() {
                        let mut no_proxy_entries: Vec<String> = original
                            .iter()
                            .find(|(name, _)| name.eq_ignore_ascii_case("NO_PROXY"))
                            .and_then(|(_, value)| value.as_deref())
                            .and_then(|v| v.to_str())
                            .map(bypass_entries)
                            .unwrap_or_default();
                        for entry in bypass_entries(&win_env.no_proxy) {
                            if !no_proxy_entries
                                .iter()
                                .any(|existing| existing.eq_ignore_ascii_case(&entry))
                            {
                                no_proxy_entries.push(entry);
                            }
                        }
                        if !no_proxy_entries.is_empty() {
                            set("NO_PROXY", Some(&no_proxy_entries.join(",")));
                        }
                        if let Some(ref v) = win_env.http_proxy {
                            set("HTTP_PROXY", Some(v));
                        }
                        if let Some(ref v) = win_env.https_proxy {
                            set("HTTPS_PROXY", Some(v));
                        }
                        if let Some(ref v) = win_env.all_proxy {
                            set("ALL_PROXY", Some(v));
                        }
                    }
                }
            }
        }
    }
}

fn restore(original: &[(String, Option<std::ffi::OsString>)], keep: impl Fn(&str) -> bool) {
    for (name, value) in original.iter().filter(|(name, _)| keep(name)) {
        match value {
            Some(value) => std::env::set_var(name, value),
            None => std::env::remove_var(name),
        }
    }
}

// ---------------------------------------------------------------------------
// Chromium (WebView2 and the HTML preview browser)
// ---------------------------------------------------------------------------

/// Chromium command-line flags for a setting. `system` adds nothing (Chromium's default).
/// Chromium flags cannot carry proxy credentials; an authenticating proxy prompts or fails.
fn chromium_args(settings: &NetworkProxySettings) -> Vec<String> {
    match settings.mode.as_str() {
        MODE_NONE => vec!["--no-proxy-server".into()],
        MODE_CUSTOM => {
            let Ok(url) = parse_url(settings.url.trim()) else {
                return Vec::new();
            };
            // Chromium's SOCKS5 already resolves names on the proxy side.
            let scheme = if url.scheme() == "socks5h" {
                "socks5"
            } else {
                url.scheme()
            };
            let host = url.host_str().unwrap_or_default();
            let server = match url.port() {
                Some(port) => format!("{scheme}://{host}:{port}"),
                None => format!("{scheme}://{host}"),
            };
            let mut bypass = full_bypass(settings);
            // Chromium implicitly bypasses loopback unless `<-loopback>` is specified;
            // keep `[::1]` and `<local>` so local/IPv6 loopback hosts stay direct.
            if !bypass.iter().any(|e| e.eq_ignore_ascii_case("[::1]")) {
                bypass.push("[::1]".into());
            }
            bypass.push("<local>".into());
            vec![
                format!("--proxy-server={server}"),
                format!("--proxy-bypass-list={}", bypass.join(";")),
            ]
        }
        _ => Vec::new(),
    }
}

/// Proxy flags for a freshly started headless browser (follows the live setting).
pub fn browser_proxy_args() -> Vec<String> {
    chromium_args(&active())
}

/// WebView2 browser arguments for this process, or `None` to keep wry's defaults (system).
/// Frozen at first use: every WebView2 in one process must share identical arguments.
pub fn webview_browser_args() -> Option<String> {
    webview_browser_args_for(&active())
}

fn webview_browser_args_for(settings: &NetworkProxySettings) -> Option<String> {
    static FROZEN: OnceLock<Option<String>> = OnceLock::new();
    FROZEN
        .get_or_init(|| {
            let args = chromium_args(settings);
            // Setting browser args replaces wry's defaults, so restate them.
            (!args.is_empty()).then(|| {
                format!(
                    "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection {}",
                    args.join(" ")
                )
            })
        })
        .clone()
}

// ---------------------------------------------------------------------------
// Commands
// ---------------------------------------------------------------------------

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NetworkProxyTestResult {
    pub latency_ms: u64,
    pub status: u16,
}

/// Probe a (possibly unsaved) setting with one request to an external endpoint.
pub async fn network_proxy_test(
    settings: NetworkProxySettings,
) -> Result<NetworkProxyTestResult, String> {
    validate(&settings)?;
    let mut settings = settings;
    sanitize(&mut settings);
    let client = apply(reqwest::Client::builder(), &settings)
        .timeout(TEST_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| format!("Cannot create the test client: {e}"))?;
    let started = Instant::now();
    let response = client
        .get(TEST_URL)
        .send()
        .await
        .map_err(|e| format!("Connection failed: {}", describe(&e)))?;
    Ok(NetworkProxyTestResult {
        latency_ms: started.elapsed().as_millis() as u64,
        status: response.status().as_u16(),
    })
}

fn describe(error: &reqwest::Error) -> String {
    use std::error::Error as _;
    if error.is_timeout() {
        return "timed out".into();
    }
    let mut message = error.to_string();
    let mut source = error.source();
    while let Some(inner) = source {
        message = format!("{message}: {inner}");
        source = inner.source();
    }
    message
}

#[cfg(test)]
mod tests {
    use super::*;

    fn custom(url: &str, bypass: &str) -> NetworkProxySettings {
        NetworkProxySettings {
            mode: MODE_CUSTOM.into(),
            url: url.into(),
            bypass: bypass.into(),
        }
    }

    #[test]
    fn sanitize_keeps_valid_custom_and_resets_unusable_settings() {
        let mut valid = custom(" socks5h://u:p@127.0.0.1:1080 ", "a.com;b.com\n a.com");
        sanitize(&mut valid);
        assert_eq!(valid.mode, MODE_CUSTOM);
        assert_eq!(valid.url, "socks5h://u:p@127.0.0.1:1080");
        assert_eq!(valid.bypass, "a.com, b.com");

        for url in ["", "127.0.0.1:7890", "ftp://h:1", "http://h:1/path"] {
            let mut invalid = custom(url, "");
            assert!(validate(&invalid).is_err(), "{url}");
            sanitize(&mut invalid);
            assert_eq!(invalid.mode, MODE_SYSTEM, "{url}");
        }

        let mut unknown = NetworkProxySettings {
            mode: "bogus".into(),
            ..Default::default()
        };
        sanitize(&mut unknown);
        assert_eq!(unknown.mode, MODE_SYSTEM);
    }

    #[test]
    fn chromium_args_map_modes_and_always_bypass_loopback() {
        assert!(chromium_args(&NetworkProxySettings::default()).is_empty());
        let none = NetworkProxySettings {
            mode: MODE_NONE.into(),
            ..Default::default()
        };
        assert_eq!(chromium_args(&none), vec!["--no-proxy-server"]);
        let args = chromium_args(&custom("socks5h://user:secret@10.0.0.2:1080", "corp.local"));
        assert_eq!(args[0], "--proxy-server=socks5://10.0.0.2:1080");
        assert!(!args.join(" ").contains("secret"));
        assert_eq!(
            args[1],
            "--proxy-bypass-list=corp.local;localhost;127.0.0.1;::1;[::1];<local>"
        );
        assert!(validate(&custom("http://127.0.0.1:7890", "\" --flag")).is_err());
        assert!(validate(&custom("http://127.0.0.1:7890", "--disable-web-security")).is_err());
        let mut dirty = custom("http://127.0.0.1:7890", "ok.local, \"bad\", --flag");
        sanitize(&mut dirty);
        assert_eq!(dirty.bypass, "ok.local");
    }

    /// A custom proxy must carry traffic for external hosts but never for loopback.
    #[tokio::test]
    async fn custom_proxy_routes_external_requests_and_bypasses_loopback() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        async fn serve_once(listener: tokio::net::TcpListener, body: &'static str) -> String {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 4096];
            let n = socket.read(&mut buf).await.unwrap();
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(response.as_bytes()).await.unwrap();
            String::from_utf8_lossy(&buf[..n]).into_owned()
        }

        let proxy = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_url = format!("http://{}", proxy.local_addr().unwrap());
        let settings = custom(&proxy_url, "");
        let client = apply(reqwest::Client::builder(), &settings)
            .build()
            .unwrap();

        let proxied = tokio::spawn(serve_once(proxy, "via-proxy"));
        let body = client
            .get("http://example.invalid/ping")
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert_eq!(body, "via-proxy");
        assert!(proxied
            .await
            .unwrap()
            .starts_with("GET http://example.invalid/ping"));

        let local = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let local_url = format!("http://{}/local", local.local_addr().unwrap());
        let direct = tokio::spawn(serve_once(local, "direct"));
        let body = client
            .get(&local_url)
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert_eq!(body, "direct");
        assert!(direct.await.unwrap().starts_with("GET /local"));
    }

    #[test]
    fn fixed_shared_client_is_never_rebuilt() {
        let shared = SharedHttp::fixed(reqwest::Client::new());
        GENERATION.fetch_add(1, Ordering::AcqRel);
        let _ = shared.get();
        assert_eq!(shared.slot.read().unwrap().as_ref().unwrap().0, 0);
    }

    #[tokio::test]
    async fn websocket_http_connect_proxy_sends_auth_and_bypasses_loopback() {
        use futures::{SinkExt, StreamExt};
        use tokio_tungstenite::tungstenite::client::IntoClientRequest;

        // Spin up a local echo WebSocket server
        let ws_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let ws_addr = ws_listener.local_addr().unwrap();
        let ws_server = tokio::spawn(async move {
            let (sock, _) = ws_listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(sock).await.unwrap();
            if let Some(Ok(msg)) = ws.next().await {
                ws.send(msg).await.unwrap();
            }
        });

        // Spin up a mock HTTP CONNECT proxy that forwards to ws_addr
        let proxy_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_addr = proxy_listener.local_addr().unwrap();
        let proxy_task = tokio::spawn(async move {
            let (mut client_sock, _) = proxy_listener.accept().await.unwrap();
            let mut buf = vec![0u8; 2048];
            let n = client_sock.read(&mut buf).await.unwrap();
            let req_text = String::from_utf8_lossy(&buf[..n]).into_owned();
            assert!(req_text.starts_with("CONNECT relay.example.invalid:80 HTTP/1.1\r\n"));
            assert!(req_text.contains("Proxy-Authorization: Basic YWxpY2U6cEBzcw=="));
            client_sock
                .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                .await
                .unwrap();
            let mut upstream = TcpStream::connect(ws_addr).await.unwrap();
            let _ = tokio::io::copy_bidirectional(&mut client_sock, &mut upstream).await;
        });

        let settings = custom(&format!("http://alice:p%40ss@{proxy_addr}"), "*.corp.local");
        assert!(host_matches_bypass("127.0.0.1", &full_bypass(&settings)));
        assert!(host_matches_bypass(
            "api.corp.local",
            &full_bypass(&settings)
        ));
        assert!(!host_matches_bypass(
            "relay.example.invalid",
            &full_bypass(&settings)
        ));

        let req = "ws://relay.example.invalid/ws"
            .into_client_request()
            .unwrap();
        let (mut ws, _) = connect_websocket_with_settings(req, &settings)
            .await
            .unwrap();
        ws.send(tokio_tungstenite::tungstenite::Message::Text(
            "hi-http-proxy".into(),
        ))
        .await
        .unwrap();
        let echoed = ws.next().await.unwrap().unwrap();
        assert_eq!(echoed.into_text().unwrap(), "hi-http-proxy");
        drop(ws);
        ws_server.await.unwrap();
        let _ = proxy_task.await;
    }

    #[tokio::test]
    async fn websocket_socks5_proxy_handles_rfc1929_auth() {
        use futures::{SinkExt, StreamExt};
        use tokio_tungstenite::tungstenite::client::IntoClientRequest;

        let ws_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let ws_addr = ws_listener.local_addr().unwrap();
        let ws_server = tokio::spawn(async move {
            let (sock, _) = ws_listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(sock).await.unwrap();
            if let Some(Ok(msg)) = ws.next().await {
                ws.send(msg).await.unwrap();
            }
        });

        let socks_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let socks_addr = socks_listener.local_addr().unwrap();
        let socks_task = tokio::spawn(async move {
            let (mut c, _) = socks_listener.accept().await.unwrap();
            let mut greet = [0u8; 4];
            c.read_exact(&mut greet).await.unwrap();
            assert_eq!(greet, [0x05, 0x02, 0x00, 0x02]);
            c.write_all(&[0x05, 0x02]).await.unwrap();

            let mut auth_head = [0u8; 2];
            c.read_exact(&mut auth_head).await.unwrap();
            assert_eq!(auth_head[0], 0x01);
            let mut u = vec![0u8; auth_head[1] as usize];
            c.read_exact(&mut u).await.unwrap();
            let mut plen = [0u8; 1];
            c.read_exact(&mut plen).await.unwrap();
            let mut p = vec![0u8; plen[0] as usize];
            c.read_exact(&mut p).await.unwrap();
            assert_eq!(u, b"bob");
            assert_eq!(p, b"s3cr3t");
            c.write_all(&[0x01, 0x00]).await.unwrap();

            let mut req_head = [0u8; 4];
            c.read_exact(&mut req_head).await.unwrap();
            assert_eq!(&req_head[0..3], &[0x05, 0x01, 0x00]);
            assert_eq!(req_head[3], 0x03);
            let mut dlen = [0u8; 1];
            c.read_exact(&mut dlen).await.unwrap();
            let mut domain = vec![0u8; dlen[0] as usize];
            c.read_exact(&mut domain).await.unwrap();
            let mut port = [0u8; 2];
            c.read_exact(&mut port).await.unwrap();
            assert_eq!(domain, b"relay.socks.invalid");
            assert_eq!(u16::from_be_bytes(port), 80);

            c.write_all(&[0x05, 0x00, 0x00, 0x01, 127, 0, 0, 1, 0, 0])
                .await
                .unwrap();
            let mut upstream = TcpStream::connect(ws_addr).await.unwrap();
            let _ = tokio::io::copy_bidirectional(&mut c, &mut upstream).await;
        });

        let settings = custom(&format!("socks5h://bob:s3cr3t@{socks_addr}"), "");
        let req = "ws://relay.socks.invalid/ws".into_client_request().unwrap();
        let (mut ws, _) = connect_websocket_with_settings(req, &settings)
            .await
            .unwrap();
        ws.send(tokio_tungstenite::tungstenite::Message::Text(
            "hi-socks5".into(),
        ))
        .await
        .unwrap();
        let echoed = ws.next().await.unwrap().unwrap();
        assert_eq!(echoed.into_text().unwrap(), "hi-socks5");
        drop(ws);
        ws_server.await.unwrap();
        let _ = socks_task.await;
    }

    #[test]
    fn parses_macos_scutil_proxy_and_respects_exceptions() {
        let sample = r#"<dictionary> {
  ExceptionsList : <array> {
    0 : 127.0.0.1
    1 : 192.168.0.0/16
    2 : *.local
    3 : <local>
  }
  HTTPEnable : 1
  HTTPPort : 7897
  HTTPProxy : 127.0.0.1
  HTTPSEnable : 1
  HTTPSPort : 7897
  HTTPSProxy : 127.0.0.1
  SOCKSEnable : 1
  SOCKSPort : 7898
  SOCKSProxy : 127.0.0.1
}"#;
        assert_eq!(
            parse_macos_scutil_proxy(sample, "openws.work.weixin.qq.com", true)
                .map(|u| u.to_string()),
            Some("http://127.0.0.1:7897/".to_string())
        );
        assert!(parse_macos_scutil_proxy(sample, "printer.local", true).is_none());
        assert!(parse_macos_scutil_proxy(sample, "intranet", true).is_none());
        assert!(parse_macos_scutil_proxy(sample, "192.168.1.10", true).is_none());

        let socks_only =
            "<dictionary> {\n  SOCKSEnable : 1\n  SOCKSProxy : 127.0.0.1\n  SOCKSPort : 1080\n}";
        assert_eq!(
            parse_macos_scutil_proxy(socks_only, "gateway.discord.gg", true).map(|u| u.to_string()),
            Some("socks5h://127.0.0.1:1080".to_string())
        );
    }

    #[test]
    fn parses_windows_registry_proxy_and_respects_overrides() {
        assert!(
            parse_windows_registry_proxy(0, "127.0.0.1:7897", "", "example.com", true).is_none()
        );
        assert_eq!(
            parse_windows_registry_proxy(
                1,
                "127.0.0.1:7897",
                "localhost;<local>;*.corp.lan",
                "openws.work.weixin.qq.com",
                true
            )
            .map(|u| u.to_string()),
            Some("http://127.0.0.1:7897/".to_string())
        );
        assert!(parse_windows_registry_proxy(
            1,
            "127.0.0.1:7897",
            "<local>;*.corp.lan",
            "api.corp.lan",
            true
        )
        .is_none());
        assert!(
            parse_windows_registry_proxy(1, "127.0.0.1:7897", "<local>", "fileserver", true)
                .is_none()
        );
        assert_eq!(
            parse_windows_registry_proxy(
                1,
                "http=127.0.0.1:7890;socks=127.0.0.1:7891",
                "",
                "gateway.discord.gg",
                true
            )
            .map(|u| u.to_string()),
            Some("socks5h://127.0.0.1:7891".to_string())
        );
        assert!(parse_windows_registry_proxy(
            1,
            "127.0.0.1:7897",
            "192.168.*;10.*;corp.local",
            "192.168.1.50",
            true
        )
        .is_none());
        assert!(parse_windows_registry_proxy(
            1,
            "127.0.0.1:7897",
            "192.168.*;10.*;corp.local",
            "api.corp.local",
            true
        )
        .is_none());
        let mac_short_cidr = "<dictionary> {\n  ExcludeSimpleHostnames : 1\n  ExceptionsList : <array> {\n    0 : 169.254/16\n  }\n  HTTPSEnable : 1\n  HTTPSProxy : 127.0.0.1\n  HTTPSPort : 7897\n}";
        assert!(parse_macos_scutil_proxy(mac_short_cidr, "169.254.12.3", true).is_none());
        assert!(parse_macos_scutil_proxy(mac_short_cidr, "intranet", true).is_none());
    }

    #[test]
    fn windows_registry_child_proxy_env_maps_single_and_scheme_entries() {
        assert!(windows_registry_child_proxy_env(0, "127.0.0.1:7897", "").is_none());
        assert!(windows_registry_child_proxy_env(1, "   ", "").is_none());

        let single = windows_registry_child_proxy_env(
            1,
            "127.0.0.1:7897",
            "localhost;<local>;*.corp.lan;192.168.*",
        )
        .unwrap();
        assert_eq!(single.http_proxy.as_deref(), Some("http://127.0.0.1:7897"));
        assert_eq!(single.https_proxy.as_deref(), Some("http://127.0.0.1:7897"));
        assert_eq!(single.all_proxy, None);
        assert_eq!(
            single.no_proxy,
            "localhost,127.0.0.1,::1,10.0.2.2,*.corp.lan,192.168.*"
        );

        let socks_only =
            windows_registry_child_proxy_env(1, "socks5h://127.0.0.1:7898", "").unwrap();
        assert_eq!(
            socks_only.http_proxy.as_deref(),
            Some("socks5h://127.0.0.1:7898")
        );
        assert_eq!(
            socks_only.https_proxy.as_deref(),
            Some("socks5h://127.0.0.1:7898")
        );
        assert_eq!(
            socks_only.all_proxy.as_deref(),
            Some("socks5h://127.0.0.1:7898")
        );
        assert_eq!(socks_only.no_proxy, "localhost,127.0.0.1,::1,10.0.2.2");

        let per_scheme = windows_registry_child_proxy_env(
            1,
            "http=127.0.0.1:7890;https=127.0.0.1:7891;socks=127.0.0.1:7892",
            "10.*",
        )
        .unwrap();
        assert_eq!(
            per_scheme.http_proxy.as_deref(),
            Some("http://127.0.0.1:7890")
        );
        assert_eq!(
            per_scheme.https_proxy.as_deref(),
            Some("http://127.0.0.1:7891")
        );
        assert_eq!(
            per_scheme.all_proxy.as_deref(),
            Some("socks5h://127.0.0.1:7892")
        );
        assert_eq!(per_scheme.no_proxy, "localhost,127.0.0.1,::1,10.0.2.2,10.*");
    }
}
