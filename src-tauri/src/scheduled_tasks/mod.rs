//! Thin `src-tauri` host bridge, `TaskHost` impl, tool adapter, and re-exports for
//! `kivio_work::scheduled_tasks`.
//!
//! All domain logic (`ScheduledTasks`, calendar/cron/interval rules, durable storage, OS file
//! watchers, execution state machine, and tool schema/dispatch) lives in `kivio-work`.

pub mod commands;

use std::path::PathBuf;
use uuid::Uuid;

use crate::host::{AppHandle, Emitter, Manager, Runtime};

pub use kivio_work::scheduled_tasks::{
    clean_selection, normalize_schedule, now_secs, preview, truncate_head_bytes,
    truncate_tail_chars, validate_input, CancelRunAction, PrecheckStep, RunFinishDetails,
    ScheduledTasks, ValidInput, CHANGED_EVENT, MAX_OUTPUT_SNAPSHOT_BYTES,
    MAX_PRECHECK_OUTPUT_CHARS, TASK_NOT_BOUND,
};
pub use kivio_work::scheduled_tasks::{execution, rule, store, types, watch};

use types::{
    PrecheckResult, RunStatus, RunTrigger, ScheduledTask, ScheduledTaskInput, TaskPrecheck,
    TaskRun, TaskRunUsage, TaskSource, TaskTarget, MAX_PRECHECK_TIMEOUT_SECS,
};

pub fn service<R: Runtime>(app: &AppHandle<R>) -> crate::host::State<'_, ScheduledTasks> {
    app.state::<ScheduledTasks>()
}

/// Deletes all scheduled tasks bound to any conversation in `conv_ids` (used when deleting a Bot).
pub fn delete_tasks_for_conversations(
    app: &AppHandle,
    conv_ids: &std::collections::HashSet<String>,
) {
    if conv_ids.is_empty() {
        return;
    }
    let Some(svc) = app.try_state::<ScheduledTasks>() else {
        return;
    };
    let matching_ids: Vec<String> = svc
        .list()
        .into_iter()
        .filter(|task| conv_ids.contains(&task.conversation_id))
        .map(|task| task.id)
        .collect();
    for id in matching_ids {
        if svc.delete(&id).is_ok() {
            emit_changed(app, &id, None);
        }
    }
}

/// Editor/command entry: resolves the target to one concrete conversation
/// (creating it for `NewConversation`), then saves the task bound to it.
pub async fn save_task(
    app: &AppHandle,
    mut input: ScheduledTaskInput,
    source: TaskSource,
) -> Result<ScheduledTask, String> {
    let now = now_secs();
    let valid = validate_input(&input, now)?;
    let conversation_id = match &input.target {
        TaskTarget::NewConversation {
            agent_runtime,
            provider_id,
            model,
            project_id,
            thinking_level,
        } => {
            let (provider_id, model) = (
                clean_selection(provider_id.as_deref()),
                clean_selection(model.as_deref()),
            );
            if provider_id.is_some() != model.is_some() {
                return Err("模型需要同时指定服务商和模型".into());
            }
            let thinking_level = clean_selection(thinking_level.as_deref());
            if thinking_level
                .as_deref()
                .is_some_and(|level| !matches!(level, "off" | "low" | "medium" | "high"))
            {
                return Err("思考等级无效".into());
            }
            use crate::chat::commands::catalog::{
                create_chat_conversation_configured, ConversationLaunch,
            };
            use crate::chat::types::{AgentRuntimeConfig, AgentRuntimeKind};
            let runtime = agent_runtime
                .clone()
                .or_else(|| provider_id.as_ref().map(|_| AgentRuntimeConfig::default()));
            if let Some(runtime) = runtime
                .as_ref()
                .filter(|r| r.kind == AgentRuntimeKind::External)
            {
                if provider_id.is_some() || thinking_level.is_some() {
                    return Err("外部 CLI 的模型和思考等级应在代理配置中指定".into());
                }
                let id = runtime.external_agent_id.as_deref().unwrap_or_default();
                let def = crate::external_agents::registry::get_agent_def(id)
                    .ok_or_else(|| format!("未知外部 CLI：{id}"))?;
                if !crate::external_agents::spawn::external_agent_available(def, false).await {
                    return Err(format!("{} 已停用、未安装或不可用", def.name));
                }
            }
            create_chat_conversation_configured(
                app,
                app.state::<crate::state::AppState>().inner(),
                provider_id,
                model,
                None,
                clean_selection(project_id.as_deref()),
                None,
                None,
                false,
                Some(ConversationLaunch {
                    id: format!("conv_{}", Uuid::new_v4()),
                    title: valid.name.clone(),
                    runtime,
                    thinking_level,
                    cwd: None,
                    worktree: None,
                    bot_id: None,
                }),
            )
            .await?
            .id
        }
        TaskTarget::Conversation { conversation_id } => {
            let conversation_id = conversation_id.trim().to_string();
            if crate::chat::storage::load_conversation(app, &conversation_id).is_err() {
                return Err("选择的对话不存在".into());
            }
            conversation_id
        }
    };
    input.target = TaskTarget::Conversation { conversation_id };
    service(app).save(input, source, now)
}

/// Rekey task targets without changing their schedule or pause state.
pub(crate) fn rebind_conversation_targets<R: Runtime>(
    app: &AppHandle<R>,
    from: &str,
    to: &str,
) -> Result<(), String> {
    let svc = service(app);
    let rebound = svc.rebind_targets(from, to, now_secs())?;
    if !rebound.is_empty() {
        for id in rebound {
            emit_changed(app, &id, None);
        }
        svc.notify_wake();
    }
    Ok(())
}

pub(crate) fn emit_changed<R: Runtime>(app: &AppHandle<R>, task_id: &str, run: Option<&TaskRun>) {
    let _ = app.emit(
        CHANGED_EVENT,
        serde_json::json!({ "taskId": task_id, "run": run }),
    );
}

pub fn spawn_scheduler(app: AppHandle) {
    crate::host::async_runtime::spawn(execution::scheduler(app));
}

/// Records the run and executes it in the background. Returns the initial record.
pub fn start_run(
    app: &AppHandle,
    task: ScheduledTask,
    trigger: RunTrigger,
    scheduled_at: Option<i64>,
) -> Result<TaskRun, String> {
    start_run_with_prompt(app, task, trigger, scheduled_at, None)
}

/// Records a folded webhook pre-wake filter skip without waking any model.
pub fn record_webhook_filter_skip(app: &AppHandle, task: &ScheduledTask, reason: String) {
    if let Some(saved) =
        service(app).record_filter_skip(task, RunTrigger::Webhook, reason, now_secs())
    {
        emit_changed(app, &task.id, Some(&saved));
    }
}

/// Like [`start_run`], allowing a webhook trigger to supply a framed per-delivery prompt
/// without mutating the task's stored template.
pub fn start_run_with_prompt(
    app: &AppHandle,
    task: ScheduledTask,
    trigger: RunTrigger,
    scheduled_at: Option<i64>,
    prompt_override: Option<String>,
) -> Result<TaskRun, String> {
    execution::start(app, task, trigger, scheduled_at, prompt_override)
}

pub async fn cancel_run(
    app: &AppHandle,
    task_id: &str,
    run_id: &str,
) -> Result<Option<TaskRun>, String> {
    execution::cancel(app, task_id, run_id).await
}

pub(crate) fn resolve_precheck_cwd(app: &AppHandle, conversation_id: &str) -> PathBuf {
    if let Ok(conv) = crate::chat::storage::load_conversation(app, conversation_id) {
        if let Some(worktree) = conv.worktree.as_ref() {
            let path = PathBuf::from(&worktree.path);
            if path.is_dir() {
                return path;
            }
        }
        if let Some(bot_id) = conv.bot_id.as_deref() {
            if let Ok(home) = crate::bots::resolve_bot_home(app, bot_id) {
                if home.is_dir() {
                    return home;
                }
            }
        }
        if let Ok(Some(project)) = crate::chat::storage::resolve_conversation_project(app, &conv) {
            if let Some(root) = project.root_path.as_deref() {
                let path = PathBuf::from(root);
                if path.is_dir() {
                    return path;
                }
            }
        }
        if let Some(folder) = conv.folder.as_deref() {
            let path = PathBuf::from(folder);
            if path.is_dir() {
                return path;
            }
        }
    }
    let configured = app
        .state::<crate::state::AppState>()
        .settings_read()
        .chat_tools
        .native_tools
        .working_directory
        .clone();
    let configured_path = PathBuf::from(configured.trim());
    if !configured.trim().is_empty() && configured_path.is_dir() {
        return configured_path;
    }
    crate::native_tools::user_home_dir()
        .or_else(|_| std::env::current_dir().map_err(|e| e.to_string()))
        .unwrap_or_else(|_| PathBuf::from("."))
}

async fn run_precheck(
    app: &AppHandle,
    precheck: &TaskPrecheck,
    cwd: PathBuf,
    cancelled: &mut tokio::sync::watch::Receiver<bool>,
) -> PrecheckStep {
    if *cancelled.borrow() {
        return PrecheckStep::Cancelled;
    }
    let started = std::time::Instant::now();
    let timeout_ms = u64::from(precheck.timeout_seconds.clamp(1, MAX_PRECHECK_TIMEOUT_SECS)) * 1000;
    let state = app.state::<crate::state::AppState>();
    let outcome = tokio::select! {
        biased;
        _ = cancelled.wait_for(|value| *value) => return PrecheckStep::Cancelled,
        result = crate::native_tools::run_captured_command(
            &precheck.command,
            cwd,
            timeout_ms,
            Some(state.inner()),
        ) => result,
    };
    let duration_ms = started.elapsed().as_millis() as u64;
    match outcome {
        Ok(captured) => {
            let (stdout, stdout_truncated) =
                truncate_tail_chars(&captured.stdout, MAX_PRECHECK_OUTPUT_CHARS);
            let (stderr, stderr_truncated) =
                truncate_tail_chars(&captured.stderr, MAX_PRECHECK_OUTPUT_CHARS);
            let result = PrecheckResult {
                command: precheck.command.clone(),
                exit_code: Some(captured.exit_code),
                timed_out: false,
                duration_ms,
                stdout,
                stderr,
                stdout_truncated,
                stderr_truncated,
                error: None,
            };
            if captured.exit_code == 0 {
                PrecheckStep::Passed(result)
            } else {
                let reason = format!(
                    "前置预检未通过（退出码 {}），本次已跳过",
                    captured.exit_code
                );
                PrecheckStep::Skipped { result, reason }
            }
        }
        Err(err) => {
            let lowered = err.to_ascii_lowercase();
            let timed_out = lowered.contains("timed out") || err.contains("超时");
            let reason = if timed_out {
                format!(
                    "前置预检超时（超过 {} 秒），本次已跳过",
                    precheck.timeout_seconds
                )
            } else {
                format!("前置预检执行失败：{err}")
            };
            let result = PrecheckResult {
                command: precheck.command.clone(),
                exit_code: None,
                timed_out,
                duration_ms,
                stdout: String::new(),
                stderr: String::new(),
                stdout_truncated: false,
                stderr_truncated: false,
                error: Some(err),
            };
            PrecheckStep::Skipped { result, reason }
        }
    }
}

fn build_run_usage(
    app: &AppHandle,
    conversation_id: &str,
    assistant_message_id: Option<&str>,
    turn_started_at: i64,
    fallback: Option<crate::chat::model::ModelUsage>,
) -> Option<TaskRunUsage> {
    if let Some(state) = app.try_state::<crate::state::AppState>() {
        if let Some(summary) = crate::usage::summarize_conversation_turn(
            state.inner(),
            conversation_id,
            assistant_message_id,
            turn_started_at,
        ) {
            return Some(TaskRunUsage {
                input_tokens: summary.input_tokens,
                output_tokens: summary.output_tokens,
                total_tokens: summary.total_tokens,
                cost_usd: summary.cost_usd,
            });
        }
    }
    let usage = fallback?;
    let total_tokens = usage.total_tokens.or_else(|| {
        usage
            .input_tokens
            .zip(usage.output_tokens)
            .map(|(a, b)| a.saturating_add(b))
    });
    if usage.input_tokens.is_none() && usage.output_tokens.is_none() && total_tokens.is_none() {
        return None;
    }
    Some(TaskRunUsage {
        input_tokens: usage.input_tokens,
        output_tokens: usage.output_tokens,
        total_tokens,
        cost_usd: None,
    })
}

fn target_bot_paused(target: Option<(&crate::bots::Bots, &str)>) -> bool {
    target
        .and_then(|(bots, id)| bots.store.get_bot(id).ok())
        .is_some_and(|bot| bot.paused)
}

impl execution::TaskHost for AppHandle {
    fn tasks(&self) -> &ScheduledTasks {
        service(self).inner()
    }

    fn spawn(&self, pending: execution::PendingRun) {
        let app = self.clone();
        crate::host::async_runtime::spawn(async move {
            pending.execute(&app).await;
        });
    }

    fn changed(&self, run: &TaskRun) {
        crate::chat::inbox::task_changed(self, run);
        emit_changed(self, &run.task_id, Some(run));
    }

    fn settled(&self, task: &ScheduledTask, run: &TaskRun) {
        if let Some(text) = run.output_snapshot.as_deref().filter(|text| {
            run.status == RunStatus::Succeeded
                && !crate::bots::connector::should_suppress_outbound_reply(text)
        }) {
            if let Ok(conv) = crate::chat::storage::load_conversation(self, &task.conversation_id) {
                if let Some(bot_id) = conv.bot_id.as_deref() {
                    let preview: String = text.chars().take(1800).collect();
                    crate::im::notify_proactive_for_bot(
                        self,
                        bot_id,
                        &format!("定时任务完成 · {}", task.name),
                        &preview,
                    );
                }
            }
        }
        crate::bots::items::on_schedule_settled(self, task, run);
    }

    fn working_directory(&self, conversation: &str) -> PathBuf {
        resolve_precheck_cwd(self, conversation)
    }

    fn pause_check(&self, conversation: &str) -> impl Fn() -> bool + Send + Sync + '_ {
        let bot_id = crate::chat::storage::load_conversation(self, conversation)
            .ok()
            .and_then(|conv| conv.bot_id);
        let bots = crate::bots::try_service(self);
        move || target_bot_paused(bots.as_deref().zip(bot_id.as_deref()))
    }

    async fn precheck(
        &self,
        check: &TaskPrecheck,
        cwd: PathBuf,
        cancelled: &mut tokio::sync::watch::Receiver<bool>,
    ) -> PrecheckStep {
        run_precheck(self, check, cwd, cancelled).await
    }

    async fn interrupt(&self, conversation: &str, reservation: &str) -> Result<(), String> {
        crate::chat::commands::interaction::cancel_reserved_stream(self, conversation, reservation)
            .await
    }

    async fn deliver(&self, turn: execution::Turn<'_>) -> execution::Delivery {
        use crate::chat::commands::send::{
            send_user_message_when_idle, QueuedSendOutcome, ReplyOptions,
        };
        use execution::Delivery;
        let task = turn.task;
        let turn_started_at = now_secs();
        let outcome = send_user_message_when_idle(
            self,
            &task.conversation_id,
            turn.prompt,
            ReplyOptions {
                provider_id: task.provider_id_override.as_deref(),
                model: task.model_override.as_deref(),
                thinking_level: task.thinking_level_override.as_deref(),
                silent_on_no_change: task.silent_on_no_change,
                ..Default::default()
            },
            turn.cancelled,
            turn.ready,
            turn.saved,
            turn.finished,
        )
        .await;
        match outcome {
            Ok(QueuedSendOutcome::Sent {
                user_message_id,
                assistant_message_id,
                reply_text,
                no_change,
                usage,
            }) => {
                let usage = build_run_usage(
                    self,
                    &task.conversation_id,
                    assistant_message_id.as_deref(),
                    turn_started_at,
                    usage,
                );
                Delivery::Sent {
                    user_message_id,
                    assistant_message_id,
                    reply_text,
                    no_change,
                    usage,
                }
            }
            Ok(QueuedSendOutcome::Interrupted) => Delivery::Interrupted,
            Ok(QueuedSendOutcome::Cancelled) => Delivery::Cancelled,
            Err(message) => Delivery::Failed {
                binding_missing: crate::chat::storage::conversation_file_path(
                    self,
                    &task.conversation_id,
                )
                .is_ok_and(|p| matches!(p.try_exists(), Ok(false))),
                message,
            },
        }
    }
}

pub mod tools {
    use std::path::PathBuf;

    use serde_json::{json, Value};

    use crate::host::{AppHandle, Manager, Runtime};
    use crate::mcp::native_registry::NativeToolFuture;
    use crate::mcp::registry::NativeToolContext;
    use crate::mcp::types::{ChatToolDefinition, McpToolCallResult};
    use crate::state::AppState;

    pub use kivio_work::scheduled_tasks::tools::{
        ScheduleAccess, ToolBoundary, CLI_INSTRUCTIONS, TOOL_DESCRIPTION, TOOL_ID, TOOL_NAME,
    };

    use super::{emit_changed, resolve_precheck_cwd, service, start_run, types::RunTrigger};

    pub fn tool_definition() -> ChatToolDefinition {
        ChatToolDefinition {
            id: TOOL_ID.into(),
            name: TOOL_NAME.into(),
            description: TOOL_DESCRIPTION.into(),
            source: "native".into(),
            server_id: None,
            server_name: Some("Kivio".into()),
            input_schema: kivio_work::scheduled_tasks::tools::tool_input_schema(),
            sensitive: false,
            annotations: None,
            output_schema: None,
        }
    }

    pub fn append_tools(
        app: &AppHandle,
        conversation_id: &str,
        tools: &mut Vec<ChatToolDefinition>,
    ) {
        if service(app).is_scheduled_conversation_busy(conversation_id) {
            return;
        }
        tools.push(tool_definition());
    }

    fn boundary_for_conversation(
        app: &AppHandle,
        conversation_id: &str,
        enforce_unrestricted_precheck: bool,
    ) -> ToolBoundary {
        let configured = app
            .state::<AppState>()
            .settings_read()
            .chat_tools
            .native_tools
            .working_directory
            .clone();
        fn push_root(roots: &mut Vec<PathBuf>, path: PathBuf) {
            if !path.as_os_str().is_empty() && !roots.contains(&path) {
                roots.push(path);
            }
        }
        let mut allowed_watch_roots = Vec::new();
        let mut allow_precheck = !enforce_unrestricted_precheck;
        if let Ok(conv) = crate::chat::storage::load_conversation(app, conversation_id) {
            if enforce_unrestricted_precheck {
                let queue = app.try_state::<crate::chat::orchestration_queue::OrchestrationQueue>();
                let builtin_unrestricted = crate::chat::orchestration::builtin_approval_policy_for(
                    app,
                    queue.as_deref(),
                    &conv,
                )
                .is_ok_and(|policy| policy == "auto");
                let bot = crate::chat::tool_runtime::BotToolScope::for_conversation(app, &conv);
                allow_precheck = if conv.agent_runtime.is_external() {
                    conv.agent_runtime
                        .external_agent_id
                        .as_deref()
                        .and_then(crate::external_agents::registry::get_agent_def)
                        .is_some_and(|def| {
                            def.delegation
                                .authority(conv.agent_runtime.external_sandbox.as_deref())
                                == crate::external_agents::delegation::Authority::Unrestricted
                        })
                        && bot.is_ok_and(|bot| bot.is_none() || builtin_unrestricted)
                } else {
                    builtin_unrestricted
                };
            }
            if let Some(worktree) = conv.worktree.as_ref() {
                push_root(&mut allowed_watch_roots, PathBuf::from(&worktree.path));
            }
            if let Some(bot_id) = conv.bot_id.as_deref() {
                if let Ok(home) = crate::bots::resolve_bot_home(app, bot_id) {
                    push_root(&mut allowed_watch_roots, home);
                }
            }
            if let Ok(Some(project)) =
                crate::chat::storage::resolve_conversation_project(app, &conv)
            {
                if let Some(root) = project.root_path.as_deref() {
                    push_root(&mut allowed_watch_roots, PathBuf::from(root));
                }
            }
            if let Some(folder) = conv.folder.as_deref() {
                push_root(&mut allowed_watch_roots, PathBuf::from(folder));
            }
            if let Some(cwd) = conv.external_cwd.as_deref() {
                push_root(&mut allowed_watch_roots, PathBuf::from(cwd));
            }
            for extra in &conv.additional_directories {
                push_root(&mut allowed_watch_roots, PathBuf::from(&extra.path));
            }
        }
        if allowed_watch_roots.is_empty() {
            if let Ok(ordinary) =
                crate::native_tools::ordinary_workspace_directory(&configured, conversation_id)
            {
                push_root(&mut allowed_watch_roots, ordinary);
            } else if let Ok(default_dir) =
                crate::native_tools::default_working_directory(&configured)
            {
                push_root(&mut allowed_watch_roots, default_dir);
            }
        }
        let base_cwd = allowed_watch_roots
            .first()
            .cloned()
            .unwrap_or_else(|| resolve_precheck_cwd(app, conversation_id));
        ToolBoundary {
            base_cwd,
            allowed_watch_roots,
            allow_precheck,
        }
    }

    fn is_orchestrated_child<R: Runtime>(app: &AppHandle<R>, conversation_id: &str) -> bool {
        app.try_state::<crate::chat::orchestration_queue::OrchestrationQueue>()
            .is_some_and(|queue| queue.owner(conversation_id).is_some())
    }

    fn result(value: Value, is_error: bool) -> McpToolCallResult {
        McpToolCallResult {
            content: serde_json::to_string_pretty(&value).unwrap_or_default(),
            is_error,
            raw: value,
            ..Default::default()
        }
    }

    pub fn handle_conversation_tool_call<'a>(
        app: &'a AppHandle,
        ctx: &'a NativeToolContext,
        _tool_name: &'a str,
        arguments: Value,
    ) -> NativeToolFuture<'a> {
        Box::pin(async move {
            let access = if ctx.depth > 0 {
                ScheduleAccess::ReadOnly
            } else {
                ScheduleAccess::NativeWrite
            };
            let boundary = boundary_for_conversation(app, &ctx.conversation_id, false);
            let svc = service(app);
            let dispatched = kivio_work::scheduled_tasks::tools::dispatch(
                svc.inner(),
                is_orchestrated_child(app, &ctx.conversation_id),
                &ctx.conversation_id,
                access,
                &boundary,
                arguments,
                |task_id, run| emit_changed(app, task_id, run),
                |task| start_run(app, task, RunTrigger::Manual, None),
            );
            Ok(match dispatched {
                Ok(value) => result(value, false),
                Err(message) => result(json!({ "error": message }), true),
            })
        })
    }

    pub(crate) fn mcp_enabled<R: Runtime>(app: &AppHandle<R>) -> bool {
        app.state::<AppState>()
            .settings_read()
            .chat_tools
            .native_tools
            .scheduled_tasks
    }

    pub(crate) fn call_mcp(
        app: &AppHandle,
        conversation_id: &str,
        read_only: bool,
        arguments: Value,
    ) -> Result<Value, String> {
        let boundary = boundary_for_conversation(app, conversation_id, true);
        let svc = service(app);
        kivio_work::scheduled_tasks::tools::dispatch_mcp(
            svc.inner(),
            mcp_enabled(app),
            is_orchestrated_child(app, conversation_id),
            conversation_id,
            read_only,
            &boundary,
            arguments,
            |task_id, run| emit_changed(app, task_id, run),
            |task| start_run(app, task, RunTrigger::Manual, None),
        )
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use types::{ScheduleRule, TaskSkipKind};

    pub(crate) fn start_running_job(svc: &ScheduledTasks) -> (ScheduledTask, TaskRun) {
        kivio_work::scheduled_tasks::start_running_job_for_test(svc)
    }

    #[cfg(windows)]
    #[test]
    fn scheduled_no_change_retracts_the_bound_turn_and_charges_the_override_model() {
        use crate::bots::{commands::bots_get_usage, types::BotCreateInput, Bots};
        use crate::chat::agent::loop_::tests::{test_provider, MockModelServer, MockResponse};
        use crate::chat::repository::repository;
        use crate::external_agents::run::regression_tests::{
            conversation, isolated_peer_test, run_peer, with_acp_peer,
        };
        use serde_json::{json, Value};
        use std::time::Duration;

        if isolated_peer_test() {
            return;
        }
        with_acp_peer("complete", |app, directory| {
            let provider_server = MockModelServer::start(vec![MockResponse::Sse(vec![
                json!({"choices":[{"delta":{"content":"`NO_CHANGE`"},"finish_reason":"stop"}]})
                    .to_string(),
                json!({"choices":[],"usage":{"prompt_tokens":17,"completion_tokens":4,"total_tokens":21}})
                    .to_string(),
                "[DONE]".into(),
            ])]);
            let mut override_provider = test_provider(&provider_server.base_url);
            override_provider.id = "routine".into();
            let mut default_provider = test_provider("http://127.0.0.1:1/v1");
            default_provider.id = "interactive".into();
            app.state::<crate::state::AppState>()
                .update_settings_for_test(|settings| {
                    settings.providers = vec![default_provider, override_provider];
                    settings.chat_completion_notifications = false;
                });
            app.manage(Bots::load(directory.join("bots")).unwrap());
            app.manage(ScheduledTasks::load(directory.join("schedules")).unwrap());
            let bot = crate::bots::service(app)
                .store
                .create_bot(BotCreateInput {
                    name: "Stock Watcher".into(),
                    ..Default::default()
                })
                .unwrap()
                .0;

            run_peer(async {
                let mut chat = conversation("conv_routine");
                chat.bot_id = Some(bot.id.clone());
                chat.agent_runtime = Default::default();
                chat.provider_id = "interactive".into();
                chat.model = "gpt-5".into();
                chat.thinking_level = Some("high".into());
                chat.updated_at = 17;
                let chat = repository(app).create(app, chat).await.unwrap();
                crate::bots::service(app)
                    .store
                    .set_home_conversation_id(&bot.id, &chat.id)
                    .unwrap();

                let draft = ScheduledTaskInput {
                    id: None,
                    name: "日报".into(),
                    prompt: "总结今天的进展".into(),
                    schedule: ScheduleRule::Webhook { filters: vec![] },
                    target: TaskTarget::Conversation {
                        conversation_id: chat.id.clone(),
                    },
                    enabled: Some(true),
                    missed_run_grace_minutes: None,
                    precheck: None,
                    provider_id_override: Some("routine".into()),
                    model_override: Some("gpt-5-mini".into()),
                    thinking_level_override: Some("low".into()),
                    silent_on_no_change: Some(true),
                };
                let task = service(app)
                    .save(draft, TaskSource::User, now_secs())
                    .unwrap();
                let active = start_run(app, task.clone(), RunTrigger::Manual, None).unwrap();
                let run = loop {
                    let run = service(app)
                        .runs(&task.id)
                        .unwrap()
                        .into_iter()
                        .find(|run| run.id == active.id)
                        .unwrap();
                    if run.status.is_terminal() {
                        break run;
                    }
                    tokio::time::sleep(Duration::from_millis(15)).await;
                };
                assert_eq!(run.status, RunStatus::Skipped, "{run:?}");
                assert_eq!(run.skip_kind, Some(TaskSkipKind::NoChange));
                assert_eq!(run.output_snapshot.as_deref(), Some("NO_CHANGE"));
                assert_eq!(run.usage.unwrap().total_tokens, Some(21));

                let saved = repository(app).get(app, &chat.id).await.unwrap();
                assert!(saved.messages.is_empty());
                assert_eq!(saved.updated_at, chat.updated_at);
                assert!(
                    crate::bots::service(app)
                        .store
                        .get_bot(&bot.id)
                        .unwrap()
                        .first_run
                );
                assert_eq!(saved.provider_id, "interactive");
                assert_eq!(saved.model, "gpt-5");
                assert_eq!(saved.thinking_level.as_deref(), Some("high"));
                let requests = provider_server.captured_bodies();
                assert_eq!(requests.len(), 1);
                let request: Value = serde_json::from_str(&requests[0]).unwrap();
                assert_eq!(request["model"], "gpt-5-mini");
                assert_eq!(request["reasoning_effort"], "low");
                assert!(request["messages"].to_string().contains("静默巡检模式"));

                let report = bots_get_usage(app.clone(), bot.id.clone(), Some(7))
                    .await
                    .unwrap();
                assert_eq!(report.routine_runs_silent, 1);
                assert_eq!(report.scheduled.total_tokens, 21);
                assert_eq!(report.interactive.total_tokens, 0);
            });
        });
    }

    #[test]
    fn daemon_client_startup_preserves_running_jobs_and_lost_owner_cannot_write() {
        use crate::kivio_link::ownership::ServerOwnershipGuard;
        let root = tempfile::tempdir().unwrap();
        let guard = ServerOwnershipGuard::acquire(root.path()).unwrap();
        let owner = crate::host::AppHandle::new(root.path().to_owned());
        crate::install_host_work(&owner, root.path(), Some(&guard)).unwrap();
        let svc = owner.state::<ScheduledTasks>();
        let (task, run) = start_running_job(&svc);
        for _ in 0..2 {
            let client = crate::host::AppHandle::new(root.path().to_owned());
            crate::install_host_work(&client, root.path(), None).unwrap();
            assert!(client.try_state::<ScheduledTasks>().is_none());
            assert_eq!(svc.runs(&task.id).unwrap()[0].status, RunStatus::Running);
        }
        drop(guard);
        let replacement = ServerOwnershipGuard::acquire(root.path()).unwrap();
        assert!(svc
            .queue_run(&task, RunTrigger::Manual, None, 1_020)
            .is_err());
        assert!(!svc.begin_send(&task, &run.id, "test-reservation", || false));
        assert!(svc.prepare_cancel_run(&task.id, &run.id, 1_021).is_err());
        assert!(svc
            .finish_run(
                &task,
                &run.id,
                RunStatus::Succeeded,
                None,
                false,
                1_022,
                RunFinishDetails::default(),
            )
            .is_none());
        let recovered = ScheduledTasks::load_owned(
            root.path().join("scheduled_tasks"),
            replacement.write_permit(),
        )
        .unwrap();
        let history = recovered.runs(&task.id).unwrap();
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].status, RunStatus::Interrupted);
    }
}
