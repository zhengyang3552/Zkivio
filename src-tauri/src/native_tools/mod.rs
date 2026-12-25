//! Thin re-exports and generic shell helpers for `kivio-tools::native_tools`.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::Value;

pub(crate) use kivio_tools::native_tools::background_registry;
#[cfg(target_os = "windows")]
pub use kivio_tools::native_tools::find_git_bash;
pub(crate) use kivio_tools::native_tools::lsp;
pub use kivio_tools::native_tools::{
    apply_plugin_bin_path, bash_foreground_timeout_ms, build_delivery_artifact_for_path,
    build_shell_command, cleanup_stale_sandbox_exports, conversation_workspace_directory,
    credential_path, default_working_directory, edit_file, export_sandbox_artifacts,
    format_export_error, format_exported_paths, glob_files, html_to_text, kill_process_group,
    legacy_outputs_dir, list_dir, merge_directory_without_overwrite, ordinary_workspace_directory,
    path_under_directory, preflight_directory_merge, read_file, read_file_summary,
    read_text_content, remove_sandbox_exports_for_conversation, resolve_read_path,
    resolve_sandbox_export_file_path, resolve_tool_existing_dir, resolve_tool_read_path,
    resolve_tool_write_path, run_command_shell_hint, search_files, user_home_dir, web_fetch,
    workspace_display_path, write_file, BackgroundCommand, BackgroundCommandStatus,
    CapturedCommand, FileMutationResult, NativeToolWorkspace, ProjectWorkspaceContext,
    ReadFileResult, SandboxExportContext, ShellToolOutcome, WriteArgs, WriteFile,
    BG_CMD_LOG_PREFIX, DEFAULT_BASH_OUTPUT_WAIT_MS, MAX_READ_FILE_BYTES, TOOL_OUTPUT_MAX_BYTES,
    TOOL_OUTPUT_MAX_LINES,
};

static DESKTOP_RUNTIME: AtomicBool = AtomicBool::new(false);

/// Marks this process as running the desktop GUI shell (as opposed to headless `kivio up`).
pub(crate) fn mark_desktop_runtime() {
    DESKTOP_RUNTIME.store(true, Ordering::Relaxed);
}

pub(crate) fn is_desktop_runtime() -> bool {
    DESKTOP_RUNTIME.load(Ordering::Relaxed)
}

pub async fn run_captured_command<R: kivio_tools::ShellToolRuntime>(
    command: &str,
    cwd: PathBuf,
    timeout_ms: u64,
    state: Option<&R>,
) -> Result<CapturedCommand, String> {
    kivio_tools::native_tools::run_captured_command(
        command,
        cwd,
        timeout_ms,
        state.map(|s| s as &dyn kivio_tools::ShellToolRuntime),
    )
    .await
}

pub async fn run_command<R: kivio_tools::ShellToolRuntime>(
    workspace: &NativeToolWorkspace,
    arguments: &Value,
    state: Option<&R>,
    conversation_id: Option<&str>,
) -> Result<String, String> {
    kivio_tools::native_tools::run_command(
        workspace,
        arguments,
        state.map(|s| s as &dyn kivio_tools::ShellToolRuntime),
        conversation_id,
    )
    .await
}

pub(crate) async fn run_command_with_outcome<R: kivio_tools::ShellToolRuntime>(
    workspace: &NativeToolWorkspace,
    arguments: &Value,
    state: Option<&R>,
    conversation_id: Option<&str>,
    environment: &[(String, String)],
) -> Result<(String, ShellToolOutcome), String> {
    kivio_tools::native_tools::run_command_with_outcome(
        workspace,
        arguments,
        state.map(|s| s as &dyn kivio_tools::ShellToolRuntime),
        conversation_id,
        environment,
    )
    .await
}

pub async fn bash_output<R: kivio_tools::ShellToolRuntime>(
    state: &R,
    arguments: &Value,
    conversation_id: Option<&str>,
) -> Result<String, String> {
    kivio_tools::native_tools::bash_output(state, arguments, conversation_id).await
}

pub(crate) async fn bash_output_with_outcome<R: kivio_tools::ShellToolRuntime>(
    state: &R,
    arguments: &Value,
    conversation_id: Option<&str>,
) -> Result<(String, ShellToolOutcome), String> {
    kivio_tools::native_tools::bash_output_with_outcome(state, arguments, conversation_id).await
}

pub fn list_background<R: kivio_tools::ShellToolRuntime>(
    state: &R,
    arguments: &Value,
    conversation_id: Option<&str>,
) -> Result<String, String> {
    kivio_tools::native_tools::list_background(state, arguments, conversation_id)
}

pub fn kill_background<R: kivio_tools::ShellToolRuntime>(
    state: &R,
    arguments: &Value,
    conversation_id: Option<&str>,
) -> Result<String, String> {
    kivio_tools::native_tools::kill_background(state, arguments, conversation_id)
}
