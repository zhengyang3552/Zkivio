//! Thin host orchestration and assembly layer over the standalone `kivio-external-agents` crate.
//!
//! All 10 external CLI protocol state machines, subprocess drivers, detection, installation,
//! provider profiles, native history parsers, and replay tests live in `crates/kivio-external-agents`.
//! This module preserves the existing `crate::external_agents::*` export surface while wiring
//! host-only capabilities (`AppHandle`, `AppState`, `chat::commands::external_reply`,
//! `chat::repository`, `app_mcp::KivioServer`, `bots`, `market`, `plugins`).

pub use kivio_external_agents::{
    account, antigravity_slash, ask_user, attachments, background_tasks, cc_switch, claude_todo,
    delegation, detection, diagnostics, discovery_state, dsh_profile, errors, import_history,
    overrides, pi_extensions, pi_skills, provider_profile, providers, registry, relay_models,
    skill_stage, spawn, stream, types, wsl,
};

pub mod commands;
pub mod compact;
pub mod composer_plugins;
pub mod context;
pub mod dsh_plugins;
pub mod host_bridge;
pub mod import;
pub mod installer;
pub mod kimi_usage;
pub mod prompt;
pub mod run;
pub mod session;
pub mod slash;
pub mod workspace;

pub use run::{run_external_cli_reply, run_external_cli_slash_command, ExternalCliTurnOutcome};
