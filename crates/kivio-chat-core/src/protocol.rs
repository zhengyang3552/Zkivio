use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

use kivio_agent_sdk::model::types::ModelArtifact as ChatToolArtifact;
use kivio_host_core::chat_types::ToolCallRecord;

pub use kivio_host_core::chat_protocol::*;

pub const MAX_REPLAY_EVENTS: usize = 512;
pub const MAX_REPLAY_BYTES: usize = 2 * 1024 * 1024;
/// 运行中快照的正文/推理字段字节上限。replay 有 2MB 裁剪，但 fold_snapshot 持续
/// 追加的快照本体没有——超长流式（多工具轮 + 长 reasoning）会让 popout 打开或
/// sync 补缺口时一次性 clone + 序列化数 MB JSON 跨 IPC。留尾裁头：live 视图只要
/// 最近内容；终态后前端整段 reload 会话，落库数据不受影响。
const SNAPSHOT_TEXT_MAX_BYTES: usize = 512 * 1024;
/// 单个段的文本上限（段数本身受轮次约束）。
pub const SNAPSHOT_SEGMENT_MAX_BYTES: usize = 256 * 1024;
// The persisted message owns long answers. Short terminal text can still
// correct an in-progress snapshot or fill one when no chunks were emitted.
const TERMINAL_TEXT_MAX_BYTES: usize = 512;

pub fn terminal_content(full: &str) -> &str {
    if full.len() <= TERMINAL_TEXT_MAX_BYTES {
        full
    } else {
        ""
    }
}

fn bounded_tail(text: &str, max_bytes: usize) -> &str {
    let mut cut = text.len().saturating_sub(max_bytes);
    while !text.is_char_boundary(cut) {
        cut += 1;
    }
    &text[cut..]
}

/// 超限时从头部裁掉多余字节，保住最新的尾部（对齐到字符边界）。
fn cap_text_tail(text: &mut String, max_bytes: usize) {
    if text.len() <= max_bytes {
        return;
    }
    let cut = text.len() - bounded_tail(text, max_bytes).len();
    text.replace_range(..cut, "");
}

fn append_bounded_tail(text: &mut String, delta: &str, max_bytes: usize) {
    if delta.len() >= max_bytes {
        *text = bounded_tail(delta, max_bytes).to_owned();
    } else {
        cap_text_tail(text, max_bytes - delta.len());
        text.push_str(delta);
    }
}
const COMPLETED_RUN_TTL: Duration = Duration::from_secs(5 * 60);
const MAX_COMPLETED_RUNS: usize = 32;
/// Text/Reasoning delta 的合帧窗口。多对话并发时「每 token 一条 IPC 事件」是压垮
/// WebView 主线程和协议锁的主因；窗口内的同段 delta 合并成一条再入库+emit。
/// 前端渲染本身按 50–220ms 合帧，25ms 的后端窗口对观感不可见。
pub const DELTA_COALESCE_WINDOW: Duration = Duration::from_millis(25);
/// 单条合帧缓冲的尺寸上限：SSE 偶发的大块（整段贴文）不该在缓冲里再攒一份。
pub const DELTA_COALESCE_MAX_BYTES: usize = 8 * 1024;

pub fn labels_matching_filters<'a>(
    entries: impl IntoIterator<Item = (&'a str, &'a ChatProtocolFilter)>,
    conversation_id: &str,
    high_frequency: bool,
) -> Vec<String> {
    let entries: Vec<_> = entries.into_iter().collect();
    let exclusive_live = entries.iter().any(|(_, filter)| {
        matches!(filter, ChatProtocolFilter::Conversation(id) if id == conversation_id)
    });
    entries
        .into_iter()
        .filter(|(_, filter)| filter.accepts(conversation_id, high_frequency, exclusive_live))
        .map(|(label, _)| label.to_string())
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PendingDeltaKind {
    Text,
    Reasoning,
}

/// 合帧缓冲：还没入库（没有 seq、不在 replay/snapshot 里）的流式增量。
/// 只有「同 kind + 段 payload 完全相等」的连续 delta 会并进来，所以冲刷时
/// 折叠结果与逐条入库逐字节一致。
#[derive(Debug)]
pub struct PendingDelta {
    kind: PendingDeltaKind,
    delta: String,
    segment: Option<ChatSegmentPayload>,
    buffered_at: Instant,
}

impl PendingDelta {
    pub fn into_event(self) -> ChatRunEvent {
        match self.kind {
            PendingDeltaKind::Text => ChatRunEvent::TextDelta {
                delta: self.delta,
                segment: self.segment,
            },
            PendingDeltaKind::Reasoning => ChatRunEvent::ReasoningDelta {
                delta: self.delta,
                segment: self.segment,
            },
        }
    }
}

pub struct RunState {
    pub journal: Option<crate::stream_journal::StreamJournal>,
    pub journal_failed: bool,
    pub cli_artifacts: Option<Vec<ChatToolArtifact>>,
    pub cli_messages: Option<Vec<ToolCallRecord>>,
    pub snapshot: ChatRunSnapshot,
    pub replay: VecDeque<(usize, ChatRunEventEnvelope)>,
    pub replay_bytes: usize,
    pub terminal_at: Option<Instant>,
    pub pending_delta: Option<PendingDelta>,
    /// 已有一个延迟冲刷任务在飞，别再叠加计时器。
    pub flush_scheduled: bool,
}

#[derive(Default)]
pub struct ChatProtocolHub {
    pub runs: HashMap<String, RunState>,
}

impl ChatProtocolHub {
    pub fn has_running_run(&self, conversation_id: &str) -> bool {
        self.runs
            .values()
            .any(|run| run.snapshot.conversation_id == conversation_id && run.terminal_at.is_none())
    }

    pub fn running_conversation_ids(&self) -> Vec<String> {
        let mut ids: Vec<String> = self
            .runs
            .values()
            .filter(|run| run.terminal_at.is_none())
            .map(|run| run.snapshot.conversation_id.clone())
            .collect();
        ids.sort_unstable();
        ids.dedup();
        ids
    }

    pub fn conversation_run_summary(&self, conversation_id: &str) -> ChatConversationRunSummary {
        let mut is_running = false;
        let mut has_approval = false;
        let mut has_consent = false;
        let mut has_input = false;
        for run in self.runs.values() {
            if run.snapshot.conversation_id != conversation_id || run.terminal_at.is_some() {
                continue;
            }
            is_running = true;
            for pending in &run.snapshot.pending_interactions {
                match pending {
                    ChatPendingInteractionSnapshot::ToolApprovalRequested { .. } => {
                        has_approval = true;
                    }
                    ChatPendingInteractionSnapshot::SessionConsentRequested => {
                        has_consent = true;
                    }
                    ChatPendingInteractionSnapshot::UserPromptRequested { .. } => {
                        has_input = true;
                    }
                }
            }
        }
        let wait_kind = if has_approval {
            Some("approval")
        } else if has_consent {
            Some("consent")
        } else if has_input {
            Some("input")
        } else {
            None
        };
        ChatConversationRunSummary {
            is_running,
            wait_kind,
        }
    }

    pub fn forget_conversation(&mut self, conversation_id: &str) {
        self.runs
            .retain(|_, run| run.snapshot.conversation_id != conversation_id);
    }

    /// The live run that dispatched a sub-agent: its own run, or the live run whose
    /// message holds the dispatching `task` call. Lifecycle events never move into a
    /// later, unrelated run; once the dispatching turn ended there is no live owner.
    pub fn dispatching_run(
        &self,
        conversation_id: &str,
        origin_run_id: &str,
        dispatch_call: &str,
    ) -> Option<String> {
        self.runs
            .values()
            .filter(|run| {
                run.snapshot.conversation_id == conversation_id && run.terminal_at.is_none()
            })
            .find(|run| {
                run.snapshot.run_id == origin_run_id
                    || run
                        .snapshot
                        .tools
                        .iter()
                        .any(|tool| tool.id == dispatch_call)
                    || run
                        .snapshot
                        .segments
                        .iter()
                        .any(|item| item.tool_call_id.as_deref() == Some(dispatch_call))
            })
            .map(|run| run.snapshot.run_id.clone())
    }

    /// Read the authoritative, already folded tool records of this exact live run.
    /// Goal validation must not wait for the assistant's final message to be saved.
    pub fn running_snapshot(
        &self,
        conversation_id: &str,
        run_id: &str,
        message_id: &str,
    ) -> Option<&ChatRunSnapshot> {
        let snapshot = &self.runs.get(run_id)?.snapshot;
        (snapshot.status == ChatRunStatus::Running
            && snapshot.conversation_id == conversation_id
            && snapshot.message_id == message_id)
            .then_some(snapshot)
    }

    fn running_group_keys(&self) -> std::collections::HashSet<(&str, &str)> {
        self.runs
            .values()
            .filter(|run| run.terminal_at.is_none())
            .filter_map(|run| Self::group_recovery_key(&run.snapshot))
            .collect()
    }

    fn group_recovery_key(snapshot: &ChatRunSnapshot) -> Option<(&str, &str)> {
        snapshot
            .recovery
            .as_ref()
            .filter(|group| group.active_arm_count.unwrap_or(group.group_size) > 1)
            .map(|group| (snapshot.conversation_id.as_str(), group.group_id.as_str()))
    }

    fn prune(&mut self) {
        let now = Instant::now();
        let mut completed: Vec<_> = self
            .runs
            .iter()
            .filter_map(|(id, run)| run.terminal_at.map(|at| (id, run, at)))
            .collect();
        let expired = |at| now.duration_since(at) > COMPLETED_RUN_TTL;
        if completed.len() <= MAX_COMPLETED_RUNS && !completed.iter().any(|(_, _, at)| expired(*at))
        {
            return;
        }

        // A settled arm remains part of the recoverable state while a sibling runs.
        let live_groups = self.running_group_keys();
        completed.retain(|(_, run, _)| {
            !Self::group_recovery_key(&run.snapshot).is_some_and(|key| live_groups.contains(&key))
        });
        completed.sort_by_key(|(_, _, at)| *at);
        let overflow = completed.len().saturating_sub(MAX_COMPLETED_RUNS);
        let remove: Vec<_> = completed
            .into_iter()
            .enumerate()
            .take_while(|(index, (_, _, at))| *index < overflow || expired(*at))
            .map(|(_, (id, _, _))| id.clone())
            .collect();
        for id in remove {
            self.runs.remove(&id);
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn register(
        &mut self,
        conversation_id: &str,
        run_id: &str,
        message_id: &str,
        base_revision: u64,
    ) -> Option<ChatRunEventEnvelope> {
        self.register_with_recovery(conversation_id, run_id, message_id, base_revision, None)
    }

    pub fn register_with_recovery(
        &mut self,
        conversation_id: &str,
        run_id: &str,
        message_id: &str,
        base_revision: u64,
        recovery: Option<ChatRunRecoveryMetadata>,
    ) -> Option<ChatRunEventEnvelope> {
        self.prune();
        if self.runs.contains_key(run_id) {
            return None;
        }
        let snapshot = empty_run_snapshot(
            conversation_id,
            run_id,
            message_id,
            base_revision,
            recovery.clone(),
        );
        self.runs.insert(
            run_id.to_string(),
            RunState {
                journal: None,
                journal_failed: false,
                cli_artifacts: Some(Vec::new()),
                cli_messages: Some(Vec::new()),
                snapshot,
                replay: VecDeque::new(),
                replay_bytes: 0,
                terminal_at: None,
                pending_delta: None,
                flush_scheduled: false,
            },
        );
        self.push(run_id, ChatRunEvent::RunStarted { recovery })
            .ok()
    }

    pub fn push(
        &mut self,
        run_id: &str,
        event: ChatRunEvent,
    ) -> Result<ChatRunEventEnvelope, String> {
        let run = self
            .runs
            .get_mut(run_id)
            .ok_or_else(|| format!("chat protocol run is not registered: {run_id}"))?;
        // HookFailed 是旁路警告（对齐 Pi 的 extension_error），不该被 run 封口绑死。
        // agent_end 脚本常常在 finish_run 之后才跑完；其它内容事件仍拒绝。
        if run.terminal_at.is_some() && !event.is_hook_failed() {
            return Err(format!("chat protocol run is already terminal: {run_id}"));
        }
        // Explicit host messages were committed when the host accepted delivery.
        let staged = matches!(&event, ChatRunEvent::ToolUpdated { tool }
            if run.cli_messages.as_ref().is_some_and(|items| items.iter().any(|item| item.id == tool.id)));
        let first_journal_failure = !run.journal_failed
            && run.journal.as_mut().is_some_and(|journal| {
                journal.has_failed() || (!staged && journal.record_event(&event).is_err())
            });
        if first_journal_failure {
            run.journal_failed = true;
            run.pending_delta = None;
        }
        let event = if run.journal_failed {
            match event {
                // A committed complete reply can still win a race with cancellation.
                ChatRunEvent::RunCompleted { .. } if run.journal.is_none() => event,
                _ if event.is_terminal() => journal_failure_event(run),
                _ if first_journal_failure => journal_failure_note(),
                _ => return Err("Run history journal is unavailable".into()),
            }
        } else {
            event
        };
        let seq = run.snapshot.last_seq.saturating_add(1);
        let envelope = ChatRunEventEnvelope {
            protocol_version: CHAT_PROTOCOL_VERSION,
            scope: ChatProtocolScope::Run,
            conversation_id: run.snapshot.conversation_id.clone(),
            run_id: run.snapshot.run_id.clone(),
            message_id: run.snapshot.message_id.clone(),
            seq,
            base_revision: run.snapshot.base_revision,
            event,
        };
        fold_snapshot(&mut run.snapshot, &envelope.event, false);
        run.snapshot.last_seq = seq;
        if envelope.event.is_terminal() {
            run.terminal_at = Some(Instant::now());
            run.journal = None;
        }
        let bytes = replay_bytes_estimate(&envelope);
        if bytes > MAX_REPLAY_BYTES {
            // This sequence can only be recovered from a snapshot. Skip
            // cloning a payload that would evict itself and all older events.
            run.replay.clear();
            run.replay_bytes = 0;
        } else {
            run.replay.push_back((bytes, envelope.clone()));
            run.replay_bytes = run.replay_bytes.saturating_add(bytes);
        }
        while run.replay.len() > MAX_REPLAY_EVENTS || run.replay_bytes > MAX_REPLAY_BYTES {
            if let Some((removed, _)) = run.replay.pop_front() {
                run.replay_bytes = run.replay_bytes.saturating_sub(removed);
            } else {
                break;
            }
        }
        if envelope.event.is_terminal() {
            self.prune();
        }
        Ok(envelope)
    }

    /// 把该 run 的合帧缓冲作为一条正式事件入库（拿 seq、进 replay/snapshot），
    /// 返回待 emit 的 envelope。没有缓冲或 run 已不在时是 no-op。
    pub fn flush_pending_delta(&mut self, run_id: &str) -> Option<ChatRunEventEnvelope> {
        let pending = self.runs.get_mut(run_id)?.pending_delta.take()?;
        self.push(run_id, pending.into_event()).ok()
    }

    /// 尝试把一条流式 delta 并入合帧缓冲。`Err` 把 delta 原样退回，让调用方走常规
    /// `push`——run 不存在 / 已终态的错误信息是 push 的对外契约，不在这里复刻。
    /// `Ok` 返回（需要立即 emit 的已入库事件, 是否要调度一次延迟冲刷）。
    pub fn buffer_delta(
        &mut self,
        run_id: &str,
        pending: PendingDelta,
    ) -> Result<(Vec<ChatRunEventEnvelope>, bool), PendingDelta> {
        let now = pending.buffered_at;
        let (previous, flush_now, schedule_flush) = {
            let Some(run) = self.runs.get_mut(run_id) else {
                return Err(pending);
            };
            if run.terminal_at.is_some() {
                return Err(pending);
            }
            let previous = match run.pending_delta.as_mut() {
                Some(current)
                    if current.kind == pending.kind && current.segment == pending.segment =>
                {
                    current.delta.push_str(&pending.delta);
                    None
                }
                // 段位或种类切换：旧缓冲先按原顺序入库，再另起新缓冲。
                _ => {
                    let previous = run.pending_delta.take();
                    run.pending_delta = Some(pending);
                    previous
                }
            };
            let current = run
                .pending_delta
                .as_ref()
                .expect("pending delta was just set");
            let flush_now = current.delta.len() >= DELTA_COALESCE_MAX_BYTES
                || now.duration_since(current.buffered_at) >= DELTA_COALESCE_WINDOW;
            let schedule_flush = !flush_now && !run.flush_scheduled;
            if schedule_flush {
                run.flush_scheduled = true;
            }
            (previous, flush_now, schedule_flush)
        };
        let mut envelopes = Vec::new();
        if let Some(previous) = previous {
            if let Ok(envelope) = self.push(run_id, previous.into_event()) {
                envelopes.push(envelope);
            }
        }
        if flush_now {
            if let Some(envelope) = self.flush_pending_delta(run_id) {
                envelopes.push(envelope);
            }
        }
        Ok((envelopes, schedule_flush))
    }

    pub fn sync(&mut self, request: &ChatSyncRequest) -> ChatSyncResult {
        self.prune();
        let cursors: HashMap<_, _> = request
            .cursors
            .iter()
            .map(|cursor| (cursor.run_id.as_str(), cursor.last_seq))
            .collect();
        let known_run_ids: std::collections::HashSet<_> = self
            .runs
            .values()
            .filter(|run| run.snapshot.conversation_id == request.conversation_id)
            .map(|run| run.snapshot.run_id.as_str())
            .collect();
        let missing_run_ids = request
            .cursors
            .iter()
            .filter(|cursor| !known_run_ids.contains(cursor.run_id.as_str()))
            .map(|cursor| cursor.run_id.clone())
            .collect();
        // A window can subscribe between two terminals of the same fan-out.
        // Recover the settled siblings of a still-running group alongside its live arms.
        let running_groups = self.running_group_keys();
        let mut runs = Vec::new();
        for run in self
            .runs
            .values()
            .filter(|run| run.snapshot.conversation_id == request.conversation_id)
        {
            let Some(last_seq) = cursors.get(run.snapshot.run_id.as_str()).copied() else {
                if run.terminal_at.is_none()
                    || Self::group_recovery_key(&run.snapshot)
                        .is_some_and(|key| running_groups.contains(&key))
                {
                    runs.push(ChatRunSync::Snapshot {
                        snapshot: run.snapshot.clone(),
                    });
                }
                continue;
            };
            let cursor_has_gap = last_seq > run.snapshot.last_seq
                || match run.replay.front() {
                    Some((_, first_available)) => last_seq.saturating_add(1) < first_available.seq,
                    None => last_seq < run.snapshot.last_seq,
                };
            if cursor_has_gap {
                runs.push(ChatRunSync::Snapshot {
                    snapshot: run.snapshot.clone(),
                });
                continue;
            }
            let events: Vec<_> = run
                .replay
                .iter()
                .filter(|(_, event)| event.seq > last_seq)
                .map(|(_, event)| event.clone())
                .collect();
            runs.push(ChatRunSync::Events {
                run_id: run.snapshot.run_id.clone(),
                from_seq: last_seq.saturating_add(1),
                through_seq: run.snapshot.last_seq,
                events,
            });
        }
        ChatSyncResult {
            protocol_version: CHAT_PROTOCOL_VERSION,
            conversation_revision: None,
            history_replay: None,
            missing_run_ids,
            runs,
        }
    }

    pub fn withdraw_tool_approval(&mut self, interaction_id: &str) -> Option<ChatRunEventEnvelope> {
        let run_id = self.runs.iter().find_map(|(run_id, run)| {
            run.snapshot
                .pending_interactions
                .iter()
                .any(|event| {
                    matches!(
                        event,
                        ChatPendingInteractionSnapshot::ToolApprovalRequested {
                            interaction_id: pending_id,
                            ..
                        } if pending_id == interaction_id
                    )
                })
                .then(|| run_id.clone())
        })?;
        self.push(
            &run_id,
            ChatRunEvent::ToolApprovalWithdrawn {
                interaction_id: interaction_id.to_string(),
            },
        )
        .ok()
    }

    pub fn resolve_session_consent(&mut self, run_id: &str) -> Option<ChatRunEventEnvelope> {
        let pending = self
            .runs
            .get(run_id)?
            .snapshot
            .pending_interactions
            .iter()
            .any(|pending| {
                matches!(
                    pending,
                    ChatPendingInteractionSnapshot::SessionConsentRequested
                )
            });
        if !pending {
            return None;
        }
        self.push(run_id, ChatRunEvent::SessionConsentResolved).ok()
    }

    pub fn resolve_user_prompt(
        &mut self,
        run_id: &str,
        interaction_id: &str,
    ) -> Option<ChatRunEventEnvelope> {
        let pending = self
            .runs
            .get(run_id)?
            .snapshot
            .pending_interactions
            .iter()
            .any(|pending| {
                matches!(pending, ChatPendingInteractionSnapshot::UserPromptRequested {
                interaction_id: pending_id, ..
            } if pending_id == interaction_id)
            });
        if !pending {
            return None;
        }
        self.push(
            run_id,
            ChatRunEvent::UserPromptResolved {
                interaction_id: interaction_id.to_string(),
            },
        )
        .ok()
    }
}

pub fn truncate_stream_tail(text: &mut String, chars: u32) {
    let keep = text.chars().count().saturating_sub(chars as usize);
    let end = text
        .char_indices()
        .nth(keep)
        .map_or(text.len(), |(index, _)| index);
    text.truncate(end);
}

pub fn empty_run_snapshot(
    conversation_id: &str,
    run_id: &str,
    message_id: &str,
    base_revision: u64,
    recovery: Option<ChatRunRecoveryMetadata>,
) -> ChatRunSnapshot {
    ChatRunSnapshot {
        protocol_version: CHAT_PROTOCOL_VERSION,
        conversation_id: conversation_id.to_string(),
        run_id: run_id.to_string(),
        message_id: message_id.to_string(),
        last_seq: 0,
        base_revision,
        recovery,
        status: ChatRunStatus::Running,
        content: String::new(),
        reasoning: String::new(),
        segments: Vec::new(),
        tools: Vec::new(),
        context_usage: None,
        subagents: Vec::new(),
        compaction: None,
        todo_state: None,
        plan_state: None,
        pending_interactions: Vec::new(),
        warnings: Vec::new(),
        status_note: None,
        retry_status: None,
        cli_connecting_agent: None,
        terminal: None,
    }
}

pub fn fold_snapshot(snapshot: &mut ChatRunSnapshot, event: &ChatRunEvent, recover_full: bool) {
    let text_limit = if recover_full {
        usize::MAX
    } else {
        SNAPSHOT_TEXT_MAX_BYTES
    };
    let segment_limit = if recover_full {
        usize::MAX
    } else {
        SNAPSHOT_SEGMENT_MAX_BYTES
    };
    match event {
        ChatRunEvent::TextDelta { delta, segment } => {
            if !delta.is_empty() {
                snapshot.status_note = None;
                snapshot.retry_status = None;
            }
            append_bounded_tail(&mut snapshot.content, delta, text_limit);
            upsert_segment(&mut snapshot.segments, segment, delta, segment_limit);
        }
        ChatRunEvent::TextSegmentReplaced {
            segment_id,
            text,
            content,
        } => {
            if let Some(segment) = snapshot
                .segments
                .iter_mut()
                .find(|segment| segment.id == *segment_id)
            {
                segment.text = Some(bounded_tail(text, segment_limit).to_owned());
                snapshot.content = bounded_tail(content, text_limit).to_owned();
            }
        }
        ChatRunEvent::ReasoningDelta { delta, segment } => {
            if !delta.is_empty() {
                snapshot.status_note = None;
                snapshot.retry_status = None;
            }
            append_bounded_tail(&mut snapshot.reasoning, delta, text_limit);
            upsert_segment(&mut snapshot.segments, segment, delta, segment_limit);
        }
        ChatRunEvent::StreamAttemptDiscarded {
            text_chars,
            reasoning_chars,
            segment_ids,
            tool_ids,
        } => {
            truncate_stream_tail(&mut snapshot.content, *text_chars);
            truncate_stream_tail(&mut snapshot.reasoning, *reasoning_chars);
            snapshot
                .segments
                .retain(|segment| !segment_ids.contains(&segment.id));
            snapshot.tools.retain(|tool| !tool_ids.contains(&tool.id));
        }
        ChatRunEvent::ToolUpdated { tool } => {
            if let Some(existing) = snapshot.tools.iter_mut().find(|item| item.id == tool.id) {
                *existing = tool.clone();
            } else {
                snapshot.tools.push(tool.clone());
            }
        }
        ChatRunEvent::SubagentUpdated {
            parent_tool_call_id,
            external_session_id,
            task_id,
            name,
            model,
            generation,
            child_run_id,
            progress,
            depth,
            status,
            preview,
            steps,
        } => {
            let update = ChatSubagentSnapshot::SubagentUpdated {
                parent_tool_call_id: parent_tool_call_id.clone(),
                external_session_id: external_session_id.clone(),
                task_id: task_id.clone(),
                name: name.clone(),
                model: model.clone(),
                generation: *generation,
                child_run_id: child_run_id.clone(),
                progress: progress.clone(),
                depth: *depth,
                status: status.clone(),
                preview: preview.clone(),
                steps: steps.clone(),
            };
            let native_task = snapshot.tools.iter().any(|tool| {
                tool.id == *parent_tool_call_id
                    && tool.source == "native"
                    && matches!(tool.name.as_str(), "task" | "native__task")
            });
            if let Some(existing) = snapshot.subagents.iter_mut().find(|pending| {
                matches!(
                    pending,
                    ChatSubagentSnapshot::SubagentUpdated {
                        parent_tool_call_id: pending_tool_id,
                        external_session_id: pending_session_id,
                        task_id: pending_id,
                        ..
                    } if pending_id == task_id && pending_tool_id == parent_tool_call_id
                        && pending_session_id == external_session_id
                )
            }) {
                let ChatSubagentSnapshot::SubagentUpdated {
                    status: previous, ..
                } = &*existing;
                if !native_task
                    || !matches!(
                        previous.as_str(),
                        "completed" | "failed" | "aborted" | "cancelled"
                    )
                {
                    *existing = update;
                }
            } else {
                snapshot.subagents.push(update);
            }
        }
        ChatRunEvent::ContextUsageUpdated { usage } => snapshot.context_usage = Some(usage.clone()),
        ChatRunEvent::CompactionUpdated {
            phase,
            trigger,
            boundary,
            error,
        } => {
            snapshot.compaction = Some(ChatCompactionSnapshot::CompactionUpdated {
                phase: phase.clone(),
                trigger: trigger.clone(),
                boundary: boundary.clone(),
                error: error.clone(),
            })
        }
        ChatRunEvent::TodoUpdated { todo_state } => snapshot.todo_state = Some(todo_state.clone()),
        ChatRunEvent::PlanUpdated { plan_state } => snapshot.plan_state = Some(plan_state.clone()),
        ChatRunEvent::SessionConsentRequested => snapshot
            .pending_interactions
            .push(ChatPendingInteractionSnapshot::SessionConsentRequested),
        ChatRunEvent::SessionConsentResolved => {
            snapshot.pending_interactions.retain(|pending| {
                !matches!(
                    pending,
                    ChatPendingInteractionSnapshot::SessionConsentRequested
                )
            });
        }
        ChatRunEvent::ToolApprovalRequested {
            interaction_id,
            tool_call_id,
            name,
            source,
            server_id,
            target,
            arguments_preview,
            sensitivity,
        } => {
            snapshot.pending_interactions.push(
                ChatPendingInteractionSnapshot::ToolApprovalRequested {
                    interaction_id: interaction_id.clone(),
                    tool_call_id: tool_call_id.clone(),
                    name: name.clone(),
                    source: source.clone(),
                    server_id: server_id.clone(),
                    target: target.clone(),
                    arguments_preview: arguments_preview.clone(),
                    sensitivity: sensitivity.clone(),
                },
            );
        }
        ChatRunEvent::UserPromptRequested {
            interaction_id,
            tool_call_id,
            name,
            source,
            prompt,
            structured_content,
        } => {
            snapshot.pending_interactions.push(
                ChatPendingInteractionSnapshot::UserPromptRequested {
                    interaction_id: interaction_id.clone(),
                    tool_call_id: tool_call_id.clone(),
                    name: name.clone(),
                    source: source.clone(),
                    prompt: prompt.clone(),
                    structured_content: structured_content.clone(),
                },
            );
        }
        ChatRunEvent::UserPromptResolved { interaction_id } => {
            snapshot.pending_interactions.retain(|pending| !matches!(pending,
                ChatPendingInteractionSnapshot::UserPromptRequested { interaction_id: pending_id, .. }
                if pending_id == interaction_id
            ));
        }
        ChatRunEvent::ToolApprovalWithdrawn { interaction_id } => {
            snapshot
                .pending_interactions
                .retain(|pending| match pending {
                    ChatPendingInteractionSnapshot::ToolApprovalRequested {
                        interaction_id: pending_id,
                        ..
                    } => pending_id != interaction_id,
                    _ => true,
                });
        }
        ChatRunEvent::HookFailed {
            hook_name,
            event,
            message,
        } => {
            snapshot.warnings.push(ChatWarningSnapshot::HookFailed {
                hook_name: hook_name.clone(),
                event: event.clone(),
                message: message.clone(),
            });
            if snapshot.warnings.len() > 20 {
                snapshot.warnings.remove(0);
            }
        }
        ChatRunEvent::StatusNoteUpdated { note, retry } => {
            snapshot.status_note = note.clone();
            snapshot.retry_status = retry.clone();
        }
        ChatRunEvent::CliConnectionUpdated { agent } => {
            snapshot.cli_connecting_agent.clone_from(agent);
        }
        ChatRunEvent::RunCompleted {
            full,
            conversation_revision,
            withdrawn,
        } => {
            snapshot.status = ChatRunStatus::Completed;
            if *withdrawn == Some(true) {
                snapshot.content.clear();
            } else {
                apply_terminal_preview(&mut snapshot.content, full);
            }
            snapshot.terminal = Some(ChatTerminalSnapshot::RunCompleted {
                full: full.clone(),
                conversation_revision: *conversation_revision,
                withdrawn: *withdrawn,
            });
            snapshot.pending_interactions.clear();
            snapshot.status_note = None;
            snapshot.retry_status = None;
            snapshot.cli_connecting_agent = None;
        }
        ChatRunEvent::RunFailed {
            error,
            full,
            conversation_revision,
        } => {
            snapshot.status = ChatRunStatus::Failed;
            apply_terminal_preview(&mut snapshot.content, full);
            snapshot.terminal = Some(ChatTerminalSnapshot::RunFailed {
                error: error.clone(),
                full: full.clone(),
                conversation_revision: *conversation_revision,
            });
            snapshot.pending_interactions.clear();
            snapshot.status_note = None;
            snapshot.retry_status = None;
            snapshot.cli_connecting_agent = None;
        }
        ChatRunEvent::RunCancelled {
            full,
            conversation_revision,
        } => {
            snapshot.status = ChatRunStatus::Cancelled;
            apply_terminal_preview(&mut snapshot.content, full);
            snapshot.terminal = Some(ChatTerminalSnapshot::RunCancelled {
                full: full.clone(),
                conversation_revision: *conversation_revision,
            });
            snapshot.pending_interactions.clear();
            snapshot.status_note = None;
            snapshot.retry_status = None;
            snapshot.cli_connecting_agent = None;
        }
        _ => {}
    }
}

fn apply_terminal_preview(content: &mut String, preview: &str) {
    if !preview.is_empty() {
        *content = bounded_tail(preview, SNAPSHOT_TEXT_MAX_BYTES).to_owned();
    }
}

fn upsert_segment(
    segments: &mut Vec<ChatSegmentPayload>,
    segment: &Option<ChatSegmentPayload>,
    delta: &str,
    segment_limit: usize,
) {
    let Some(segment) = segment else { return };
    let existing = if segments.last().is_some_and(|tail| tail.id == segment.id) {
        Some(segments.len() - 1)
    } else {
        segments.iter().position(|item| item.id == segment.id)
    };
    let text = if let Some(index) = existing {
        let mut accumulated = segments[index].text.take().unwrap_or_default();
        append_bounded_tail(&mut accumulated, delta, segment_limit);
        accumulated
    } else {
        let base = segment.text.as_deref().unwrap_or_default();
        if base.ends_with(delta) {
            bounded_tail(base, segment_limit).to_owned()
        } else if delta.len() >= segment_limit {
            bounded_tail(delta, segment_limit).to_owned()
        } else {
            let mut text = bounded_tail(base, segment_limit - delta.len()).to_owned();
            text.push_str(delta);
            text
        }
    };
    let segment = ChatSegmentPayload {
        id: segment.id.clone(),
        kind: segment.kind.clone(),
        phase: segment.phase,
        order: segment.order,
        step_number: segment.step_number,
        round: segment.round,
        text: Some(text),
        tool_call_id: segment.tool_call_id.clone(),
    };
    let order_changed = if let Some(index) = existing {
        let order_changed = segments[index].order != segment.order;
        segments[index] = segment;
        order_changed
    } else {
        let out_of_order = segments
            .last()
            .is_some_and(|tail| tail.order > segment.order);
        segments.push(segment);
        out_of_order
    };
    if order_changed {
        segments.sort_by_key(|item| item.order);
    }
}

/// Host consumers receive every protocol event, including those produced with
/// no window attached. Only the desktop build fans out to WebView channels.

pub fn journal_failure_note() -> ChatRunEvent {
    ChatRunEvent::StatusNoteUpdated {
        note: Some("无法保存回复进度，正在停止生成。".into()),
        retry: None,
    }
}

pub fn journal_failure_event(run: &RunState) -> ChatRunEvent {
    terminal_run_event(
        "无法保存回复进度，已停止生成。请检查磁盘空间和数据目录的写入权限，已有记录仍可恢复。",
        &run.snapshot.content,
        run.snapshot.base_revision,
    )
}

/// 一遍纯属浪费——delta 和终态按字段长度估；其它低频事件实序列化拿准数。
pub fn replay_bytes_estimate(envelope: &ChatRunEventEnvelope) -> usize {
    const ENVELOPE_OVERHEAD: usize = 128;
    const SEGMENT_OVERHEAD: usize = 160;
    let base = ENVELOPE_OVERHEAD
        + envelope.conversation_id.len()
        + envelope.run_id.len()
        + envelope.message_id.len();
    match &envelope.event {
        ChatRunEvent::TextDelta { delta, segment }
        | ChatRunEvent::ReasoningDelta { delta, segment } => {
            let segment_bytes = segment.as_ref().map_or(0, |segment| {
                SEGMENT_OVERHEAD
                    + segment.id.len()
                    + segment.text.as_ref().map_or(0, |text| text.len())
            });
            base + delta.len() + segment_bytes
        }
        ChatRunEvent::RunCompleted { full, .. } | ChatRunEvent::RunCancelled { full, .. } => {
            base + full.len() * 6
        }
        ChatRunEvent::RunFailed { full, error, .. } => base + (full.len() + error.len()) * 6,
        _ => serde_json::to_vec(envelope)
            .map(|value| value.len())
            .unwrap_or(0)
            .max(base),
    }
}

/// 能进合帧缓冲的 delta 拆出来；其余事件原样退回。段 payload 自带 `text` 的 delta 不合
/// 帧——fold 的 `ends_with` 去重语义对「合并后的 delta」不再成立，宁可单发。
pub fn split_coalescible_delta(event: ChatRunEvent) -> Result<PendingDelta, ChatRunEvent> {
    let has_inline_text = |segment: &Option<ChatSegmentPayload>| {
        segment
            .as_ref()
            .is_some_and(|segment| segment.text.is_some())
    };
    match event {
        ChatRunEvent::TextDelta { delta, segment } if !has_inline_text(&segment) => {
            Ok(PendingDelta {
                kind: PendingDeltaKind::Text,
                delta,
                segment,
                buffered_at: Instant::now(),
            })
        }
        ChatRunEvent::ReasoningDelta { delta, segment } if !has_inline_text(&segment) => {
            Ok(PendingDelta {
                kind: PendingDeltaKind::Reasoning,
                delta,
                segment,
                buffered_at: Instant::now(),
            })
        }
        other => Err(other),
    }
}

pub fn terminal_run_event(reason: &str, full: &str, conversation_revision: u64) -> ChatRunEvent {
    let full = terminal_content(full).to_owned();
    match reason {
        "done" | "completed" | "recovered" => ChatRunEvent::RunCompleted {
            full,
            conversation_revision,
            withdrawn: None,
        },
        "cancelled" => ChatRunEvent::RunCancelled {
            full,
            conversation_revision,
        },
        error => ChatRunEvent::RunFailed {
            error: bounded_tail(error, TERMINAL_TEXT_MAX_BYTES).to_owned(),
            full,
            conversation_revision,
        },
    }
}

/// Stored message that owns the dispatching 	ask call; the latest visible message
/// only when that call is not stored yet.
pub fn dispatching_message_id(
    messages: &[crate::types::ChatMessage],
    dispatch_call: &str,
) -> Option<String> {
    messages
        .iter()
        .rev()
        .find(|message| {
            message
                .tool_calls
                .iter()
                .any(|call| call.id == dispatch_call)
        })
        .or_else(|| {
            messages
                .iter()
                .rev()
                .find(|message| !message.id.starts_with("subagent-result-"))
        })
        .map(|message| message.id.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subagent_lifecycle_stays_with_the_dispatching_turn() {
        let tool = |id: &str| -> ChatRunEvent {
            serde_json::from_value(serde_json::json!({
                "type":"tool_updated",
                "tool":{"id":id,"name":"task","source":"native","serverId":null,"status":"running",
                    "argumentsPreview":"{}","resultPreview":null,"error":null,"startedAt":null,
                    "completedAt":null,"durationMs":null,"round":1,"sensitive":false,"artifacts":[],
                    "traceId":null,"spanId":null,"structuredContent":null}
            }))
            .unwrap()
        };
        let mut hub = ChatProtocolHub::default();
        hub.register("conv", "first", "first-message", 0).unwrap();
        hub.push("first", tool("dispatch")).unwrap();
        assert_eq!(
            hub.dispatching_run("conv", "first", "dispatch").as_deref(),
            Some("first")
        );
        // A continuation under a new run id still owns the message with the task call.
        assert_eq!(
            hub.dispatching_run("conv", "retired", "dispatch")
                .as_deref(),
            Some("first")
        );
        hub.runs.get_mut("first").unwrap().terminal_at = Some(Instant::now());
        hub.register("conv", "second", "second-message", 0).unwrap();
        assert_eq!(
            hub.dispatching_run("conv", "first", "dispatch"),
            None,
            "an unrelated later turn must not adopt the finish event"
        );

        let messages: Vec<crate::types::ChatMessage> = serde_json::from_value(serde_json::json!([
            {"id":"user-1","role":"user","content":"start","timestamp":1},
            {"id":"first-message","role":"assistant","content":"started","timestamp":2,
             "tool_calls":[{"id":"dispatch","name":"task","arguments":"{}","status":"success"}]},
            {"id":"user-2","role":"user","content":"next","timestamp":3},
            {"id":"second-message","role":"assistant","content":"later","timestamp":4},
            {"id":"subagent-result-x","role":"assistant","content":"report","timestamp":5}
        ]))
        .unwrap();
        assert_eq!(
            dispatching_message_id(&messages, "dispatch").as_deref(),
            Some("first-message")
        );
        assert_eq!(
            dispatching_message_id(&messages, "unknown").as_deref(),
            Some("second-message")
        );
    }

    #[test]
    fn sync_snapshot_keeps_terminal_task_progress_when_a_stale_event_arrives() {
        let mut hub = ChatProtocolHub::default();
        hub.register("conv", "run", "message", 0).unwrap();
        let tool: ChatRunEvent = serde_json::from_value(serde_json::json!({
            "type":"tool_updated",
            "tool":{"id":"call","name":"task","source":"native","serverId":null,"status":"running",
                "argumentsPreview":"{}","resultPreview":null,"error":null,"startedAt":null,
                "completedAt":null,"durationMs":null,"round":1,"sensitive":false,"artifacts":[],
                "traceId":null,"spanId":null,"structuredContent":null}
        }))
        .unwrap();
        hub.push("run", tool).unwrap();
        let update = |id: &str, status: &str, preview: &str| -> ChatRunEvent {
            serde_json::from_value(serde_json::json!({
                "type":"subagent_updated", "parentToolCallId":"call", "taskId":id,
                "name":id, "model":null, "depth":1, "status":status, "preview":preview, "steps":[]
            }))
            .unwrap()
        };
        hub.push("run", update("a", "completed", "A final"))
            .unwrap();
        hub.push("run", update("b", "running", "B working"))
            .unwrap();
        hub.push("run", update("a", "running", "A stale")).unwrap();
        let snapshot = &hub.runs.get("run").unwrap().snapshot;
        let progress = serde_json::to_value(&snapshot.subagents).unwrap();
        assert_eq!(progress[0]["status"], "completed");
        assert_eq!(progress[0]["preview"], "A final");
        assert_eq!(progress[1]["status"], "running");
        assert_eq!(progress[1]["preview"], "B working");
    }

    #[test]
    fn serializes_exact_camel_case_wire_shape() {
        let mut hub = ChatProtocolHub::default();
        let event = hub.register("conv", "run", "message", 7).unwrap();
        assert_eq!(
            serde_json::to_value(ChatProtocolEvent::Run(event)).unwrap(),
            serde_json::json!({
                "protocolVersion": 1,
                "scope": "run",
                "conversationId": "conv",
                "runId": "run",
                "messageId": "message",
                "seq": 1,
                "baseRevision": 7,
                "type": "run_started",
                "recovery": null
            })
        );
    }

    #[test]
    fn all_protocol_events_have_exact_wire_shapes() {
        let run_events = vec![
            serde_json::json!({"type": "run_started", "recovery": null}),
            serde_json::json!({"type": "text_delta", "delta": "text", "segment": null}),
            serde_json::json!({"type": "reasoning_delta", "delta": "thought", "segment": null}),
            serde_json::json!({
                "type": "tool_updated",
                "tool": {
                    "id": "tool", "name": "read_file", "source": "native", "serverId": null,
                    "status": "running", "argumentsPreview": "{}", "resultPreview": null,
                    "error": null, "startedAt": 1, "completedAt": null, "durationMs": null,
                    "round": 1, "sensitive": false, "artifacts": [], "traceId": null,
                    "spanId": null, "structuredContent": null
                }
            }),
            serde_json::json!({
                "type": "subagent_updated", "parentToolCallId": "tool", "taskId": "task",
                "name": "reviewer", "model": null, "depth": 1, "status": "running",
                "preview": null, "steps": []
            }),
            serde_json::json!({
                "type": "context_usage_updated",
                "usage": {
                    "usedTokens": 10, "contextWindowTokens": 100,
                    "tokenCountSource": "provider_context_reported",
                    "cacheInputTokens": 100, "cacheReadTokens": 88,
                    "measurementSeq": 0, "lifecycleId": 0
                }
            }),
            serde_json::json!({
                "type": "compaction_updated", "phase": "started", "trigger": null,
                "boundary": null
            }),
            serde_json::json!({
                "type": "todo_updated", "todoState": {"items": [], "updatedAt": 1}
            }),
            serde_json::json!({
                "type": "plan_updated",
                "planState": {"mode": "plan", "status": "draft", "plan": "step", "updatedAt": 1}
            }),
            serde_json::json!({"type": "session_consent_requested"}),
            serde_json::json!({"type": "session_consent_resolved"}),
            serde_json::json!({
                "type": "tool_approval_requested", "interactionId": "approve-1", "toolCallId": "tool", "name": "shell",
                "source": "native", "serverId": null, "target": "repo",
                "argumentsPreview": "cmd", "sensitivity": "sensitive"
            }),
            serde_json::json!({"type": "tool_approval_withdrawn", "interactionId": "approve-1"}),
            serde_json::json!({
                "type": "user_prompt_requested", "interactionId": "ask-1", "toolCallId": "ask", "name": "ask_user",
                "source": "native", "prompt": {"title": null, "questions": []},
                "structuredContent": null
            }),
            serde_json::json!({
                "type": "hook_failed", "hookName": "after", "event": "stop", "message": "failed"
            }),
            serde_json::json!({"type": "status_note_updated", "note": "retry 2/10"}),
            serde_json::json!({"type": "status_note_updated", "note": null}),
            serde_json::json!({
                "type": "queued_texts_restored", "texts": ["Change direction"]
            }),
            serde_json::json!({
                "type": "run_completed", "full": "answer", "conversationRevision": 2
            }),
            serde_json::json!({
                "type": "run_failed", "error": "failed", "full": "partial",
                "conversationRevision": 2
            }),
            serde_json::json!({
                "type": "run_cancelled", "full": "partial", "conversationRevision": 2
            }),
        ];
        for (index, expected_event) in run_events.into_iter().enumerate() {
            let event: ChatRunEvent = serde_json::from_value(expected_event.clone()).unwrap();
            let envelope = ChatRunEventEnvelope {
                protocol_version: CHAT_PROTOCOL_VERSION,
                scope: ChatProtocolScope::Run,
                conversation_id: "conv".to_string(),
                run_id: "run".to_string(),
                message_id: "message".to_string(),
                seq: index as u64 + 1,
                base_revision: 7,
                event,
            };
            let mut expected = serde_json::json!({
                "protocolVersion": 1, "scope": "run", "conversationId": "conv",
                "runId": "run", "messageId": "message", "seq": index as u64 + 1,
                "baseRevision": 7
            });
            expected
                .as_object_mut()
                .unwrap()
                .extend(expected_event.as_object().unwrap().clone());
            assert_eq!(serde_json::to_value(envelope).unwrap(), expected);
        }

        let conversation_events = vec![
            serde_json::json!({"type": "title_updated", "title": "Weather"}),
            serde_json::json!({
                "type": "context_updated",
                "contextState": {
                    "estimatedInputTokens": 0, "contextWindowTokens": null,
                    "contextWindowEstimated": false, "autoCompactThresholdTokens": null, "usageRatio": null, "status": "idle",
                    "segments": [], "lastMeasuredAt": 1, "lastCompressedAt": null,
                    "reportedContextTokens": null, "cacheHitRate": null,
                    "measurementSeq": 0, "lifecycleId": 0,
                    "compressedMessageCount": 0, "compressionCount": 0, "summary": null,
                    "compactionBoundaries": [], "clearBoundaries": [], "warning": null, "contextSource": null,
                    "tokenCountSource": null, "sessionInputTokens": null,
                    "sessionOutputTokens": null, "externalAgentId": null, "externalModel": null
                }
            }),
            serde_json::json!({
                "type": "todo_updated", "todoState": {"items": [], "updatedAt": 1}
            }),
            serde_json::json!({
                "type": "plan_updated",
                "planState": {"mode": "act", "status": "empty", "plan": null, "updatedAt": 1}
            }),
        ];
        for (index, expected_event) in conversation_events.into_iter().enumerate() {
            let event: ChatConversationEvent =
                serde_json::from_value(expected_event.clone()).unwrap();
            let envelope = ChatConversationEventEnvelope {
                protocol_version: CHAT_PROTOCOL_VERSION,
                scope: ChatProtocolScope::Conversation,
                conversation_id: "conv".to_string(),
                revision: index as u64 + 1,
                event,
            };
            let mut expected = serde_json::json!({
                "protocolVersion": 1, "scope": "conversation", "conversationId": "conv",
                "revision": index as u64 + 1
            });
            expected
                .as_object_mut()
                .unwrap()
                .extend(expected_event.as_object().unwrap().clone());
            assert_eq!(serde_json::to_value(envelope).unwrap(), expected);
        }
    }

    #[test]
    fn rejects_unknown_wire_fields() {
        let value = serde_json::json!({
            "protocolVersion": 1,
            "scope": "run",
            "conversationId": "conv",
            "runId": "run",
            "messageId": "message",
            "seq": 1,
            "baseRevision": 0,
            "type": "run_started",
            "recovery": null,
            "unexpected": true
        });
        assert!(serde_json::from_value::<ChatProtocolEvent>(value).is_err());
    }

    #[test]
    fn rejects_wrong_protocol_version_during_rust_decode() {
        let value = serde_json::json!({
            "protocolVersion": CHAT_PROTOCOL_VERSION + 1,
            "scope": "run",
            "conversationId": "conv",
            "runId": "run",
            "messageId": "message",
            "seq": 1,
            "baseRevision": 0,
            "type": "run_started",
            "recovery": null
        });
        assert!(serde_json::from_value::<ChatProtocolEvent>(value).is_err());
    }

    #[test]
    fn assigns_sequence_and_replays_after_cursor() {
        let mut hub = ChatProtocolHub::default();
        let started = hub.register("conv", "run", "message", 7).unwrap();
        assert_eq!(started.seq, 1);
        hub.push(
            "run",
            ChatRunEvent::TextDelta {
                delta: "a".into(),
                segment: None,
            },
        )
        .unwrap();
        let result = hub.sync(&ChatSyncRequest {
            after: None,
            protocol_version: CHAT_PROTOCOL_VERSION,
            conversation_id: "conv".into(),
            cursors: vec![ChatRunCursor {
                run_id: "run".into(),
                last_seq: 1,
            }],
        });
        let ChatRunSync::Events { events, .. } = &result.runs[0] else {
            panic!("expected replay");
        };
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].seq, 2);
    }

    #[test]
    fn rejects_events_after_terminal() {
        let mut hub = ChatProtocolHub::default();
        hub.register("conv", "run", "message", 0).unwrap();
        hub.push(
            "run",
            ChatRunEvent::RunCompleted {
                full: "done".into(),
                conversation_revision: 3,
                withdrawn: None,
            },
        )
        .unwrap();
        assert!(hub
            .push(
                "run",
                ChatRunEvent::TextDelta {
                    delta: "late".into(),
                    segment: None,
                },
            )
            .is_err());
    }

    #[test]
    fn accepts_hook_failed_after_terminal() {
        let mut hub = ChatProtocolHub::default();
        hub.register("conv", "run", "message", 0).unwrap();
        hub.push(
            "run",
            ChatRunEvent::RunCompleted {
                full: "done".into(),
                conversation_revision: 3,
                withdrawn: None,
            },
        )
        .unwrap();
        let envelope = hub
            .push(
                "run",
                ChatRunEvent::HookFailed {
                    hook_name: "after".into(),
                    event: "agent_end".into(),
                    message: "boom".into(),
                },
            )
            .expect("hook_failed must land after the run is terminal");
        assert!(matches!(
            envelope.event,
            ChatRunEvent::HookFailed { ref hook_name, .. } if hook_name == "after"
        ));
        assert_eq!(
            hub.runs.get("run").unwrap().snapshot.warnings.len(),
            1,
            "post-terminal hook_failed still folds into the snapshot"
        );
        assert!(
            hub.push(
                "run",
                ChatRunEvent::TextDelta {
                    delta: "late".into(),
                    segment: None,
                },
            )
            .is_err(),
            "content events stay rejected after terminal"
        );
    }

    #[test]
    fn hook_failed_on_unknown_run_is_not_recorded() {
        let mut hub = ChatProtocolHub::default();
        assert!(hub
            .push(
                "missing",
                ChatRunEvent::HookFailed {
                    hook_name: "after".into(),
                    event: "agent_end".into(),
                    message: "boom".into(),
                },
            )
            .is_err());
    }

    #[test]
    fn falls_back_to_snapshot_when_cursor_is_evicted() {
        let mut hub = ChatProtocolHub::default();
        hub.register("conv", "run", "message", 0).unwrap();
        for _ in 0..MAX_REPLAY_EVENTS + 10 {
            hub.push(
                "run",
                ChatRunEvent::TextDelta {
                    delta: "x".into(),
                    segment: None,
                },
            )
            .unwrap();
        }
        let result = hub.sync(&ChatSyncRequest {
            after: None,
            protocol_version: CHAT_PROTOCOL_VERSION,
            conversation_id: "conv".into(),
            cursors: vec![ChatRunCursor {
                run_id: "run".into(),
                last_seq: 1,
            }],
        });
        assert!(matches!(result.runs[0], ChatRunSync::Snapshot { .. }));
    }

    #[test]
    fn running_snapshot_text_is_capped_keeping_tail() {
        let mut hub = ChatProtocolHub::default();
        hub.register("conv", "run", "message", 0).unwrap();
        let chunk = "中x".repeat(SNAPSHOT_TEXT_MAX_BYTES / 8);
        for _ in 0..3 {
            hub.push(
                "run",
                ChatRunEvent::TextDelta {
                    delta: chunk.clone(),
                    segment: None,
                },
            )
            .unwrap();
        }
        let snapshot = &hub.runs["run"].snapshot;
        assert!(snapshot.content.len() <= SNAPSHOT_TEXT_MAX_BYTES);
        assert!(snapshot.content.ends_with('x'));
        // 裁切必须落在字符边界上，不能产出半个 UTF-8 字符。
        assert!(snapshot.content.is_char_boundary(0));
    }

    #[test]
    fn first_mount_returns_aggregate_snapshot() {
        let mut hub = ChatProtocolHub::default();
        hub.register("conv", "run", "message", 0).unwrap();
        hub.push(
            "run",
            ChatRunEvent::TextDelta {
                delta: "complete state".into(),
                segment: None,
            },
        )
        .unwrap();
        let result = hub.sync(&ChatSyncRequest {
            after: None,
            protocol_version: CHAT_PROTOCOL_VERSION,
            conversation_id: "conv".into(),
            cursors: Vec::new(),
        });
        let ChatRunSync::Snapshot { snapshot } = &result.runs[0] else {
            panic!("expected snapshot");
        };
        assert_eq!(snapshot.content, "complete state");
        assert_eq!(snapshot.last_seq, 2);
    }

    #[test]
    fn recovery_metadata_is_preserved_in_run_started_and_snapshot() {
        let mut hub = ChatProtocolHub::default();
        let recovery = ChatRunRecoveryMetadata {
            active_arm_count: None,
            group_id: "group".to_string(),
            group_size: 2,
            arm_index: 1,
            provider_id: "provider".to_string(),
            model: "model".to_string(),
        };
        let started = hub
            .register_with_recovery("conv", "run", "message", 4, Some(recovery.clone()))
            .unwrap();
        assert_eq!(
            started.event,
            ChatRunEvent::RunStarted {
                recovery: Some(recovery.clone())
            }
        );

        let sync = hub.sync(&ChatSyncRequest {
            after: None,
            protocol_version: CHAT_PROTOCOL_VERSION,
            conversation_id: "conv".to_string(),
            cursors: Vec::new(),
        });
        let ChatRunSync::Snapshot { snapshot } = &sync.runs[0] else {
            panic!("first mount should receive an active run snapshot");
        };
        assert_eq!(snapshot.recovery.as_ref(), Some(&recovery));
    }

    #[test]
    fn between_group_terminals_a_new_window_recovers_the_settled_sibling_too() {
        let mut hub = ChatProtocolHub::default();
        for (index, run_id) in ["settled", "running"].into_iter().enumerate() {
            hub.register_with_recovery(
                "conv",
                run_id,
                run_id,
                0,
                Some(ChatRunRecoveryMetadata {
                    group_id: "group".into(),
                    group_size: 2,
                    active_arm_count: Some(2),
                    arm_index: index as u32,
                    provider_id: "provider".into(),
                    model: "model".into(),
                }),
            )
            .unwrap();
        }
        hub.push(
            "settled",
            ChatRunEvent::RunFailed {
                error: "failed before model execution".into(),
                full: String::new(),
                conversation_revision: 1,
            },
        )
        .unwrap();
        for index in 0..=MAX_COMPLETED_RUNS {
            let run_id = format!("other-run-{index}");
            hub.register("other", &run_id, "message", 0).unwrap();
            hub.push(
                &run_id,
                ChatRunEvent::RunCompleted {
                    full: String::new(),
                    conversation_revision: 1,
                    withdrawn: None,
                },
            )
            .unwrap();
        }
        let sync = hub.sync(&ChatSyncRequest {
            after: None,
            protocol_version: CHAT_PROTOCOL_VERSION,
            conversation_id: "conv".into(),
            cursors: vec![],
        });
        assert_eq!(sync.runs.len(), 2);
        assert!(sync.runs.iter().any(|run| matches!(run,
            ChatRunSync::Snapshot { snapshot } if snapshot.run_id == "settled" && snapshot.terminal.is_some()
        )));
    }

    #[test]
    fn first_mount_does_not_restore_retained_completed_runs() {
        let mut hub = ChatProtocolHub::default();
        hub.register("conv", "run", "message", 0).unwrap();
        hub.push(
            "run",
            ChatRunEvent::RunCompleted {
                full: "done".into(),
                conversation_revision: 1,
                withdrawn: None,
            },
        )
        .unwrap();
        let result = hub.sync(&ChatSyncRequest {
            after: None,
            protocol_version: CHAT_PROTOCOL_VERSION,
            conversation_id: "conv".into(),
            cursors: Vec::new(),
        });
        assert!(result.runs.is_empty());
    }

    #[test]
    fn cursor_ahead_of_server_falls_back_to_snapshot() {
        let mut hub = ChatProtocolHub::default();
        hub.register("conv", "run", "message", 0).unwrap();
        let result = hub.sync(&ChatSyncRequest {
            after: None,
            protocol_version: CHAT_PROTOCOL_VERSION,
            conversation_id: "conv".into(),
            cursors: vec![ChatRunCursor {
                run_id: "run".into(),
                last_seq: 9,
            }],
        });
        assert!(matches!(result.runs[0], ChatRunSync::Snapshot { .. }));
    }

    #[test]
    fn snapshot_accumulates_delta_text_into_segment_timeline() {
        let mut hub = ChatProtocolHub::default();
        hub.register("conv", "run", "message", 0).unwrap();
        let segment = ChatSegmentPayload {
            id: "segment".into(),
            kind: ChatSegmentKind::Text,
            phase: ChatSegmentPhase::ToolLoop,
            order: 1,
            step_number: Some(1),
            round: Some(1),
            text: None,
            tool_call_id: None,
        };
        for delta in ["hel", "lo"] {
            hub.push(
                "run",
                ChatRunEvent::TextDelta {
                    delta: delta.into(),
                    segment: Some(segment.clone()),
                },
            )
            .unwrap();
        }
        assert_eq!(
            hub.runs["run"].snapshot.segments[0].text.as_deref(),
            Some("hello")
        );
        hub.push(
            "run",
            ChatRunEvent::TextSegmentReplaced {
                segment_id: "segment".into(),
                text: "最终🌱".into(),
                content: "最终🌱".into(),
            },
        )
        .unwrap();
        assert_eq!(hub.runs["run"].snapshot.content, "最终🌱");
        assert_eq!(
            hub.runs["run"].snapshot.segments[0].text.as_deref(),
            Some("最终🌱")
        );
        let sync = hub.sync(&ChatSyncRequest {
            after: None,
            protocol_version: CHAT_PROTOCOL_VERSION,
            conversation_id: "conv".into(),
            cursors: vec![],
        });
        let ChatRunSync::Snapshot { snapshot } = &sync.runs[0] else {
            panic!("snapshot missing")
        };
        assert_eq!(snapshot.content, "最终🌱");
    }

    #[test]
    fn empty_delta_with_segment_reserves_its_timeline_slot() {
        // 工具卡 / 内置搜索卡的占位事件：delta 是空的，段本身才是信息（order 决定它插在
        // 时间线哪一格）。快照必须收下它，否则前端流式期间没有卡可渲染。
        let mut hub = ChatProtocolHub::default();
        hub.register("conv", "run", "message", 0).unwrap();
        let tool_slot = ChatSegmentPayload {
            id: "tool-slot".into(),
            kind: ChatSegmentKind::Tool,
            phase: ChatSegmentPhase::ToolLoop,
            order: 1,
            step_number: Some(1),
            round: Some(1),
            text: None,
            tool_call_id: Some("call-1".into()),
        };
        hub.push(
            "run",
            ChatRunEvent::TextDelta {
                delta: String::new(),
                segment: Some(tool_slot),
            },
        )
        .unwrap();
        hub.push(
            "run",
            ChatRunEvent::TextDelta {
                delta: "answer".into(),
                segment: Some(ChatSegmentPayload {
                    id: "text".into(),
                    kind: ChatSegmentKind::Text,
                    phase: ChatSegmentPhase::Plain,
                    order: 2,
                    step_number: None,
                    round: None,
                    text: None,
                    tool_call_id: None,
                }),
            },
        )
        .unwrap();
        let segments = &hub.runs["run"].snapshot.segments;
        assert_eq!(segments.len(), 2);
        assert_eq!(segments[0].id, "tool-slot");
        assert_eq!(segments[0].order, 1);
        assert_eq!(segments[0].tool_call_id.as_deref(), Some("call-1"));
        assert_eq!(segments[1].id, "text");
        assert_eq!(hub.runs["run"].snapshot.content, "answer");
    }

    #[test]
    fn retry_rollback_preserves_prior_output_in_replay_snapshot() {
        let mut hub = ChatProtocolHub::default();
        hub.register("conv", "run", "message", 0).unwrap();
        hub.push(
            "run",
            ChatRunEvent::TextDelta {
                delta: "prior🌱失败".into(),
                segment: None,
            },
        )
        .unwrap();
        hub.push(
            "run",
            ChatRunEvent::ReasoningDelta {
                delta: "thought🌱".into(),
                segment: None,
            },
        )
        .unwrap();
        hub.push(
            "run",
            ChatRunEvent::StreamAttemptDiscarded {
                text_chars: 2,
                reasoning_chars: 1,
                segment_ids: vec![],
                tool_ids: vec![],
            },
        )
        .unwrap();
        hub.push(
            "run",
            ChatRunEvent::StatusNoteUpdated {
                note: Some("重连 1/4".into()),
                retry: None,
            },
        )
        .unwrap();
        let snapshot = &hub.runs["run"].snapshot;
        assert_eq!(snapshot.content, "prior🌱");
        assert_eq!(snapshot.reasoning, "thought");
        assert_eq!(snapshot.status_note.as_deref(), Some("重连 1/4"));
        hub.push(
            "run",
            ChatRunEvent::TextDelta {
                delta: "recovered".into(),
                segment: None,
            },
        )
        .unwrap();
        let snapshot = &hub.runs["run"].snapshot;
        assert_eq!(snapshot.content, "prior🌱recovered");
        assert!(snapshot.status_note.is_none());
    }

    #[test]
    fn empty_failure_terminal_preserves_accumulated_snapshot_content() {
        let mut hub = ChatProtocolHub::default();
        hub.register("conv", "run", "message", 0).unwrap();
        hub.push(
            "run",
            ChatRunEvent::TextDelta {
                delta: "partial".into(),
                segment: None,
            },
        )
        .unwrap();
        hub.push(
            "run",
            ChatRunEvent::RunFailed {
                error: "disconnected".into(),
                full: String::new(),
                conversation_revision: 1,
            },
        )
        .unwrap();
        assert_eq!(hub.runs["run"].snapshot.content, "partial");
    }

    #[test]
    fn sequence_allocation_is_monotonic_under_concurrent_callers() {
        let hub = std::sync::Arc::new(std::sync::Mutex::new(ChatProtocolHub::default()));
        hub.lock()
            .unwrap()
            .register("conv", "run", "message", 0)
            .unwrap();
        let workers: Vec<_> = (0..16)
            .map(|_| {
                let hub = hub.clone();
                std::thread::spawn(move || {
                    hub.lock()
                        .unwrap()
                        .push(
                            "run",
                            ChatRunEvent::TextDelta {
                                delta: "x".into(),
                                segment: None,
                            },
                        )
                        .unwrap()
                        .seq
                })
            })
            .collect();
        let mut sequences: Vec<_> = workers
            .into_iter()
            .map(|worker| worker.join().unwrap())
            .collect();
        sequences.sort_unstable();
        assert_eq!(sequences, (2..=17).collect::<Vec<_>>());
    }

    fn pending_text(delta: &str, segment: Option<ChatSegmentPayload>) -> PendingDelta {
        PendingDelta {
            kind: PendingDeltaKind::Text,
            delta: delta.to_string(),
            segment,
            buffered_at: Instant::now(),
        }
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
    fn recovered_segments_keep_order_when_a_delta_moves_an_earlier_segment() {
        let mut hub = ChatProtocolHub::default();
        hub.register("conv", "run", "message", 0).unwrap();
        for (id, order, delta) in [
            ("first", 1, "a"),
            ("last", 3, "c"),
            ("last", 3, "d"),
            ("next", 2, "b"),
            ("first", 4, "e"),
        ] {
            let segment = ChatSegmentPayload {
                order,
                ..text_segment(id)
            };
            hub.push(
                "run",
                ChatRunEvent::TextDelta {
                    delta: delta.into(),
                    segment: Some(segment),
                },
            )
            .unwrap();
        }

        let result = hub.sync(&ChatSyncRequest {
            after: None,
            protocol_version: CHAT_PROTOCOL_VERSION,
            conversation_id: "conv".into(),
            cursors: vec![],
        });
        let ChatRunSync::Snapshot { snapshot } = &result.runs[0] else {
            panic!("new window should recover the current segments");
        };
        let segments: Vec<_> = snapshot
            .segments
            .iter()
            .map(|segment| (segment.id.as_str(), segment.order, segment.text.as_deref()))
            .collect();
        assert_eq!(
            segments,
            [
                ("next", 2, Some("b")),
                ("last", 3, Some("cd")),
                ("first", 4, Some("ae")),
            ]
        );
    }

    #[test]
    fn buffered_deltas_merge_into_single_event_with_identical_fold() {
        let mut hub = ChatProtocolHub::default();
        hub.register("conv", "run", "message", 0).unwrap();
        let (envelopes, schedule) = hub.buffer_delta("run", pending_text("你好", None)).unwrap();
        assert!(envelopes.is_empty());
        assert!(schedule);
        let (envelopes, schedule) = hub
            .buffer_delta("run", pending_text("，世界", None))
            .unwrap();
        assert!(envelopes.is_empty());
        // 已有一个在飞的延迟冲刷，不重复调度。
        assert!(!schedule);
        // 缓冲期间不占 seq、不进快照。
        assert_eq!(hub.runs["run"].snapshot.last_seq, 1);
        assert_eq!(hub.runs["run"].snapshot.content, "");
        let flushed = hub.flush_pending_delta("run").unwrap();
        assert_eq!(flushed.seq, 2);
        assert!(matches!(
            &flushed.event,
            ChatRunEvent::TextDelta { delta, .. } if delta == "你好，世界"
        ));
        assert_eq!(hub.runs["run"].snapshot.content, "你好，世界");
        assert!(hub.flush_pending_delta("run").is_none());
    }

    #[test]
    fn segment_switch_flushes_previous_buffer_in_arrival_order() {
        let mut hub = ChatProtocolHub::default();
        hub.register("conv", "run", "message", 0).unwrap();
        hub.buffer_delta("run", pending_text("a", Some(text_segment("seg_1"))))
            .unwrap();
        let (envelopes, _) = hub
            .buffer_delta("run", pending_text("b", Some(text_segment("seg_2"))))
            .unwrap();
        // 段位切换：旧缓冲立即入库，seq 在新缓冲之前。
        assert_eq!(envelopes.len(), 1);
        assert!(matches!(
            &envelopes[0].event,
            ChatRunEvent::TextDelta { delta, segment: Some(segment) }
                if delta == "a" && segment.id == "seg_1"
        ));
        let flushed = hub.flush_pending_delta("run").unwrap();
        assert!(flushed.seq > envelopes[0].seq);
        assert!(matches!(
            &flushed.event,
            ChatRunEvent::TextDelta { delta, segment: Some(segment) }
                if delta == "b" && segment.id == "seg_2"
        ));
    }

    #[test]
    fn oversized_buffer_flushes_immediately() {
        let mut hub = ChatProtocolHub::default();
        hub.register("conv", "run", "message", 0).unwrap();
        let (envelopes, schedule) = hub
            .buffer_delta(
                "run",
                pending_text(&"x".repeat(DELTA_COALESCE_MAX_BYTES), None),
            )
            .unwrap();
        assert_eq!(envelopes.len(), 1);
        assert!(!schedule);
        assert!(hub.runs["run"].pending_delta.is_none());
    }

    #[test]
    fn buffer_delta_refuses_unknown_and_terminal_runs() {
        let mut hub = ChatProtocolHub::default();
        assert!(hub
            .buffer_delta("missing", pending_text("x", None))
            .is_err());
        hub.register("conv", "run", "message", 0).unwrap();
        hub.push(
            "run",
            ChatRunEvent::RunCompleted {
                full: String::new(),
                conversation_revision: 1,
                withdrawn: None,
            },
        )
        .unwrap();
        assert!(hub.buffer_delta("run", pending_text("x", None)).is_err());
    }

    #[test]
    fn oversized_event_falls_back_to_snapshot_when_replay_is_empty() {
        let mut hub = ChatProtocolHub::default();
        hub.register("conv", "run", "message", 0).unwrap();
        hub.push(
            "run",
            ChatRunEvent::TextDelta {
                delta: "x".repeat(MAX_REPLAY_BYTES + 1),
                segment: Some(text_segment("first")),
            },
        )
        .unwrap();
        assert!(hub.runs["run"].replay.is_empty());
        let result = hub.sync(&ChatSyncRequest {
            after: None,
            protocol_version: CHAT_PROTOCOL_VERSION,
            conversation_id: "conv".into(),
            cursors: vec![ChatRunCursor {
                run_id: "run".into(),
                last_seq: 1,
            }],
        });
        let ChatRunSync::Snapshot { snapshot } = &result.runs[0] else {
            panic!("oversized first delta must restore from a bounded snapshot");
        };
        assert_eq!(snapshot.content.len(), SNAPSHOT_TEXT_MAX_BYTES);
        assert_eq!(
            snapshot.segments[0].text.as_ref().unwrap().len(),
            SNAPSHOT_SEGMENT_MAX_BYTES
        );
    }

    #[test]
    fn long_terminal_text_uses_persisted_content_and_keeps_streamed_snapshot_text() {
        let mut hub = ChatProtocolHub::default();
        hub.register("conv", "run", "message", 0).unwrap();
        let streamed = "streamed content\n".repeat(500);
        hub.push(
            "run",
            ChatRunEvent::TextDelta {
                delta: streamed.clone(),
                segment: None,
            },
        )
        .unwrap();
        let full = "\0🌱".repeat(10_000);
        let envelope = hub
            .push("run", terminal_run_event(&full, &full, 1))
            .unwrap();
        let ChatRunEvent::RunFailed {
            full,
            error,
            conversation_revision,
        } = &envelope.event
        else {
            panic!("expected failure acknowledgement");
        };
        assert_eq!(*conversation_revision, 1);
        assert!(full.is_empty());
        assert!(error.len() <= TERMINAL_TEXT_MAX_BYTES);
        assert!(error.ends_with('🌱'));
        assert!(serde_json::to_vec(&envelope).unwrap().len() < 8192);
        assert_eq!(hub.runs["run"].snapshot.content, streamed);
    }

    #[test]
    fn recovered_snapshot_preserves_short_terminal_text_that_corrects_streamed_draft() {
        let mut hub = ChatProtocolHub::default();
        hub.register("conv", "run", "message", 0).unwrap();
        hub.push(
            "run",
            ChatRunEvent::TextDelta {
                delta: "draft".repeat(MAX_REPLAY_BYTES / 5 + 1),
                segment: None,
            },
        )
        .unwrap();
        hub.push("run", terminal_run_event("done", "corrected", 2))
            .unwrap();

        let result = hub.sync(&ChatSyncRequest {
            after: None,
            protocol_version: CHAT_PROTOCOL_VERSION,
            conversation_id: "conv".into(),
            cursors: vec![ChatRunCursor {
                run_id: "run".into(),
                last_seq: 1,
            }],
        });
        let ChatRunSync::Snapshot { snapshot } = &result.runs[0] else {
            panic!("the oversized draft requires snapshot recovery");
        };
        assert_eq!(snapshot.content, "corrected");
    }

    #[test]
    fn resolved_consent_and_user_prompt_are_removed_from_snapshot() {
        let mut hub = ChatProtocolHub::default();
        hub.register("conv", "run", "message", 0).unwrap();
        hub.push("run", ChatRunEvent::SessionConsentRequested)
            .unwrap();
        for id in ["interaction-1", "interaction-2"] {
            hub.push(
                "run",
                ChatRunEvent::UserPromptRequested {
                    interaction_id: id.into(),
                    tool_call_id: "same-tool".into(),
                    name: "ask_user".into(),
                    source: "native".into(),
                    prompt: ChatAskUserPromptPayload {
                        title: None,
                        questions: Vec::new(),
                    },
                    structured_content: None,
                },
            )
            .unwrap();
        }

        let consent_resolved = hub
            .resolve_session_consent("run")
            .expect("consent resolution must reach live clients");
        assert!(matches!(
            consent_resolved.event,
            ChatRunEvent::SessionConsentResolved
        ));
        assert!(hub.resolve_session_consent("run").is_none());
        let resolved = hub
            .resolve_user_prompt("run", "interaction-1")
            .expect("resolution must reach live clients");
        assert!(matches!(
            resolved.event,
            ChatRunEvent::UserPromptResolved { .. }
        ));
        assert!(hub.resolve_user_prompt("run", "interaction-1").is_none());
        assert_eq!(hub.runs["run"].snapshot.pending_interactions.len(), 1);
        assert!(hub.resolve_user_prompt("run", "interaction-2").is_some());
        assert!(hub.runs["run"].snapshot.pending_interactions.is_empty());
    }

    #[test]
    fn parallel_tool_completion_keeps_other_pending_session_consent() {
        // 工具 A 弹会话授权、同轮工具 B 完成：B 的 tool_updated 不能把 A 的授权卡清掉。
        let mut hub = ChatProtocolHub::default();
        hub.register("conv", "run", "message", 0).unwrap();
        hub.push("run", ChatRunEvent::SessionConsentRequested)
            .unwrap();
        let record: crate::types::ToolCallRecord = serde_json::from_value(serde_json::json!({
            "id": "tool-b",
            "name": "read_file",
            "status": "success"
        }))
        .unwrap();
        hub.push(
            "run",
            ChatRunEvent::ToolUpdated {
                tool: ChatToolPayload::from_record(&record, String::new()),
            },
        )
        .unwrap();

        assert_eq!(
            hub.runs["run"].snapshot.pending_interactions,
            vec![ChatPendingInteractionSnapshot::SessionConsentRequested]
        );

        let consent_resolved = hub
            .resolve_session_consent("run")
            .expect("consent resolution must reach live clients");
        assert!(matches!(
            consent_resolved.event,
            ChatRunEvent::SessionConsentResolved
        ));
        assert!(hub.resolve_session_consent("run").is_none());
        assert!(hub.runs["run"].snapshot.pending_interactions.is_empty());
    }

    #[test]
    fn sync_marks_evicted_cursor_for_persisted_conversation_fallback() {
        let mut hub = ChatProtocolHub::default();
        let result = hub.sync(&ChatSyncRequest {
            after: None,
            protocol_version: CHAT_PROTOCOL_VERSION,
            conversation_id: "conv".into(),
            cursors: vec![ChatRunCursor {
                run_id: "evicted-run".into(),
                last_seq: 9,
            }],
        });
        assert_eq!(result.missing_run_ids, vec!["evicted-run"]);
        assert!(result.runs.is_empty());
    }

    #[test]
    fn completed_run_cleanup_enforces_ttl_and_global_limit() {
        let mut hub = ChatProtocolHub::default();
        for index in 0..MAX_COMPLETED_RUNS + 3 {
            let run_id = format!("run-{index}");
            hub.register("conv", &run_id, "message", 0).unwrap();
            hub.push(
                &run_id,
                ChatRunEvent::RunCompleted {
                    full: String::new(),
                    conversation_revision: 1,
                    withdrawn: None,
                },
            )
            .unwrap();
        }
        hub.prune();
        assert_eq!(hub.runs.len(), MAX_COMPLETED_RUNS);

        let expired = hub.runs.keys().next().unwrap().clone();
        hub.runs.get_mut(&expired).unwrap().terminal_at =
            Some(Instant::now() - COMPLETED_RUN_TTL - Duration::from_secs(1));
        hub.prune();
        assert!(!hub.runs.contains_key(&expired));
    }

    #[test]
    fn all_filter_accepts_every_conversation_until_exclusive_high_frequency() {
        let all = ChatProtocolFilter::All;
        let popout = ChatProtocolFilter::Conversation("conv-a".into());

        assert!(all.accepts("conv-a", false, false));
        assert!(all.accepts("conv-b", true, false));
        assert!(popout.accepts("conv-a", true, true));
        assert!(!popout.accepts("conv-b", true, true));

        assert!(
            all.accepts("conv-a", false, true),
            "lifecycle edges still reach the main window"
        );
        assert!(
            !all.accepts("conv-a", true, true),
            "token stream of a popped conversation stays off the main window"
        );
        assert!(all.accepts("conv-b", true, false));
        assert!(
            all.accepts("conv-a", true, false),
            "no live Conversation subscriber → do not black-hole tokens"
        );
    }

    #[test]
    fn popped_conversation_does_not_black_hole_when_popout_subscribed_as_all() {
        let all = ChatProtocolFilter::All;
        let popout = ChatProtocolFilter::Conversation("conv-a".into());
        let both_all = labels_matching_filters(
            [("chat", &all), ("chat-popout-conv-a", &all)],
            "conv-a",
            true,
        );
        assert_eq!(
            both_all,
            vec!["chat".to_string(), "chat-popout-conv-a".to_string()],
            "a popout that subscribed as All must still receive tokens"
        );

        let exclusive = labels_matching_filters(
            [("chat", &all), ("chat-popout-conv-a", &popout)],
            "conv-a",
            true,
        );
        assert_eq!(exclusive, vec!["chat-popout-conv-a".to_string()]);

        let lifecycle = labels_matching_filters(
            [("chat", &all), ("chat-popout-conv-a", &popout)],
            "conv-a",
            false,
        );
        assert_eq!(
            lifecycle,
            vec!["chat".to_string(), "chat-popout-conv-a".to_string()]
        );
    }

    #[test]
    fn run_delta_is_high_frequency_but_run_started_is_not() {
        let delta = ChatProtocolEvent::Run(ChatRunEventEnvelope {
            protocol_version: CHAT_PROTOCOL_VERSION,
            scope: ChatProtocolScope::Run,
            conversation_id: "conv-a".into(),
            run_id: "run".into(),
            message_id: "msg".into(),
            seq: 2,
            base_revision: 0,
            event: ChatRunEvent::TextDelta {
                delta: "x".into(),
                segment: None,
            },
        });
        let started = ChatProtocolEvent::Run(ChatRunEventEnvelope {
            protocol_version: CHAT_PROTOCOL_VERSION,
            scope: ChatProtocolScope::Run,
            conversation_id: "conv-a".into(),
            run_id: "run".into(),
            message_id: "msg".into(),
            seq: 1,
            base_revision: 0,
            event: ChatRunEvent::RunStarted { recovery: None },
        });
        assert!(delta.is_high_frequency());
        assert!(!started.is_high_frequency());
        assert_eq!(delta.conversation_id(), "conv-a");
    }
}
