//! Narrow host callback contracts decoupling `kivio-tools` from `src-tauri`
//! (`AppState`, `AppHandle`, desktop browser/shell launchers, vault redactions,
//! settings persistence, and chat/app_mcp tool policy hooks).

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, OnceLock};

use base64::{engine::general_purpose, Engine as _};
use kivio_agent_sdk::tools::{ArgumentPolicy, ToolTimeout};
use kivio_host_core::settings::{ChatNativeToolsConfig, ModelProvider, Settings};
use serde_json::Value;

use crate::mcp::types::ChatToolDefinition;
use crate::native_tools::background_registry::BackgroundCommandRegistry;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Streaming byte-level secret redactor used by shell tool output capture.
pub trait SecretRedactor: Send + Sync {
    fn max_len(&self) -> usize;
    fn has_partial_prefix(&self, bytes: &[u8]) -> bool;
    fn match_at<'a>(&'a self, bytes: &'a [u8]) -> Option<(usize, &'a [u8])>;
    fn redact(&self, text: &str) -> String;
}

/// Standalone [`SecretRedactor`] implementation covering environment secrets and
/// Playwright extension tokens when no host vault is installed.
#[derive(Default, Clone)]
pub struct DefaultSecretRedactor {
    patterns: Vec<(Vec<u8>, Vec<u8>)>,
}

impl DefaultSecretRedactor {
    pub fn new<'a>(secrets: impl IntoIterator<Item = (String, &'a str)>) -> Self {
        let mut redactions = Self::default();
        for (name, value) in secrets {
            if value.chars().take(6).count() < 6 {
                continue;
            }
            let component =
                url::form_urlencoded::byte_serialize(value.as_bytes()).collect::<String>();
            let percent = component
                .replace('+', "%20")
                .replace('*', "%2A")
                .replace("%7E", "~");
            let mut variants = vec![value.to_owned(), component, percent];
            let escaped = serde_json::to_string(value).expect("serialize string");
            variants.push(escaped[1..escaped.len() - 1].to_owned());
            for variant in variants[1..].to_vec() {
                let mut bytes = variant.into_bytes();
                let mut cursor = 0;
                while cursor + 2 < bytes.len() {
                    if bytes[cursor] == b'%' {
                        bytes[cursor + 1..cursor + 3].make_ascii_lowercase();
                        cursor += 3;
                    } else {
                        cursor += 1;
                    }
                }
                variants.push(String::from_utf8(bytes).expect("URL encoding is ASCII"));
            }
            for engine in [
                general_purpose::STANDARD,
                general_purpose::STANDARD_NO_PAD,
                general_purpose::URL_SAFE,
                general_purpose::URL_SAFE_NO_PAD,
            ] {
                variants.push(engine.encode(value));
                if value.len() >= 8 {
                    for offset in [1, 2] {
                        let mut aligned = vec![0; offset];
                        aligned.extend_from_slice(value.as_bytes());
                        let encoded = engine.encode(aligned);
                        let start = (offset * 8usize).div_ceil(6);
                        let end = ((offset + value.len()) * 8) / 6;
                        variants.push(encoded[start..end].to_owned());
                    }
                }
            }
            let marker = format!("[REDACTED:{name}]").into_bytes();
            for variant in variants {
                redactions
                    .patterns
                    .push((variant.into_bytes(), marker.clone()));
            }
        }
        redactions
            .patterns
            .sort_by_key(|(value, _)| std::cmp::Reverse(value.len()));
        redactions.patterns.dedup_by(|(a, _), (b, _)| a == b);
        redactions
    }

    pub fn with_playwright_token(mut self, token: &str) -> Self {
        if !token.is_empty() {
            self.patterns
                .push((token.as_bytes().to_vec(), b"[redacted]".to_vec()));
            self.patterns
                .sort_by_key(|(value, _)| std::cmp::Reverse(value.len()));
        }
        self
    }
}

impl SecretRedactor for DefaultSecretRedactor {
    fn max_len(&self) -> usize {
        self.patterns.first().map_or(0, |(value, _)| value.len())
    }

    fn has_partial_prefix(&self, bytes: &[u8]) -> bool {
        self.patterns
            .iter()
            .any(|(value, _)| value.len() > bytes.len() && value.starts_with(bytes))
    }

    fn match_at<'a>(&'a self, bytes: &'a [u8]) -> Option<(usize, &'a [u8])> {
        self.patterns
            .iter()
            .find(|(value, _)| bytes.starts_with(value))
            .map(|(value, marker)| (value.len(), marker.as_slice()))
    }

    fn redact(&self, text: &str) -> String {
        if self.patterns.is_empty() {
            return text.to_owned();
        }
        let mut output = Vec::with_capacity(text.len());
        let bytes = text.as_bytes();
        let mut offset = 0;
        while offset < bytes.len() {
            let rest = &bytes[offset..];
            if rest.starts_with(b"[REDACTED:KIVIO_SECRET_") {
                let marker = self
                    .patterns
                    .iter()
                    .find_map(|(_, marker)| rest.starts_with(marker).then_some(marker));
                if let Some(marker) = marker {
                    output.extend_from_slice(marker);
                    offset += marker.len();
                    continue;
                }
            }
            if let Some((len, marker)) = self.match_at(rest) {
                output.extend_from_slice(marker);
                offset += len;
            } else {
                output.push(bytes[offset]);
                offset += 1;
            }
        }
        String::from_utf8(output).expect("redaction preserves UTF-8")
    }
}

/// Narrow runtime handle passed to shell tool operations instead of `AppState`.
pub trait ShellToolRuntime: Send + Sync {
    fn playwright_extension_token(&self) -> String;
    fn background_commands(&self) -> Arc<BackgroundCommandRegistry>;
}

/// Standalone [`ShellToolRuntime`] for tests and headless callers.
#[derive(Default)]
pub struct DefaultShellToolRuntime {
    playwright_extension_token: parking_lot::RwLock<String>,
    pub background_commands: Arc<BackgroundCommandRegistry>,
}

impl DefaultShellToolRuntime {
    pub fn with_playwright_token(token: impl Into<String>) -> Self {
        Self {
            playwright_extension_token: parking_lot::RwLock::new(token.into()),
            background_commands: Arc::new(BackgroundCommandRegistry::default()),
        }
    }

    pub fn set_playwright_token(&self, token: impl Into<String>) {
        *self.playwright_extension_token.write() = token.into();
    }
}

impl ShellToolRuntime for DefaultShellToolRuntime {
    fn playwright_extension_token(&self) -> String {
        self.playwright_extension_token.read().clone()
    }

    fn background_commands(&self) -> Arc<BackgroundCommandRegistry> {
        Arc::clone(&self.background_commands)
    }
}

/// Static metadata for a builtin native tool, used by `ChatToolDefinition` policy methods
/// without depending on `src-tauri`'s domain dispatch table.
#[derive(Clone, Copy)]
pub struct NativeToolMeta {
    pub parallel_safe: bool,
    pub timeout: ToolTimeout,
    pub arguments: ArgumentPolicy,
    pub read_only: bool,
    pub read_only_actions: &'static [&'static str],
}

/// Sink for MCP server state notifications (`mcp-server-state`).
pub trait McpEventSink: Send + Sync {
    fn emit_server_state(&self, payload: Value);

    fn as_any(&self) -> Option<&dyn std::any::Any> {
        None
    }
}

/// Narrow host capability contract implemented by the embedding Kivio host (`src-tauri`).
///
/// Every method is a mandatory contract so missing overrides fail at compile time;
/// standalone unit tests use [`StandaloneToolsHost`].
pub trait ToolsHost: Send + Sync + 'static {
    /// Bundled skills directory (Tauri resource_dir/skills when packaged).
    fn bundled_skills_dir(&self) -> Option<PathBuf>;

    /// Bundled resources directory (Tauri resource_dir when packaged).
    fn resources_dir(&self) -> Option<PathBuf>;

    /// Optional stack probe hook for Windows debug diagnostics.
    fn probe_log_stack(&self, label: &str);

    /// Builds a streaming redactor combining explicit `environment`, host vault secrets,
    /// and an optional Playwright extension token.
    fn build_shell_redactor(
        &self,
        environment: &[(String, String)],
        playwright_token: Option<&str>,
    ) -> Result<Arc<dyn SecretRedactor>, String>;

    /// Returns true if an MCP server name/id is reserved by Kivio's own local MCP server.
    fn is_reserved_mcp_server_name(&self, name: &str) -> bool;

    /// Returns true if `tool` is classified as on-demand rather than eagerly declared.
    fn is_tool_on_demand(&self, tool: &ChatToolDefinition) -> bool;

    /// Returns true if `tool` requires approval under `settings`.
    fn tool_requires_approval(&self, settings: &Settings, tool: &ChatToolDefinition) -> bool;

    /// Returns metadata for a named builtin native tool.
    fn native_tool_meta(&self, name: &str) -> Option<NativeToolMeta>;

    /// Lists enabled builtin native tool definitions for the given settings flags.
    fn list_native_builtin_tool_defs(
        &self,
        native: &ChatNativeToolsConfig,
        web_search_configured: bool,
        memory_enabled: bool,
    ) -> Vec<ChatToolDefinition>;

    /// Maximum images supported by `(provider, model)` for Mixer image generation tool schema.
    fn image_generation_output_limit(&self, provider: &ModelProvider, model: &str) -> u64;

    /// Minimum timeout (ms) for Mixer image generation tool calls.
    fn image_generation_timeout_ms(&self) -> u64;

    /// Schema hint appended to the `automation` native tool's `automation` property description.
    fn automation_upsert_schema_hint(&self) -> String;

    /// Returns HTML render / preview tool definitions owned by the host shell.
    fn html_tool_definitions(&self) -> Vec<ChatToolDefinition>;

    /// Builds a sandboxed Content-Security-Policy string for SEP-1865 MCP Apps HTML resources.
    fn build_mcp_app_csp(&self, csp: Option<&Value>) -> String;

    /// Opens a URL or local file path in the desktop shell browser (used by live preview).
    fn open_external_url(&self, url: &str) -> Result<(), String>;

    /// Whether the host is running as a desktop UI (enables live OfficeCLI preview).
    fn is_desktop_runtime(&self) -> bool;

    /// Spawns a detached background async task on the host's async runtime.
    ///
    /// Embedding hosts (`src-tauri`) override this with `crate::host::async_runtime::spawn`
    /// so synchronous IPC handlers (e.g. `plugins_list_cached`) never panic when invoked
    /// outside an entered Tokio runtime.
    fn spawn_task(&self, fut: BoxFuture<'static, ()>);
}

/// Pure, Tauri-free [`ToolsHost`] test double for standalone tests.
pub struct StandaloneToolsHost;

impl ToolsHost for StandaloneToolsHost {
    fn bundled_skills_dir(&self) -> Option<PathBuf> {
        None
    }

    fn resources_dir(&self) -> Option<PathBuf> {
        None
    }

    fn probe_log_stack(&self, _label: &str) {}

    fn build_shell_redactor(
        &self,
        environment: &[(String, String)],
        playwright_token: Option<&str>,
    ) -> Result<Arc<dyn SecretRedactor>, String> {
        default_build_shell_redactor(environment, playwright_token)
    }

    fn is_reserved_mcp_server_name(&self, name: &str) -> bool {
        default_is_reserved_mcp_server_name(name)
    }

    fn is_tool_on_demand(&self, _tool: &ChatToolDefinition) -> bool {
        false
    }

    fn tool_requires_approval(&self, settings: &Settings, tool: &ChatToolDefinition) -> bool {
        default_tool_requires_approval(settings, tool)
    }

    fn native_tool_meta(&self, name: &str) -> Option<NativeToolMeta> {
        default_native_tool_meta(name)
    }

    fn list_native_builtin_tool_defs(
        &self,
        native: &ChatNativeToolsConfig,
        web_search_configured: bool,
        memory_enabled: bool,
    ) -> Vec<ChatToolDefinition> {
        default_list_native_builtin_tool_defs(native, web_search_configured, memory_enabled)
    }

    fn image_generation_output_limit(&self, _provider: &ModelProvider, _model: &str) -> u64 {
        default_image_generation_output_limit()
    }

    fn image_generation_timeout_ms(&self) -> u64 {
        default_image_generation_timeout_ms()
    }

    fn automation_upsert_schema_hint(&self) -> String {
        String::new()
    }

    fn html_tool_definitions(&self) -> Vec<ChatToolDefinition> {
        Vec::new()
    }

    fn build_mcp_app_csp(&self, csp: Option<&Value>) -> String {
        default_build_mcp_app_csp(csp)
    }

    fn open_external_url(&self, url: &str) -> Result<(), String> {
        default_open_external_url(url)
    }

    fn is_desktop_runtime(&self) -> bool {
        false
    }

    fn spawn_task(&self, fut: BoxFuture<'static, ()>) {
        default_spawn_task(fut);
    }
}

static HOST: OnceLock<Arc<dyn ToolsHost>> = OnceLock::new();
#[cfg(test)]
static FALLBACK_HOST: StandaloneToolsHost = StandaloneToolsHost;

#[cfg(test)]
fn ensure_test_dependency_hosts() {
    static INIT: OnceLock<()> = OnceLock::new();
    INIT.get_or_init(|| {
        kivio_providers::install_host(Arc::new(kivio_providers::host::StandaloneProvidersHost));
        kivio_chat_core::install_host(Arc::new(kivio_chat_core::StandaloneChatCoreHost));
    });
}

/// Registers the process-wide [`ToolsHost`] implementation.
///
/// Safe to call multiple times (only the first registration takes effect).
pub fn install_host(host: Arc<dyn ToolsHost>) {
    let _ = HOST.set(host);
}

/// Returns the active [`ToolsHost`], falling back to [`StandaloneToolsHost`] in unit tests.
pub fn host() -> &'static dyn ToolsHost {
    #[cfg(test)]
    ensure_test_dependency_hosts();

    if let Some(installed) = HOST.get() {
        installed.as_ref()
    } else {
        #[cfg(test)]
        {
            &FALLBACK_HOST
        }
        #[cfg(not(test))]
        {
            panic!(
                "kivio-tools ToolsHost is not installed; call host_wiring::install_all_hosts() at process startup"
            );
        }
    }
}

pub fn default_build_shell_redactor(
    environment: &[(String, String)],
    playwright_token: Option<&str>,
) -> Result<Arc<dyn SecretRedactor>, String> {
    let mut redactor = DefaultSecretRedactor::new(
        environment
            .iter()
            .map(|(name, value)| (name.clone(), value.as_str())),
    );
    if let Some(token) = playwright_token {
        redactor = redactor.with_playwright_token(token);
    }
    Ok(Arc::new(redactor))
}

pub fn default_is_reserved_mcp_server_name(name: &str) -> bool {
    let trimmed = name.trim();
    trimmed.eq_ignore_ascii_case("kivio-server") || trimmed.eq_ignore_ascii_case("kivio_server")
}

pub fn default_tool_requires_approval(_settings: &Settings, tool: &ChatToolDefinition) -> bool {
    tool.sensitive
}

pub fn default_list_native_builtin_tool_defs(
    native: &ChatNativeToolsConfig,
    web_search_configured: bool,
    memory_enabled: bool,
) -> Vec<ChatToolDefinition> {
    crate::mcp::types::default_list_native_builtin_tool_defs(
        native,
        web_search_configured,
        memory_enabled,
    )
}

pub const fn default_image_generation_output_limit() -> u64 {
    4
}

pub const fn default_image_generation_timeout_ms() -> u64 {
    300_000
}

pub fn default_open_external_url(_url: &str) -> Result<(), String> {
    Err("Desktop shell browser opener is unavailable in standalone mode".to_string())
}

pub fn default_spawn_task(fut: BoxFuture<'static, ()>) {
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        handle.spawn(fut);
    }
}

/// Narrow callback contract for operations that read/mutate `Settings` and control
/// live MCP connections (used by `plugins`, `market`, and `self_config`).
pub trait SettingsMcpHost: Send + Sync {
    fn settings_snapshot(&self) -> Settings;
    fn update_settings(
        &self,
        change: Box<dyn FnOnce(&mut Settings) -> Result<(), String> + Send>,
    ) -> Result<Settings, String>;
    fn mcp_disconnect_server<'a>(&'a self, server_id: &'a str) -> BoxFuture<'a, ()>;
    fn spawn_mcp_disconnect(&self, _server_id: String) {}
    fn spawn_mcp_warmup(&self, _server_id: String) {}
    fn invalidate_chat_resources(&self) {}
    fn list_mcp_tool_defs<'a>(
        &'a self,
        _server_id: &'a str,
    ) -> BoxFuture<'a, Result<Vec<crate::mcp::registry::ConnectorToolInfo>, String>> {
        Box::pin(async { Err("MCP tool discovery requires a connected host".to_string()) })
    }
    fn emit_event(&self, _event: &str, _payload: Value) {}
    fn resources_dir(&self) -> Option<PathBuf> {
        host().resources_dir()
    }
    fn bundled_skills_dir(&self) -> Option<PathBuf> {
        host().bundled_skills_dir()
    }
    fn open_external_url(&self, url: &str) -> Result<(), String> {
        host().open_external_url(url)
    }
}

/// In-memory [`SettingsMcpHost`] implementation for standalone callers and unit tests.
#[derive(Default)]
pub struct DefaultSettingsMcpHost {
    settings: parking_lot::RwLock<Settings>,
    resources_dir: Option<PathBuf>,
    bundled_skills_dir: Option<PathBuf>,
}

impl DefaultSettingsMcpHost {
    pub fn new(settings: Settings) -> Self {
        Self {
            settings: parking_lot::RwLock::new(settings),
            resources_dir: None,
            bundled_skills_dir: None,
        }
    }

    pub fn with_resources_dir(mut self, dir: PathBuf) -> Self {
        self.resources_dir = Some(dir);
        self
    }

    pub fn with_bundled_skills_dir(mut self, dir: PathBuf) -> Self {
        self.bundled_skills_dir = Some(dir);
        self
    }

    pub fn mutate_settings(&self, change: impl FnOnce(&mut Settings)) {
        let mut guard = self.settings.write();
        change(&mut guard);
    }
}

impl SettingsMcpHost for DefaultSettingsMcpHost {
    fn settings_snapshot(&self) -> Settings {
        self.settings.read().clone()
    }

    fn update_settings(
        &self,
        change: Box<dyn FnOnce(&mut Settings) -> Result<(), String> + Send>,
    ) -> Result<Settings, String> {
        let mut next = self.settings.read().clone();
        change(&mut next)?;
        let sanitized = kivio_host_core::settings::sanitize_settings(next);
        *self.settings.write() = sanitized.clone();
        Ok(sanitized)
    }

    fn mcp_disconnect_server<'a>(&'a self, _server_id: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }

    fn resources_dir(&self) -> Option<PathBuf> {
        self.resources_dir
            .clone()
            .or_else(|| host().resources_dir())
    }

    fn bundled_skills_dir(&self) -> Option<PathBuf> {
        self.bundled_skills_dir
            .clone()
            .or_else(|| host().bundled_skills_dir())
    }
}

pub fn default_build_mcp_app_csp(csp_meta: Option<&Value>) -> String {
    let sanitize = |value: Option<&Value>| -> Vec<String> {
        value
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && !s.contains([';', '\r', '\n', '\0']))
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default()
    };
    let Some(meta) = csp_meta.and_then(Value::as_object) else {
        return "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data: blob:; font-src data:; media-src data: blob:; connect-src 'none'; frame-src 'none'; object-src 'none'; base-uri 'none'; form-action 'none'; sandbox allow-scripts allow-forms".to_string();
    };
    let connect = sanitize(meta.get("connectDomains"));
    let resources = sanitize(meta.get("resourceDomains"));
    let frames = sanitize(meta.get("frameDomains"));
    let base_uris = sanitize(meta.get("baseUriDomains"));
    let resource_sources = if resources.is_empty() {
        String::new()
    } else {
        format!(" {}", resources.join(" "))
    };
    let connect_src = if connect.is_empty() {
        "'none'".to_string()
    } else {
        connect.join(" ")
    };
    let frame_src = if frames.is_empty() {
        "'none'".to_string()
    } else {
        frames.join(" ")
    };
    let base_uri = if base_uris.is_empty() {
        "'none'".to_string()
    } else {
        base_uris.join(" ")
    };
    format!(
        "default-src 'none'; script-src 'unsafe-inline'{resource_sources}; style-src 'unsafe-inline'{resource_sources}; img-src data: blob:{resource_sources}; font-src data:{resource_sources}; media-src data: blob:{resource_sources}; connect-src {connect_src}; frame-src {frame_src}; object-src 'none'; base-uri {base_uri}; form-action 'none'; sandbox allow-scripts allow-forms"
    )
}

pub fn default_native_tool_meta(name: &str) -> Option<NativeToolMeta> {
    use kivio_agent_sdk::tools::{ArgumentPolicy, ToolTimeout};

    let meta = match name {
        "web_search" | "web_fetch" | "knowledge_search" | "advisor" | "read" | "ls" | "grep"
        | "glob" => NativeToolMeta {
            parallel_safe: true,
            timeout: ToolTimeout::Default,
            arguments: ArgumentPolicy::Schema,
            read_only: true,
            read_only_actions: &[],
        },
        "bash_output" => NativeToolMeta {
            parallel_safe: true,
            timeout: ToolTimeout::Arguments(crate::mcp::types::bash_output_timeout_ms),
            arguments: ArgumentPolicy::Schema,
            read_only: true,
            read_only_actions: &[],
        },
        "write" | "edit" | "kill_background" | "save_assistant" | "kivio_configure" => {
            NativeToolMeta {
                parallel_safe: false,
                timeout: ToolTimeout::Default,
                arguments: ArgumentPolicy::Schema,
                read_only: false,
                read_only_actions: &[],
            }
        }
        "bash" => NativeToolMeta {
            parallel_safe: false,
            timeout: ToolTimeout::Managed,
            arguments: ArgumentPolicy::Schema,
            read_only: false,
            read_only_actions: &[],
        },
        "automation" => NativeToolMeta {
            parallel_safe: false,
            timeout: ToolTimeout::Default,
            arguments: ArgumentPolicy::Schema,
            read_only: false,
            read_only_actions: &["list", "get", "runs"],
        },
        "present_artifacts" | "html_render" | "html_preview" | "kivio_inspect" | "memory_read"
        | "memory_search" => NativeToolMeta {
            parallel_safe: false,
            timeout: ToolTimeout::Default,
            arguments: ArgumentPolicy::Schema,
            read_only: true,
            read_only_actions: &[],
        },
        "memory_modify" => NativeToolMeta {
            parallel_safe: false,
            timeout: ToolTimeout::Default,
            arguments: ArgumentPolicy::Schema,
            read_only: false,
            read_only_actions: &[],
        },
        "schedule" => NativeToolMeta {
            parallel_safe: false,
            timeout: ToolTimeout::Default,
            arguments: ArgumentPolicy::Schema,
            read_only: false,
            read_only_actions: &["list"],
        },
        "task" => NativeToolMeta {
            parallel_safe: true,
            timeout: ToolTimeout::Managed,
            arguments: ArgumentPolicy::ToolAfterApproval,
            read_only: false,
            read_only_actions: &[],
        },
        _ => return None,
    };
    Some(meta)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standalone_tools_host_provides_safe_defaults() {
        assert!(host().is_reserved_mcp_server_name("Kivio-server"));
        assert!(!host().is_desktop_runtime());
        assert!(host().open_external_url("https://example.com").is_err());
        assert!(host().native_tool_meta("read").is_some());
    }
}
