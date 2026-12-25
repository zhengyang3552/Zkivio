//! 定时任务：按计划把一段提示词以用户消息发送到一条绑定的对话里。
//!
//! Independent of the canvas `automation` domain (no shared code or state).
//! Every task is bound to exactly one conversation: the editor either picks an
//! existing one or has a new one created (named after the task) when the task
//! is saved; chat tools bind the current conversation. Sending goes through
//! Chat's normal send transaction and waits in line while the conversation is
//! still replying.
//!
//! `ScheduledTasks` is the single owner of task/run state; the scheduler loop,
//! Tauri commands and chat tools all call into it.

pub mod execution;
pub mod rule;
pub mod store;
pub mod tools;
pub mod types;
pub mod watch;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;

use uuid::Uuid;

use store::Store;
use types::{
    DashboardRunEntry, PrecheckResult, RunStatus, RunTrigger, RunsDashboardCounts, ScheduleRule,
    ScheduledTask, ScheduledTaskInput, ScheduledTasksRunsDashboard, ScheduledTasksSnapshot,
    TaskPrecheck, TaskRun, TaskRunUsage, TaskSkipKind, TaskSource, TaskStatus, TaskTarget,
    TaskUsageSummary, DEFAULT_NEW_GRACE_MINUTES, DEFAULT_PRECHECK_TIMEOUT_SECS, MAX_GRACE_MINUTES,
    MAX_PRECHECK_TIMEOUT_SECS,
};

pub const CHANGED_EVENT: &str = "scheduled-tasks-changed";
const MAX_SLEEP_SECS: i64 = 60;
/// Small jitter allowance when a task opts into "No grace" (0 min), so normal scheduler
/// wake latency never falsely skips an on-time slot.
const ZERO_GRACE_JITTER_SECS: i64 = 59;
pub const MAX_PRECHECK_OUTPUT_CHARS: usize = 4_000;
pub const MAX_OUTPUT_SNAPSHOT_BYTES: usize = 8 * 1024;
const MISSED_REASON: &str = "错过了计划时间（电脑休眠或应用未运行），本次未发送";
const STILL_QUEUED_REASON: &str = "上一次运行仍在等待对话空闲，本次未重复排队";
const CANCELLED_REASON: &str = "任务已暂停、删除或修改，本次未发送";
const MANUAL_CANCELLED_REASON: &str = "已手动取消本次运行";
pub const TASK_NOT_BOUND: &str = "这个对话下没有该定时任务";

pub struct ScheduledTasks {
    store: Store,
    tasks: Mutex<Vec<ScheduledTask>>,
    runs_lock: Mutex<()>,
    wake: tokio::sync::Notify,
    /// All in-flight runs, including replies already sending while another run queues.
    active_runs: Mutex<HashMap<String, ActiveRun>>,
    file_watchers: watch::FileWatchRegistry,
    /// Only routing keys. The notification store starts after scheduler recovery.
    startup_interruptions: Vec<(String, String)>,
}

pub(crate) struct Fire {
    task: ScheduledTask,
    scheduled_at: i64,
}

struct ActiveRun {
    run: TaskRun,
    cancel: tokio::sync::watch::Sender<bool>,
    /// Admission after obtaining Chat's send reservation is the cancellation boundary.
    phase: SendPhase,
}

enum SendPhase {
    Waiting,
    Reserved(String),
    /// Chat has released its slot. Accounting may still be in progress.
    Settling,
}

fn same_execution(a: &ScheduledTask, b: &ScheduledTask) -> bool {
    a.revision == b.revision
        && a.prompt == b.prompt
        && a.conversation_id == b.conversation_id
        && a.schedule == b.schedule
}

impl ScheduledTasks {
    #[cfg(any(test, feature = "test-support"))]
    pub fn load(dir: PathBuf) -> Result<Self, String> {
        Self::recover(Store::new(dir))
    }

    pub fn load_owned(
        dir: PathBuf,
        permit: kivio_host_core::ownership::HostWritePermit,
    ) -> Result<Self, String> {
        Self::recover(Store::owned(dir, permit))
    }

    fn recover(store: Store) -> Result<Self, String> {
        let tasks = store.load_tasks()?;
        let mut startup_interruptions = Vec::new();
        // A run cannot survive a restart: close out whatever was in flight.
        let now = now_secs();
        for task in &tasks {
            let mut runs = store.load_runs(&task.id)?;
            let mut changed = false;
            for run in runs.iter_mut().filter(|run| !run.status.is_terminal()) {
                let target = run
                    .conversation_id
                    .as_ref()
                    .unwrap_or(&task.conversation_id);
                startup_interruptions.push((run.id.clone(), target.clone()));
                run.status = RunStatus::Interrupted;
                run.error = Some("应用退出时该次运行尚未完成".into());
                run.finished_at = Some(now);
                changed = true;
            }
            if changed {
                if let Err(err) = store.save_runs(&task.id, &runs) {
                    eprintln!("[scheduled-tasks] reconcile runs failed: {err}");
                }
            }
        }
        Ok(Self {
            store,
            tasks: Mutex::new(tasks),
            runs_lock: Mutex::new(()),
            wake: tokio::sync::Notify::new(),
            active_runs: Mutex::new(HashMap::new()),
            file_watchers: Default::default(),
            startup_interruptions,
        })
    }

    pub fn startup_interruptions(&self) -> &[(String, String)] {
        &self.startup_interruptions
    }

    pub fn list(&self) -> Vec<ScheduledTask> {
        let mut tasks = self.lock_tasks().clone();
        tasks.sort_by(|a, b| b.created_at.cmp(&a.created_at));
        tasks
    }

    pub fn get(&self, id: &str) -> Result<ScheduledTask, String> {
        self.lock_tasks()
            .iter()
            .find(|task| task.id == id)
            .cloned()
            .ok_or_else(|| "定时任务不存在".to_string())
    }

    /// Publish only after the candidate snapshot is durable. Keep the lock across
    /// both steps so concurrent edits and the scheduler see one committed value.
    /// Invalidating edits cancel waiters inside the same lock as the durable commit.
    fn mutate_tasks<T>(
        &self,
        invalidate: Option<&str>,
        mutate: impl FnOnce(&mut Vec<ScheduledTask>) -> Result<T, String>,
    ) -> Result<T, String> {
        let mut current = self.lock_tasks();
        let mut candidate = current.clone();
        let result = mutate(&mut candidate)?;
        self.store.save_tasks(&candidate)?;
        *current = candidate;
        if let Some(id) = invalidate {
            self.cancel_waiters(id);
        }
        Ok(result)
    }

    pub fn rebind_targets(&self, from: &str, to: &str, now: i64) -> Result<Vec<String>, String> {
        let mut current = self.lock_tasks();
        if from == to || !current.iter().any(|task| task.conversation_id == from) {
            return Ok(Vec::new());
        }
        let mut candidate = current.clone();
        let mut rebound = Vec::new();
        for task in candidate
            .iter_mut()
            .filter(|task| task.conversation_id == from)
        {
            task.conversation_id = to.to_string();
            task.updated_at = now;
            task.revision = task.revision.wrapping_add(1);
            task.last_error = None;
            rebound.push(task.id.clone());
        }
        self.store.save_tasks(&candidate)?;
        *current = candidate;
        for id in &rebound {
            self.cancel_waiters(id);
        }
        Ok(rebound)
    }

    /// Creates (no id) or fully replaces a task bound to an existing
    /// conversation. Run history and counters survive edits. A
    /// `NewConversation` target must first be resolved by [`save_task`].
    pub fn save(
        &self,
        input: ScheduledTaskInput,
        source: TaskSource,
        now: i64,
    ) -> Result<ScheduledTask, String> {
        self.save_checked(input, source, now, None)
    }

    fn save_checked(
        &self,
        input: ScheduledTaskInput,
        source: TaskSource,
        now: i64,
        expected: Option<&ScheduledTask>,
    ) -> Result<ScheduledTask, String> {
        let TaskTarget::Conversation { conversation_id } = &input.target else {
            return Err("新对话需要先创建再绑定".into());
        };
        let conversation_id = conversation_id.trim().to_string();
        if conversation_id.is_empty() {
            return Err("请选择要发送到的对话".into());
        }
        let ValidInput {
            name,
            prompt,
            schedule,
            enabled,
            next_run_at,
            missed_run_grace_minutes,
            precheck,
        } = validate_input(&input, now)?;

        let provider_id_override = clean_selection(input.provider_id_override.as_deref());
        let model_override = clean_selection(input.model_override.as_deref());
        let thinking_level_override = input
            .thinking_level_override
            .as_deref()
            .and_then(types::normalize_thinking_override);
        let task = self.mutate_tasks(input.id.as_deref().map(str::trim), |tasks| {
            let task = match input
                .id
                .as_deref()
                .map(str::trim)
                .filter(|id| !id.is_empty())
            {
                Some(id) => {
                    let existing = tasks
                        .iter_mut()
                        .find(|task| task.id == id)
                        .ok_or("定时任务不存在")?;
                    if let Some(expected) = expected {
                        if existing.conversation_id != expected.conversation_id {
                            return Err(TASK_NOT_BOUND.into());
                        }
                        if existing.revision != expected.revision {
                            return Err("定时任务已修改，请重新读取后再试".into());
                        }
                    }
                    existing.name = name;
                    existing.prompt = prompt;
                    existing.schedule = schedule;
                    existing.conversation_id = conversation_id;
                    existing.enabled = enabled;
                    existing.status = TaskStatus::Active;
                    existing.next_run_at = next_run_at;
                    existing.last_error = None;
                    if let Some(grace) = missed_run_grace_minutes {
                        existing.missed_run_grace_minutes = grace;
                    }
                    existing.precheck = precheck;
                    existing.provider_id_override = provider_id_override;
                    existing.model_override = model_override;
                    existing.thinking_level_override = thinking_level_override;
                    if let Some(silent) = input.silent_on_no_change {
                        existing.silent_on_no_change = silent;
                    }
                    existing.updated_at = now;
                    existing.revision = existing.revision.wrapping_add(1);
                    existing.clone()
                }
                None => {
                    let task = ScheduledTask {
                        id: format!("sched_{}", Uuid::new_v4()),
                        name,
                        prompt,
                        schedule,
                        conversation_id,
                        enabled,
                        status: TaskStatus::Active,
                        next_run_at,
                        last_run_at: None,
                        last_run_status: None,
                        run_count: 0,
                        last_error: None,
                        missed_run_grace_minutes: missed_run_grace_minutes
                            .unwrap_or(DEFAULT_NEW_GRACE_MINUTES),
                        precheck,
                        provider_id_override,
                        model_override,
                        thinking_level_override,
                        silent_on_no_change: input.silent_on_no_change.unwrap_or_default(),
                        usage_summary: TaskUsageSummary::default(),
                        source,
                        created_at: now,
                        updated_at: now,
                        revision: 0,
                    };
                    tasks.push(task.clone());
                    task
                }
            };
            Ok(task)
        })?;
        self.wake.notify_one();
        Ok(task)
    }

    pub fn delete(&self, id: &str) -> Result<(), String> {
        self.delete_checked(id, None).map(|_| ())
    }

    fn delete_checked(
        &self,
        id: &str,
        conversation_id: Option<&str>,
    ) -> Result<ScheduledTask, String> {
        let removed = self.mutate_tasks(Some(id), |tasks| {
            let index = tasks
                .iter()
                .position(|task| {
                    task.id == id
                        && conversation_id.is_none_or(|owner| owner == task.conversation_id)
                })
                .ok_or(if conversation_id.is_some() {
                    TASK_NOT_BOUND
                } else {
                    "定时任务不存在"
                })?;
            Ok(tasks.remove(index))
        })?;
        let _runs = self.lock_runs();
        self.store.delete_runs(id);
        self.wake.notify_one();
        Ok(removed)
    }

    /// Re-enabling reschedules from now so a paused task never fires a stale slot.
    pub fn set_enabled(&self, id: &str, enabled: bool, now: i64) -> Result<ScheduledTask, String> {
        let task = self.mutate_tasks(Some(id), |tasks| {
            let task = tasks
                .iter_mut()
                .find(|task| task.id == id)
                .ok_or("定时任务不存在")?;
            if enabled && !task.enabled {
                let next = rule::next_after(&task.schedule, now)?;
                if next.is_none() && !task.schedule.is_event_driven() {
                    return Err("计划时间已过，请编辑任务选择新的时间".into());
                }
                task.status = TaskStatus::Active;
                task.next_run_at = next;
            }
            task.enabled = enabled;
            task.revision = task.revision.wrapping_add(1);
            task.updated_at = now;
            Ok(task.clone())
        })?;
        self.wake.notify_one();
        Ok(task)
    }

    pub fn runs(&self, task_id: &str) -> Result<Vec<TaskRun>, String> {
        let _runs = self.lock_runs();
        self.store.load_runs(task_id)
    }

    pub fn runs_for_conversations(
        &self,
        conversations: &std::collections::HashSet<String>,
    ) -> Result<Vec<TaskRun>, String> {
        let tasks = self.lock_tasks();
        let _runs = self.lock_runs();
        let mut result = Vec::new();
        for task in tasks.iter() {
            for mut run in self.store.load_runs(&task.id)? {
                // Older run records omitted the binding until delivery.
                let bound = run
                    .conversation_id
                    .get_or_insert_with(|| task.conversation_id.clone());
                if conversations.contains(bound.as_str()) {
                    result.push(run);
                }
            }
        }
        Ok(result)
    }

    pub fn delete_run(&self, task_id: &str, run_id: &str) -> Result<(), String> {
        let mut tasks = self.lock_tasks();
        let _runs = self.lock_runs();
        let mut runs = self.store.load_runs(task_id)?;
        let index = runs
            .iter()
            .position(|run| run.id == run_id)
            .ok_or("运行记录不存在")?;
        if !runs[index].status.is_terminal() {
            return Err("排队或运行中的记录不能删除".into());
        }
        runs.remove(index);
        self.store.save_runs(task_id, &runs)?;
        if let Some(task) = tasks.iter_mut().find(|task| task.id == task_id) {
            task.usage_summary = summarize_runs_usage(&runs);
            if let Err(err) = self.store.save_tasks(&tasks) {
                eprintln!("[scheduled-tasks] save usage summary after delete_run failed: {err}");
            }
        }
        Ok(())
    }

    pub fn runs_dashboard(
        &self,
        limit: usize,
        now: i64,
    ) -> Result<ScheduledTasksRunsDashboard, String> {
        let tasks = self.lock_tasks().clone();
        let active: Vec<TaskRun> = self
            .lock_active()
            .values()
            .map(|entry| entry.run.clone())
            .collect();
        let _runs = self.lock_runs();
        let since_24h = now - 24 * 3600;
        let since_7d = now - 7 * 24 * 3600;
        let mut counts = RunsDashboardCounts::default();
        let mut entries = Vec::new();
        for task in &tasks {
            let mut task_runs = self.store.load_runs(&task.id)?;
            for live in active.iter().filter(|run| run.task_id == task.id) {
                if !task_runs.iter().any(|existing| existing.id == live.id) {
                    task_runs.push(live.clone());
                }
            }
            for run in task_runs {
                let ts = run.listed_at();
                if ts >= since_7d {
                    match run.status {
                        RunStatus::Succeeded => {
                            counts.successful_7d += 1;
                            if ts >= since_24h {
                                counts.successful_24h += 1;
                            }
                        }
                        RunStatus::Failed => {
                            counts.failed_7d += 1;
                            if ts >= since_24h {
                                counts.failed_24h += 1;
                            }
                        }
                        RunStatus::Skipped => {
                            counts.skipped_7d += 1;
                            if ts >= since_24h {
                                counts.skipped_24h += 1;
                            }
                        }
                        RunStatus::Queued | RunStatus::Running | RunStatus::Interrupted => {}
                    }
                }
                entries.push(DashboardRunEntry {
                    run,
                    task_name: task.name.clone(),
                    task_enabled: task.enabled,
                });
            }
        }
        entries.sort_by(|a, b| {
            b.run
                .listed_at()
                .cmp(&a.run.listed_at())
                .then_with(|| b.run.created_at.cmp(&a.run.created_at))
        });
        entries.truncate(limit.clamp(1, 500));
        Ok(ScheduledTasksRunsDashboard {
            counts,
            runs: entries,
        })
    }

    /// Takes every due task, advances its schedule and returns what to send.
    /// Fires later than the task's grace window are recorded as skipped instead.
    pub(crate) fn claim_due(&self, now: i64) -> (Vec<Fire>, Vec<TaskRun>) {
        let mut fires = Vec::new();
        let mut missed = Vec::new();
        let mut current = self.lock_tasks();
        let mut tasks = current.clone();
        let mut changed = false;
        for task in tasks.iter_mut() {
            let Some(due) = task.next_run_at.filter(|due| *due <= now) else {
                continue;
            };
            if !task.enabled || task.status != TaskStatus::Active {
                continue;
            }
            changed = true;
            match rule::next_after(&task.schedule, now) {
                Ok(Some(next)) => task.next_run_at = Some(next),
                Ok(None) => {
                    task.next_run_at = None;
                    task.status = TaskStatus::Completed;
                }
                Err(err) => {
                    task.next_run_at = None;
                    task.enabled = false;
                    task.last_error = Some(err);
                    continue;
                }
            }
            task.updated_at = now;
            let grace_secs = if task.missed_run_grace_minutes == 0 {
                ZERO_GRACE_JITTER_SECS
            } else {
                i64::from(task.missed_run_grace_minutes) * 60
            };
            if now - due > grace_secs {
                task.last_run_status = Some(RunStatus::Skipped);
                missed.push(TaskRun {
                    id: new_run_id(),
                    task_id: task.id.clone(),
                    trigger: RunTrigger::Schedule,
                    scheduled_at: Some(due),
                    status: RunStatus::Skipped,
                    skip_kind: Some(TaskSkipKind::Missed),
                    conversation_id: Some(task.conversation_id.clone()),
                    user_message_id: None,
                    assistant_message_id: None,
                    output_snapshot: None,
                    output_truncated: false,
                    precheck_result: None,
                    usage: None,
                    occurrence_count: 1,
                    last_occurrence_at: None,
                    error: Some(MISSED_REASON.into()),
                    created_at: now,
                    started_at: None,
                    finished_at: Some(now),
                });
            } else {
                fires.push(Fire {
                    task: task.clone(),
                    scheduled_at: due,
                });
            }
        }
        if changed {
            if let Err(err) = self.store.save_tasks(&tasks) {
                eprintln!("[scheduled-tasks] save after claim failed: {err}");
                return (Vec::new(), Vec::new());
            }
        }
        *current = tasks;
        drop(current);
        let mut recorded_missed = Vec::with_capacity(missed.len());
        for run in missed {
            if let Some(saved) = self.record_run(&run) {
                recorded_missed.push(saved);
            }
        }
        (fires, recorded_missed)
    }

    fn next_wake(&self) -> Option<i64> {
        self.lock_tasks()
            .iter()
            .filter(|task| task.enabled && task.status == TaskStatus::Active)
            .filter_map(|task| task.next_run_at)
            .min()
    }

    /// Lock order: tasks -> active runs -> run files. No lock crosses an await.
    pub fn snapshot(&self) -> ScheduledTasksSnapshot {
        let tasks = self.lock_tasks();
        let active = self.lock_active();
        let live_runs = active
            .values()
            .filter(|entry| tasks.iter().any(|task| task.id == entry.run.task_id))
            .map(|entry| entry.run.clone())
            .collect();
        let mut tasks = tasks.clone();
        tasks.sort_by(|a, b| b.created_at.cmp(&a.created_at));
        ScheduledTasksSnapshot { tasks, live_runs }
    }

    fn persist_run(&self, run: &TaskRun) -> Result<TaskRun, String> {
        let _runs = self.lock_runs();
        self.store.upsert_run(run)
    }

    fn record_run(&self, run: &TaskRun) -> Option<TaskRun> {
        let tasks = self.lock_tasks();
        if !tasks.iter().any(|task| task.id == run.task_id) {
            return None;
        }
        match self.persist_run(run) {
            Ok(saved) => Some(saved),
            Err(err) => {
                eprintln!("[scheduled-tasks] save run failed: {err}");
                None
            }
        }
    }

    pub fn record_filter_skip(
        &self,
        task: &ScheduledTask,
        trigger: RunTrigger,
        reason: String,
        now: i64,
    ) -> Option<TaskRun> {
        let mut tasks = self.lock_tasks();
        let latest = tasks.iter_mut().find(|t| t.id == task.id)?;
        if !same_execution(latest, task) || !latest.enabled {
            return None;
        }
        let run = TaskRun {
            id: new_run_id(),
            task_id: task.id.clone(),
            trigger,
            scheduled_at: None,
            status: RunStatus::Skipped,
            skip_kind: Some(TaskSkipKind::Filter),
            conversation_id: Some(task.conversation_id.clone()),
            user_message_id: None,
            assistant_message_id: None,
            output_snapshot: None,
            output_truncated: false,
            precheck_result: None,
            usage: None,
            occurrence_count: 1,
            last_occurrence_at: None,
            error: Some(reason),
            created_at: now,
            started_at: None,
            finished_at: Some(now),
        };
        let saved = self.persist_run(&run).ok()?;
        if latest.last_run_status != Some(RunStatus::Skipped) {
            latest.last_run_status = Some(RunStatus::Skipped);
            let _ = self.store.save_tasks(&tasks);
        }
        Some(saved)
    }

    pub fn queue_run(
        &self,
        task: &ScheduledTask,
        trigger: RunTrigger,
        scheduled_at: Option<i64>,
        now: i64,
    ) -> Result<(TaskRun, Option<tokio::sync::watch::Receiver<bool>>), String> {
        let mut tasks = self.lock_tasks();
        let latest = tasks
            .iter_mut()
            .find(|latest| latest.id == task.id)
            .ok_or("定时任务不存在")?;
        if !same_execution(latest, task) || (trigger != RunTrigger::Manual && !latest.enabled) {
            return Err(CANCELLED_REASON.into());
        }
        let mut active = self.lock_active();
        let duplicate = active
            .values()
            .any(|entry| entry.run.task_id == task.id && entry.run.status == RunStatus::Queued);
        let run = TaskRun {
            id: new_run_id(),
            task_id: task.id.clone(),
            trigger,
            scheduled_at,
            status: if duplicate {
                RunStatus::Skipped
            } else {
                RunStatus::Queued
            },
            skip_kind: duplicate.then_some(TaskSkipKind::DuplicateQueued),
            conversation_id: Some(task.conversation_id.clone()),
            user_message_id: None,
            assistant_message_id: None,
            output_snapshot: None,
            output_truncated: false,
            precheck_result: None,
            usage: None,
            occurrence_count: 1,
            last_occurrence_at: None,
            error: duplicate.then(|| STILL_QUEUED_REASON.into()),
            created_at: now,
            started_at: None,
            finished_at: duplicate.then_some(now),
        };
        let persisted = self.persist_run(&run)?;
        if duplicate {
            return Ok((persisted, None));
        }
        latest.run_count += 1;
        latest.last_run_at = Some(now);
        if let Err(err) = self.store.save_tasks(&tasks) {
            eprintln!("[scheduled-tasks] save after fire failed: {err}");
        }
        let (cancel, receiver) = tokio::sync::watch::channel(false);
        active.insert(
            persisted.id.clone(),
            ActiveRun {
                run: persisted.clone(),
                cancel,
                phase: SendPhase::Waiting,
            },
        );
        Ok((persisted, Some(receiver)))
    }

    /// Called only after Chat has atomically reserved the idle conversation.
    pub fn begin_send(
        &self,
        task: &ScheduledTask,
        run_id: &str,
        reservation_id: &str,
        paused: impl FnOnce() -> bool,
    ) -> bool {
        if self.store.check_owner().is_err() {
            return false;
        }
        let tasks = self.lock_tasks();
        if !tasks
            .iter()
            .any(|latest| latest.id == task.id && same_execution(latest, task))
        {
            return false;
        }
        let mut active = self.lock_active();
        let Some(entry) = active.get_mut(run_id) else {
            return false;
        };
        if entry.run.task_id != task.id
            || !matches!(entry.phase, SendPhase::Waiting)
            || (entry.run.trigger != RunTrigger::Manual && paused())
        {
            return false;
        }
        entry.phase = SendPhase::Reserved(reservation_id.to_owned());
        true
    }

    pub fn end_send(&self, run_id: &str) {
        if let Some(entry) = self.lock_active().get_mut(run_id) {
            entry.phase = SendPhase::Settling;
        }
    }

    pub fn mark_running(&self, run_id: &str, now: i64) -> Option<TaskRun> {
        let tasks = self.lock_tasks();
        self.store.check_owner().ok()?;
        let mut active = self.lock_active();
        let entry = active.get_mut(run_id)?;
        entry.run.status = RunStatus::Running;
        entry.run.started_at = Some(now);
        if !tasks.iter().any(|task| task.id == entry.run.task_id) {
            return None;
        }
        if let Err(err) = self.persist_run(&entry.run) {
            eprintln!("[scheduled-tasks] save running state failed: {err}");
        }
        Some(entry.run.clone())
    }

    pub fn finish_run(
        &self,
        task: &ScheduledTask,
        run_id: &str,
        status: RunStatus,
        error: Option<String>,
        disable: bool,
        now: i64,
        details: RunFinishDetails,
    ) -> Option<TaskRun> {
        let mut tasks = self.lock_tasks();
        let mut active = self.lock_active();
        let mut run = active.remove(run_id)?.run;
        drop(active);
        // Recovery and downstream notifications now belong to the replacement host.
        self.store.check_owner().ok()?;
        run.status = status;
        run.skip_kind = details.skip_kind;
        run.precheck_result = details.precheck_result;
        run.user_message_id = details.user_message_id;
        run.assistant_message_id = details.assistant_message_id;
        run.output_snapshot = details.output_snapshot;
        run.output_truncated = details.output_truncated;
        run.usage = details.usage;
        run.error = error.clone();
        run.finished_at = Some(now);
        let latest = tasks.iter_mut().find(|latest| latest.id == task.id)?;
        let saved_run = match self.persist_run(&run) {
            Ok(saved) => saved,
            Err(err) => {
                eprintln!("[scheduled-tasks] save outcome failed: {err}");
                self.store.check_owner().ok()?;
                run
            }
        };
        if same_execution(latest, task) {
            latest.last_run_status = Some(status);
            if let Ok(all_runs) = self.runs_unchecked(&task.id) {
                latest.usage_summary = summarize_runs_usage(&all_runs);
            }
            // A reply from an old definition must not clear errors or disable its replacement.
            if status != RunStatus::Skipped {
                latest.last_error = error;
                if disable {
                    latest.enabled = false;
                    latest.revision = latest.revision.wrapping_add(1);
                }
            }
            if let Err(err) = self.store.save_tasks(&tasks) {
                eprintln!("[scheduled-tasks] save task outcome failed: {err}");
            }
            if status != RunStatus::Skipped && disable {
                self.cancel_waiters(&task.id);
            }
        }
        Some(saved_run)
    }

    fn runs_unchecked(&self, task_id: &str) -> Result<Vec<TaskRun>, String> {
        let _runs = self.lock_runs();
        self.store.load_runs(task_id)
    }

    /// A late interrupt must never target a successor in the same conversation.
    pub fn prepare_cancel_run(
        &self,
        task_id: &str,
        run_id: &str,
        now: i64,
    ) -> Result<CancelRunAction, String> {
        // Serialize the orphan fallback with finish_run removing the active entry
        // and writing the terminal state. Release all locks before interrupting Chat.
        let _tasks = self.lock_tasks();
        self.store.check_owner()?;
        {
            let mut active = self.lock_active();
            if let Some(entry) = active.get(run_id) {
                if entry.run.task_id != task_id {
                    return Err("运行记录不属于该任务".into());
                }
                match &entry.phase {
                    SendPhase::Reserved(reservation_id) => {
                        let conversation_id = entry
                            .run
                            .conversation_id
                            .clone()
                            .ok_or("运行记录缺少目标对话")?;
                        return Ok(CancelRunAction::Interrupt {
                            conversation_id,
                            reservation_id: reservation_id.clone(),
                        });
                    }
                    SendPhase::Settling => return Err("该次运行已结束".into()),
                    SendPhase::Waiting => {}
                }
                let mut run = entry.run.clone();
                run.status = RunStatus::Skipped;
                run.skip_kind = Some(TaskSkipKind::Cancelled);
                run.error = Some(MANUAL_CANCELLED_REASON.into());
                run.finished_at = Some(now);
                let saved = self.persist_run(&run)?;
                entry.cancel.send_replace(true);
                active.remove(run_id);
                return Ok(CancelRunAction::Cancelled(saved));
            }
        }
        // Fallback for a persisted run stuck in a non-terminal state.
        let _runs = self.lock_runs();
        let mut runs = self.store.load_runs(task_id)?;
        let Some(run) = runs.iter_mut().find(|run| run.id == run_id) else {
            return Err("运行记录不存在".into());
        };
        if run.status.is_terminal() {
            return Err("该次运行已结束".into());
        }
        run.status = RunStatus::Interrupted;
        run.error = Some(MANUAL_CANCELLED_REASON.into());
        run.finished_at = Some(now);
        let updated = run.clone();
        self.store.save_runs(task_id, &runs)?;
        Ok(CancelRunAction::Cancelled(updated))
    }

    /// Caller holds the task-definition lock after a successful edit commit.
    fn cancel_waiters(&self, task_id: &str) {
        self.lock_active().retain(|_, entry| {
            if entry.run.task_id != task_id || !matches!(entry.phase, SendPhase::Waiting) {
                return true;
            }
            entry.cancel.send_replace(true);
            entry.run.status = RunStatus::Skipped;
            entry.run.skip_kind = Some(TaskSkipKind::Cancelled);
            entry.run.error = Some(CANCELLED_REASON.into());
            entry.run.finished_at = Some(now_secs());
            if let Err(err) = self.persist_run(&entry.run) {
                eprintln!("[scheduled-tasks] save cancellation failed: {err}");
            }
            false
        });
    }

    /// Only actual scheduled sends/replies suppress recursive task mutations.
    pub fn is_scheduled_conversation_busy(&self, conversation_id: &str) -> bool {
        self.lock_active().values().any(|entry| {
            matches!(entry.phase, SendPhase::Reserved(_))
                && entry.run.conversation_id.as_deref() == Some(conversation_id)
        })
    }

    pub fn notify_wake(&self) {
        self.wake.notify_one();
    }

    fn lock_tasks(&self) -> std::sync::MutexGuard<'_, Vec<ScheduledTask>> {
        self.tasks.lock().unwrap_or_else(|err| err.into_inner())
    }

    fn lock_runs(&self) -> std::sync::MutexGuard<'_, ()> {
        self.runs_lock.lock().unwrap_or_else(|err| err.into_inner())
    }

    fn lock_active(&self) -> std::sync::MutexGuard<'_, HashMap<String, ActiveRun>> {
        self.active_runs
            .lock()
            .unwrap_or_else(|err| err.into_inner())
    }
}

pub fn now_secs() -> i64 {
    chrono::Local::now().timestamp()
}

fn new_run_id() -> String {
    format!("run_{}", Uuid::new_v4())
}

#[derive(Default)]
pub struct RunFinishDetails {
    skip_kind: Option<TaskSkipKind>,
    precheck_result: Option<PrecheckResult>,
    user_message_id: Option<String>,
    assistant_message_id: Option<String>,
    output_snapshot: Option<String>,
    output_truncated: bool,
    usage: Option<TaskRunUsage>,
}

pub enum CancelRunAction {
    Cancelled(TaskRun),
    Interrupt {
        conversation_id: String,
        reservation_id: String,
    },
}

fn summarize_runs_usage(runs: &[TaskRun]) -> TaskUsageSummary {
    let mut summary = TaskUsageSummary::default();
    for run in runs {
        let Some(usage) = run.usage.as_ref() else {
            continue;
        };
        let tokens = usage.total_tokens.or_else(|| {
            usage
                .input_tokens
                .zip(usage.output_tokens)
                .map(|(a, b)| a.saturating_add(b))
        });
        if let Some(tokens) = tokens {
            summary.known_runs += 1;
            summary.total_tokens = summary.total_tokens.saturating_add(tokens);
        } else if usage.cost_usd.is_some() {
            summary.known_runs += 1;
        }
        if let Some(cost) = usage
            .cost_usd
            .filter(|cost| cost.is_finite() && *cost >= 0.0)
        {
            summary.priced_runs += 1;
            summary.cost_usd += cost;
        }
    }
    summary
}

pub fn clean_selection(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

pub struct ValidInput {
    pub name: String,
    pub prompt: String,
    pub schedule: ScheduleRule,
    pub enabled: bool,
    pub next_run_at: Option<i64>,
    pub missed_run_grace_minutes: Option<u32>,
    pub precheck: Option<TaskPrecheck>,
}

/// Everything about a task except its conversation; checked before a new
/// conversation is created so a bad schedule never leaves an orphan behind.
pub fn validate_input(input: &ScheduledTaskInput, now: i64) -> Result<ValidInput, String> {
    let prompt = input.prompt.trim().to_string();
    if prompt.is_empty() {
        return Err("提示词不能为空".into());
    }
    let name = match input.name.trim() {
        "" => prompt.chars().take(24).collect(),
        name => name.to_string(),
    };
    let schedule = normalize_schedule(input.schedule.clone(), now)?;
    let enabled = input.enabled.unwrap_or(true);
    let next_run_at = rule::next_after(&schedule, now)?;
    if next_run_at.is_none() && enabled && !schedule.is_event_driven() {
        return Err("计划时间已过，请选择将来的时间".into());
    }
    if let Some(grace) = input.missed_run_grace_minutes {
        if grace > MAX_GRACE_MINUTES {
            return Err(format!("漏跑宽限期不能超过 {MAX_GRACE_MINUTES} 分钟"));
        }
    }
    let precheck = input.precheck.as_ref().and_then(|spec| {
        let command = spec.command.trim().to_string();
        if command.is_empty() {
            None
        } else {
            Some(TaskPrecheck {
                command,
                timeout_seconds: if spec.timeout_seconds == 0 {
                    DEFAULT_PRECHECK_TIMEOUT_SECS
                } else {
                    spec.timeout_seconds.clamp(1, MAX_PRECHECK_TIMEOUT_SECS)
                },
            })
        }
    });
    Ok(ValidInput {
        name,
        prompt,
        schedule,
        enabled,
        next_run_at,
        missed_run_grace_minutes: input.missed_run_grace_minutes,
        precheck,
    })
}

pub fn normalize_schedule(schedule: ScheduleRule, now: i64) -> Result<ScheduleRule, String> {
    rule::validate(&schedule)?;
    Ok(match schedule {
        ScheduleRule::Interval { minutes, anchor_at } => ScheduleRule::Interval {
            minutes,
            anchor_at: Some(anchor_at.unwrap_or(now + i64::from(minutes) * 60)),
        },
        ScheduleRule::Weekly {
            mut weekdays,
            hour,
            minute,
        } => {
            weekdays.sort_unstable();
            weekdays.dedup();
            ScheduleRule::Weekly {
                weekdays,
                hour,
                minute,
            }
        }
        ScheduleRule::Monthly {
            mut days,
            hour,
            minute,
        } => {
            days.sort_unstable();
            days.dedup();
            ScheduleRule::Monthly { days, hour, minute }
        }
        ScheduleRule::Cron { expr } => ScheduleRule::Cron {
            expr: expr.split_whitespace().collect::<Vec<_>>().join(" "),
        },
        ScheduleRule::Webhook { filters } => ScheduleRule::Webhook {
            filters: filters
                .into_iter()
                .map(|mut f| {
                    f.source = f.source.trim().to_string();
                    f
                })
                .collect(),
        },
        ScheduleRule::FileWatch {
            path,
            patterns,
            debounce_seconds,
            recursive,
        } => {
            let mut normalized_patterns = Vec::with_capacity(patterns.len());
            for pat in patterns {
                let trimmed = pat.trim().to_string();
                if !trimmed.is_empty() && !normalized_patterns.contains(&trimmed) {
                    normalized_patterns.push(trimmed);
                }
            }
            ScheduleRule::FileWatch {
                path: path.trim().to_string(),
                patterns: normalized_patterns,
                debounce_seconds,
                recursive,
            }
        }
        other => other,
    })
}

pub fn preview(schedule: &ScheduleRule) -> Result<Vec<i64>, String> {
    let now = now_secs();
    let schedule = normalize_schedule(schedule.clone(), now)?;
    rule::preview(&schedule, now, 5)
}

pub enum PrecheckStep {
    Passed(PrecheckResult),
    Skipped {
        result: PrecheckResult,
        reason: String,
    },
    Cancelled,
}

pub fn truncate_tail_chars(text: &str, max_chars: usize) -> (String, bool) {
    let total = text.chars().count();
    if total <= max_chars {
        return (text.to_string(), false);
    }
    let tail: String = text.chars().skip(total - max_chars).collect();
    (tail, true)
}

pub fn truncate_head_bytes(text: &str, max_bytes: usize) -> (String, bool) {
    if text.len() <= max_bytes {
        return (text.to_string(), false);
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    (text[..end].to_string(), true)
}

#[cfg(any(test, feature = "test-support"))]
pub fn start_running_job_for_test(svc: &ScheduledTasks) -> (ScheduledTask, TaskRun) {
    let task = svc
        .save(
            ScheduledTaskInput {
                id: None,
                name: "日报".into(),
                prompt: "总结今天的进展".into(),
                schedule: ScheduleRule::Daily { hour: 9, minute: 0 },
                target: TaskTarget::Conversation {
                    conversation_id: "conv_1".into(),
                },
                enabled: Some(true),
                missed_run_grace_minutes: None,
                precheck: None,
                provider_id_override: None,
                model_override: None,
                thinking_level_override: None,
                silent_on_no_change: None,
            },
            TaskSource::User,
            1_000,
        )
        .unwrap();
    let (run, _) = svc
        .queue_run(&task, RunTrigger::Manual, None, 1_010)
        .unwrap();
    assert!(svc.begin_send(&task, &run.id, "test-reservation", || false));
    svc.mark_running(&run.id, 1_011).unwrap();
    (task, run)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn service_in(dir: &std::path::Path) -> ScheduledTasks {
        ScheduledTasks::load(dir.to_path_buf()).unwrap()
    }

    pub(super) fn input(schedule: ScheduleRule) -> ScheduledTaskInput {
        ScheduledTaskInput {
            id: None,
            name: "日报".into(),
            prompt: "总结今天的进展".into(),
            schedule,
            target: TaskTarget::Conversation {
                conversation_id: "conv_1".into(),
            },
            enabled: None,
            missed_run_grace_minutes: None,
            precheck: None,
            provider_id_override: None,
            model_override: None,
            thinking_level_override: None,
            silent_on_no_change: None,
        }
    }

    #[test]
    fn scheduled_turn_overrides_round_trip_and_legacy_tasks_default() {
        use serde_json::{json, Value};

        let dir = tempfile::tempdir().unwrap();
        let svc = service_in(dir.path());
        let draft = json!({
            "name": "Overview",
            "prompt": "Check stock",
            "schedule": {"kind": "webhook"},
            "target": {"kind": "conversation", "conversationId": "conv_1"},
            "providerIdOverride": " low-cost ",
            "modelOverride": " gpt-5-mini ",
            "thinkingLevelOverride": "low",
            "silentOnNoChange": true
        });
        let saved = svc
            .save(
                serde_json::from_value(draft.clone()).unwrap(),
                TaskSource::User,
                1_000,
            )
            .unwrap();
        drop(svc);
        let reopened = service_in(dir.path());
        let wire = serde_json::to_value(reopened.get(&saved.id).unwrap()).unwrap();
        assert_eq!(wire["providerIdOverride"], "low-cost");
        assert_eq!(wire["modelOverride"], "gpt-5-mini");
        assert_eq!(wire["thinkingLevelOverride"], "low");
        assert_eq!(wire["silentOnNoChange"], true);

        let mut legacy = wire;
        for key in [
            "providerIdOverride",
            "modelOverride",
            "thinkingLevelOverride",
            "silentOnNoChange",
        ] {
            legacy.as_object_mut().unwrap().remove(key);
        }
        let legacy: ScheduledTask = serde_json::from_value(legacy).unwrap();
        assert_eq!(legacy.provider_id_override, None);
        assert_eq!(legacy.model_override, None);
        assert_eq!(legacy.thinking_level_override, None);
        assert!(!legacy.silent_on_no_change);

        let mut edit = draft;
        edit["id"] = json!(saved.id);
        edit["providerIdOverride"] = Value::Null;
        edit["modelOverride"] = Value::Null;
        edit["thinkingLevelOverride"] = json!("unsupported");
        edit["silentOnNoChange"] = json!(false);
        let edited = reopened
            .save(
                serde_json::from_value(edit).unwrap(),
                TaskSource::User,
                1_001,
            )
            .unwrap();
        assert_eq!(edited.provider_id_override, None);
        assert_eq!(edited.model_override, None);
        assert_eq!(edited.thinking_level_override, None);
        assert!(!edited.silent_on_no_change);
    }

    #[test]
    fn consecutive_no_change_runs_keep_each_usage_receipt() {
        let dir = tempfile::tempdir().unwrap();
        let svc = service_in(dir.path());
        let task = svc
            .save(
                input(ScheduleRule::Once { at: 2_000 }),
                TaskSource::User,
                1_000,
            )
            .unwrap();
        for (now, tokens) in [(1_100, 31), (1_300, 46)] {
            let (active, _cancel) = svc.queue_run(&task, RunTrigger::Manual, None, now).unwrap();
            assert!(svc.begin_send(&task, &active.id, "test-reservation", || false));
            svc.mark_running(&active.id, now).unwrap();
            let finished = svc
                .finish_run(
                    &task,
                    &active.id,
                    RunStatus::Skipped,
                    None,
                    false,
                    now + 1,
                    RunFinishDetails {
                        skip_kind: Some(TaskSkipKind::NoChange),
                        output_snapshot: Some("NO_CHANGE".into()),
                        usage: Some(TaskRunUsage {
                            total_tokens: Some(tokens),
                            ..Default::default()
                        }),
                        ..Default::default()
                    },
                )
                .unwrap();
            assert_eq!(
                serde_json::to_value(finished).unwrap()["skipKind"],
                "noChange"
            );
        }
        drop(svc);
        let reopened = service_in(dir.path());
        let runs = reopened.runs(&task.id).unwrap();
        assert_eq!(runs.len(), 2);
        assert!(runs.iter().all(|run| run.status == RunStatus::Skipped
            && run.skip_kind == Some(TaskSkipKind::NoChange)
            && run.output_snapshot.as_deref() == Some("NO_CHANGE")));
        let summary = reopened.get(&task.id).unwrap().usage_summary;
        assert_eq!((summary.known_runs, summary.total_tokens), (2, 77));
    }

    #[test]
    fn scoped_edits_cannot_overwrite_newer_edits_or_a_rebound_task() {
        let dir = tempfile::tempdir().unwrap();
        let svc = service_in(dir.path());
        let mut edit = input(ScheduleRule::Once { at: 2_000 });
        let old = svc.save(edit.clone(), TaskSource::User, 1_000).unwrap();
        edit.id = Some(old.id.clone());
        let mut newer = edit.clone();
        newer.name = "Edited by the user".into();
        let current = svc.save(newer.clone(), TaskSource::User, 1_100).unwrap();
        assert!(svc
            .save_checked(edit.clone(), TaskSource::User, 1_100, Some(&old))
            .is_err());
        assert_eq!(svc.get(&old.id).unwrap().name, newer.name);

        newer.target = TaskTarget::Conversation {
            conversation_id: "conv_2".into(),
        };
        svc.save(newer, TaskSource::User, 1_100).unwrap();
        assert_eq!(
            svc.save_checked(edit, TaskSource::User, 1_100, Some(&current))
                .unwrap_err(),
            TASK_NOT_BOUND
        );
        assert_eq!(
            svc.delete_checked(&old.id, Some("conv_1")).unwrap_err(),
            TASK_NOT_BOUND
        );
        assert_eq!(svc.get(&old.id).unwrap().conversation_id, "conv_2");
    }

    #[test]
    fn task_rebind_can_retry_a_failed_save_without_losing_the_target_or_queue() {
        let dir = tempfile::tempdir().unwrap();
        let svc = service_in(dir.path());
        let task = svc
            .save(
                input(ScheduleRule::Once { at: 2_000 }),
                TaskSource::User,
                1_000,
            )
            .unwrap();
        let (run, _cancel) = svc
            .queue_run(&task, RunTrigger::Manual, None, 1_000)
            .unwrap();

        let path = dir.path().join("tasks.json");
        let backup = dir.path().join("tasks-original.json");
        std::fs::rename(&path, &backup).unwrap();
        std::fs::create_dir(&path).unwrap();

        assert!(svc.rebind_targets("conv_1", "conv_2", 1_100).is_err());
        assert_eq!(svc.get(&task.id).unwrap().conversation_id, "conv_1");
        assert_eq!(svc.runs(&task.id).unwrap()[0].status, RunStatus::Queued);

        std::fs::remove_dir(&path).unwrap();
        std::fs::rename(&backup, &path).unwrap();
        assert_eq!(
            svc.rebind_targets("conv_1", "conv_2", 1_100).unwrap(),
            [task.id.clone()]
        );
        assert!(svc
            .rebind_targets("conv_1", "conv_2", 1_100)
            .unwrap()
            .is_empty());
        let reopened = service_in(dir.path());
        let rebound = reopened.get(&task.id).unwrap();
        assert_eq!(rebound.conversation_id, "conv_2");
        assert_eq!(rebound.next_run_at, task.next_run_at);
        assert_eq!(rebound.enabled, task.enabled);
        let runs = reopened.runs(&task.id).unwrap();
        assert_eq!(runs[0].id, run.id);
        assert_eq!(runs[0].skip_kind, Some(TaskSkipKind::Cancelled));
    }

    #[test]
    fn due_task_fires_once_and_advances() {
        let dir = tempfile::tempdir().unwrap();
        let svc = service_in(dir.path());
        let task = svc
            .save(
                input(ScheduleRule::Interval {
                    minutes: 10,
                    anchor_at: None,
                }),
                TaskSource::User,
                1_000,
            )
            .unwrap();
        assert_eq!(task.next_run_at, Some(1_600));

        let (fires, missed) = svc.claim_due(1_599);
        assert!(fires.is_empty() && missed.is_empty());

        let (fires, missed) = svc.claim_due(1_610);
        assert_eq!(fires.len(), 1);
        assert_eq!(fires[0].scheduled_at, 1_600);
        assert!(missed.is_empty());
        assert_eq!(svc.get(&task.id).unwrap().next_run_at, Some(2_200));
        assert!(
            svc.claim_due(1_620).0.is_empty(),
            "the same slot must not fire twice"
        );
    }

    #[test]
    fn long_missed_slot_is_recorded_as_skipped_not_sent() {
        let dir = tempfile::tempdir().unwrap();
        let svc = service_in(dir.path());
        let task = svc
            .save(
                input(ScheduleRule::Once { at: 5_000 }),
                TaskSource::User,
                1_000,
            )
            .unwrap();

        let grace_secs = i64::from(task.missed_run_grace_minutes) * 60;
        let (fires, missed) = svc.claim_due(5_000 + grace_secs + 1);
        assert!(fires.is_empty());
        assert_eq!(missed.len(), 1);
        assert_eq!(missed[0].status, RunStatus::Skipped);
        assert_eq!(missed[0].skip_kind, Some(TaskSkipKind::Missed));
        let task = svc.get(&task.id).unwrap();
        assert_eq!(task.status, TaskStatus::Completed);
        assert_eq!(task.next_run_at, None);
        assert_eq!(task.last_run_status, Some(RunStatus::Skipped));
        assert_eq!(svc.runs(&task.id).unwrap().len(), 1);
    }

    #[test]
    fn paused_bot_blocks_waiting_automatic_runs_but_allows_manual_send() {
        use crate::bots::types::{BotCreateInput, BotUpdateInput};

        let dir = tempfile::tempdir().unwrap();
        let svc = service_in(dir.path());
        let bots = crate::bots::Bots::load(dir.path().join("bots")).unwrap();
        let (bot, _) = bots
            .store
            .create_bot(BotCreateInput {
                name: "Scheduler".into(),
                ..Default::default()
            })
            .unwrap();
        let runs: Vec<_> = [
            RunTrigger::Schedule,
            RunTrigger::Webhook,
            RunTrigger::FileWatch,
            RunTrigger::Manual,
        ]
        .into_iter()
        .map(|trigger| {
            let task = svc
                .save(
                    input(ScheduleRule::Once { at: 2_000 }),
                    TaskSource::User,
                    1_000,
                )
                .unwrap();
            let (run, _) = svc.queue_run(&task, trigger, None, 1_010).unwrap();
            (task, run)
        })
        .collect();
        bots.store
            .update_bot(
                &bot.id,
                BotUpdateInput {
                    paused: Some(true),
                    ..Default::default()
                },
            )
            .unwrap();
        let paused = || bots.store.get_bot(&bot.id).ok().is_some_and(|b| b.paused);
        for (task, run) in runs {
            assert_eq!(
                svc.begin_send(&task, &run.id, "test-reservation", paused),
                run.trigger == RunTrigger::Manual
            );
        }
    }

    #[test]
    fn paused_task_does_not_fire_and_resumes_from_now() {
        let dir = tempfile::tempdir().unwrap();
        let svc = service_in(dir.path());
        let task = svc
            .save(
                input(ScheduleRule::Interval {
                    minutes: 10,
                    anchor_at: Some(1_600),
                }),
                TaskSource::User,
                1_000,
            )
            .unwrap();
        svc.set_enabled(&task.id, false, 1_100).unwrap();
        assert!(svc.claim_due(1_700).0.is_empty());

        let resumed = svc.set_enabled(&task.id, true, 5_000).unwrap();
        assert_eq!(resumed.next_run_at, Some(5_200));
    }

    #[test]
    fn past_one_shot_cannot_be_saved_enabled() {
        let dir = tempfile::tempdir().unwrap();
        let svc = service_in(dir.path());
        assert!(svc
            .save(
                input(ScheduleRule::Once { at: 500 }),
                TaskSource::User,
                1_000
            )
            .is_err());
    }

    #[test]
    fn edit_keeps_counters_and_restart_interrupts_inflight_runs() {
        let dir = tempfile::tempdir().unwrap();
        let svc = service_in(dir.path());
        let task = svc
            .save(
                input(ScheduleRule::Daily { hour: 9, minute: 0 }),
                TaskSource::User,
                1_000,
            )
            .unwrap();
        let (run, _) = svc
            .queue_run(&task, RunTrigger::Manual, None, 1_010)
            .unwrap();
        assert!(svc.begin_send(&task, &run.id, "test-reservation", || false));
        svc.mark_running(&run.id, 1_011).unwrap();
        let mut edit = input(ScheduleRule::Daily {
            hour: 10,
            minute: 0,
        });
        edit.id = Some(task.id.clone());
        let edited = svc.save(edit, TaskSource::User, 1_020).unwrap();
        assert_eq!(edited.run_count, 1);
        assert_eq!(edited.created_at, 1_000);

        let reloaded = service_in(dir.path());
        assert_eq!(reloaded.list().len(), 1);
        assert_eq!(
            reloaded.runs(&task.id).unwrap()[0].status,
            RunStatus::Interrupted
        );
    }

    #[test]
    fn user_authored_schedules_keep_path_and_cli_prompts() {
        let mut draft = input(ScheduleRule::webhook());
        for prompt in ["/var/log/app.log 里今天有哪些错误？", "请执行 /review"] {
            draft.prompt = prompt.into();
            assert_eq!(validate_input(&draft, 1_000).unwrap().prompt, prompt);
        }
    }

    #[test]
    fn service_only_saves_tasks_bound_to_a_conversation() {
        let dir = tempfile::tempdir().unwrap();
        let svc = service_in(dir.path());
        let mut unresolved = input(ScheduleRule::Daily { hour: 9, minute: 0 });
        unresolved.target = TaskTarget::NewConversation {
            agent_runtime: None,
            provider_id: None,
            model: None,
            project_id: None,
            thinking_level: None,
        };
        assert!(svc.save(unresolved, TaskSource::User, 1_000).is_err());
        assert!(svc.list().is_empty());
    }
    #[test]
    fn failed_schedule_save_must_not_activate_task() {
        let dir = tempfile::tempdir().unwrap();
        let service = service_in(dir.path());
        // A directory at the destination deterministically fails the atomic rename.
        std::fs::create_dir(dir.path().join("tasks.json")).unwrap();
        let result = service.save(
            ScheduledTaskInput {
                id: None,
                name: "failed task".into(),
                prompt: "must not run".into(),
                schedule: ScheduleRule::Interval {
                    minutes: 1,
                    anchor_at: Some(1060),
                },
                target: TaskTarget::Conversation {
                    conversation_id: "conv_test".into(),
                },
                enabled: Some(true),
                missed_run_grace_minutes: None,
                precheck: None,
                provider_id_override: None,
                model_override: None,
                thinking_level_override: None,
                silent_on_no_change: None,
            },
            TaskSource::User,
            1000,
        );
        assert!(result.is_err());
        assert!(
            service.list().is_empty(),
            "failed save left an enabled task in memory: {:?}",
            service.list()
        );
    }

    #[test]
    fn failed_task_edits_leave_committed_state_and_allow_retry() {
        let dir = tempfile::tempdir().unwrap();
        let svc = service_in(dir.path());
        let task = svc
            .save(
                input(ScheduleRule::Once { at: 2000 }),
                TaskSource::User,
                1000,
            )
            .unwrap();
        let before = serde_json::to_value(svc.list()).unwrap();
        let path = dir.path().join("tasks.json");
        let backup = dir.path().join("committed.json");
        std::fs::rename(&path, &backup).unwrap();
        std::fs::create_dir(&path).unwrap();
        let mut edit = input(ScheduleRule::Once { at: 3000 });
        edit.id = Some(task.id.clone());
        edit.prompt = "new prompt".into();
        assert!(svc.save(edit.clone(), TaskSource::User, 1100).is_err());
        assert!(svc.set_enabled(&task.id, false, 1100).is_err());
        assert!(svc.delete(&task.id).is_err());
        assert!(svc.claim_due(2000).0.is_empty());
        assert_eq!(serde_json::to_value(svc.list()).unwrap(), before);
        std::fs::remove_dir(&path).unwrap();
        std::fs::rename(&backup, &path).unwrap();
        assert_eq!(
            serde_json::to_value(service_in(dir.path()).list()).unwrap(),
            before
        );
        svc.save(edit, TaskSource::User, 1100).unwrap();
        assert_eq!(
            service_in(dir.path()).get(&task.id).unwrap().prompt,
            "new prompt"
        );
        svc.set_enabled(&task.id, false, 1200).unwrap();
        assert!(!service_in(dir.path()).get(&task.id).unwrap().enabled);
        svc.delete(&task.id).unwrap();
        assert!(service_in(dir.path()).list().is_empty());
    }

    #[test]
    fn old_completion_keeps_the_next_waiter_and_busy_guard() {
        let dir = tempfile::tempdir().unwrap();
        let svc = service_in(dir.path());
        let task = svc
            .save(
                input(ScheduleRule::Daily { hour: 9, minute: 0 }),
                TaskSource::User,
                1000,
            )
            .unwrap();
        let (first, _) = svc
            .queue_run(&task, RunTrigger::Manual, None, 1010)
            .unwrap();
        assert!(!svc.is_scheduled_conversation_busy("conv_1"));
        assert!(svc.begin_send(&task, &first.id, "test-reservation", || false));
        svc.mark_running(&first.id, 1011).unwrap();
        let (second, _) = svc
            .queue_run(&task, RunTrigger::Manual, None, 1012)
            .unwrap();
        assert_eq!(svc.snapshot().live_runs.len(), 2);
        svc.finish_run(
            &task,
            &first.id,
            RunStatus::Succeeded,
            None,
            false,
            1013,
            RunFinishDetails::default(),
        )
        .unwrap();
        assert!(!svc.is_scheduled_conversation_busy("conv_1"));
        let (duplicate, receiver) = svc
            .queue_run(&task, RunTrigger::Manual, None, 1014)
            .unwrap();
        assert!(receiver.is_none());
        assert_eq!(duplicate.status, RunStatus::Skipped);
        assert_eq!(svc.snapshot().live_runs[0].id, second.id);
        assert!(svc.begin_send(&task, &second.id, "test-reservation", || false));
        assert!(svc.is_scheduled_conversation_busy("conv_1"));
    }

    #[test]
    fn pausing_cancels_waiters_but_preserves_an_admitted_send() {
        let dir = tempfile::tempdir().unwrap();
        let svc = service_in(dir.path());
        let task = svc
            .save(
                input(ScheduleRule::Daily { hour: 9, minute: 0 }),
                TaskSource::User,
                1000,
            )
            .unwrap();
        let (running, _) = svc
            .queue_run(&task, RunTrigger::Manual, None, 1010)
            .unwrap();
        assert!(svc.begin_send(&task, &running.id, "test-reservation", || false));
        svc.mark_running(&running.id, 1011).unwrap();
        let (waiting, receiver) = svc
            .queue_run(&task, RunTrigger::Manual, None, 1012)
            .unwrap();
        svc.set_enabled(&task.id, false, 1013).unwrap();
        assert!(*receiver.unwrap().borrow());
        assert!(!svc.begin_send(&task, &waiting.id, "test-reservation", || false));
        assert_eq!(svc.snapshot().live_runs[0].id, running.id);
        assert_eq!(svc.runs(&task.id).unwrap()[0].status, RunStatus::Skipped);
        svc.finish_run(
            &task,
            &running.id,
            RunStatus::Succeeded,
            None,
            false,
            1014,
            RunFinishDetails::default(),
        )
        .unwrap();
        assert!(svc.snapshot().live_runs.is_empty());
        assert!(!svc.get(&task.id).unwrap().enabled);
    }

    #[test]
    fn editing_cancels_old_snapshot_even_when_edit_timestamps_match() {
        let dir = tempfile::tempdir().unwrap();
        let svc = service_in(dir.path());
        let task = svc
            .save(
                input(ScheduleRule::Daily { hour: 9, minute: 0 }),
                TaskSource::User,
                1000,
            )
            .unwrap();
        let (waiting, receiver) = svc
            .queue_run(&task, RunTrigger::Manual, None, 1000)
            .unwrap();
        let mut edit = input(task.schedule.clone());
        edit.id = Some(task.id.clone());
        edit.prompt = "new prompt".into();
        edit.target = TaskTarget::Conversation {
            conversation_id: "conv_2".into(),
        };
        let updated = svc.save(edit, TaskSource::User, 1000).unwrap();
        assert!(*receiver.unwrap().borrow());
        assert!(!svc.begin_send(&task, &waiting.id, "test-reservation", || false));
        assert!(svc
            .queue_run(&task, RunTrigger::Manual, None, 1000)
            .is_err());
        let (new_run, _) = svc
            .queue_run(&updated, RunTrigger::Manual, None, 1000)
            .unwrap();
        assert_eq!(new_run.conversation_id.as_deref(), Some("conv_2"));
        assert!(svc.begin_send(&updated, &new_run.id, "test-reservation", || false));
        assert!(svc.is_scheduled_conversation_busy("conv_2"));
        assert!(!svc.is_scheduled_conversation_busy("conv_1"));
    }

    #[test]
    fn deletion_cancels_waiters_and_late_completion_cannot_recreate_history() {
        let dir = tempfile::tempdir().unwrap();
        let svc = service_in(dir.path());
        let task = svc
            .save(
                input(ScheduleRule::Daily { hour: 9, minute: 0 }),
                TaskSource::User,
                1000,
            )
            .unwrap();
        let (running, _) = svc
            .queue_run(&task, RunTrigger::Manual, None, 1010)
            .unwrap();
        assert!(svc.begin_send(&task, &running.id, "test-reservation", || false));
        svc.mark_running(&running.id, 1011).unwrap();
        let (waiting, receiver) = svc
            .queue_run(&task, RunTrigger::Manual, None, 1012)
            .unwrap();
        svc.delete(&task.id).unwrap();
        assert!(*receiver.unwrap().borrow());
        assert!(!svc.begin_send(&task, &waiting.id, "test-reservation", || false));
        assert!(svc.is_scheduled_conversation_busy("conv_1"));
        assert!(svc
            .finish_run(
                &task,
                &running.id,
                RunStatus::Succeeded,
                None,
                false,
                1013,
                RunFinishDetails::default(),
            )
            .is_none());
        svc.record_run(&running);
        assert!(!svc.is_scheduled_conversation_busy("conv_1"));
        assert!(svc.snapshot().tasks.is_empty());
        assert!(svc.snapshot().live_runs.is_empty());
        assert!(!dir
            .path()
            .join("runs")
            .join(format!("{}.json", task.id))
            .exists());
    }

    #[test]
    fn failed_pause_or_edit_does_not_cancel_committed_waiter() {
        let dir = tempfile::tempdir().unwrap();
        let svc = service_in(dir.path());
        let task = svc
            .save(
                input(ScheduleRule::Daily { hour: 9, minute: 0 }),
                TaskSource::User,
                1000,
            )
            .unwrap();
        let (waiting, receiver) = svc
            .queue_run(&task, RunTrigger::Manual, None, 1010)
            .unwrap();
        let path = dir.path().join("tasks.json");
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert!(svc.set_enabled(&task.id, false, 1011).is_err());
        assert!(svc.delete(&task.id).is_err());
        assert!(!*receiver.unwrap().borrow());
        assert!(svc.begin_send(&task, &waiting.id, "test-reservation", || false));
        assert_eq!(svc.runs(&task.id).unwrap()[0].status, RunStatus::Queued);
    }

    #[test]
    fn old_reply_completion_does_not_disable_an_edited_binding() {
        let dir = tempfile::tempdir().unwrap();
        let svc = service_in(dir.path());
        let task = svc
            .save(
                input(ScheduleRule::Daily { hour: 9, minute: 0 }),
                TaskSource::User,
                1000,
            )
            .unwrap();
        let (run, _) = svc
            .queue_run(&task, RunTrigger::Manual, None, 1010)
            .unwrap();
        assert!(svc.begin_send(&task, &run.id, "test-reservation", || false));
        svc.mark_running(&run.id, 1011).unwrap();
        svc.end_send(&run.id);
        // The next user turn can mutate schedules before outcome persistence completes.
        assert!(!svc.is_scheduled_conversation_busy("conv_1"));
        let mut edit = input(task.schedule.clone());
        edit.id = Some(task.id.clone());
        edit.target = TaskTarget::Conversation {
            conversation_id: "conv_2".into(),
        };
        svc.save(edit, TaskSource::User, 1012).unwrap();
        svc.finish_run(
            &task,
            &run.id,
            RunStatus::Failed,
            Some("old binding deleted".into()),
            true,
            1013,
            RunFinishDetails::default(),
        )
        .unwrap();
        let latest = svc.get(&task.id).unwrap();
        assert!(latest.enabled);
        assert_eq!(latest.last_error, None);
        assert_eq!(latest.conversation_id, "conv_2");
        assert_eq!(svc.runs(&task.id).unwrap()[0].status, RunStatus::Failed);
    }

    #[test]
    fn deleted_binding_failure_cancels_the_next_waiter() {
        let dir = tempfile::tempdir().unwrap();
        let svc = service_in(dir.path());
        let task = svc
            .save(
                input(ScheduleRule::Daily { hour: 9, minute: 0 }),
                TaskSource::User,
                1000,
            )
            .unwrap();
        let (running, _) = svc
            .queue_run(&task, RunTrigger::Manual, None, 1010)
            .unwrap();
        assert!(svc.begin_send(&task, &running.id, "test-reservation", || false));
        svc.mark_running(&running.id, 1011).unwrap();
        let (waiting, receiver) = svc
            .queue_run(&task, RunTrigger::Schedule, Some(1012), 1012)
            .unwrap();
        svc.finish_run(
            &task,
            &running.id,
            RunStatus::Failed,
            Some("binding deleted".into()),
            true,
            1013,
            RunFinishDetails::default(),
        )
        .unwrap();
        assert!(*receiver.unwrap().borrow());
        assert!(!svc.begin_send(&task, &waiting.id, "test-reservation", || false));
        assert!(!svc.get(&task.id).unwrap().enabled);
        assert!(svc.snapshot().live_runs.is_empty());
        assert_eq!(svc.runs(&task.id).unwrap()[0].status, RunStatus::Skipped);
    }

    #[test]
    fn custom_grace_window_catches_up_within_limit_and_folds_repeated_misses() {
        let dir = tempfile::tempdir().unwrap();
        let svc = service_in(dir.path());
        let mut draft = input(ScheduleRule::Interval {
            minutes: 10,
            anchor_at: Some(2_000),
        });
        draft.missed_run_grace_minutes = Some(60);
        let task = svc.save(draft, TaskSource::User, 1_000).unwrap();
        assert_eq!(task.missed_run_grace_minutes, 60);

        // 45 minutes late is within 60-minute grace -> fires once.
        let (fires, missed) = svc.claim_due(2_000 + 45 * 60);
        assert_eq!(fires.len(), 1);
        assert!(missed.is_empty());

        // Jump far past the next slot twice -> consecutive missed runs fold into one row.
        let next_due = svc.get(&task.id).unwrap().next_run_at.unwrap();
        let (fires, missed1) = svc.claim_due(next_due + 90 * 60);
        assert!(fires.is_empty());
        assert_eq!(missed1.len(), 1);
        assert_eq!(missed1[0].occurrence_count, 1);

        let next_due2 = svc.get(&task.id).unwrap().next_run_at.unwrap();
        let (fires, missed2) = svc.claim_due(next_due2 + 90 * 60);
        assert!(fires.is_empty());
        assert_eq!(missed2.len(), 1);
        assert_eq!(missed2[0].occurrence_count, 2);
        assert_eq!(missed2[0].last_occurrence_at, Some(next_due2));
        assert_eq!(svc.runs(&task.id).unwrap().len(), 1);
    }

    #[test]
    fn legacy_task_json_defaults_grace_to_five_minutes() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("tasks.json"),
            r#"[{
              "id": "sched_legacy",
              "name": "旧任务",
              "prompt": "汇报",
              "schedule": {"kind": "once", "at": 5000},
              "conversationId": "conv_1",
              "enabled": true,
              "status": "active",
              "nextRunAt": 5000,
              "lastRunAt": null,
              "runCount": 0,
              "lastError": null,
              "source": "user",
              "createdAt": 1000,
              "updatedAt": 1000
            }]"#,
        )
        .unwrap();
        let svc = service_in(dir.path());
        let task = svc.get("sched_legacy").unwrap();
        assert_eq!(task.missed_run_grace_minutes, 5);
        assert_eq!(task.last_run_status, None);
        assert_eq!(task.precheck, None);
    }

    #[test]
    fn cancel_run_cancels_queued_and_signals_interrupt_for_sending() {
        let dir = tempfile::tempdir().unwrap();
        let svc = service_in(dir.path());
        let task = svc
            .save(
                input(ScheduleRule::Daily { hour: 9, minute: 0 }),
                TaskSource::User,
                1_000,
            )
            .unwrap();
        let (queued, rx) = svc
            .queue_run(&task, RunTrigger::Manual, None, 1_010)
            .unwrap();
        match svc.prepare_cancel_run(&task.id, &queued.id, 1_011).unwrap() {
            CancelRunAction::Cancelled(run) => {
                assert_eq!(run.status, RunStatus::Skipped);
                assert_eq!(run.skip_kind, Some(TaskSkipKind::Cancelled));
            }
            CancelRunAction::Interrupt { .. } => panic!("expected direct cancel"),
        }
        assert!(*rx.unwrap().borrow());

        let (running, _) = svc
            .queue_run(&task, RunTrigger::Manual, None, 1_020)
            .unwrap();
        assert!(svc.begin_send(&task, &running.id, "test-reservation", || false));
        svc.mark_running(&running.id, 1_021).unwrap();
        match svc
            .prepare_cancel_run(&task.id, &running.id, 1_022)
            .unwrap()
        {
            CancelRunAction::Interrupt {
                conversation_id,
                reservation_id,
            } => {
                assert_eq!(conversation_id, "conv_1");
                assert_eq!(reservation_id, "test-reservation");
            }
            CancelRunAction::Cancelled(_) => panic!("expected interrupt action"),
        }
    }

    #[test]
    fn usage_summary_and_dashboard_counts_track_completed_and_deleted_runs() {
        let dir = tempfile::tempdir().unwrap();
        let svc = service_in(dir.path());
        let task = svc
            .save(
                input(ScheduleRule::Daily { hour: 9, minute: 0 }),
                TaskSource::User,
                1_000,
            )
            .unwrap();
        let now = 100_000;
        let (run1, _) = svc
            .queue_run(&task, RunTrigger::Manual, None, now - 1_000)
            .unwrap();
        assert!(svc.begin_send(&task, &run1.id, "test-reservation", || false));
        svc.mark_running(&run1.id, now - 1_000).unwrap();
        svc.finish_run(
            &task,
            &run1.id,
            RunStatus::Succeeded,
            None,
            false,
            now - 990,
            RunFinishDetails {
                output_snapshot: Some("All green".into()),
                usage: Some(TaskRunUsage {
                    input_tokens: Some(100),
                    output_tokens: Some(50),
                    total_tokens: Some(150),
                    cost_usd: Some(0.012),
                }),
                ..Default::default()
            },
        )
        .unwrap();

        let (run2, _) = svc
            .queue_run(&task, RunTrigger::Manual, None, now - 500)
            .unwrap();
        assert!(svc.begin_send(&task, &run2.id, "test-reservation", || false));
        svc.mark_running(&run2.id, now - 500).unwrap();
        svc.finish_run(
            &task,
            &run2.id,
            RunStatus::Failed,
            Some("boom".into()),
            false,
            now - 495,
            RunFinishDetails::default(),
        )
        .unwrap();

        let updated = svc.get(&task.id).unwrap();
        assert_eq!(updated.last_run_status, Some(RunStatus::Failed));
        assert_eq!(updated.usage_summary.total_tokens, 150);
        assert_eq!(updated.usage_summary.priced_runs, 1);
        assert!((updated.usage_summary.cost_usd - 0.012).abs() < 1e-9);

        let dash = svc.runs_dashboard(50, now).unwrap();
        assert_eq!(dash.counts.successful_24h, 1);
        assert_eq!(dash.counts.failed_24h, 1);
        assert_eq!(dash.counts.successful_7d, 1);
        assert_eq!(dash.counts.failed_7d, 1);
        assert_eq!(dash.runs.len(), 2);
        assert_eq!(dash.runs[0].run.id, run2.id);

        svc.delete_run(&task.id, &run1.id).unwrap();
        let after_delete = svc.get(&task.id).unwrap();
        assert_eq!(after_delete.usage_summary.total_tokens, 0);
        assert_eq!(after_delete.usage_summary.priced_runs, 0);
    }

    #[test]
    fn consecutive_webhook_filter_skips_fold_into_single_zero_token_row() {
        let dir = tempfile::tempdir().unwrap();
        let svc = service_in(dir.path());
        let task = svc
            .save(
                input(ScheduleRule::Webhook {
                    filters: vec![types::WebhookFilter {
                        source: "body.action".into(),
                        op: types::WebhookFilterOp::Equals,
                        value: "opened".into(),
                    }],
                }),
                TaskSource::User,
                1_000,
            )
            .unwrap();
        let first = svc
            .record_filter_skip(
                &task,
                RunTrigger::Webhook,
                "Webhook 前置过滤未命中（body.action），本次静默跳过".into(),
                1_010,
            )
            .unwrap();
        assert_eq!(first.occurrence_count, 1);
        assert_eq!(first.skip_kind, Some(TaskSkipKind::Filter));

        let second = svc
            .record_filter_skip(
                &task,
                RunTrigger::Webhook,
                "Webhook 前置过滤未命中（body.action），本次静默跳过".into(),
                1_025,
            )
            .unwrap();
        assert_eq!(second.id, first.id);
        assert_eq!(second.occurrence_count, 2);
        assert_eq!(second.last_occurrence_at, Some(1_025));

        let runs = svc.runs(&task.id).unwrap();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].occurrence_count, 2);
        assert_eq!(svc.get(&task.id).unwrap().run_count, 0);
    }
}
