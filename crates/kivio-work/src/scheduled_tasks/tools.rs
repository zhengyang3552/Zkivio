//! Host-independent chat tool schema, validation, and dispatch for scheduled tasks.
//!
//! The `src-tauri` shell adapts `TOOL_NAME` / `TOOL_DESCRIPTION` / `tool_input_schema()` into
//! `ChatToolDefinition` and binds `AppHandle` conversation boundaries into `dispatch(...)`.

use std::path::{Component, Path, PathBuf};

use chrono::{Local, NaiveDateTime, TimeZone};
use serde::Deserialize;
use serde_json::{json, Value};

use super::types::{
    ScheduleRule, ScheduledTask, ScheduledTaskInput, TaskPrecheck, TaskRun, TaskSource, TaskTarget,
    WebhookFilter, WebhookFilterOp, DEFAULT_FILE_WATCH_DEBOUNCE_SECS,
};
use super::{now_secs, ScheduledTasks, TASK_NOT_BOUND};

pub const TOOL_NAME: &str = "schedule";
pub const TOOL_ID: &str = "native__schedule";
pub const TOOL_DESCRIPTION: &str = "Schedule future/recurring tasks or event-driven direct wakeups (定时与事件唤醒任务) in this conversation. Prefer event-driven `fileWatch` (OS file/folder change wakeup), `webhook` with `filters`, or timers gated by `precheck` (exit 0 wakes AI, non-zero skips at zero token cost) instead of empty polling loops. create saves a self-contained prompt and schedule or delay_minutes. list shows this conversation's tasks. update/delete/run_now need id.";
pub const CLI_INSTRUCTIONS: &str = "For a user's request to schedule future/recurring work or event-driven wakeups in this chat, use Kivio-server's tool_search with query `schedule`, then tool_call with name `schedule` and arguments containing action `create`, the trigger (`schedule`) and a self-contained prompt. Prefer event-driven triggers over blind polling: use `kind: \"fileWatch\"` for local file/folder changes, `kind: \"webhook\"` (with optional `filters`) for external callbacks, or attach a `precheck` shell gate on recurring timers so unchanged runs skip at zero token cost. For a daily request without a time, omit time to use 09:00 local. When asked only to schedule, leave the work for the triggered turn. Confirm creation and the next local run time (or event trigger summary) from the tool result. Read-only, delegated and scheduled turns may only list tasks.";

pub fn schedule_schema() -> Value {
    json!({
        "type": "object",
        "description": "When to wake this conversation. Prefer event-driven `fileWatch` or filtered `webhook` (or attach `precheck` to timers) instead of blind recurring polling. Calendar times use the user's local time.",
        "properties": {
            "kind": {
                "type": "string",
                "enum": ["once", "interval", "daily", "weekly", "monthly", "yearly", "cron", "webhook", "fileWatch"],
                "description": "`fileWatch` wakes directly on OS file/folder changes with zero polling. `webhook` wakes on HTTP POST (use `kivio_schedule_webhook` to issue its URL; add `filters` to ignore noise at zero token cost)."
            },
            "at": { "type": "string", "description": "once: local date-time `YYYY-MM-DD HH:MM`." },
            "minutes": { "type": "integer", "minimum": 1, "description": "interval: every N minutes." },
            "time": { "type": "string", "description": "daily/weekly/monthly/yearly: local time `HH:MM`. Daily defaults to 09:00 when omitted." },
            "weekdays": { "type": "array", "items": { "type": "integer", "minimum": 0, "maximum": 6 }, "description": "weekly: 0=Sunday … 6=Saturday." },
            "days": { "type": "array", "items": { "type": "integer", "minimum": 1, "maximum": 31 }, "description": "monthly: days of month; months without that day are skipped." },
            "month": { "type": "integer", "minimum": 1, "maximum": 12, "description": "yearly: month." },
            "day": { "type": "integer", "minimum": 1, "maximum": 31, "description": "yearly: day of month." },
            "expr": { "type": "string", "description": "cron: five fields `minute hour day-of-month month day-of-week`." },
            "path": { "type": "string", "description": "fileWatch: file or directory path to watch (relative paths resolve against the conversation/Bot directory)." },
            "patterns": { "type": "array", "items": { "type": "string" }, "description": "fileWatch: optional filename/glob filters (e.g. `[\"*.pdf\", \"*.csv\"]`). Empty matches all non-ignored files." },
            "debounce_seconds": { "type": "integer", "minimum": 1, "maximum": 300, "description": "fileWatch: quiet window in seconds before waking so burst writes coalesce (default 3)." },
            "recursive": { "type": "boolean", "description": "fileWatch: watch subdirectories recursively (default true)." },
            "filters": {
                "type": "array",
                "description": "webhook: pre-wake filters (all must match before waking the model or consuming rate limit).",
                "items": {
                    "type": "object",
                    "properties": {
                        "source": { "type": "string", "description": "`body`, `body.<json.path>`, `headers.<name>`, or `query.<name>`." },
                        "op": { "type": "string", "enum": ["equals", "notEquals", "contains", "startsWith", "exists"] },
                        "value": { "type": "string" }
                    },
                    "required": ["source", "op"]
                }
            }
        },
        "required": ["kind"]
    })
}

pub fn tool_input_schema() -> Value {
    json!({
        "type":"object", "properties": {
            "action": {"type":"string", "enum":["create","list","update","delete","run_now"]},
            "name": {"type":"string"}, "prompt": {"type":"string"},
            "schedule": schedule_schema(),
            "delay_minutes": {"type":"integer", "minimum":1},
            "missed_run_grace_minutes": {"type":"integer", "minimum":0, "maximum":2880},
            "precheck": {
                "type": "object",
                "description": "Optional shell gate run before scheduled fires; exit 0 proceeds, non-zero skips.",
                "properties": {
                    "command": {"type": "string"},
                    "timeout_seconds": {"type": "integer", "minimum": 1, "maximum": 600}
                },
                "required": ["command"]
            },
            "id": {"type":"string"}, "enabled": {"type":"boolean"},
            "thinking_level_override": {"type":"string", "enum":["off","low","medium","high"], "description":"Thinking level for this task only."},
            "silent_on_no_change": {"type":"boolean", "description":"Ask for NO_CHANGE and retract the turn without notifying if no change is found."}
        }, "required":["action"]
    })
}

#[derive(Deserialize)]
struct WebhookFilterArgs {
    source: String,
    op: String,
    #[serde(default)]
    value: String,
}

fn parse_webhook_filter_op(raw: &str) -> Result<WebhookFilterOp, String> {
    match raw.trim() {
        "equals" | "eq" => Ok(WebhookFilterOp::Equals),
        "notEquals" | "not_equals" | "neq" => Ok(WebhookFilterOp::NotEquals),
        "contains" => Ok(WebhookFilterOp::Contains),
        "startsWith" | "starts_with" => Ok(WebhookFilterOp::StartsWith),
        "exists" => Ok(WebhookFilterOp::Exists),
        other => Err(format!("未知的过滤操作符：{other}")),
    }
}

#[derive(Deserialize, Default)]
struct ScheduleArgs {
    kind: String,
    at: Option<String>,
    minutes: Option<u32>,
    time: Option<String>,
    weekdays: Option<Vec<u8>>,
    expr: Option<String>,
    #[serde(default)]
    days: Option<Vec<u8>>,
    #[serde(default)]
    month: Option<u8>,
    #[serde(default)]
    day: Option<u8>,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    patterns: Option<Vec<String>>,
    #[serde(default, alias = "debounceSeconds")]
    debounce_seconds: Option<u32>,
    #[serde(default)]
    recursive: Option<bool>,
    #[serde(default)]
    filters: Option<Vec<WebhookFilterArgs>>,
}

#[derive(Deserialize)]
struct PrecheckArgs {
    command: String,
    #[serde(default, alias = "timeoutSeconds")]
    timeout_seconds: Option<u32>,
}

impl From<PrecheckArgs> for TaskPrecheck {
    fn from(args: PrecheckArgs) -> Self {
        Self {
            command: args.command,
            timeout_seconds: args
                .timeout_seconds
                .unwrap_or(super::types::DEFAULT_PRECHECK_TIMEOUT_SECS),
        }
    }
}

#[derive(Deserialize)]
struct CreateArgs {
    #[serde(default)]
    name: String,
    prompt: String,
    schedule: Option<ScheduleArgs>,
    delay_minutes: Option<u32>,
    #[serde(default, alias = "missedRunGraceMinutes")]
    missed_run_grace_minutes: Option<u32>,
    #[serde(default)]
    precheck: Option<PrecheckArgs>,
    thinking_level_override: Option<String>,
    silent_on_no_change: Option<bool>,
}

#[derive(Deserialize)]
struct UpdateArgs {
    id: String,
    name: Option<String>,
    prompt: Option<String>,
    schedule: Option<ScheduleArgs>,
    delay_minutes: Option<u32>,
    enabled: Option<bool>,
    #[serde(default, alias = "missedRunGraceMinutes")]
    missed_run_grace_minutes: Option<u32>,
    #[serde(default)]
    precheck: Option<PrecheckArgs>,
    thinking_level_override: Option<String>,
    silent_on_no_change: Option<bool>,
}

#[derive(Deserialize)]
struct IdArgs {
    id: String,
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
enum ScheduleAction {
    Create(CreateArgs),
    List,
    Update(UpdateArgs),
    Delete(IdArgs),
    RunNow(IdArgs),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ScheduleAccess {
    ReadOnly,
    NativeWrite,
    McpWrite,
}

#[derive(Clone)]
pub struct ToolBoundary {
    pub base_cwd: PathBuf,
    pub allowed_watch_roots: Vec<PathBuf>,
    pub allow_precheck: bool,
}

fn lexical_normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(prefix) => out.push(prefix.as_os_str()),
            Component::RootDir => out.push(component.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if !matches!(
                    out.components().next_back(),
                    None | Some(Component::RootDir | Component::Prefix(_) | Component::ParentDir)
                ) {
                    out.pop();
                }
            }
            Component::Normal(part) => out.push(part),
        }
    }
    out
}

fn normalize_path_for_boundary(path: &Path) -> PathBuf {
    let lexical = lexical_normalize(path);
    let mut ancestor = lexical.as_path();
    let mut tail = Vec::new();
    loop {
        if let Ok(canon) = std::fs::canonicalize(ancestor) {
            let mut resolved = canon;
            for segment in tail.into_iter().rev() {
                resolved.push(segment);
            }
            return resolved;
        }
        let Some(name) = ancestor.file_name() else {
            return lexical;
        };
        tail.push(name.to_os_string());
        let Some(parent) = ancestor.parent() else {
            return lexical;
        };
        ancestor = parent;
    }
}

fn path_within_root(target: &Path, root: &Path) -> bool {
    let target_components: Vec<_> = target.components().collect();
    let root_components: Vec<_> = root.components().collect();
    if root_components.is_empty() || target_components.len() < root_components.len() {
        return false;
    }
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    {
        root_components
            .iter()
            .zip(target_components.iter())
            .all(|(r, t)| {
                r.as_os_str()
                    .to_string_lossy()
                    .eq_ignore_ascii_case(&t.as_os_str().to_string_lossy())
            })
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        target_components.starts_with(&root_components)
    }
}

fn validate_tool_file_watch_path(boundary: &ToolBoundary, raw_path: &str) -> Result<(), String> {
    let trimmed = raw_path.trim();
    if trimmed.is_empty() {
        return Err("fileWatch 需要 path".into());
    }
    let resolved = super::watch::resolve_watch_path(&boundary.base_cwd, trimmed);
    let normalized_target = normalize_path_for_boundary(&resolved);
    let within_allowed = boundary.allowed_watch_roots.iter().any(|root| {
        let normalized_root = normalize_path_for_boundary(root);
        path_within_root(&normalized_target, &normalized_root)
    });
    if !within_allowed {
        return Err(
            "文件监听路径超出当前对话允许的工作区目录；如需监听工作区外或系统级路径，请在定时任务界面中手动配置。"
                .into(),
        );
    }
    Ok(())
}

fn validate_tool_precheck(
    boundary: &ToolBoundary,
    precheck: Option<&PrecheckArgs>,
) -> Result<(), String> {
    let has_command = precheck.is_some_and(|spec| !spec.command.trim().is_empty());
    if has_command && !boundary.allow_precheck {
        return Err(
            "当前会话处于受限审批模式，禁止通过 AI 工具自动配置 Shell 预检命令（precheck）；请在定时任务界面中手动配置，或切换到完全自动授权模式。"
                .into(),
        );
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn dispatch_mcp(
    svc: &ScheduledTasks,
    mcp_enabled: bool,
    is_orchestrated_child: bool,
    conversation_id: &str,
    read_only: bool,
    boundary: &ToolBoundary,
    arguments: Value,
    on_changed: impl Fn(&str, Option<&TaskRun>),
    start: impl FnOnce(ScheduledTask) -> Result<TaskRun, String>,
) -> Result<Value, String> {
    if !mcp_enabled {
        return Err("定时任务工具已关闭".into());
    }
    let access = if read_only {
        ScheduleAccess::ReadOnly
    } else {
        ScheduleAccess::McpWrite
    };
    dispatch(
        svc,
        is_orchestrated_child,
        conversation_id,
        access,
        boundary,
        arguments,
        on_changed,
        start,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn dispatch(
    svc: &ScheduledTasks,
    is_orchestrated_child: bool,
    conversation_id: &str,
    access: ScheduleAccess,
    boundary: &ToolBoundary,
    arguments: Value,
    on_changed: impl Fn(&str, Option<&TaskRun>),
    start: impl FnOnce(ScheduledTask) -> Result<TaskRun, String>,
) -> Result<Value, String> {
    let action: ScheduleAction =
        serde_json::from_value(arguments).map_err(|err| format!("参数无效：{err}"))?;
    let host = crate::host::host();
    match action {
        ScheduleAction::List => {
            let tasks: Vec<Value> = svc
                .list()
                .iter()
                .filter(|task| task.conversation_id == conversation_id)
                .map(describe)
                .collect();
            Ok(json!({ "tasks": tasks }))
        }
        _ if svc.is_scheduled_conversation_busy(conversation_id) => {
            Err("定时任务触发的这一轮对话里不能再创建或修改定时任务".into())
        }
        _ if access == ScheduleAccess::ReadOnly => {
            Err("只读轮次只能使用 schedule action=list，不能创建或修改定时任务".into())
        }
        _ if is_orchestrated_child => Err("编排子对话只能查看定时任务".into()),
        ScheduleAction::Create(args) => {
            host.validate_automation_prompt(&args.prompt)?;
            validate_tool_precheck(boundary, args.precheck.as_ref())?;
            let now = now_secs();
            let schedule = schedule_from(args.schedule, args.delay_minutes, now)?
                .ok_or("需要提供 schedule 或 delay_minutes")?;
            if let ScheduleRule::FileWatch { ref path, .. } = schedule {
                validate_tool_file_watch_path(boundary, path)?;
            }
            let task = svc.save(
                ScheduledTaskInput {
                    id: None,
                    name: args.name,
                    prompt: args.prompt,
                    schedule,
                    target: TaskTarget::Conversation {
                        conversation_id: conversation_id.to_string(),
                    },
                    enabled: Some(true),
                    missed_run_grace_minutes: args.missed_run_grace_minutes,
                    precheck: args.precheck.map(Into::into),
                    provider_id_override: None,
                    model_override: None,
                    thinking_level_override: args.thinking_level_override,
                    silent_on_no_change: args.silent_on_no_change,
                },
                TaskSource::Chat,
                now,
            )?;
            on_changed(&task.id, None);
            Ok(json!({ "created": describe(&task) }))
        }
        ScheduleAction::Update(args) => {
            let task = svc
                .get(&args.id)
                .ok()
                .filter(|task| task.conversation_id == conversation_id)
                .ok_or(TASK_NOT_BOUND)?;
            validate_tool_precheck(boundary, args.precheck.as_ref())?;
            let now = now_secs();
            let schedule = schedule_from(args.schedule, args.delay_minutes, now)?;
            if let Some(ScheduleRule::FileWatch { ref path, .. }) = schedule {
                validate_tool_file_watch_path(boundary, path)?;
            }
            let enabled = args.enabled.unwrap_or(task.enabled);
            let prompt = args.prompt.as_deref().unwrap_or(&task.prompt);
            if enabled || args.prompt.is_some() {
                host.validate_automation_prompt(prompt)?;
            }
            let saved = svc.save_checked(
                ScheduledTaskInput {
                    id: Some(task.id.clone()),
                    name: args.name.unwrap_or(task.name.clone()),
                    prompt: prompt.to_owned(),
                    schedule: schedule.unwrap_or(task.schedule.clone()),
                    target: TaskTarget::Conversation {
                        conversation_id: task.conversation_id.clone(),
                    },
                    enabled: Some(enabled),
                    missed_run_grace_minutes: args.missed_run_grace_minutes,
                    precheck: args
                        .precheck
                        .map(Into::into)
                        .or_else(|| task.precheck.clone()),
                    provider_id_override: task.provider_id_override.clone(),
                    model_override: task.model_override.clone(),
                    thinking_level_override: args
                        .thinking_level_override
                        .or_else(|| task.thinking_level_override.clone()),
                    silent_on_no_change: args.silent_on_no_change,
                },
                task.source,
                now,
                Some(&task),
            )?;
            on_changed(&saved.id, None);
            Ok(json!({ "updated": describe(&saved), "previousEnabled": task.enabled }))
        }
        ScheduleAction::Delete(args) => {
            let task = svc.delete_checked(&args.id, Some(conversation_id))?;
            on_changed(&task.id, None);
            Ok(json!({ "deleted": task.id, "taskName": task.name }))
        }
        ScheduleAction::RunNow(args) => {
            let task = svc
                .get(&args.id)
                .ok()
                .filter(|task| task.conversation_id == conversation_id)
                .ok_or(TASK_NOT_BOUND)?;
            host.validate_automation_prompt(&task.prompt)?;
            let name = task.name.clone();
            Ok(json!({ "run": start(task)?, "taskName": name }))
        }
    }
}

fn schedule_from(
    schedule: Option<ScheduleArgs>,
    delay_minutes: Option<u32>,
    now: i64,
) -> Result<Option<ScheduleRule>, String> {
    match (schedule, delay_minutes) {
        (Some(_), Some(_)) => Err("schedule 与 delay_minutes 只能二选一".into()),
        (None, Some(minutes)) if minutes >= 1 => Ok(Some(ScheduleRule::Once {
            at: now + i64::from(minutes) * 60,
        })),
        (None, Some(_)) => Err("delay_minutes 至少为 1".into()),
        (None, None) => Ok(None),
        (Some(args), None) => rule_from_args(args).map(Some),
    }
}

fn rule_from_args(args: ScheduleArgs) -> Result<ScheduleRule, String> {
    match args.kind.as_str() {
        "once" => {
            let text = args.at.ok_or("once 需要 at")?;
            let naive = [
                "%Y-%m-%d %H:%M",
                "%Y-%m-%dT%H:%M",
                "%Y-%m-%d %H:%M:%S",
                "%Y-%m-%dT%H:%M:%S",
            ]
            .iter()
            .find_map(|format| NaiveDateTime::parse_from_str(text.trim(), format).ok())
            .ok_or("at 须为本地时间 YYYY-MM-DD HH:MM")?;
            let at = Local
                .from_local_datetime(&naive)
                .earliest()
                .ok_or("该本地时间不存在（夏令时切换）")?;
            Ok(ScheduleRule::Once { at: at.timestamp() })
        }
        "interval" => Ok(ScheduleRule::Interval {
            minutes: args.minutes.ok_or("interval 需要 minutes")?,
            anchor_at: None,
        }),
        "daily" => {
            let (hour, minute) = match args.time {
                Some(ref time) => parse_time(Some(time))?,
                None => (9, 0),
            };
            Ok(ScheduleRule::Daily { hour, minute })
        }
        "weekly" => {
            let (hour, minute) = parse_time(args.time.as_deref())?;
            Ok(ScheduleRule::Weekly {
                weekdays: args.weekdays.ok_or("weekly 需要 weekdays")?,
                hour,
                minute,
            })
        }
        "monthly" => {
            let (hour, minute) = parse_time(args.time.as_deref())?;
            Ok(ScheduleRule::Monthly {
                days: args.days.ok_or("monthly 需要 days")?,
                hour,
                minute,
            })
        }
        "yearly" => {
            let (hour, minute) = parse_time(args.time.as_deref())?;
            Ok(ScheduleRule::Yearly {
                month: args.month.ok_or("yearly 需要 month")?,
                day: args.day.ok_or("yearly 需要 day")?,
                hour,
                minute,
            })
        }
        "webhook" => {
            let mut filters = Vec::new();
            for item in args.filters.unwrap_or_default() {
                filters.push(WebhookFilter {
                    source: item.source,
                    op: parse_webhook_filter_op(&item.op)?,
                    value: item.value,
                });
            }
            Ok(ScheduleRule::Webhook { filters })
        }
        "fileWatch" | "file_watch" => Ok(ScheduleRule::FileWatch {
            path: args.path.ok_or("fileWatch 需要 path")?,
            patterns: args.patterns.unwrap_or_default(),
            debounce_seconds: args
                .debounce_seconds
                .unwrap_or(DEFAULT_FILE_WATCH_DEBOUNCE_SECS),
            recursive: args.recursive.unwrap_or(true),
        }),
        "cron" => Ok(ScheduleRule::Cron {
            expr: args.expr.ok_or("cron 需要 expr")?,
        }),
        other => Err(format!("未知的 schedule.kind：{other}")),
    }
}

fn parse_time(time: Option<&str>) -> Result<(u8, u8), String> {
    let time = time.ok_or("需要 time（HH:MM）")?;
    let (hour, minute) = time.trim().split_once(':').ok_or("time 须为 HH:MM")?;
    let hour = hour.parse::<u8>().map_err(|_| "time 须为 HH:MM")?;
    let minute = minute.parse::<u8>().map_err(|_| "time 须为 HH:MM")?;
    Ok((hour, minute))
}

fn format_local(timestamp: Option<i64>) -> Value {
    timestamp
        .and_then(|ts| Local.timestamp_opt(ts, 0).single())
        .map(|time| Value::String(time.format("%Y-%m-%d %H:%M %:z (%a)").to_string()))
        .unwrap_or(Value::Null)
}

fn describe(task: &ScheduledTask) -> Value {
    json!({
        "id": task.id,
        "name": task.name,
        "prompt": task.prompt,
        "schedule": task.schedule,
        "enabled": task.enabled,
        "status": task.status,
        "nextRunAt": format_local(task.next_run_at),
        "lastRunAt": format_local(task.last_run_at),
        "lastRunStatus": task.last_run_status,
        "missedRunGraceMinutes": task.missed_run_grace_minutes,
        "precheck": task.precheck,
        "providerIdOverride": task.provider_id_override,
        "modelOverride": task.model_override,
        "thinkingLevelOverride": task.thinking_level_override,
        "silentOnNoChange": task.silent_on_no_change,
        "runCount": task.run_count,
        "lastError": task.last_error,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scheduled_tasks::types::RunTrigger;
    use crate::scheduled_tasks::ScheduledTasks;

    fn test_service(dir: &Path) -> ScheduledTasks {
        ScheduledTasks::load(dir.join("schedules")).unwrap()
    }

    fn default_boundary(dir: &Path, allow_precheck: bool) -> ToolBoundary {
        ToolBoundary {
            base_cwd: dir.to_path_buf(),
            allowed_watch_roots: vec![dir.to_path_buf()],
            allow_precheck,
        }
    }

    fn call_mcp_local(
        svc: &ScheduledTasks,
        enabled: bool,
        boundary: &ToolBoundary,
        conversation_id: &str,
        read_only: bool,
        arguments: Value,
    ) -> Result<Value, String> {
        dispatch_mcp(
            svc,
            enabled,
            false,
            conversation_id,
            read_only,
            boundary,
            arguments,
            |_, _| {},
            |task| {
                let (run, _) = svc.queue_run(&task, RunTrigger::Manual, None, now_secs())?;
                Ok(run)
            },
        )
    }

    #[test]
    fn mcp_schedules_respect_the_live_setting() {
        let dir = tempfile::tempdir().unwrap();
        let svc = test_service(dir.path());
        let boundary = default_boundary(dir.path(), true);
        assert_eq!(
            call_mcp_local(
                &svc,
                false,
                &boundary,
                "conv",
                false,
                json!({ "action": "list" })
            )
            .unwrap_err(),
            "定时任务工具已关闭"
        );
    }

    #[test]
    fn mcp_schedules_follow_the_caller_and_the_normal_due_path() {
        let dir = tempfile::tempdir().unwrap();
        let svc = test_service(dir.path());
        let boundary = default_boundary(dir.path(), true);
        let call = |conversation, read_only, args| {
            call_mcp_local(&svc, true, &boundary, conversation, read_only, args)
        };
        let create = json!({
            "action": "create",
            "name": "Cabinet reminder",
            "prompt": "Check the supply cabinet",
            "delay_minutes": 20,
            "thinking_level_override": "low",
            "silent_on_no_change": true,
            "conversationId": "other"
        });
        let created = call("caller", false, create.clone()).unwrap();
        let id = created["created"]["id"].as_str().unwrap();
        assert_eq!(svc.get(id).unwrap().conversation_id, "caller");
        assert_eq!(created["created"]["thinkingLevelOverride"], "low");
        assert_eq!(created["created"]["silentOnNoChange"], true);
        assert_eq!(
            call("caller", true, json!({ "action": "list" })).unwrap()["tasks"][0]["id"],
            id
        );
        assert_eq!(
            call("other", false, json!({ "action": "list" })).unwrap()["tasks"],
            json!([])
        );
        let update = json!({ "action": "update", "id": id, "prompt": "Count the supplies" });
        let delete = json!({ "action": "delete", "id": id });
        let run_now = json!({ "action": "run_now", "id": id });
        for request in [&update, &delete, &run_now] {
            assert_eq!(
                call("other", false, request.clone()).unwrap_err(),
                TASK_NOT_BOUND
            );
        }
        for request in [&create, &update, &delete, &run_now] {
            assert!(call("caller", true, request.clone())
                .unwrap_err()
                .contains("action=list"));
        }
        for prompt in ["/compact", "Please /goal reset", "按计划执行"] {
            let mut unsafe_update = update.clone();
            unsafe_update["prompt"] = json!(prompt);
            assert!(call("caller", false, unsafe_update).is_err());
        }

        let updated = call("caller", false, update).unwrap();
        assert_eq!(updated["updated"]["name"], "Cabinet reminder");
        for enabled in [false, true] {
            let changed = call(
                "caller",
                false,
                json!({ "action": "update", "id": id, "enabled": enabled }),
            )
            .unwrap();
            assert_eq!(changed["previousEnabled"], !enabled);
            assert_eq!(changed["updated"]["enabled"], enabled);
        }
        let due = svc.get(id).unwrap().next_run_at.unwrap();
        let (fires, missed) = svc.claim_due(due);
        assert!(missed.is_empty());
        let [fire] = fires.as_slice() else {
            panic!("expected one due task")
        };
        assert_eq!(fire.task.conversation_id, "caller");
        assert_eq!(fire.task.prompt, "Count the supplies");
        let (run, _) = svc
            .queue_run(&fire.task, RunTrigger::Schedule, Some(due), due)
            .unwrap();
        let other_task = call("caller", false, create.clone()).unwrap();
        let other_task_id = other_task["created"]["id"].as_str().unwrap();
        assert!(svc.begin_send(&fire.task, &run.id, "test-reservation", || false));
        assert!(call("caller", false, create)
            .unwrap_err()
            .contains("定时任务触发"));
        assert!(call("caller", false, run_now)
            .unwrap_err()
            .contains("定时任务触发"));
        assert!(call("caller", false, json!({ "action": "list" })).is_ok());
        svc.end_send(&run.id);
        let deleted = call("caller", false, delete).unwrap();
        assert_eq!(deleted["deleted"], id);
        assert_eq!(deleted["taskName"], "Cabinet reminder");
        assert_eq!(
            call("caller", false, json!({ "action": "list" })).unwrap()["tasks"][0]["id"],
            other_task_id
        );
    }

    #[test]
    fn daily_request_creates_a_local_schedule_without_starting_a_run() {
        let dir = tempfile::tempdir().unwrap();
        let svc = test_service(dir.path());
        let boundary = default_boundary(dir.path(), true);
        let created = call_mcp_local(
            &svc,
            true,
            &boundary,
            "caller",
            false,
            json!({
                "action": "create", "name": "每日简报", "prompt": "收集当天的 AI 新闻",
                "schedule": { "kind": "daily" }
            }),
        )
        .unwrap();
        let receipt = &created["created"];
        let task = svc.get(receipt["id"].as_str().unwrap()).unwrap();
        assert_eq!(task.conversation_id, "caller");
        assert_eq!(task.schedule, ScheduleRule::Daily { hour: 9, minute: 0 });
        assert!(svc.runs(&task.id).unwrap().is_empty());
        let next = Local
            .timestamp_opt(task.next_run_at.unwrap(), 0)
            .single()
            .unwrap();
        assert_eq!(
            receipt["nextRunAt"],
            next.format("%Y-%m-%d 09:00 %:z (%a)").to_string()
        );

        let updated = call_mcp_local(
            &svc,
            true,
            &boundary,
            "caller",
            false,
            json!({
                "action": "update", "id": task.id, "schedule": { "kind": "daily", "time": "17:45" }
            }),
        )
        .unwrap();
        assert_eq!(
            updated["updated"]["schedule"],
            json!({"kind":"daily","hour":17,"minute":45})
        );
    }

    #[test]
    fn run_now_records_a_manual_run_without_advancing_the_schedule() {
        let dir = tempfile::tempdir().unwrap();
        let svc = test_service(dir.path());
        let boundary = default_boundary(dir.path(), true);
        let created = call_mcp_local(
            &svc,
            true,
            &boundary,
            "caller",
            false,
            json!({
                "action": "create", "name": "Cabinet reminder", "prompt": "Check the supply cabinet", "delay_minutes": 20,
            }),
        )
        .unwrap();
        let id = created["created"]["id"].as_str().unwrap();
        let original = svc.get(id).unwrap();
        let result = call_mcp_local(
            &svc,
            true,
            &boundary,
            "caller",
            false,
            json!({ "action": "run_now", "id": id }),
        )
        .unwrap();
        let run_id = result["run"]["id"].as_str().unwrap();
        assert_eq!(result["taskName"], "Cabinet reminder");
        assert_eq!(result["run"]["status"], "queued");
        assert_eq!(svc.get(id).unwrap().next_run_at, original.next_run_at);
        let recorded = svc
            .runs(id)
            .unwrap()
            .into_iter()
            .find(|run| run.id == run_id)
            .unwrap();
        assert_eq!(recorded.trigger, RunTrigger::Manual);
        assert_eq!(recorded.conversation_id.as_deref(), Some("caller"));
    }

    #[test]
    fn delay_minutes_becomes_one_shot_from_now() {
        assert_eq!(
            schedule_from(None, Some(20), 1_000).unwrap(),
            Some(ScheduleRule::Once { at: 2_200 })
        );
        assert!(schedule_from(
            Some(ScheduleArgs {
                kind: "daily".into(),
                at: None,
                minutes: None,
                time: Some("9:00".into()),
                weekdays: None,
                expr: None,
                ..Default::default()
            }),
            Some(5),
            0
        )
        .is_err());
    }

    #[test]
    fn native_write_validates_automation_prompt_on_create_and_update() {
        let dir = tempfile::tempdir().unwrap();
        let svc = test_service(dir.path());
        let boundary = default_boundary(dir.path(), true);
        let call_native = |arguments: Value| {
            dispatch(
                &svc,
                false,
                "caller",
                ScheduleAccess::NativeWrite,
                &boundary,
                arguments,
                |_, _| {},
                |task| {
                    let (run, _) = svc.queue_run(&task, RunTrigger::Manual, None, now_secs())?;
                    Ok(run)
                },
            )
        };
        let slash_err = call_native(json!({
            "action": "create",
            "prompt": "/clear",
            "delay_minutes": 10
        }))
        .unwrap_err();
        assert!(!slash_err.is_empty());
        let plan_err = call_native(json!({
            "action": "create",
            "prompt": "按计划执行",
            "delay_minutes": 10
        }))
        .unwrap_err();
        assert!(!plan_err.is_empty());

        let created = call_native(json!({
            "action": "create",
            "prompt": "汇总今天的进展",
            "delay_minutes": 10
        }))
        .unwrap();
        let id = created["created"]["id"].as_str().unwrap();
        assert!(call_native(json!({
            "action": "update",
            "id": id,
            "prompt": "/compact"
        }))
        .is_err());
    }

    #[test]
    fn weekly_args_map_to_rule() {
        let rule = rule_from_args(ScheduleArgs {
            kind: "weekly".into(),
            at: None,
            minutes: None,
            time: Some("08:30".into()),
            weekdays: Some(vec![1, 5]),
            expr: None,
            ..Default::default()
        })
        .unwrap();
        assert_eq!(
            rule,
            ScheduleRule::Weekly {
                weekdays: vec![1, 5],
                hour: 8,
                minute: 30
            }
        );
    }

    #[test]
    fn event_driven_file_watch_and_filtered_webhook_args_map_to_rules() {
        let watch_rule = rule_from_args(ScheduleArgs {
            kind: "fileWatch".into(),
            path: Some("inbox".into()),
            patterns: Some(vec!["*.csv".into(), "*.xlsx".into()]),
            debounce_seconds: Some(5),
            recursive: Some(false),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(
            watch_rule,
            ScheduleRule::FileWatch {
                path: "inbox".into(),
                patterns: vec!["*.csv".into(), "*.xlsx".into()],
                debounce_seconds: 5,
                recursive: false,
            }
        );

        let webhook_rule = rule_from_args(ScheduleArgs {
            kind: "webhook".into(),
            filters: Some(vec![
                WebhookFilterArgs {
                    source: "headers.x-github-event".into(),
                    op: "equals".into(),
                    value: "pull_request".into(),
                },
                WebhookFilterArgs {
                    source: "body.action".into(),
                    op: "not_equals".into(),
                    value: "closed".into(),
                },
            ]),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(
            webhook_rule,
            ScheduleRule::Webhook {
                filters: vec![
                    WebhookFilter {
                        source: "headers.x-github-event".into(),
                        op: WebhookFilterOp::Equals,
                        value: "pull_request".into(),
                    },
                    WebhookFilter {
                        source: "body.action".into(),
                        op: WebhookFilterOp::NotEquals,
                        value: "closed".into(),
                    },
                ],
            }
        );
    }

    #[test]
    fn tool_file_watch_rejects_out_of_workspace_paths_and_allows_workspace_paths() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("workspace");
        let inbox = workspace.join("inbox");
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(&inbox).unwrap();
        std::fs::create_dir_all(&outside).unwrap();

        let svc = test_service(dir.path());
        let boundary = ToolBoundary {
            base_cwd: workspace.clone(),
            allowed_watch_roots: vec![workspace.clone()],
            allow_precheck: false,
        };

        let ok = call_mcp_local(
            &svc,
            true,
            &boundary,
            "caller",
            false,
            json!({
                "action": "create",
                "prompt": "处理新文件",
                "schedule": { "kind": "fileWatch", "path": "inbox", "patterns": ["*.csv"] }
            }),
        );
        assert!(ok.is_ok(), "workspace inbox should be allowed: {ok:?}");

        for bad_path in ["../outside", outside.to_str().unwrap(), "/", "~", "~/.ssh"] {
            let err = call_mcp_local(
                &svc,
                true,
                &boundary,
                "caller",
                false,
                json!({
                    "action": "create",
                    "prompt": "处理新文件",
                    "schedule": { "kind": "fileWatch", "path": bad_path }
                }),
            )
            .unwrap_err();
            assert!(
                err.contains("工作区"),
                "expected workspace boundary error for {bad_path}, got: {err}"
            );
        }

        let precheck_err = call_mcp_local(
            &svc,
            true,
            &boundary,
            "caller",
            false,
            json!({
                "action": "create",
                "prompt": "检查队列",
                "schedule": { "kind": "interval", "minutes": 5 },
                "precheck": { "command": "test -f ready.flag" }
            }),
        )
        .unwrap_err();
        assert!(precheck_err.contains("precheck"));
    }
}
