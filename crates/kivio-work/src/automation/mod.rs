//! Host-independent canvas automation domain: schema, validation, interpolation,
//! storage, run history, scheduling, workflow state machine, runner, and tool parsers.

pub mod events;
pub mod history;
pub mod hotkeys;
pub mod interpolate;
pub mod runner;
pub mod schedule;
pub mod state;
pub mod storage;
pub mod tools;
pub mod types;
pub mod validate;
pub mod workflow;
pub mod workspace;

use std::path::{Path, PathBuf};

use crate::util::BoxFuture;

pub use runner::{cancel_all as cancel_all_runs, wait_all_finished as wait_runs_finished};
pub use schedule::spawn as spawn_scheduler;
pub use state::AutomationRunState;
pub use types::{
    upsert_schema_hint, AgentNodeRequest, Automation, AutomationMeta, AutomationRunEvent,
    BotNodeRequest, NodeOutput, RunOrigin, SCHEMA_VERSION,
};
pub use workspace::parse_bot_conversation_id;

/// Captured stdout/stderr/exit code returned by an `action.command` host execution.
#[derive(Debug, Clone)]
pub struct CommandExecutionOutput {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
}

/// Narrow host capability contract for automation execution & scheduling.
///
/// Implemented by `src-tauri` wrapping `AppHandle`, with standalone defaults so `kivio-work`
/// compiles and passes all unit tests without Tauri, `AppState`, or desktop clipboard crates.
pub trait AutomationHost: Send + Sync + 'static {
    fn app_data_dir(&self) -> Result<PathBuf, String> {
        kivio_host_core::app_data_dir().ok_or_else(|| "app_data_dir unavailable".to_string())
    }

    fn is_ready(&self) -> bool {
        true
    }

    fn begin_run(&self, _automation_id: &str, _run_id: &str) -> Result<(), String> {
        Ok(())
    }

    fn finish_run_slot(&self, _automation_id: &str, _run_id: &str) {}

    fn active_automation_ids(&self) -> Vec<String> {
        Vec::new()
    }

    fn automation_runs_empty(&self) -> bool {
        true
    }

    fn cancel_matching_run(
        &self,
        _automation_id: &str,
        _expected: Option<&str>,
        _agent_node_ids: &[String],
        _bot_ids: &[String],
    ) -> Result<(), String> {
        Ok(())
    }

    fn is_run_cancelled(&self, _run_id: &str) -> bool {
        false
    }

    fn emit_run_event(&self, _event: AutomationRunEvent) {}

    fn spawn_task(&self, fut: BoxFuture<'static, ()>) {
        tokio::spawn(fut);
    }

    fn http_client(&self) -> reqwest::Client {
        reqwest::Client::new()
    }

    fn settings_language(&self) -> String {
        "zh".to_string()
    }

    fn working_directory(&self) -> String {
        String::new()
    }

    fn show_notification(&self, _title: &str, _body: &str) {}

    fn on_automation_settled(&self, _automation_id: &str, _automation_name: &str, _status: &str) {}

    fn execute_clipboard(&self, _op: &str, _text: Option<&str>) -> Result<NodeOutput, String> {
        Err("Clipboard actions require a desktop host".into())
    }

    fn read_confined_file(&self, _base: &Path, path: &str) -> Result<String, String> {
        std::fs::read_to_string(path).map_err(|err| format!("read file failed: {err}"))
    }

    fn write_confined_file(&self, _base: &Path, path: &str, content: String) -> Result<(), String> {
        if let Some(parent) = Path::new(path).parent() {
            std::fs::create_dir_all(parent)
                .map_err(|err| format!("create parent dir failed: {err}"))?;
        }
        std::fs::write(path, content).map_err(|err| format!("write file failed: {err}"))
    }

    fn run_captured_command<'a>(
        &'a self,
        _command: &'a str,
        _cwd: PathBuf,
        _timeout_ms: u64,
    ) -> BoxFuture<'a, Result<CommandExecutionOutput, String>> {
        Box::pin(async { Err("Command execution requires a host runtime".into()) })
    }

    fn run_agent_node<'a>(
        &'a self,
        _request: AgentNodeRequest,
    ) -> BoxFuture<'a, Result<NodeOutput, String>> {
        Box::pin(async { Err("Agent node execution requires a host runtime".into()) })
    }

    fn run_bot_node<'a>(
        &'a self,
        _request: BotNodeRequest,
    ) -> BoxFuture<'a, Result<NodeOutput, String>> {
        Box::pin(async { Err("Bot node execution requires a host runtime".into()) })
    }
}
