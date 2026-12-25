//! 本机自动化：用户编排的触发器 → 动作图。
//!
//! 领域核心已下沉至 [`kivio_work::automation`]，本模块仅保留：
//! - `HostAutomation`（实现 [`kivio_work::automation::AutomationHost`]）
//! - Tauri IPC（[`commands`]）、桌面通知（[`notify`]）与 Agent/Bot 节点宿主执行（[`application`]）
//! - 面向 `src-tauri` 既有调用方的薄适配器与重导出。

mod application;
pub(crate) mod commands;
pub(crate) mod notify;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::host::{AppHandle, Manager};

pub use kivio_work::automation::{interpolate, state, types, validate};

pub use types::{Automation, AutomationMeta, SCHEMA_VERSION};
pub use workspace::{parse_bot_conversation_id, workspace_for_conversation};

pub(crate) use runner::{cancel_all as cancel_all_runs, wait_all_finished as wait_runs_finished};
pub(crate) use schedule::spawn as spawn_scheduler;
pub(crate) use state::AutomationRunState;
pub(crate) use types::upsert_schema_hint;
#[cfg(feature = "desktop")]
pub(crate) use {hotkeys::enabled_bindings, runner::enqueue, types::RunOrigin};

fn app_data_dir(app: &AppHandle) -> Result<PathBuf, String> {
    app.path()
        .app_data_dir()
        .map_err(|err| format!("app_data_dir failed: {err}"))
}

struct HostAutomation {
    app: AppHandle,
}

impl HostAutomation {
    fn new(app: &AppHandle) -> Self {
        Self { app: app.clone() }
    }

    fn arc(app: AppHandle) -> Arc<dyn kivio_work::automation::AutomationHost> {
        Arc::new(Self { app })
    }
}

impl kivio_work::automation::AutomationHost for HostAutomation {
    fn app_data_dir(&self) -> Result<PathBuf, String> {
        app_data_dir(&self.app)
    }

    fn is_ready(&self) -> bool {
        self.app.try_state::<crate::state::AppState>().is_some()
    }

    fn begin_run(&self, automation_id: &str, run_id: &str) -> Result<(), String> {
        application::begin_run(&self.app, automation_id, run_id)
    }

    fn finish_run_slot(&self, automation_id: &str, run_id: &str) {
        application::finish_run_slot(&self.app, automation_id, run_id);
    }

    fn active_automation_ids(&self) -> Vec<String> {
        application::active_automation_ids(&self.app)
    }

    fn automation_runs_empty(&self) -> bool {
        application::automation_runs_empty(&self.app)
    }

    fn cancel_matching_run(
        &self,
        automation_id: &str,
        expected: Option<&str>,
        agent_node_ids: &[String],
        bot_ids: &[String],
    ) -> Result<(), String> {
        let app = &self.app;
        application::cancel_matching_run(app, automation_id, expected, || {
            application::cancel_agent_generations(
                app,
                automation_id,
                agent_node_ids.iter().cloned(),
            );
            application::cancel_bot_agent_generations(app, automation_id, bot_ids.iter().cloned());
        })
    }

    fn is_run_cancelled(&self, run_id: &str) -> bool {
        application::is_run_cancelled(&self.app, run_id)
    }

    fn emit_run_event(&self, event: types::AutomationRunEvent) {
        events::emit(&self.app, event);
    }

    fn spawn_task(&self, fut: kivio_work::util::BoxFuture<'static, ()>) {
        crate::host::async_runtime::spawn(fut);
    }

    fn http_client(&self) -> reqwest::Client {
        application::http_client(&self.app)
    }

    fn settings_language(&self) -> String {
        application::settings_language(&self.app)
    }

    fn working_directory(&self) -> String {
        application::automation_working_directory(&self.app)
    }

    fn show_notification(&self, title: &str, body: &str) {
        notify::show(&self.app, title, body);
    }

    fn on_automation_settled(&self, automation_id: &str, automation_name: &str, status: &str) {
        crate::bots::items::on_automation_settled(
            &self.app,
            automation_id,
            automation_name,
            status,
        );
    }

    fn execute_clipboard(&self, op: &str, text: Option<&str>) -> Result<types::NodeOutput, String> {
        #[cfg(not(feature = "desktop"))]
        {
            let _ = (op, text);
            Err("Clipboard actions require a desktop host".into())
        }
        #[cfg(feature = "desktop")]
        {
            self.app.desktop()?;
            let mut board = arboard::Clipboard::new().map_err(|err| err.to_string())?;
            if op == "read" {
                let value = board.get_text().map_err(|err| err.to_string())?;
                return Ok(types::NodeOutput::from_text(
                    kivio_work::automation::tools::clip(
                        &value,
                        crate::native_tools::TOOL_OUTPUT_MAX_BYTES,
                    ),
                ));
            }
            let value = text.unwrap_or("").to_string();
            board.set_text(&value).map_err(|err| err.to_string())?;
            Ok(types::NodeOutput::from_text(value))
        }
    }

    fn read_confined_file(&self, base: &Path, path: &str) -> Result<String, String> {
        let workspace = crate::native_tools::NativeToolWorkspace::conversation(base.to_path_buf());
        let result =
            crate::native_tools::read_file(&workspace, &serde_json::json!({ "path": path }))?;
        Ok(result.content)
    }

    fn write_confined_file(&self, base: &Path, path: &str, content: String) -> Result<(), String> {
        let workspace = crate::native_tools::NativeToolWorkspace::conversation(base.to_path_buf());
        crate::native_tools::write_file(
            &workspace,
            &crate::native_tools::WriteArgs {
                path: path.to_string(),
                content,
            },
        )?;
        Ok(())
    }

    fn run_captured_command<'a>(
        &'a self,
        command: &'a str,
        cwd: PathBuf,
        timeout_ms: u64,
    ) -> kivio_work::util::BoxFuture<
        'a,
        Result<kivio_work::automation::CommandExecutionOutput, String>,
    > {
        let app = self.app.clone();
        let cmd = command.to_string();
        Box::pin(async move {
            let captured = application::run_captured_command(&app, &cmd, cwd, timeout_ms).await?;
            Ok(kivio_work::automation::CommandExecutionOutput {
                exit_code: captured.exit_code,
                stdout: captured.stdout,
                stderr: captured.stderr,
            })
        })
    }

    fn run_agent_node<'a>(
        &'a self,
        request: types::AgentNodeRequest,
    ) -> kivio_work::util::BoxFuture<'a, Result<types::NodeOutput, String>> {
        let app = self.app.clone();
        Box::pin(async move { application::run_agent_node(&app, request).await })
    }

    fn run_bot_node<'a>(
        &'a self,
        request: types::BotNodeRequest,
    ) -> kivio_work::util::BoxFuture<'a, Result<types::NodeOutput, String>> {
        let app = self.app.clone();
        Box::pin(async move { application::run_bot_node(&app, request).await })
    }
}

mod events {
    use super::types::{AutomationChangedEvent, AutomationRunEvent};
    use crate::host::{AppHandle, Emitter};

    pub use kivio_work::automation::events::{CHANGED, EVENT};

    pub fn emit(app: &AppHandle, event: AutomationRunEvent) {
        if let Err(err) = app.emit(EVENT, &event) {
            eprintln!("automation-run emit failed: {err}");
        }
    }

    pub fn changed(app: &AppHandle, kind: &str, id: &str, updated_at: Option<String>) {
        if let Err(err) = app.emit(
            CHANGED,
            &AutomationChangedEvent {
                kind: kind.into(),
                id: id.into(),
                updated_at,
            },
        ) {
            eprintln!("automation-changed emit failed: {err}");
        }
    }
}

mod storage {
    use std::path::PathBuf;

    use super::{
        app_data_dir, events,
        types::{Automation, AutomationMeta},
    };
    use crate::host::AppHandle;

    pub fn automations_dir(app: &AppHandle) -> Result<PathBuf, String> {
        kivio_work::automation::storage::automations_dir_in(&app_data_dir(app)?)
    }

    pub fn list(app: &AppHandle) -> Result<Vec<AutomationMeta>, String> {
        kivio_work::automation::storage::list_in(&app_data_dir(app)?)
    }

    pub fn get(app: &AppHandle, id: &str) -> Result<Automation, String> {
        kivio_work::automation::storage::get_in(&app_data_dir(app)?, id)
    }

    pub fn save(app: &AppHandle, automation: Automation) -> Result<Automation, String> {
        kivio_work::automation::storage::save_in(
            &app_data_dir(app)?,
            automation,
            |kind, id, updated_at| events::changed(app, kind, id, updated_at),
        )
    }

    pub fn delete(app: &AppHandle, id: &str) -> Result<(), String> {
        kivio_work::automation::storage::delete_in(
            &app_data_dir(app)?,
            id,
            |kind, id, updated_at| events::changed(app, kind, id, updated_at),
        )
    }

    pub fn set_enabled(app: &AppHandle, id: &str, enabled: bool) -> Result<Automation, String> {
        kivio_work::automation::storage::set_enabled_in(
            &app_data_dir(app)?,
            id,
            enabled,
            |kind, id, updated_at| events::changed(app, kind, id, updated_at),
        )
    }

    pub fn export_to_file(app: &AppHandle, id: &str, dest: &str) -> Result<(), String> {
        kivio_work::automation::storage::export_to_file_in(&app_data_dir(app)?, id, dest)
    }

    pub fn import_from_file(app: &AppHandle, src: &str) -> Result<Automation, String> {
        kivio_work::automation::storage::import_from_file_in(
            &app_data_dir(app)?,
            src,
            |kind, id, updated_at| events::changed(app, kind, id, updated_at),
        )
    }
}

mod history {
    use super::{
        app_data_dir,
        types::{AutomationRun, AutomationRunSummary},
    };
    use crate::host::AppHandle;

    #[cfg(test)]
    pub use kivio_work::automation::history::{read_run_file, write_run_in};

    pub fn list(app: &AppHandle, automation_id: &str) -> Result<Vec<AutomationRunSummary>, String> {
        kivio_work::automation::history::list_in(&app_data_dir(app)?, automation_id)
    }

    pub fn get(
        app: &AppHandle,
        automation_id: &str,
        run_id: &str,
    ) -> Result<AutomationRun, String> {
        kivio_work::automation::history::get_in(&app_data_dir(app)?, automation_id, run_id)
    }

    pub fn get_details(
        app: &AppHandle,
        automation_id: &str,
        run_id: &str,
    ) -> Result<AutomationRun, String> {
        let bots = crate::bots::try_service(app);
        kivio_work::automation::history::get_details_in(
            &app_data_dir(app)?,
            bots.as_deref().map(|b| &b.store),
            automation_id,
            run_id,
        )
    }
}

mod hotkeys {
    #[cfg(feature = "desktop")]
    use super::app_data_dir;
    #[cfg(feature = "desktop")]
    use crate::host::AppHandle;

    pub use kivio_work::automation::hotkeys::fingerprint;

    #[cfg(feature = "desktop")]
    pub fn enabled_bindings(app: &AppHandle) -> Vec<(String, String)> {
        let Ok(dir) = app_data_dir(app) else {
            return Vec::new();
        };
        kivio_work::automation::hotkeys::enabled_bindings_in(&dir)
    }
}

mod mutations {
    use crate::host::AppHandle;
    #[cfg(feature = "desktop")]
    use crate::host::Emitter;

    use super::hotkeys::fingerprint as hotkey_fingerprint;
    use super::runner;
    use super::storage;
    use super::types::Automation;

    pub(super) fn save(app: &AppHandle, automation: Automation) -> Result<Automation, String> {
        let previous = storage::get(app, &automation.id).ok();
        let saved = storage::save(app, automation)?;
        let hotkey_changed = previous
            .as_ref()
            .map(|old| hotkey_fingerprint(old) != hotkey_fingerprint(&saved))
            .unwrap_or(saved.enabled);
        if hotkey_changed {
            refresh_hotkeys(app);
        }
        Ok(saved)
    }

    pub(super) fn delete(app: &AppHandle, id: &str) -> Result<(), String> {
        let agent_node_ids: Vec<String> = storage::get(app, id)
            .ok()
            .map(|auto| {
                auto.nodes
                    .into_iter()
                    .filter(|n| n.node_type == "action.agent" || n.node_type == "action.bot")
                    .map(|n| n.id)
                    .collect()
            })
            .unwrap_or_default();
        runner::cancel(app, id)?;
        storage::delete(app, id)?;
        super::application::cleanup_deleted_automation(app, id, agent_node_ids);
        refresh_hotkeys(app);
        Ok(())
    }

    pub(super) fn set_enabled(
        app: &AppHandle,
        id: &str,
        enabled: bool,
    ) -> Result<Automation, String> {
        let saved = storage::set_enabled(app, id, enabled)?;
        refresh_hotkeys(app);
        Ok(saved)
    }

    fn refresh_hotkeys(_app: &AppHandle) {
        #[cfg(feature = "desktop")]
        if let Ok(desktop) = _app.desktop() {
            if let Err(err) = crate::shortcuts::register_hotkeys(desktop) {
                let _ = _app.emit("hotkey-warning", err);
            }
        }
    }
}

mod runner {
    use super::types::{
        Automation, AutomationRunNode, AutomationRunStarted, NodeOutput, RunOrigin,
    };
    use super::HostAutomation;
    use crate::host::AppHandle;

    #[cfg(test)]
    pub use kivio_work::automation::runner::{finish_run_record, success_node_record};

    pub fn enqueue(
        app: AppHandle,
        id: String,
        origin: RunOrigin,
        until_node_id: Option<String>,
        input: Option<NodeOutput>,
    ) -> Result<AutomationRunStarted, String> {
        kivio_work::automation::runner::enqueue(
            HostAutomation::arc(app),
            id,
            origin,
            until_node_id,
            input,
        )
    }

    pub fn test_node(
        app: AppHandle,
        id: String,
        node_id: String,
        input: NodeOutput,
    ) -> Result<AutomationRunStarted, String> {
        kivio_work::automation::runner::test_node(HostAutomation::arc(app), id, node_id, input)
    }

    pub fn enqueue_workflow(
        app: AppHandle,
        automation: Automation,
        run_id: String,
        input: NodeOutput,
        completed: Vec<AutomationRunNode>,
    ) -> Result<AutomationRunStarted, String> {
        kivio_work::automation::runner::enqueue_workflow(
            HostAutomation::arc(app),
            automation,
            run_id,
            input,
            completed,
        )
    }

    pub fn cancel_all(app: &AppHandle) -> usize {
        kivio_work::automation::runner::cancel_all(&HostAutomation::new(app))
    }

    pub async fn wait_all_finished(app: &AppHandle) {
        kivio_work::automation::runner::wait_all_finished(&HostAutomation::new(app)).await;
    }

    pub fn cancel(app: &AppHandle, id: &str) -> Result<(), String> {
        kivio_work::automation::runner::cancel(&HostAutomation::new(app), id)
    }

    pub fn cancel_matching(
        app: &AppHandle,
        id: &str,
        expected: Option<&str>,
    ) -> Result<(), String> {
        kivio_work::automation::runner::cancel_matching(&HostAutomation::new(app), id, expected)
    }
}

mod schedule {
    use super::HostAutomation;
    use crate::host::AppHandle;

    pub fn spawn(app: AppHandle) {
        kivio_work::automation::schedule::spawn(HostAutomation::arc(app));
    }
}

pub(crate) mod workspace {
    use crate::native_tools::NativeToolWorkspace;

    pub use kivio_work::automation::workspace::{
        bot_conversation_id, conversation_id, external_conversation_id, parse_bot_conversation_id,
        remove_workbench_dir, workbench_dir,
    };

    pub fn workspace_for_conversation(
        working_directory: &str,
        conversation_id: &str,
    ) -> Option<Result<NativeToolWorkspace, String>> {
        kivio_work::automation::workspace::resolve_workspace_dir_for_conversation(
            working_directory,
            conversation_id,
        )
        .map(|res| {
            res.map(|dir| match dir {
                Some(path) => NativeToolWorkspace::conversation(path),
                None => NativeToolWorkspace::standalone(),
            })
        })
    }
}

pub(crate) mod workflow {
    use std::path::PathBuf;

    use crate::host::{AppHandle, Emitter, Manager};
    use crate::state::AppState;
    use serde_json::Value;

    use super::{
        history, runner, storage,
        types::{Automation, AutomationRun, AutomationRunNode, NodeOutput},
    };

    pub use kivio_work::automation::workflow::{definition, writes, NAME};

    fn workflow_path(app: &AppHandle, source: &str) -> Result<PathBuf, String> {
        Ok(kivio_work::automation::workflow::path_for(
            &storage::automations_dir(app)?.join("workflows"),
            source,
        ))
    }

    impl kivio_work::automation::workflow::WorkflowExecution for AppHandle {
        fn enqueue(
            &self,
            graph: Automation,
            attempt: String,
            input: NodeOutput,
            completed: Vec<AutomationRunNode>,
        ) -> Result<(), String> {
            runner::enqueue_workflow(self.clone(), graph, attempt, input, completed).map(|_| ())
        }

        fn result(&self, id: &str, attempt: &str) -> Option<AutomationRun> {
            history::get(self, id, attempt).ok()
        }

        fn is_running(&self, id: &str, attempt: &str) -> bool {
            self.state::<AppState>()
                .automation_runs
                .is_active(id, attempt)
        }

        fn cancel(&self, id: &str) -> Result<(), String> {
            runner::cancel(self, id)
        }
    }

    pub(crate) fn dispatch(
        app: &AppHandle,
        source: &str,
        arguments: Value,
    ) -> Result<Value, String> {
        let changed = writes(&arguments);
        let result = kivio_work::automation::workflow::dispatch_at(
            app,
            &workflow_path(app, source)?,
            arguments,
        )?;
        if changed {
            let _ = app.emit("thread-workflows-changed", source);
        }
        Ok(result)
    }

    pub(crate) fn hook_revision(
        app: &AppHandle,
        source: &str,
        workflow: &str,
    ) -> Result<String, String> {
        kivio_work::automation::workflow::hook_revision_in(&workflow_path(app, source)?, workflow)
    }

    pub(crate) fn start_from_hook(
        app: &AppHandle,
        source: &str,
        workflow: &str,
        revision: &str,
        idempotency_key: &str,
        input: Value,
    ) -> Result<Value, String> {
        let result = kivio_work::automation::workflow::start_from_hook_in(
            app,
            &workflow_path(app, source)?,
            workflow,
            revision,
            idempotency_key,
            input,
        )?;
        let _ = app.emit("thread-workflows-changed", source);
        Ok(result)
    }
}

pub(crate) mod tools {
    use std::time::{Duration, Instant};

    use crate::host::{AppHandle, Manager};
    use crate::mcp::types::McpToolCallResult;
    use serde_json::{json, Value};

    use super::{application, history, mutations, runner, storage, types::RunOrigin, validate};
    use kivio_work::automation::tools as core;

    pub(crate) use kivio_work::automation::tools::{
        is_read_only_action, run_timeout_ms, RUN_DEFAULT_TIMEOUT_SECS, TOOL_NAME,
    };

    fn into_mcp_result(outcome: core::ToolCallOutcome) -> McpToolCallResult {
        McpToolCallResult {
            content: outcome.content,
            is_error: outcome.is_error,
            raw: outcome.raw,
            artifacts: Vec::new(),
            structured_content: outcome.structured_content,
            follow_up_user_messages: Vec::new(),
        }
    }

    pub(crate) fn mcp_enabled_for_conversation(app: &AppHandle, conversation_id: &str) -> bool {
        if conversation_id.starts_with("conv_auto_") || conversation_id.starts_with("auto_") {
            return false;
        }
        app.try_state::<crate::state::AppState>()
            .map(|s| s.settings_read().chat_tools.native_tools.automation)
            .unwrap_or(true)
    }

    pub(crate) fn mcp_definition(writable: bool) -> Value {
        let mut def = crate::mcp::types::native_automation_tool();
        if !writable {
            def.restrict_to_read_only_calls("read-only");
        }
        json!({
            "name": def.name,
            "description": def.description,
            "inputSchema": def.input_schema,
        })
    }

    pub(crate) async fn execute_mcp_tool(
        app: &AppHandle,
        conversation_id: &str,
        arguments: &Value,
    ) -> Result<(String, Option<Value>), String> {
        if !mcp_enabled_for_conversation(app, conversation_id) {
            return Err("automation tool is not available in this session".to_string());
        }
        if let Ok(conv) = crate::chat::storage::load_conversation(app, conversation_id) {
            let in_plan_mode = !conv.agent_runtime.is_chat()
                && conv.agent_plan_state.mode == crate::chat::types::AgentPlanMode::Plan;
            if in_plan_mode && !is_read_only_action(arguments) {
                return Err(
                    "当前对话处于只读计划模式（Plan），仅允许调用 list / get / runs 查询操作"
                        .to_string(),
                );
            }
        }
        // Keep MCP run wait within Kivio-server's 620s per-call budget so long runs return `status="running"` cleanly.
        let mut adjusted = arguments.clone();
        if let Some(obj) = adjusted.as_object_mut() {
            if let Some(secs) = obj.get("timeout_seconds").and_then(Value::as_u64) {
                if secs > RUN_DEFAULT_TIMEOUT_SECS {
                    obj.insert("timeout_seconds".into(), json!(RUN_DEFAULT_TIMEOUT_SECS));
                }
            }
        }
        let res = dispatch(app, &adjusted, None).await?;
        if res.is_error {
            Err(res.content)
        } else {
            Ok((res.content, res.structured_content))
        }
    }

    pub(crate) async fn dispatch(
        app: &AppHandle,
        arguments: &Value,
        chat_generation: Option<(&str, u64)>,
    ) -> Result<McpToolCallResult, String> {
        match arguments.get("action").and_then(Value::as_str) {
            Some("list") => list(app),
            Some("get") => get(app, arguments),
            Some("upsert") => upsert(app, arguments),
            Some("set_enabled") => set_enabled(app, arguments),
            Some("run") => run(app, arguments, chat_generation).await,
            Some("runs") => runs(app, arguments),
            Some("delete") => delete(app, arguments),
            _ => Err(
                "automation requires action: list, get, upsert, set_enabled, run, runs or delete"
                    .into(),
            ),
        }
    }

    pub(crate) fn list(app: &AppHandle) -> Result<McpToolCallResult, String> {
        let items = storage::list(app)?;
        Ok(into_mcp_result(core::ok_json(
            json!({ "automations": items }),
        )?))
    }

    pub(crate) fn get(app: &AppHandle, arguments: &Value) -> Result<McpToolCallResult, String> {
        let id = core::required_id(arguments)?;
        let automation = storage::get(app, &id)?;
        Ok(into_mcp_result(core::ok_json(
            json!({ "automation": automation }),
        )?))
    }

    pub(crate) fn upsert(app: &AppHandle, arguments: &Value) -> Result<McpToolCallResult, String> {
        let mut automation = core::parse_upsert_automation(arguments)?;
        validate::prepare_for_upsert(&mut automation);
        if automation.name.trim().is_empty() {
            automation.name = "Untitled".to_string();
        }
        if !automation.id.trim().is_empty() {
            if let Ok(existing) = storage::get(app, &automation.id) {
                if automation.created_at.trim().is_empty() {
                    automation.created_at = existing.created_at;
                }
            }
        }
        let issues = validate::validate(&automation);
        let dry_run = arguments
            .get("dry_run")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if validate::has_errors(&issues) {
            return Ok(into_mcp_result(core::validation_error(
                &issues,
                Some(&automation),
            )));
        }
        if dry_run {
            return Ok(into_mcp_result(core::ok_json(json!({
                "dryRun": true,
                "automation": automation,
                "issues": issues,
            }))?));
        }
        let created = automation.id.trim().is_empty() || storage::get(app, &automation.id).is_err();
        let saved = mutations::save(app, automation)?;
        Ok(into_mcp_result(core::ok_json(json!({
            "automation": saved,
            "issues": issues,
            "created": created,
        }))?))
    }

    pub(crate) fn set_enabled(
        app: &AppHandle,
        arguments: &Value,
    ) -> Result<McpToolCallResult, String> {
        let id = core::required_id(arguments)?;
        let enabled = arguments
            .get("enabled")
            .and_then(Value::as_bool)
            .ok_or_else(|| "enabled must be a boolean".to_string())?;
        let saved = mutations::set_enabled(app, &id, enabled)?;
        Ok(into_mcp_result(core::ok_json(
            json!({ "automation": saved.meta() }),
        )?))
    }

    pub(crate) fn delete(app: &AppHandle, arguments: &Value) -> Result<McpToolCallResult, String> {
        let id = core::required_id(arguments)?;
        mutations::delete(app, &id)?;
        Ok(into_mcp_result(core::ok_json(json!({ "deleted": id }))?))
    }

    pub(crate) fn runs(app: &AppHandle, arguments: &Value) -> Result<McpToolCallResult, String> {
        let id = core::required_id(arguments)?;
        let run_id = arguments
            .get("run_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let Some(run_id) = run_id {
            let run = history::get_details(app, &id, run_id)?;
            return Ok(into_mcp_result(core::ok_json(
                json!({ "run": core::clip_run(&run) }),
            )?));
        }
        let runs = history::list(app, &id)?;
        Ok(into_mcp_result(core::ok_json(json!({ "runs": runs }))?))
    }

    pub(crate) async fn run(
        app: &AppHandle,
        arguments: &Value,
        chat_generation: Option<(&str, u64)>,
    ) -> Result<McpToolCallResult, String> {
        let id = core::required_id(arguments)?;
        let automation = storage::get(app, &id)?;
        let input = core::parse_run_input(arguments.get("input"));
        let timeout = Duration::from_secs(core::parse_timeout_secs(arguments));
        let started = runner::enqueue(app.clone(), id.clone(), RunOrigin::Agent, None, input)?;
        let run_id = started.run_id;
        let mut guard = CancelOnDrop {
            app: app.clone(),
            id: id.clone(),
            armed: true,
        };
        let deadline = Instant::now() + timeout;
        loop {
            if !application::chat_owner_active(app, chat_generation) {
                let _ = runner::cancel(app, &id);
                guard.disarm();
                return Ok(into_mcp_result(core::error_json(
                    "cancelled",
                    json!({
                        "type": "automation_run",
                        "automationId": id,
                        "runId": run_id,
                        "name": automation.name,
                        "status": "cancelled",
                    }),
                    "Automation run was cancelled.",
                )));
            }
            if Instant::now() >= deadline {
                guard.disarm();
                return Ok(into_mcp_result(core::ok_json(json!({
                    "status": "running",
                    "runId": run_id,
                    "automationId": id,
                    "name": automation.name,
                    "message": "Automation is still running. Use automation action=runs with this run_id to inspect progress.",
                }))?));
            }
            if !application::automation_run_active(app, &id, &run_id) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(core::POLL_MS)).await;
        }
        guard.disarm();
        let record = history::get(app, &id, &run_id)?;
        Ok(into_mcp_result(core::run_tool_result(
            &automation.name,
            &record,
        )))
    }

    struct CancelOnDrop {
        app: AppHandle,
        id: String,
        armed: bool,
    }

    impl CancelOnDrop {
        fn disarm(&mut self) {
            self.armed = false;
        }
    }

    impl Drop for CancelOnDrop {
        fn drop(&mut self) {
            if self.armed {
                let _ = runner::cancel(&self.app, &self.id);
            }
        }
    }
}
