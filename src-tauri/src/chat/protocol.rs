//! Thin Tauri IPC, subscriber & cross-domain observer shell over kivio_chat_core::protocol.

#[cfg(feature = "desktop")]
use std::collections::HashMap;
use std::sync::Mutex;

use crate::host::{AppHandle, Manager};
use serde_json::Value;
#[cfg(feature = "desktop")]
use tauri::WebviewWindow;
#[cfg(feature = "desktop")]
use tauri::{Emitter, Manager as _};

use crate::state::AppState;

pub use kivio_chat_core::protocol::*;

#[cfg(debug_assertions)]
type ProtocolDebugSink = std::sync::Arc<dyn Fn(&ChatProtocolEvent) + Send + Sync>;

#[cfg(debug_assertions)]
static PROTOCOL_DEBUG_SINK: std::sync::OnceLock<std::sync::Mutex<Option<ProtocolDebugSink>>> =
    std::sync::OnceLock::new();

/// Probe 注册进程内回调，避免 `app.emit` 把每条 token 广播进所有 WebView。
#[cfg(debug_assertions)]
pub fn set_protocol_debug_sink(sink: Option<ProtocolDebugSink>) {
    *PROTOCOL_DEBUG_SINK
        .get_or_init(|| std::sync::Mutex::new(None))
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = sink;
}

#[cfg(debug_assertions)]
fn notify_protocol_debug_sink(event: &ChatProtocolEvent) {
    let Some(slot) = PROTOCOL_DEBUG_SINK.get() else {
        return;
    };
    let sink = slot.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if let Some(sink) = sink {
        sink(event);
    }
}

#[cfg(feature = "desktop")]
pub struct ChatProtocolSubscriber {
    pub filter: ChatProtocolFilter,
    pub channel: tauri::ipc::Channel<ChatProtocolEvent>,
}

/// Owns replay state and live window subscriptions. No protocol map or lock is
/// exposed through the application composition root.
#[derive(Default)]
pub(crate) struct ChatProtocolState {
    hub: Mutex<ChatProtocolHub>,
    wait_changed: tokio::sync::Notify,
    #[cfg(feature = "desktop")]
    subscribers: Mutex<HashMap<String, ChatProtocolSubscriber>>,
}

impl ChatProtocolState {
    fn hub(&self) -> std::sync::MutexGuard<'_, ChatProtocolHub> {
        self.hub.lock().unwrap_or_else(|error| error.into_inner())
    }

    fn sync(&self, request: &ChatSyncRequest) -> Result<ChatSyncResult, String> {
        let mut hub = self.hub();
        let mut result = hub.sync(request);
        let mut readers = Vec::new();
        for run in &mut result.runs {
            if let ChatRunSync::Snapshot { snapshot } = run {
                if let Some(journal) = hub
                    .runs
                    .get(&snapshot.run_id)
                    .and_then(|run| run.journal.as_ref())
                {
                    readers.push((journal.text_reader()?, snapshot));
                }
            }
        }
        drop(hub);
        for (reader, snapshot) in readers {
            reader.restore(snapshot)?;
        }
        Ok(result)
    }

    #[cfg(feature = "desktop")]
    fn subscribers(&self) -> std::sync::MutexGuard<'_, HashMap<String, ChatProtocolSubscriber>> {
        self.subscribers
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    pub(crate) fn single_running_id(&self, conversation_id: &str) -> Option<String> {
        self.single_running(conversation_id, |run| run.run_id.clone())
    }

    pub(crate) fn single_running<T>(
        &self,
        conversation_id: &str,
        read: impl FnOnce(&ChatRunSnapshot) -> T,
    ) -> Option<T> {
        let hub = self.hub();
        let mut runs = hub.runs.values().filter(|run| {
            run.snapshot.conversation_id == conversation_id
                && run.snapshot.status == ChatRunStatus::Running
        });
        let run = &runs.next()?.snapshot;
        runs.next().is_none().then(|| read(run))
    }

    pub(super) fn checkpoint_compaction(
        &self,
        conversation: &str,
        run_id: &str,
        checkpoint: &super::stream_journal::CompactionCheckpoint,
    ) -> Result<(), String> {
        self.hub()
            .runs
            .get_mut(run_id)
            .filter(|run| {
                run.snapshot.conversation_id == conversation
                    && run.snapshot.status == ChatRunStatus::Running
            })
            .and_then(|run| run.journal.as_mut())
            .ok_or("Compaction requires the active reply journal")?
            .record_compaction(checkpoint)
    }

    /// Images from the shared MCP server are delivered with the owning CLI reply,
    /// including when the CLI omits tool results from its event stream.
    pub(crate) fn publish_cli_artifacts(
        &self,
        conversation: &str,
        run_id: &str,
        publish: impl FnOnce() -> Result<Vec<crate::mcp::types::ChatToolArtifact>, String>,
    ) -> Result<Vec<crate::mcp::types::ChatToolArtifact>, String> {
        let mut hub = self.hub();
        let run = hub
            .runs
            .get_mut(run_id)
            .filter(|run| {
                run.snapshot.conversation_id == conversation
                    && run.snapshot.status == ChatRunStatus::Running
            })
            .filter(|run| run.cli_artifacts.is_some())
            .ok_or("The Kivio turn ended before image delivery")?;
        let files = publish()?;
        if let Some(journal) = run.journal.as_mut() {
            journal.record_artifacts(&files)?;
        }
        run.cli_artifacts
            .as_mut()
            .expect("artifacts still attached")
            .extend(files.iter().cloned());
        Ok(files)
    }

    pub(crate) fn take_cli_artifacts(
        &self,
        run_id: &str,
    ) -> Vec<crate::mcp::types::ChatToolArtifact> {
        self.hub()
            .runs
            .get_mut(run_id)
            .and_then(|run| run.cli_artifacts.take())
            .unwrap_or_default()
    }

    pub(crate) fn stage_cli_message(
        &self,
        conversation: &str,
        run_id: &str,
        record: super::ToolCallRecord,
    ) -> Result<(), String> {
        let mut hub = self.hub();
        let run = hub
            .runs
            .get_mut(run_id)
            .filter(|run| {
                run.snapshot.conversation_id == conversation
                    && run.snapshot.status == ChatRunStatus::Running
                    && run.cli_messages.is_some()
            })
            .ok_or("The Kivio turn ended before message delivery")?;
        if let Some(journal) = run.journal.as_mut() {
            journal.record_host_message(&record)?;
        }
        run.cli_messages
            .as_mut()
            .expect("messages still attached")
            .push(record);
        Ok(())
    }

    pub(crate) fn take_cli_messages(&self, run_id: &str) -> Vec<super::ToolCallRecord> {
        self.hub()
            .runs
            .get_mut(run_id)
            .and_then(|run| run.cli_messages.take())
            .unwrap_or_default()
    }

    pub(crate) fn run_status(
        &self,
        conversation_id: &str,
        run_id: &str,
    ) -> Option<(ChatRunStatus, String)> {
        let hub = self.hub();
        let snapshot = &hub.runs.get(run_id)?.snapshot;
        (snapshot.conversation_id == conversation_id)
            .then(|| (snapshot.status.clone(), snapshot.message_id.clone()))
    }

    pub(crate) fn has_running_run(&self, conversation_id: &str) -> bool {
        self.hub().has_running_run(conversation_id)
    }

    pub(crate) fn running_conversation_ids(&self) -> Vec<String> {
        self.hub().running_conversation_ids()
    }

    pub(crate) fn conversation_run_summary(
        &self,
        conversation_id: &str,
    ) -> ChatConversationRunSummary {
        self.hub().conversation_run_summary(conversation_id)
    }

    pub(crate) fn forget_conversation(&self, conversation_id: &str) {
        self.hub().forget_conversation(conversation_id);
        self.wait_changed.notify_waiters();
    }

    pub(crate) fn has_pending_input(&self, thread: &str) -> bool {
        self.hub().runs.values().any(|r| {
            r.snapshot.conversation_id == thread
                && r.snapshot.status == ChatRunStatus::Running
                && !r.snapshot.pending_interactions.is_empty()
        })
    }

    /// Only routing keys leave the run owner. Arguments, answers and tool output stay in the conversation.
    pub(crate) fn pending_interaction_refs(&self) -> Vec<Value> {
        use ChatPendingInteractionSnapshot::*;
        let hub = self.hub();
        let mut refs = Vec::new();
        for run in hub.runs.values() {
            let snapshot = &run.snapshot;
            if snapshot.status != ChatRunStatus::Running {
                continue;
            }
            for item in &snapshot.pending_interactions {
                let (kind, id) = match item {
                    SessionConsentRequested => ("consent", &snapshot.run_id),
                    ToolApprovalRequested { interaction_id, .. } => ("approval", interaction_id),
                    UserPromptRequested { interaction_id, .. } => ("input", interaction_id),
                };
                refs.push(serde_json::json!({
                    "conversationId": snapshot.conversation_id, "runId": snapshot.run_id,
                    "interactionId": id, "kind": kind,
                }));
            }
        }
        refs
    }

    pub(crate) async fn wait_for_human_input(&self, thread: &str) {
        loop {
            let changed = self.wait_changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if self.has_pending_input(thread) {
                return;
            }
            changed.await;
        }
    }

    pub(crate) fn run_has_tool(&self, conversation_id: &str, run_id: &str, tool_id: &str) -> bool {
        let hub = self.hub();
        hub.runs
            .get(run_id)
            .filter(|run| run.snapshot.conversation_id == conversation_id)
            .is_some_and(|run| run.snapshot.tools.iter().any(|tool| tool.id == tool_id))
    }

    pub(crate) async fn wait_for_steer_or_run_end(
        &self,
        conversation_id: &str,
        run_id: &str,
        steer_tool_id: &str,
    ) -> bool {
        loop {
            let changed = self.wait_changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            let (has_tool, still_running) = {
                let hub = self.hub();
                match hub
                    .runs
                    .get(run_id)
                    .filter(|r| r.snapshot.conversation_id == conversation_id)
                {
                    Some(run) => (
                        run.snapshot.tools.iter().any(|t| t.id == steer_tool_id),
                        run.snapshot.status == ChatRunStatus::Running,
                    ),
                    None => (false, false),
                }
            };
            if has_tool {
                return true;
            }
            if !still_running {
                return false;
            }
            changed.await;
        }
    }

    pub(crate) async fn wait_run(
        &self,
        conversation_id: &str,
        run_id: &str,
    ) -> Result<(ChatRunStatus, String), String> {
        loop {
            let done = self.wait_changed.notified();
            tokio::pin!(done);
            done.as_mut().enable();
            let result = self
                .run_status(conversation_id, run_id)
                .ok_or("The run is not retained in this thread")?;
            if result.0 != ChatRunStatus::Running {
                return Ok(result);
            }
            done.await;
        }
    }

    pub(crate) fn running_snapshot(
        &self,
        conversation_id: &str,
        run_id: &str,
        message_id: &str,
    ) -> Option<ChatRunSnapshot> {
        self.hub()
            .running_snapshot(conversation_id, run_id, message_id)
            .cloned()
    }
}

#[cfg(feature = "desktop")]
pub fn matching_subscriber_labels(
    subscribers: &HashMap<String, ChatProtocolSubscriber>,
    conversation_id: &str,
    high_frequency: bool,
) -> Vec<String> {
    labels_matching_filters(
        subscribers
            .iter()
            .map(|(label, subscriber)| (label.as_str(), &subscriber.filter)),
        conversation_id,
        high_frequency,
    )
}

#[cfg(any(test, feature = "desktop"))]
pub fn unsubscribe_label(state: &AppState, label: &str) {
    state.chat_protocol().subscribers().remove(label);
}

fn emit_protocol_with_hub<R: crate::host::Runtime>(
    app: &AppHandle<R>,
    hub: &ChatProtocolHub,
    event: ChatProtocolEvent,
) {
    let summary = matches!(event, ChatProtocolEvent::Run(_))
        .then(|| hub.conversation_run_summary(event.conversation_id()));
    emit_protocol_inner(app, event, summary);
}

fn emit_protocol<R: crate::host::Runtime>(app: &AppHandle<R>, event: ChatProtocolEvent) {
    let summary = if matches!(event, ChatProtocolEvent::Run(_)) {
        app.try_state::<AppState>().and_then(|st| {
            // Never block if a caller already holds `hub` on the current thread.
            match st.chat_protocol().hub.try_lock() {
                Ok(hub) => Some(hub.conversation_run_summary(event.conversation_id())),
                Err(std::sync::TryLockError::Poisoned(err)) => Some(
                    err.into_inner()
                        .conversation_run_summary(event.conversation_id()),
                ),
                Err(std::sync::TryLockError::WouldBlock) => None,
            }
        })
    } else {
        None
    };
    emit_protocol_inner(app, event, summary);
}

fn emit_protocol_inner<R: crate::host::Runtime>(
    app: &AppHandle<R>,
    event: ChatProtocolEvent,
    summary: Option<ChatConversationRunSummary>,
) {
    super::inbox::observe(app, &event);
    crate::chat::turn_diff::observe_protocol(&event);
    crate::im::observe_protocol(app, &event);
    crate::remote_web::observe_protocol(app, &event, summary);
    crate::peer_handoff::observe_protocol(app, &event);
    #[cfg(debug_assertions)]
    notify_protocol_debug_sink(&event);
    #[cfg(feature = "desktop")]
    if let Ok(desktop) = app.desktop() {
        emit_window_protocol(desktop, event);
    }
}

#[cfg(feature = "desktop")]
fn emit_window_protocol<R: crate::host::Runtime>(
    app: &tauri::AppHandle<R>,
    event: ChatProtocolEvent,
) {
    let conversation_id = event.conversation_id().to_string();
    let high_frequency = event.is_high_frequency();
    let state = app.state::<AppState>();
    let targets: Vec<(String, tauri::ipc::Channel<ChatProtocolEvent>)> = {
        let slots = state.chat_protocol().subscribers();
        matching_subscriber_labels(&slots, &conversation_id, high_frequency)
            .into_iter()
            .filter_map(|label| {
                slots
                    .get(&label)
                    .map(|subscriber| (label, subscriber.channel.clone()))
            })
            .collect()
    };
    if targets.is_empty() {
        return;
    }
    let mut dead = Vec::new();
    let mut payload = Some(event);
    let last = targets.len();
    for (index, (label, channel)) in targets.iter().enumerate() {
        let next = if index + 1 == last {
            payload.take().expect("protocol event still owned")
        } else {
            payload
                .as_ref()
                .expect("protocol event still owned")
                .clone()
        };
        if channel.send(next).is_err() {
            dead.push((label.clone(), channel.id()));
        }
    }
    if dead.is_empty() {
        return;
    }
    let mut reset = Vec::new();
    {
        let mut slots = state.chat_protocol().subscribers();
        for (label, channel_id) in dead {
            let still_dead = slots
                .get(&label)
                .is_some_and(|subscriber| subscriber.channel.id() == channel_id);
            if still_dead {
                slots.remove(&label);
                reset.push(label);
            }
        }
    }
    for label in reset {
        if let Some(window) = app.get_webview_window(&label) {
            let _ = window.emit(CHAT_PROTOCOL_CHANNEL_RESET_EVENT, ());
        }
    }
}

/// Chat / 弹出窗挂载时调用。同一窗口 label 再订阅会替换旧槽（WebView 重载）。
/// 弹出窗以窗口 label 为准订自己那条对话（不信任前端漏传 `conversation_id`）。
/// 其它窗口：`conversation_id` 有值 = 只收该对话；缺省 = 主聊天窗订全部。
/// 订阅后前端立即对打开的会话跑 `chat_sync_state`,补齐订阅空窗期的事件。
#[cfg(feature = "desktop")]
#[tauri::command]
pub fn chat_protocol_subscribe(
    window: WebviewWindow,
    state: crate::host::State<'_, AppState>,
    channel: tauri::ipc::Channel<ChatProtocolEvent>,
    conversation_id: Option<String>,
) {
    let filter = crate::chat::popout::protocol_filter_for_window(window.label(), conversation_id);
    state.chat_protocol().subscribers().insert(
        window.label().to_string(),
        ChatProtocolSubscriber { filter, channel },
    );
}

pub fn register_run<R: crate::host::Runtime>(
    app: &AppHandle<R>,
    conversation_id: &str,
    run_id: &str,
    message_id: &str,
    base_revision: u64,
) {
    let state = app.state::<AppState>();
    let mut hub = state.chat_protocol().hub();
    if let Some(event) =
        hub.register_with_recovery(conversation_id, run_id, message_id, base_revision, None)
    {
        emit_protocol_with_hub(app, &hub, ChatProtocolEvent::Run(event));
    }
}

/// Register a generation only after its recovery projection exists. Other run
/// registrations announce work whose message was already committed by its owner.
pub(super) fn register_reply_run<R: crate::host::Runtime>(
    app: &AppHandle<R>,
    conversation: &super::Conversation,
    run_id: &str,
    message_id: &str,
    recovery: Option<ChatRunRecoveryMetadata>,
) -> Result<(), String> {
    let snapshot = empty_run_snapshot(
        &conversation.id,
        run_id,
        message_id,
        conversation.revision,
        recovery.clone(),
    );
    let journal = super::stream_journal::new_for_app(app, conversation, snapshot, {
        let app = app.clone();
        let run_id = run_id.to_owned();
        move |error| {
            crate::host::async_runtime::spawn(async move {
                fail_journalled_run(&app, &run_id, &error);
            });
        }
    })?;
    let state = app.state::<AppState>();
    let mut hub = state.chat_protocol().hub();
    let Some(event) = hub.register_with_recovery(
        &conversation.id,
        run_id,
        message_id,
        conversation.revision,
        recovery,
    ) else {
        // This message never acquired the run. Only retire its own unadvertised draft.
        drop(journal);
        super::stream_journal::clear(app, &conversation.id, message_id);
        return Err("Chat run is already registered".into());
    };
    hub.runs.get_mut(run_id).expect("just registered").journal = Some(journal);
    emit_protocol_with_hub(app, &hub, ChatProtocolEvent::Run(event));
    Ok(())
}

pub(crate) fn close_committed_run_journal(
    app: &AppHandle,
    conversation_id: &str,
    message_id: &str,
) {
    let mut hub = app.state::<AppState>().inner().chat_protocol().hub();
    if let Some(run) = hub.runs.values_mut().find(|run| {
        run.snapshot.conversation_id == conversation_id && run.snapshot.message_id == message_id
    }) {
        // The whole message is now durable, including unflushed stream deltas.
        run.pending_delta = None;
        run.journal = None;
    }
    drop(hub);
    super::stream_journal::clear(app, conversation_id, message_id);
}

fn fail_journalled_run<R: crate::host::Runtime>(app: &AppHandle<R>, run_id: &str, error: &str) {
    eprintln!("Chat run {run_id}: {error}");
    let state = app.state::<AppState>();
    let conversation_id = {
        let mut hub = state.chat_protocol().hub();
        let Some(run) = hub.runs.get(run_id) else {
            return;
        };
        if run.terminal_at.is_some() || run.journal.is_none() {
            return;
        }
        let conversation_id = run.snapshot.conversation_id.clone();
        if !run.journal_failed {
            // Host-tool delivery can be the first journal writer to fail.
            if let Ok(envelope) = hub.push(run_id, journal_failure_note()) {
                emit_protocol_with_hub(app, &hub, ChatProtocolEvent::Run(envelope));
            }
        }
        conversation_id
    };
    state.chat_runtime().cancel_run(&conversation_id, run_id);
    state.chat_protocol().wait_changed.notify_waiters();
}

/// 父轮已经终态之后仍要刷子代理进度。协议 hub 拒收终态 run 的后续事件，
/// 所以这条只走直播，不进 replay。前端靠 `onChatSubagent` 补到已落库的工具卡上。
pub fn emit_live_run_event(app: &AppHandle, conversation_id: &str, event: ChatRunEvent) {
    emit_protocol(
        app,
        ChatProtocolEvent::Run(ChatRunEventEnvelope {
            protocol_version: CHAT_PROTOCOL_VERSION,
            scope: ChatProtocolScope::Run,
            conversation_id: conversation_id.to_string(),
            run_id: String::new(),
            message_id: String::new(),
            seq: 0,
            base_revision: 0,
            event,
        }),
    );
}

/// replay 预算用的字节估算。delta 事件每秒成百上千条，为算长度整包 `serde_json::to_vec`
/// 一遍纯属浪费——delta 和终态按字段长度估；其它低频事件实序列化拿准数。
fn schedule_delta_flush<R: crate::host::Runtime>(app: &AppHandle<R>, run_id: &str) {
    let app = app.clone();
    let run_id = run_id.to_string();
    crate::host::async_runtime::spawn(async move {
        tokio::time::sleep(DELTA_COALESCE_WINDOW).await;
        let _ = crate::host::async_runtime::spawn_blocking(move || {
            let state = app.state::<AppState>();
            // emit 必须在锁内：本任务与 emit_run_event 并发时，锁外 emit 会把已按 seq
            // 入库的事件乱序发出（前端会误判丢事件、白触发一次 sync）。
            let mut hub = state.chat_protocol().hub();
            if let Some(run) = hub.runs.get_mut(&run_id) {
                run.flush_scheduled = false;
            }
            if let Some(envelope) = hub.flush_pending_delta(&run_id) {
                emit_protocol_with_hub(&app, &hub, ChatProtocolEvent::Run(envelope));
            }
        })
        .await;
    });
}

pub fn emit_run_event<R: crate::host::Runtime>(
    app: &AppHandle<R>,
    run_id: &str,
    event: ChatRunEvent,
) {
    let state = app.state::<AppState>();
    let wait_changed = event.is_terminal()
        || matches!(
            event,
            ChatRunEvent::SessionConsentRequested
                | ChatRunEvent::ToolApprovalRequested { .. }
                | ChatRunEvent::UserPromptRequested { .. }
        )
        || matches!(
            &event,
            ChatRunEvent::ToolUpdated { tool }
                if tool.name == crate::chat::agent_presentation::STEER_TOOL_NAME
        );
    let mut schedule = false;
    {
        // emit 留在锁内：入库（拿 seq）与发出必须是同一个临界区，否则与
        // 延迟冲刷任务并发时事件会乱序到达前端。合帧后事件频率已经很低，
        // 锁内一次 payload 序列化不构成争用点。
        let mut hub = state.chat_protocol().hub();
        let passthrough = match split_coalescible_delta(event) {
            Ok(pending) => match hub.buffer_delta(run_id, pending) {
                Ok((envelopes, schedule_flush)) => {
                    for envelope in envelopes {
                        emit_protocol_with_hub(app, &hub, ChatProtocolEvent::Run(envelope));
                    }
                    schedule = schedule_flush;
                    None
                }
                Err(pending) => Some(pending.into_event()),
            },
            Err(event) => {
                // 非 delta 事件必须先把缓冲按原顺序入库，seq 才与到达顺序一致。
                if let Some(envelope) = hub.flush_pending_delta(run_id) {
                    emit_protocol_with_hub(app, &hub, ChatProtocolEvent::Run(envelope));
                }
                Some(event)
            }
        };
        if let Some(event) = passthrough {
            match hub.push(run_id, event) {
                Ok(envelope) => emit_protocol_with_hub(app, &hub, ChatProtocolEvent::Run(envelope)),
                Err(error) => eprintln!("Failed to record chat protocol event: {error}"),
            }
        }
    }
    if schedule {
        schedule_delta_flush(app, run_id);
    }
    if wait_changed {
        state.chat_protocol().wait_changed.notify_waiters();
    }
}

/// Non-delta event for a run that may already be terminal or never registered
/// (subagent progress outliving its spawning turn): record it when the hub still
/// accepts the run, otherwise emit it live only. One lock, so never sent twice.
pub fn emit_run_event_or_live(
    app: &AppHandle,
    conversation_id: &str,
    run_id: &str,
    event: ChatRunEvent,
) {
    if let ChatRunEvent::SubagentUpdated {
        task_id, status, ..
    } = &event
    {
        if app
            .state::<AppState>()
            .sub_agents
            .registry
            .get(conversation_id, task_id)
            .is_some_and(|record| !record.published)
        {
            return;
        }
        if matches!(
            status.as_str(),
            "completed" | "failed" | "aborted" | "cancelled"
        ) {
            let app = app.clone();
            let conversation_id = conversation_id.to_string();
            let run_id = run_id.to_string();
            crate::host::async_runtime::spawn(async move {
                if let Err(error) =
                    emit_run_event_or_live_durable(&app, &conversation_id, &run_id, event).await
                {
                    eprintln!("Cannot persist subagent progress for {conversation_id}: {error}");
                }
            });
            return;
        }
    }
    emit_run_event_or_live_now(app, conversation_id, run_id, event);
}

fn place_subagent_activity(
    app: &AppHandle,
    conversation_id: &str,
    origin_run_id: &str,
    segment: &mut crate::chat::ChatMessageSegment,
) -> Option<String> {
    use crate::chat::ChatMessageSegmentKind;
    let state = app.state::<AppState>();
    let mut hub = state.chat_protocol().hub();
    for run in hub
        .runs
        .values()
        .filter(|run| run.snapshot.conversation_id == conversation_id)
    {
        if let Some(existing) = run
            .snapshot
            .segments
            .iter()
            .find(|item| item.id == segment.id)
        {
            if let ChatSegmentKind::Subagent(entry) = &existing.kind {
                segment.kind = ChatMessageSegmentKind::Subagent(entry.clone());
                segment.order = existing.order;
                return Some(run.snapshot.message_id.clone());
            }
        }
    }
    let ChatMessageSegmentKind::Subagent(entry) = &segment.kind else {
        return None;
    };
    let run_id = hub.dispatching_run(conversation_id, origin_run_id, &entry.parent_tool_call_id)?;
    if let Some(envelope) = hub.flush_pending_delta(&run_id) {
        emit_protocol_with_hub(app, &hub, ChatProtocolEvent::Run(envelope));
    }
    let snapshot = &hub.runs.get(&run_id)?.snapshot;
    let message_id = snapshot.message_id.clone();
    let ChatMessageSegmentKind::Subagent(entry) = &mut segment.kind else {
        return None;
    };
    if let Some(anchor) = snapshot
        .segments
        .iter()
        .rev()
        .find(|item| !matches!(item.kind, ChatSegmentKind::Subagent(_)))
    {
        entry.after_segment_id = Some(anchor.id.clone());
        entry.after_order = Some(anchor.order);
        if anchor.kind == ChatSegmentKind::Text {
            entry.text_chars = anchor
                .text
                .as_deref()
                .filter(|text| text.len() < SNAPSHOT_SEGMENT_MAX_BYTES - 3)
                .map(|text| text.chars().count() as u32);
        }
    }
    segment.order = snapshot
        .last_seq
        .saturating_add(1)
        .min(u64::from(u32::MAX - 1)) as u32;
    let envelope = hub
        .push(
            &run_id,
            ChatRunEvent::TextDelta {
                delta: String::new(),
                segment: Some(ChatSegmentPayload::from(&*segment)),
            },
        )
        .ok()?;
    emit_protocol_with_hub(app, &hub, ChatProtocolEvent::Run(envelope));
    Some(message_id)
}

pub(crate) struct SubagentActivityPlacement {
    message_id: Option<String>,
    segment: crate::chat::ChatMessageSegment,
}

pub(crate) fn capture_subagent_activity(
    app: &AppHandle,
    conversation_id: &str,
    run_id: &str,
    event: &ChatRunEvent,
    status: SubagentTimelineStatus,
) -> Option<SubagentActivityPlacement> {
    use crate::chat::{ChatMessageSegment, ChatMessageSegmentKind, ChatMessageSegmentPhase};
    let ChatRunEvent::SubagentUpdated {
        parent_tool_call_id,
        task_id,
        child_run_id,
        name,
        ..
    } = event
    else {
        return None;
    };
    if parent_tool_call_id.is_empty() {
        return None;
    }
    let record = app
        .state::<AppState>()
        .sub_agents
        .registry
        .get(conversation_id, task_id)?;
    if !record.published || record.parent_id != crate::chat::sub_agent::MAIN_AGENT_ID {
        return None;
    }
    let mut segment = ChatMessageSegment {
        id: format!(
            "subagent-{}-{}-{}-{}",
            parent_tool_call_id,
            task_id,
            child_run_id.as_deref().unwrap_or(run_id),
            if status == SubagentTimelineStatus::Started {
                "start"
            } else {
                "finish"
            }
        ),
        kind: ChatMessageSegmentKind::Subagent(SubagentTimelineEntry {
            agent_id: task_id.clone(),
            name: name.clone(),
            status,
            parent_tool_call_id: parent_tool_call_id.clone(),
            after_segment_id: None,
            after_order: None,
            text_chars: None,
        }),
        phase: ChatMessageSegmentPhase::Auxiliary,
        order: 0,
        step_number: None,
        round: None,
        text: None,
        tool_call_id: None,
    };
    let message_id = place_subagent_activity(app, conversation_id, run_id, &mut segment);
    Some(SubagentActivityPlacement {
        message_id,
        segment,
    })
}

async fn save_subagent_activity(
    app: &AppHandle,
    conversation_id: &str,
    mut progress: crate::chat::sub_agent::progress::TaskProgressRecord,
    placement: Option<SubagentActivityPlacement>,
) -> Result<(), String> {
    use crate::chat::ChatMessageSegmentKind;
    let mut target_message = None;
    let saved = crate::chat::repository::repository(app)
        .mutate(app, conversation_id, |conversation| {
            if let Some(SubagentActivityPlacement {
                message_id,
                mut segment,
            }) = placement
            {
                let existing = conversation
                    .messages
                    .iter()
                    .find(|message| message.segments.iter().any(|entry| entry.id == segment.id));
                let message_id = existing
                    .map(|message| message.id.clone())
                    .or(message_id)
                    .or_else(|| {
                        let ChatMessageSegmentKind::Subagent(entry) = &mut segment.kind else {
                            return None;
                        };
                        entry.after_order = Some(u32::MAX);
                        dispatching_message_id(&conversation.messages, &entry.parent_tool_call_id)
                    });
                if let Some(message_id) = message_id {
                    target_message = Some(message_id.clone());
                    progress.timeline = Some((message_id, segment));
                }
            }
            crate::chat::sub_agent::progress::append(app, conversation_id, &progress)
        })
        .await
        .map_err(|error| error.to_string())?;
    if target_message.is_some_and(|id| saved.messages.iter().any(|message| message.id == id)) {
        emit_conversation_event(
            app,
            conversation_id,
            saved.revision,
            ChatConversationEvent::SubagentActivityAdded,
        );
    }
    Ok(())
}

pub(crate) async fn record_subagent_started(
    app: &AppHandle,
    record: &crate::chat::sub_agent::registry::AgentRecord,
    run_id: &str,
    tool_call_id: &str,
) {
    let event = ChatRunEvent::SubagentUpdated {
        external_session_id: None,
        parent_tool_call_id: tool_call_id.into(),
        task_id: record.id.clone(),
        name: record.display_name.clone(),
        generation: Some(record.generation),
        child_run_id: record.run_id.clone(),
        depth: record.depth,
        model: None,
        progress: None,
        status: "running".into(),
        preview: None,
        steps: Vec::new(),
    };
    let Some(placement) = capture_subagent_activity(
        app,
        &record.root,
        run_id,
        &event,
        SubagentTimelineStatus::Started,
    ) else {
        return;
    };
    let progress = crate::chat::sub_agent::progress::TaskProgressRecord {
        message_id: None,
        tool_call_id: tool_call_id.into(),
        task_id: record.id.clone(),
        name: record.display_name.clone(),
        generation: Some(record.generation),
        run_id: record.run_id.clone(),
        depth: record.depth,
        status: "running".into(),
        model: None,
        progress: None,
        preview: None,
        steps: Vec::new(),
        timeline: None,
    };
    if let Err(error) = save_subagent_activity(app, &record.root, progress, Some(placement)).await {
        eprintln!("Cannot persist subagent start: {error}");
    }
}

pub async fn emit_run_event_or_live_durable(
    app: &AppHandle,
    conversation_id: &str,
    run_id: &str,
    event: ChatRunEvent,
) -> Result<(), String> {
    emit_run_event_or_live_durable_at(app, conversation_id, run_id, event, None).await
}

pub(crate) async fn emit_run_event_or_live_durable_at(
    app: &AppHandle,
    conversation_id: &str,
    run_id: &str,
    event: ChatRunEvent,
    placement: Option<SubagentActivityPlacement>,
) -> Result<(), String> {
    let progress = if let ChatRunEvent::SubagentUpdated {
        parent_tool_call_id,
        task_id,
        name,
        model,
        generation,
        child_run_id,
        progress: detail,
        depth,
        status,
        preview,
        steps,
        ..
    } = &event
    {
        let state = app.state::<AppState>();
        match state.sub_agents.registry.get(conversation_id, task_id) {
            Some(record) if !record.published => return Ok(()),
            Some(record)
                if record.parent_id == crate::chat::sub_agent::MAIN_AGENT_ID
                    && matches!(
                        status.as_str(),
                        "completed" | "failed" | "aborted" | "cancelled"
                    ) =>
            {
                let message_id = state
                    .chat_protocol()
                    .hub()
                    .runs
                    .get(run_id)
                    .filter(|run| run.snapshot.conversation_id == conversation_id)
                    .map(|run| run.snapshot.message_id.clone());
                Some(crate::chat::sub_agent::progress::TaskProgressRecord {
                    message_id,
                    tool_call_id: parent_tool_call_id.clone(),
                    task_id: task_id.clone(),
                    name: name.clone(),
                    model: model.clone(),
                    generation: *generation,
                    run_id: child_run_id.clone(),
                    progress: detail.clone(),
                    depth: *depth,
                    status: status.clone(),
                    preview: preview.clone(),
                    steps: steps.clone(),
                    timeline: None,
                })
            }
            _ => None,
        }
    } else {
        None
    };
    let result = if let Some(progress) = progress {
        if progress.tool_call_id.is_empty() {
            Err("missing parent task tool-call identity".to_string())
        } else {
            let status = match progress.status.as_str() {
                "completed" => SubagentTimelineStatus::Completed,
                "failed" => SubagentTimelineStatus::Failed,
                _ => SubagentTimelineStatus::Interrupted,
            };
            let placement = placement.or_else(|| {
                capture_subagent_activity(app, conversation_id, run_id, &event, status)
            });
            save_subagent_activity(app, conversation_id, progress, placement).await
        }
    } else {
        Ok(())
    };
    result?;
    emit_run_event_or_live_now(app, conversation_id, run_id, event);
    Ok(())
}

fn emit_run_event_or_live_now(
    app: &AppHandle,
    conversation_id: &str,
    run_id: &str,
    event: ChatRunEvent,
) {
    let state = app.state::<AppState>();
    let mut hub = state.chat_protocol().hub();
    if hub
        .runs
        .get(run_id)
        .is_some_and(|run| run.terminal_at.is_none())
    {
        if let Some(envelope) = hub.flush_pending_delta(run_id) {
            emit_protocol_with_hub(app, &hub, ChatProtocolEvent::Run(envelope));
        }
        match hub.push(run_id, event) {
            Ok(envelope) => emit_protocol_with_hub(app, &hub, ChatProtocolEvent::Run(envelope)),
            Err(error) => eprintln!("Failed to record chat protocol event: {error}"),
        }
    } else {
        drop(hub);
        emit_live_run_event(app, conversation_id, event);
    }
}

/// Hook 失败警告。run 还在 hub 里就入 replay；已被 prune 则只走直播（黄条仍能出）。
pub fn emit_hook_failed(
    app: &AppHandle,
    conversation_id: &str,
    run_id: &str,
    hook_name: String,
    event: String,
    message: String,
) {
    let event = ChatRunEvent::HookFailed {
        hook_name,
        event,
        message,
    };
    let state = app.state::<AppState>();
    let mut hub = state.chat_protocol().hub();
    match hub.push(run_id, event.clone()) {
        Ok(envelope) => emit_protocol_with_hub(app, &hub, ChatProtocolEvent::Run(envelope)),
        Err(_) => {
            drop(hub);
            emit_protocol(
                app,
                ChatProtocolEvent::Run(ChatRunEventEnvelope {
                    protocol_version: CHAT_PROTOCOL_VERSION,
                    scope: ChatProtocolScope::Run,
                    conversation_id: conversation_id.to_string(),
                    run_id: run_id.to_string(),
                    message_id: String::new(),
                    seq: 0,
                    base_revision: 0,
                    event,
                }),
            );
        }
    }
}

pub fn finish_run<R: crate::host::Runtime>(
    app: &AppHandle<R>,
    run_id: &str,
    reason: &str,
    full: &str,
    conversation_revision: u64,
) {
    emit_run_event(
        app,
        run_id,
        terminal_run_event(reason, full, conversation_revision),
    );
}

pub struct RegisteredRunGuard<R: crate::host::Runtime = crate::host::DefaultRuntime> {
    app: AppHandle<R>,
    run_id: String,
    base_revision: u64,
    deferred: bool,
}

impl<R: crate::host::Runtime> RegisteredRunGuard<R> {
    pub fn new(app: &AppHandle<R>, run_id: &str, base_revision: u64) -> Self {
        Self {
            app: app.clone(),
            run_id: run_id.to_string(),
            base_revision,
            deferred: false,
        }
    }

    pub fn defer_terminal(&mut self) {
        self.deferred = true;
    }
}

impl<R: crate::host::Runtime> Drop for RegisteredRunGuard<R> {
    fn drop(&mut self) {
        let already_terminal = self
            .app
            .state::<AppState>()
            .chat_protocol()
            .hub()
            .runs
            .get(&self.run_id)
            .is_some_and(|run| run.terminal_at.is_some());
        if !self.deferred && !already_terminal {
            finish_run(
                &self.app,
                &self.run_id,
                "run exited before persistence completed",
                "",
                self.base_revision,
            );
        }
    }
}

pub fn withdraw_tool_approval<R: crate::host::Runtime>(app: &AppHandle<R>, interaction_id: &str) {
    let state = app.state::<AppState>();
    {
        let mut hub = state.chat_protocol().hub();
        if let Some(event) = hub.withdraw_tool_approval(interaction_id) {
            emit_protocol_with_hub(app, &hub, ChatProtocolEvent::Run(event));
        }
    }
    state.chat_protocol().wait_changed.notify_waiters();
}

pub fn resolve_session_consent(app: &AppHandle, run_id: &str) {
    let state = app.state::<AppState>();
    let resolved = {
        let mut hub = state.chat_protocol().hub();
        if let Some(event) = hub.resolve_session_consent(run_id) {
            emit_protocol_with_hub(app, &hub, ChatProtocolEvent::Run(event));
            true
        } else {
            false
        }
    };
    if !resolved {
        super::inbox::consent_resolved(app, run_id);
    }
    state.chat_protocol().wait_changed.notify_waiters();
}

pub fn resolve_user_prompt(app: &AppHandle, run_id: &str, interaction_id: &str) {
    let state = app.state::<AppState>();
    {
        let mut hub = state.chat_protocol().hub();
        if let Some(event) = hub.resolve_user_prompt(run_id, interaction_id) {
            emit_protocol_with_hub(app, &hub, ChatProtocolEvent::Run(event));
        }
    }
    state.chat_protocol().wait_changed.notify_waiters();
    if let Some(queue) = app.try_state::<crate::chat::orchestration_queue::OrchestrationQueue>() {
        queue.on_child_question_resolved(app, interaction_id);
    }
}

pub fn emit_conversation_event(
    app: &AppHandle,
    conversation_id: &str,
    revision: u64,
    event: ChatConversationEvent,
) {
    emit_protocol(
        app,
        ChatProtocolEvent::Conversation(ChatConversationEventEnvelope {
            protocol_version: CHAT_PROTOCOL_VERSION,
            scope: ChatProtocolScope::Conversation,
            conversation_id: conversation_id.to_string(),
            revision,
            event,
        }),
    );
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn chat_sync_state(
    app: AppHandle,
    request: ChatSyncRequest,
) -> Result<ChatSyncResult, String> {
    if request.protocol_version != CHAT_PROTOCOL_VERSION {
        return Err(format!(
            "chat protocol version mismatch: expected {}, received {}",
            CHAT_PROTOCOL_VERSION, request.protocol_version
        ));
    }
    let sync_app = app.clone();
    let (mut result, request) = crate::host::async_runtime::spawn_blocking(move || {
        let result = sync_app.state::<AppState>().chat_protocol().sync(&request);
        result.map(|result| (result, request))
    })
    .await
    .map_err(|e| e.to_string())??;
    let repository = crate::chat::repository::repository(&app);
    if let Some(after) = request.after {
        let app = app.clone();
        let id = request.conversation_id.clone();
        let (revision, replay) = repository
            .with_conversation_storage(
                &request.conversation_id,
                move || {
                    let path = super::storage::conversation_file_path(&app, &id)?;
                    match std::fs::metadata(path) {
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                            Ok((None, None))
                        }
                        Err(error) => Err(error.to_string()),
                        Ok(_) => super::history_projection::read(&app, &id, |view| {
                            Ok((Some(view.revision), view.replay(&after)?))
                        }),
                    }
                },
                "resume conversation history",
            )
            .await
            .map_err(crate::chat::repository::repository_error)?;
        result.conversation_revision = revision;
        result.history_replay = replay;
    } else {
        result.conversation_revision = repository
            .revision(&app, &request.conversation_id)
            .await
            .map_err(crate::chat::repository::repository_error)?;
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workbench_only_advertises_unresolved_interactions() {
        let protocol = ChatProtocolState::default();
        let mut hub = protocol.hub();
        hub.register("conv", "run", "msg", 0).unwrap();
        hub.push("run", ChatRunEvent::SessionConsentRequested)
            .unwrap();
        drop(hub);
        assert_eq!(
            protocol.pending_interaction_refs(),
            vec![serde_json::json!({
                "conversationId": "conv", "runId": "run", "interactionId": "run", "kind": "consent"
            })]
        );
        protocol.hub().resolve_session_consent("run");
        assert!(protocol.pending_interaction_refs().is_empty());
    }

    #[test]
    fn protocol_owner_exposes_only_matching_live_run_snapshot() {
        let protocol = ChatProtocolState::default();
        protocol.hub().register("conversation", "run", "message", 1);
        let snapshot = protocol
            .running_snapshot("conversation", "run", "message")
            .expect("registered run");
        assert_eq!(snapshot.run_id, "run");
        assert!(protocol
            .running_snapshot("another", "run", "message")
            .is_none());
        assert!(protocol
            .running_snapshot("conversation", "run", "wrong-message")
            .is_none());
    }

    fn text_segment(id: &str) -> ChatSegmentPayload {
        ChatSegmentPayload {
            id: id.to_string(),
            kind: ChatSegmentKind::Text,
            phase: ChatSegmentPhase::Plain,
            order: 0,
            step_number: None,
            round: None,
            text: None,
            tool_call_id: None,
        }
    }

    #[test]
    fn journalled_sync_restores_long_answers_and_replays_only_later_commits() {
        let dir = tempfile::tempdir().unwrap();
        let app = crate::host::AppHandle::new(dir.path().to_path_buf());
        let conversation = serde_json::from_value(serde_json::json!({
            "id":"conv_sync","title":"sync","model":"test","provider_id":"test",
            "messages":[],"created_at":1,"updated_at":1
        }))
        .unwrap();
        let state = ChatProtocolState::default();
        let mut hub = state.hub();
        hub.register("conv_sync", "run", "msg_text", 1).unwrap();
        let run = hub.runs.get_mut("run").unwrap();
        let journal = super::super::stream_journal::new_for_app(
            &app,
            &conversation,
            run.snapshot.clone(),
            |_| {},
        )
        .unwrap();
        run.journal = Some(journal);
        let text = format!("开头{}结尾", "中文".repeat(100_000));
        let segment = Some(text_segment("answer"));
        hub.push(
            "run",
            ChatRunEvent::TextDelta {
                delta: text.clone(),
                segment: segment.clone(),
            },
        )
        .unwrap();
        let pinned = hub.runs["run"]
            .journal
            .as_ref()
            .unwrap()
            .text_reader()
            .unwrap();
        let mut earlier = hub.runs["run"].snapshot.clone();
        assert!(earlier.content.len() < text.len());
        let next = hub
            .push(
                "run",
                ChatRunEvent::TextDelta {
                    delta: "追加".into(),
                    segment,
                },
            )
            .unwrap();
        drop(hub);
        pinned.restore(&mut earlier).unwrap();
        assert_eq!(earlier.content, text);
        assert_eq!(earlier.segments[0].text.as_ref(), Some(&text));

        let mut request = ChatSyncRequest {
            conversation_id: "conv_sync".into(),
            protocol_version: CHAT_PROTOCOL_VERSION,
            cursors: vec![],
            after: None,
        };
        for cursors in [
            vec![],
            vec![ChatRunCursor {
                run_id: "run".into(),
                last_seq: next.seq + 7,
            }],
        ] {
            request.cursors = cursors;
            let sync = state.sync(&request).unwrap();
            let ChatRunSync::Snapshot { snapshot } = &sync.runs[0] else {
                panic!("missing full snapshot")
            };
            assert_eq!(snapshot.content, format!("{text}追加"));
            assert_eq!(snapshot.segments[0].text.as_ref(), Some(&snapshot.content));
            assert_eq!(snapshot.last_seq, next.seq);
        }

        request.cursors = vec![ChatRunCursor {
            run_id: "run".into(),
            last_seq: earlier.last_seq,
        }];
        let sync = state.sync(&request).unwrap();
        let ChatRunSync::Events { events, .. } = &sync.runs[0] else {
            panic!("missing delta")
        };
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].seq, next.seq);

        let path = app
            .path()
            .app_data_dir()
            .unwrap()
            .join("conversations/.stream-drafts/conv_sync.msg_text.stream.sqlite3");
        let db = rusqlite::Connection::open(path).unwrap();
        db.execute_batch("CREATE TRIGGER reject_text BEFORE INSERT ON text_parts BEGIN SELECT RAISE(ABORT,'disk fault'); END").unwrap();
        let notice = state
            .hub()
            .push(
                "run",
                ChatRunEvent::TextDelta {
                    delta: "未提交".into(),
                    segment: None,
                },
            )
            .unwrap();
        assert!(matches!(
            notice.event,
            ChatRunEvent::StatusNoteUpdated { .. }
        ));
        request.cursors.clear();
        let sync = state.sync(&request).unwrap();
        let ChatRunSync::Snapshot { snapshot } = &sync.runs[0] else {
            panic!("missing committed snapshot")
        };
        assert_eq!(snapshot.content, format!("{text}追加"));
    }
}
