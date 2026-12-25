//! Narrow host and runtime contracts decoupling `kivio-providers` from `src-tauri`
//! (`AppState`, `AppHandle`, desktop browser opener, legacy credential migration, and MCP pool).

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::hash::{BuildHasher, RandomState};
use std::path::Path;
use std::pin::Pin;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use base64::{engine::general_purpose, Engine as _};
use kivio_host_core::settings::{ModelProvider, ProviderApiFormat};
use regex::Regex;
use reqwest::Url;

const KEY_COOLDOWN: Duration = Duration::from_secs(60);
const MAX_INPUT_IMAGE_BYTES: usize = 24 * 1024 * 1024;

/// Type-erased legacy OAuth credential payload + best-effort cleanup callback.
///
/// `kivio-providers` itself never touches any OS credential store; a desktop host
/// may supply a one-way read+cleanup callback strictly for migrating pre-JSON desktop records.
pub type LegacyOAuthMigration = (Vec<u8>, Box<dyn FnOnce() + Send>);

/// Narrow host capability contract implemented by the embedding Kivio host (`src-tauri`).
///
/// Every method is a mandatory contract so missing overrides fail at compile time;
/// standalone unit tests use [`StandaloneProvidersHost`].
pub trait ProvidersHost: Send + Sync + 'static {
    /// Reads an optional legacy OAuth device ID during desktop-only migration.
    /// Standalone / headless hosts always return `None`.
    fn legacy_oauth_device_id(&self) -> Option<String>;

    /// Reads an optional legacy OAuth token payload during desktop-only migration.
    /// Returns `Ok(None)` when legacy migration is disabled or not applicable.
    /// Returning `Ok(Some((json_bytes, cleanup)))` lets `provider_oauth` write the JSON
    /// file atomically first and invoke `cleanup()` only after durable persistence succeeds.
    fn read_legacy_oauth_tokens(&self, id: &str) -> Result<Option<LegacyOAuthMigration>, String>;

    /// Best-effort cleanup of any legacy pre-JSON OAuth record on disconnect.
    fn delete_legacy_oauth_credential(&self, id: &str) -> Result<(), String>;

    /// Checks whether `(provider, model)` has a known direct image generation route.
    fn has_known_direct_image_generation_route(
        &self,
        provider: &ModelProvider,
        model: &str,
    ) -> bool;

    /// Checks whether `(provider, model)` uses DashScope native image generation routing.
    fn is_dashscope_native_image_route(&self, provider: &ModelProvider, model: &str) -> bool;

    /// Loads an input image from disk and encodes it as a `data:<mime>;base64,...` URL.
    fn load_input_image_data_url(&self, path: &Path) -> Result<String, String>;

    /// Optional stack probe hook for Windows debug diagnostics.
    fn probe_log_stack(&self, label: &str);

    /// Spawns a detached background async task on the host's async runtime.
    ///
    /// Embedding hosts (`src-tauri`) override this with `crate::host::async_runtime::spawn`
    /// so synchronous startup hooks (e.g. desktop `setup` on the OS main thread) never panic
    /// with `there is no reactor running`.
    fn spawn_task(&self, fut: Pin<Box<dyn Future<Output = ()> + Send + 'static>>);
}

/// Pure, Tauri-free, keyring-free [`ProvidersHost`] test double for standalone tests.
pub struct StandaloneProvidersHost;

impl ProvidersHost for StandaloneProvidersHost {
    fn legacy_oauth_device_id(&self) -> Option<String> {
        None
    }

    fn read_legacy_oauth_tokens(&self, _id: &str) -> Result<Option<LegacyOAuthMigration>, String> {
        Ok(None)
    }

    fn delete_legacy_oauth_credential(&self, _id: &str) -> Result<(), String> {
        Ok(())
    }

    fn has_known_direct_image_generation_route(
        &self,
        provider: &ModelProvider,
        model: &str,
    ) -> bool {
        default_has_known_direct_image_generation_route(provider, model)
    }

    fn is_dashscope_native_image_route(&self, provider: &ModelProvider, model: &str) -> bool {
        default_is_dashscope_native_image_route(provider, model)
    }

    fn load_input_image_data_url(&self, path: &Path) -> Result<String, String> {
        default_load_input_image_data_url(path)
    }

    fn probe_log_stack(&self, _label: &str) {}

    fn spawn_task(&self, fut: Pin<Box<dyn Future<Output = ()> + Send + 'static>>) {
        default_spawn_task(fut);
    }
}

static HOST: OnceLock<Arc<dyn ProvidersHost>> = OnceLock::new();
#[cfg(test)]
static FALLBACK_HOST: StandaloneProvidersHost = StandaloneProvidersHost;

#[cfg(test)]
fn ensure_test_dependency_hosts() {
    static INIT: OnceLock<()> = OnceLock::new();
    INIT.get_or_init(|| {
        kivio_external_agents::install_host(Arc::new(
            kivio_external_agents::StandaloneExternalAgentHost,
        ));
    });
}

/// Registers the process-wide [`ProvidersHost`] implementation.
///
/// Safe to call multiple times (only the first registration takes effect).
pub fn install_host(host: Arc<dyn ProvidersHost>) {
    let _ = HOST.set(host);
}

/// Returns the active [`ProvidersHost`], falling back to [`StandaloneProvidersHost`] in unit tests.
pub fn host() -> &'static dyn ProvidersHost {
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
                "kivio-providers ProvidersHost is not installed; call host_wiring::install_all_hosts() at process startup"
            );
        }
    }
}

/// Process-local provider failover and learned endpoint capabilities.
///
/// Implemented by `src-tauri`'s `ProviderRuntimeState` and by [`DefaultProviderRuntime`]
/// for standalone callers and tests.
pub trait ProviderRuntime: Send + Sync {
    fn pick_active_key(
        &self,
        provider_id: &str,
        keys: &[String],
        tried: &HashSet<usize>,
    ) -> Option<usize>;
    fn mark_key_failed(&self, provider_id: &str, key: &str);
    fn mark_key_ok(&self, provider_id: &str, key: &str);
    fn prompt_cache_key_unsupported(&self, base_url: &str) -> bool;
    fn mark_prompt_cache_key_unsupported(&self, base_url: &str);
    fn reasoning_replay_unsupported(&self, base_url: &str, model: &str) -> bool;
    fn mark_reasoning_replay_unsupported(&self, base_url: &str, model: &str);
    fn prompt_cache_retention_unsupported(&self, base_url: &str) -> bool;
    fn mark_prompt_cache_retention_unsupported(&self, base_url: &str);
}

/// Standalone in-memory [`ProviderRuntime`] implementation.
#[derive(Default)]
pub struct DefaultProviderRuntime {
    key_cooldowns: Mutex<HashMap<u64, Instant>>,
    key_hasher: RandomState,
    prompt_cache_key_unsupported: Mutex<HashSet<String>>,
    prompt_cache_retention_unsupported: Mutex<HashSet<String>>,
    reasoning_replay_unsupported: Mutex<HashSet<(String, String)>>,
}

impl ProviderRuntime for DefaultProviderRuntime {
    fn pick_active_key(
        &self,
        provider_id: &str,
        keys: &[String],
        tried: &HashSet<usize>,
    ) -> Option<usize> {
        let now = Instant::now();
        let cooldowns = self.key_cooldowns.lock().unwrap_or_else(|e| e.into_inner());
        let available = (0..keys.len()).filter(|i| !tried.contains(i));
        available
            .clone()
            .find(|&i| {
                let id = self.key_hasher.hash_one((provider_id, keys[i].as_str()));
                cooldowns.get(&id).is_none_or(|until| *until <= now)
            })
            .or_else(|| available.into_iter().next())
    }

    fn mark_key_failed(&self, provider_id: &str, key: &str) {
        let now = Instant::now();
        let mut cooldowns = self.key_cooldowns.lock().unwrap_or_else(|e| e.into_inner());
        cooldowns.retain(|_, until| *until > now);
        cooldowns.insert(
            self.key_hasher.hash_one((provider_id, key)),
            now + KEY_COOLDOWN,
        );
    }

    fn mark_key_ok(&self, provider_id: &str, key: &str) {
        self.key_cooldowns
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.key_hasher.hash_one((provider_id, key)));
    }

    fn prompt_cache_key_unsupported(&self, base_url: &str) -> bool {
        self.prompt_cache_key_unsupported
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(base_url)
    }

    fn mark_prompt_cache_key_unsupported(&self, base_url: &str) {
        self.prompt_cache_key_unsupported
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(base_url.to_string());
    }

    fn reasoning_replay_unsupported(&self, base_url: &str, model: &str) -> bool {
        self.reasoning_replay_unsupported
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(&(base_url.to_owned(), model.to_owned()))
    }

    fn mark_reasoning_replay_unsupported(&self, base_url: &str, model: &str) {
        self.reasoning_replay_unsupported
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert((base_url.to_owned(), model.to_owned()));
    }

    fn prompt_cache_retention_unsupported(&self, base_url: &str) -> bool {
        self.prompt_cache_retention_unsupported
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(base_url)
    }

    fn mark_prompt_cache_retention_unsupported(&self, base_url: &str) {
        self.prompt_cache_retention_unsupported
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(base_url.to_string());
    }
}

// ---------------------------------------------------------------------------
// Standalone default helpers (mirroring chat::image_generation routing rules)
// ---------------------------------------------------------------------------

const OPENROUTER_CHAT_VENDOR_PREFIXES: [&str; 8] = [
    "black-forest-labs/",
    "bytedance-seed/",
    "google/",
    "microsoft/",
    "openai/gpt-5",
    "recraft/",
    "sourceful/",
    "x-ai/",
];

fn is_dashscope_host(base_url: &str) -> bool {
    Url::parse(base_url.trim()).is_ok_and(|url| {
        url.host_str().is_some_and(|host| {
            matches!(
                host,
                "dashscope.aliyuncs.com"
                    | "dashscope-intl.aliyuncs.com"
                    | "dashscope-us.aliyuncs.com"
            ) || host.ends_with(".maas.aliyuncs.com")
        })
    })
}

fn is_dashscope_image_model(name: &str) -> bool {
    static WAN: OnceLock<Regex> = OnceLock::new();
    let wan = WAN.get_or_init(|| Regex::new(r"^wan[0-9]+\.[0-9]+-image(?:-|$)").unwrap());
    name == "qwen-image"
        || name.starts_with("qwen-image-")
        || name.starts_with("z-image-")
        || wan.is_match(name)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DefaultImageRoute {
    GeminiNative,
    DashScopeNative,
    Chat,
    ImagesApi,
}

fn default_resolve_image_route(provider: &ModelProvider, model: &str) -> DefaultImageRoute {
    if provider.api_format_kind() == ProviderApiFormat::Gemini {
        return DefaultImageRoute::GeminiNative;
    }
    let normalized = crate::model_metadata::normalize_model_name(model);
    if matches!(
        provider.api_format_kind(),
        ProviderApiFormat::OpenAiChat | ProviderApiFormat::OpenAiResponses
    ) && is_dashscope_image_model(&normalized)
        && is_dashscope_host(&provider.base_url)
    {
        return DefaultImageRoute::DashScopeNative;
    }
    let base_url = provider.base_url.trim().to_ascii_lowercase();
    if base_url.contains("openrouter.ai") {
        return DefaultImageRoute::Chat;
    }
    if base_url.contains("api.openai.com") || base_url.contains("api.x.ai") {
        return DefaultImageRoute::ImagesApi;
    }
    if OPENROUTER_CHAT_VENDOR_PREFIXES
        .iter()
        .any(|prefix| normalized.starts_with(prefix))
    {
        return DefaultImageRoute::Chat;
    }
    if (normalized.contains("gemini") && normalized.contains("image"))
        || normalized.contains("nano-banana")
        || normalized.starts_with("imagen")
    {
        return DefaultImageRoute::Chat;
    }
    DefaultImageRoute::ImagesApi
}

pub fn default_is_dashscope_native_image_route(provider: &ModelProvider, model: &str) -> bool {
    default_resolve_image_route(provider, model) == DefaultImageRoute::DashScopeNative
}

pub fn default_has_known_direct_image_generation_route(
    provider: &ModelProvider,
    model: &str,
) -> bool {
    let openai_chat_or_xai = matches!(
        provider.api_format_kind(),
        ProviderApiFormat::OpenAiChat | ProviderApiFormat::XaiResponses
    );
    match default_resolve_image_route(provider, model) {
        DefaultImageRoute::DashScopeNative => true,
        DefaultImageRoute::Chat => openai_chat_or_xai,
        DefaultImageRoute::ImagesApi => {
            let descriptor =
                format!("{} {} {}", provider.base_url, provider.name, model).to_ascii_lowercase();
            let xai = descriptor.contains("api.x.ai") || descriptor.contains("grok-imagine-image");
            let lower = model.to_ascii_lowercase();
            let openai = lower.contains("gpt-image") || lower.contains("dall-e");
            openai_chat_or_xai && (xai || openai)
        }
        DefaultImageRoute::GeminiNative => false,
    }
}

pub fn default_load_input_image_data_url(path: &Path) -> Result<String, String> {
    let bytes = std::fs::read(path).map_err(|err| format!("Read input image failed: {err}"))?;
    if bytes.is_empty() {
        return Err("Input image is empty".to_string());
    }
    if bytes.len() > MAX_INPUT_IMAGE_BYTES {
        return Err("Input image is too large".to_string());
    }
    let mime = image::guess_format(&bytes)
        .map_err(|e| format!("Invalid image: {e}"))?
        .to_mime_type();
    Ok(format!(
        "data:{mime};base64,{}",
        general_purpose::STANDARD.encode(bytes)
    ))
}

pub fn default_spawn_task(fut: Pin<Box<dyn Future<Output = ()> + Send + 'static>>) {
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        handle.spawn(fut);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standalone_providers_host_provides_safe_defaults() {
        assert_eq!(host().legacy_oauth_device_id(), None);
        assert!(host().read_legacy_oauth_tokens("none").unwrap().is_none());
        assert!(host().delete_legacy_oauth_credential("none").is_ok());
        host().probe_log_stack("test");
    }
}
