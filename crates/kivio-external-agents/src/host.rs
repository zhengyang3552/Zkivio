//! Narrow host callback interface severing cyclic dependencies between external CLI adapters
//! and the `src-tauri` application shell (`path_env`, `native_tools`, `chat`, `skills`).

use std::path::Path;
use std::sync::{Arc, OnceLock};

use kivio_host_core::model_database::model_database_entry;
use serde_json::Value;

const FALLBACK_CONTEXT_WINDOW_TOKENS: usize = 200_000;

/// Narrow host capability contract implemented by the embedding Kivio host (`src-tauri`).
///
/// Every method is a required contract without silent default bodies so production hosts
/// cannot accidentally omit an override; standalone tests use [`StandaloneExternalAgentHost`].
pub trait ExternalAgentHost: Send + Sync + 'static {
    /// Re-reads the live OS `PATH` (registry/common install directories) without mutating process env.
    fn refreshed_path(&self) -> String;

    /// Merges enabled host plugin `bin/` directories into `cmd`'s `PATH` before spawning a terminal.
    fn apply_plugin_bin_path(&self, cmd: &mut tokio::process::Command);

    /// Builds the platform shell command (`bash -c` / PowerShell / `sh -c`) for ACP terminal execution.
    fn build_shell_command(&self, command: &str) -> tokio::process::Command;

    /// Looks up `(context_window_tokens, is_estimated)` for a model ID from the host model database.
    fn context_window_for_model(&self, model: &str) -> (usize, bool);

    /// Validates that a skill `SKILL.md` source path is a regular file outside symlink escapes.
    fn ensure_skill_source(&self, path: &Path) -> Result<(), String>;
}

/// Standalone Tauri-free test double implementing [`ExternalAgentHost`] via pure `default_*` helpers.
pub struct StandaloneExternalAgentHost;

impl ExternalAgentHost for StandaloneExternalAgentHost {
    fn refreshed_path(&self) -> String {
        default_refreshed_path()
    }

    fn apply_plugin_bin_path(&self, cmd: &mut tokio::process::Command) {
        default_apply_plugin_bin_path(cmd);
    }

    fn build_shell_command(&self, command: &str) -> tokio::process::Command {
        default_build_shell_command(command)
    }

    fn context_window_for_model(&self, model: &str) -> (usize, bool) {
        default_context_window_for_model(model)
    }

    fn ensure_skill_source(&self, path: &Path) -> Result<(), String> {
        default_ensure_skill_source(path)
    }
}

static HOST: OnceLock<Arc<dyn ExternalAgentHost>> = OnceLock::new();
#[cfg(test)]
static FALLBACK_HOST: StandaloneExternalAgentHost = StandaloneExternalAgentHost;

/// Registers the process-wide [`ExternalAgentHost`] implementation.
///
/// Safe to call multiple times (only the first registration takes effect).
pub fn install_host(host: Arc<dyn ExternalAgentHost>) {
    let _ = HOST.set(host);
}

/// Returns the active [`ExternalAgentHost`].
///
/// Panics immediately in non-test builds if [`install_host`] was not called at process startup.
pub fn host() -> &'static dyn ExternalAgentHost {
    if let Some(installed) = HOST.get() {
        return installed.as_ref();
    }
    #[cfg(test)]
    {
        &FALLBACK_HOST
    }
    #[cfg(not(test))]
    {
        panic!("kivio-external-agents ExternalAgentHost is not installed; call host_wiring::install_all_hosts() at process startup");
    }
}

pub fn default_refreshed_path() -> String {
    std::env::var("PATH").unwrap_or_default()
}

pub fn default_apply_plugin_bin_path(_cmd: &mut tokio::process::Command) {}

pub fn default_build_shell_command(command: &str) -> tokio::process::Command {
    #[cfg(target_os = "windows")]
    {
        let mut cmd = tokio::process::Command::new("powershell");
        cmd.args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            command,
        ]);
        cmd
    }
    #[cfg(not(target_os = "windows"))]
    {
        let mut cmd = tokio::process::Command::new("sh");
        cmd.args(["-c", command]);
        cmd
    }
}

pub fn default_context_window_for_model(model: &str) -> (usize, bool) {
    if let Some(tokens) = model_database_entry(model)
        .and_then(|entry| entry.get("contextWindow").and_then(Value::as_u64))
        .and_then(|tokens| usize::try_from(tokens).ok())
        .filter(|tokens| *tokens > 0)
    {
        return (tokens, false);
    }

    let lower = model.to_ascii_lowercase();
    let known = [
        ("1m", 1_000_000usize),
        ("256k", 262_144usize),
        ("200k", 200_000usize),
        ("128k", 128_000usize),
        ("100k", 100_000usize),
        ("64k", 64_000usize),
        ("32k", 32_000usize),
        ("16k", 16_000usize),
        ("8k", 8_000usize),
    ];
    for (needle, tokens) in known {
        if lower.contains(needle) {
            return (tokens, false);
        }
    }
    if lower.contains("claude") {
        return (200_000, false);
    }
    if lower.contains("gpt-4o")
        || lower.contains("gpt-4.1")
        || lower.contains("gpt-5")
        || lower.contains("deepseek")
        || lower.contains("qwen")
        || lower.contains("gemini")
    {
        return (128_000, true);
    }
    (FALLBACK_CONTEXT_WINDOW_TOKENS, true)
}

pub fn default_ensure_skill_source(path: &Path) -> Result<(), String> {
    if !path.symlink_metadata().is_ok_and(|meta| meta.is_file()) {
        return Err(format!(
            "Skill {} is no longer a regular file",
            path.display()
        ));
    }
    let Some(parent) = path
        .parent()
        .filter(|dir| dir.symlink_metadata().is_ok_and(|meta| meta.is_dir()))
    else {
        return Err("Skill directory must not be a symbolic link".into());
    };
    if let Some(bot_skills) = parent.ancestors().find(|directory| {
        directory.file_name().is_some_and(|name| name == "skills")
            && directory
                .parent()
                .is_some_and(|home| home.join("bot.json").is_file())
    }) {
        if parent
            .ancestors()
            .take_while(|part| *part != bot_skills)
            .chain(std::iter::once(bot_skills))
            .any(|part| !part.symlink_metadata().is_ok_and(|meta| meta.is_dir()))
        {
            return Err("Bot skill must stay in its original directory".into());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standalone_external_agent_host_provides_complete_contract() {
        let standalone = StandaloneExternalAgentHost;
        let _ = standalone.refreshed_path();
        let mut cmd = standalone.build_shell_command("echo ok");
        standalone.apply_plugin_bin_path(&mut cmd);
        let (window, _) = standalone.context_window_for_model("claude-sonnet-4.6");
        assert!(window > 0);

        let dir = tempfile::tempdir().unwrap();
        let skill_dir = dir.path().join("demo");
        std::fs::create_dir_all(&skill_dir).unwrap();
        let skill_md = skill_dir.join("SKILL.md");
        std::fs::write(&skill_md, "# Demo").unwrap();
        standalone.ensure_skill_source(&skill_md).unwrap();

        // Fallback under #[cfg(test)] works seamlessly
        assert!(host().context_window_for_model("claude-sonnet-4.6").0 > 0);
    }
}
