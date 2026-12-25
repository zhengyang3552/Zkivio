//! Host-independent external CLI agent adapters, protocol state machines, subprocess drivers,
//! detection, installation, provider profiles, native history importers, and replay fixtures.

pub mod host;
pub mod mcp_protocol;
pub mod platform;
pub mod protocol_helpers;
pub mod slash_ranges;

pub mod account;
pub mod antigravity_slash;
pub mod ask_user;
pub mod ask_user_schema;
pub mod attachments;
pub mod background_tasks;
pub mod cc_switch;
pub mod claude_todo;
pub mod composer_plugins;
pub mod context;
pub mod delegation;
pub mod detection;
pub mod diagnostics;
pub mod discovery_state;
pub mod dsh_plugins;
pub mod dsh_profile;
pub mod errors;
pub mod import;
pub mod import_history;
pub mod installer;
pub mod kimi_usage;
pub mod overrides;
pub mod pi_extensions;
pub mod pi_skills;
pub mod provider_profile;
pub mod providers;
pub mod registry;
pub mod relay_models;
pub mod session;
pub mod skill_stage;
pub mod slash;
pub mod spawn;
pub mod stream;
pub mod types;
pub mod wsl;

pub use host::{install_host, ExternalAgentHost, StandaloneExternalAgentHost};
pub use mcp_protocol::McpCredentialHandle;
pub use protocol_helpers::{
    is_qualified_html_render_name, persistent_protocol_tag, usage_tokens_all_zero,
};

#[cfg(test)]
pub(crate) mod replay_tests;

/// Launch identity includes the entire environment. Keep PATH mutations and
/// multi-step identity checks independent of parallel tests in this process.
#[cfg(test)]
pub(crate) fn in_isolated_cli_test() -> bool {
    const CHILD: &str = "KIVIO_ISOLATED_CLI_TEST";
    let thread = std::thread::current();
    let name = thread.name().expect("named Rust test");
    if std::env::var(CHILD).as_deref() == Ok(name) {
        return true;
    }
    let home = tempfile::tempdir().unwrap();
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", name, "--nocapture"])
        .env(CHILD, name)
        .env("CODEX_HOME", home.path())
        .env_remove("CODEX_ACCESS_TOKEN")
        .env_remove("CODEX_API_KEY")
        .env_remove("OPENAI_API_KEY")
        .env_remove("OPENAI_IDENTITY_TOKEN_FILE")
        .output()
        .unwrap();
    assert!(
        output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
        "{name}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    false
}
