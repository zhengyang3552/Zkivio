//! The scheduler owns the claimed definition, delivery boundary and settlement.
//! Only the host knows how to launch work, send to Chat and notify subscribers.
use super::*;
use std::future::Future;
use std::time::Duration;
use tokio::sync::watch::Receiver;

pub(super) trait TaskHost: Clone + Send + Sync + 'static {
    fn tasks(&self) -> &ScheduledTasks;
    fn spawn(&self, pending: PendingRun);
    fn changed(&self, run: &TaskRun);
    fn settled(&self, task: &ScheduledTask, run: &TaskRun);
    fn working_directory(&self, conversation: &str) -> PathBuf;
    fn pause_check(&self, conversation: &str) -> impl Fn() -> bool + Send + Sync + '_;
    fn precheck(
        &self,
        check: &TaskPrecheck,
        cwd: PathBuf,
        cancelled: &mut Receiver<bool>,
    ) -> impl Future<Output = PrecheckStep> + Send;
    fn deliver(&self, turn: Turn<'_>) -> impl Future<Output = Delivery> + Send;
    fn interrupt(
        &self,
        conversation: &str,
        reservation: &str,
    ) -> impl Future<Output = Result<(), String>> + Send;
}

pub(super) struct PendingRun {
    task: ScheduledTask,
    id: String,
    trigger: RunTrigger,
    prompt: Option<String>,
    cancelled: Receiver<bool>,
}

/// Chat calls ready after reserving the conversation, saved after committing
/// user input, and finished before releasing that exact reservation.
pub(super) struct Turn<'a> {
    pub task: &'a ScheduledTask,
    pub prompt: String,
    pub cancelled: Receiver<bool>,
    pub ready: &'a (dyn Fn(&str) -> bool + Send + Sync),
    pub saved: &'a (dyn Fn() + Send + Sync),
    pub finished: &'a (dyn Fn() + Send + Sync),
}

pub(super) enum Delivery {
    Sent {
        user_message_id: String,
        assistant_message_id: Option<String>,
        reply_text: String,
        no_change: bool,
        usage: Option<TaskRunUsage>,
    },
    Interrupted,
    Cancelled,
    SkippedPrecheck(String),
    Failed {
        message: String,
        binding_missing: bool,
    },
}

pub(super) async fn scheduler(host: impl TaskHost) {
    let tasks = host.tasks();
    loop {
        if tasks.store.check_owner().is_err() {
            tasks.file_watchers.reconcile(&host, &[]);
            return;
        }
        let notified = tasks.wake.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        tasks.file_watchers.reconcile(&host, &tasks.list());
        let wait = tick(&host, now_secs());
        tokio::select! {
            _ = tokio::time::sleep(wait) => {}
            _ = notified => {}
        }
    }
}

fn tick(host: &impl TaskHost, now: i64) -> Duration {
    let tasks = host.tasks();
    let (fires, missed) = tasks.claim_due(now);
    for run in &missed {
        host.changed(run);
    }
    for fire in fires {
        if let Err(err) = start(
            host,
            fire.task,
            RunTrigger::Schedule,
            Some(fire.scheduled_at),
            None,
        ) {
            eprintln!("[scheduled-tasks] start run failed: {err}");
        }
    }
    let wait = tasks
        .next_wake()
        .map(|next| (next - now).clamp(1, MAX_SLEEP_SECS))
        .unwrap_or(MAX_SLEEP_SECS);
    Duration::from_secs(wait as u64)
}

pub(super) fn start(
    host: &impl TaskHost,
    task: ScheduledTask,
    trigger: RunTrigger,
    scheduled_at: Option<i64>,
    prompt: Option<String>,
) -> Result<TaskRun, String> {
    let (run, receiver) = host
        .tasks()
        .queue_run(&task, trigger, scheduled_at, now_secs())?;
    host.changed(&run);
    if let Some(cancelled) = receiver {
        host.spawn(PendingRun {
            task,
            id: run.id.clone(),
            trigger,
            prompt,
            cancelled,
        });
    }
    Ok(run)
}

pub(super) async fn cancel(
    host: &impl TaskHost,
    task_id: &str,
    run_id: &str,
) -> Result<Option<TaskRun>, String> {
    match host
        .tasks()
        .prepare_cancel_run(task_id, run_id, now_secs())?
    {
        CancelRunAction::Cancelled(run) => {
            host.changed(&run);
            Ok(Some(run))
        }
        CancelRunAction::Interrupt {
            conversation_id,
            reservation_id,
        } => {
            host.interrupt(&conversation_id, &reservation_id).await?;
            Ok(None)
        }
    }
}

impl PendingRun {
    pub(super) async fn execute(mut self, host: &impl TaskHost) {
        let tasks = host.tasks();
        if *self.cancelled.borrow() || tasks.store.check_owner().is_err() {
            return;
        }
        let task = &self.task;
        let pause_check =
            (self.trigger != RunTrigger::Manual).then(|| host.pause_check(&task.conversation_id));
        let paused = || pause_check.as_ref().is_some_and(|check| check());
        let mut details = RunFinishDetails::default();
        let deliver = async {
            if paused() {
                return Delivery::Cancelled;
            }
            if matches!(self.trigger, RunTrigger::Schedule | RunTrigger::FileWatch) {
                if let Some(check) = task.precheck.as_ref() {
                    let cwd = host.working_directory(&task.conversation_id);
                    match host.precheck(check, cwd, &mut self.cancelled).await {
                        PrecheckStep::Passed(result) => details.precheck_result = Some(result),
                        PrecheckStep::Skipped { result, reason } => {
                            details.precheck_result = Some(result);
                            return Delivery::SkippedPrecheck(reason);
                        }
                        PrecheckStep::Cancelled => return Delivery::Cancelled,
                    }
                }
            }
            let mut prompt = self.prompt.unwrap_or_else(|| task.prompt.clone());
            if task.silent_on_no_change {
                prompt.push_str("\n\n[静默巡检模式：若经核查本次无实质新变化、无需打扰主人，请仅回复精确标记 NO_CHANGE，不要附带其他文字。]");
            }
            let ready = |reservation: &str| tasks.begin_send(task, &self.id, reservation, paused);
            let saved = || {
                if let Some(running) = tasks.mark_running(&self.id, now_secs()) {
                    host.changed(&running);
                }
            };
            let finished = || tasks.end_send(&self.id);
            host.deliver(Turn {
                task,
                prompt,
                cancelled: self.cancelled,
                ready: &ready,
                saved: &saved,
                finished: &finished,
            })
            .await
        };
        let (status, error, disable) = match deliver.await {
            Delivery::Sent {
                user_message_id,
                assistant_message_id,
                reply_text,
                no_change,
                usage,
            } => {
                details.user_message_id = Some(user_message_id);
                details.assistant_message_id = assistant_message_id;
                details.usage = usage;
                if no_change {
                    details.skip_kind = Some(TaskSkipKind::NoChange);
                    details.output_snapshot = Some("NO_CHANGE".into());
                    (RunStatus::Skipped, None, false)
                } else {
                    let trimmed = reply_text.trim();
                    if !trimmed.is_empty() {
                        let (text, truncated) =
                            truncate_head_bytes(trimmed, MAX_OUTPUT_SNAPSHOT_BYTES);
                        details.output_snapshot = Some(text);
                        details.output_truncated = truncated;
                    }
                    (RunStatus::Succeeded, None, false)
                }
            }
            Delivery::Interrupted => (RunStatus::Interrupted, None, false),
            Delivery::Cancelled => {
                details.skip_kind = Some(TaskSkipKind::Cancelled);
                (RunStatus::Skipped, Some(CANCELLED_REASON.into()), false)
            }
            Delivery::SkippedPrecheck(reason) => {
                details.skip_kind = Some(TaskSkipKind::Precheck);
                (RunStatus::Skipped, Some(reason), false)
            }
            Delivery::Failed {
                message,
                binding_missing,
            } => (RunStatus::Failed, Some(message), binding_missing),
        };
        if let Some(finished) =
            tasks.finish_run(task, &self.id, status, error, disable, now_secs(), details)
        {
            host.changed(&finished);
            host.settled(task, &finished);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::input;
    use super::*;
    use std::sync::Arc;

    #[derive(Clone)]
    struct Host {
        tasks: Arc<ScheduledTasks>,
        work: Arc<Mutex<Vec<PendingRun>>>,
        events: Arc<Mutex<Vec<RunStatus>>>,
        interrupts: Arc<Mutex<Vec<(String, String)>>>,
        interrupt: bool,
    }

    impl Host {
        fn new(dir: &std::path::Path) -> Self {
            Self {
                tasks: Arc::new(ScheduledTasks::load(dir.to_owned()).unwrap()),
                work: Arc::default(),
                events: Arc::default(),
                interrupts: Arc::default(),
                interrupt: false,
            }
        }

        async fn run(&self) {
            let work = self.work.lock().unwrap().pop().unwrap();
            work.execute(self).await;
        }
    }

    impl TaskHost for Host {
        fn tasks(&self) -> &ScheduledTasks {
            &self.tasks
        }
        fn spawn(&self, work: PendingRun) {
            self.work.lock().unwrap().push(work)
        }
        fn changed(&self, run: &TaskRun) {
            self.events.lock().unwrap().push(run.status)
        }
        fn settled(&self, task: &ScheduledTask, run: &TaskRun) {
            assert_eq!(self.tasks.runs(&task.id).unwrap()[0].status, run.status);
            assert!(self.tasks.snapshot().live_runs.is_empty());
        }
        fn working_directory(&self, _: &str) -> PathBuf {
            PathBuf::from(".")
        }
        fn pause_check(&self, _: &str) -> impl Fn() -> bool + Send + Sync + '_ {
            || false
        }
        async fn precheck(
            &self,
            check: &TaskPrecheck,
            _: PathBuf,
            _: &mut Receiver<bool>,
        ) -> PrecheckStep {
            PrecheckStep::Skipped {
                result: PrecheckResult {
                    command: check.command.clone(),
                    exit_code: Some(1),
                    timed_out: false,
                    duration_ms: 1,
                    stdout: String::new(),
                    stderr: String::new(),
                    stdout_truncated: false,
                    stderr_truncated: false,
                    error: None,
                },
                reason: "unavailable".into(),
            }
        }
        async fn deliver(&self, turn: Turn<'_>) -> Delivery {
            assert!(!*turn.cancelled.borrow());
            assert!(turn.prompt.starts_with(&turn.task.prompt));
            assert!((turn.ready)("chat-reservation"));
            assert!(!(turn.ready)("later-reservation"));
            (turn.saved)();
            let active = self.tasks.snapshot().live_runs[0].clone();
            if self.interrupt {
                assert!(cancel(self, &active.task_id, &active.id)
                    .await
                    .unwrap()
                    .is_none());
            }
            (turn.finished)();
            assert!(cancel(self, &active.task_id, &active.id).await.is_err());
            if self.interrupt {
                return Delivery::Interrupted;
            }
            Delivery::Sent {
                user_message_id: "input".into(),
                assistant_message_id: Some("output".into()),
                reply_text: "  hello ".into(),
                no_change: turn.task.silent_on_no_change,
                usage: Some(TaskRunUsage {
                    total_tokens: Some(42),
                    ..Default::default()
                }),
            }
        }
        async fn interrupt(&self, conversation: &str, reservation: &str) -> Result<(), String> {
            self.interrupts
                .lock()
                .unwrap()
                .push((conversation.to_owned(), reservation.to_owned()));
            Ok(())
        }
    }

    #[tokio::test]
    async fn due_run_records_usage_and_settles_without_a_desktop() {
        let dir = tempfile::tempdir().unwrap();
        let host = Host::new(dir.path());
        let task = host
            .tasks
            .save(
                input(ScheduleRule::Once { at: 2000 }),
                TaskSource::User,
                1000,
            )
            .unwrap();
        tick(&host, 2000);
        tick(&host, 2001);
        assert_eq!(host.work.lock().unwrap().len(), 1);
        host.run().await;
        assert_eq!(
            *host.events.lock().unwrap(),
            [RunStatus::Queued, RunStatus::Running, RunStatus::Succeeded]
        );
        assert!(host.interrupts.lock().unwrap().is_empty());
        drop(host);
        let reopened = Host::new(dir.path());
        let saved = reopened.tasks.runs(&task.id).unwrap().remove(0);
        assert_eq!(saved.scheduled_at, Some(2000));
        assert_eq!(saved.output_snapshot.as_deref(), Some("hello"));
        assert_eq!(saved.usage.unwrap().total_tokens, Some(42));
    }

    #[tokio::test]
    async fn precheck_skips_automatic_turn_and_manual_cancel_targets_only_its_reservation() {
        let dir = tempfile::tempdir().unwrap();
        let mut host = Host::new(dir.path());
        let mut draft = input(ScheduleRule::Once { at: 2000 });
        draft.precheck = Some(TaskPrecheck {
            command: "test".into(),
            timeout_seconds: 10,
        });
        let task = host.tasks.save(draft, TaskSource::User, 1000).unwrap();
        tick(&host, 2000);
        host.run().await;
        assert_eq!(
            host.tasks.runs(&task.id).unwrap()[0].skip_kind,
            Some(TaskSkipKind::Precheck)
        );
        assert_eq!(
            *host.events.lock().unwrap(),
            [RunStatus::Queued, RunStatus::Skipped]
        );

        let queued = start(&host, task.clone(), RunTrigger::Manual, None, None).unwrap();
        cancel(&host, &task.id, &queued.id).await.unwrap();
        host.run().await;
        assert!(host.interrupts.lock().unwrap().is_empty());

        host.interrupt = true;
        start(&host, task.clone(), RunTrigger::Manual, None, None).unwrap();
        host.run().await;
        assert_eq!(
            *host.interrupts.lock().unwrap(),
            [("conv_1".to_owned(), "chat-reservation".to_owned())]
        );
        assert_eq!(
            host.tasks.runs(&task.id).unwrap()[0].status,
            RunStatus::Interrupted
        );
    }
}
