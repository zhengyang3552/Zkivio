//! Chat owns a turn from admission through durable completion. A CLI may
//! reject preparation, or return a partial answer that still needs saving.
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::host::{AppHandle, Manager, State};
use uuid::Uuid;

use super::messages::{push_assistant_message, ExternalTurnDelivery};
use super::reply::{agent_run_entry_label, publish_reply_terminal, SilentReplyTerminal};
use super::reply_runtime::ChatReplyGuard;
use crate::chat::agent::AgentRunEntry;
use crate::chat::protocol::RegisteredRunGuard;
use crate::chat::{Conversation, ToolCallRecord, ToolCallStatus};
use crate::external_agents::prompt::is_cli_slash_input;
use crate::external_agents::run::{
    execute_turn, is_cancellation, ExternalCliTurnOutcome, ExternalTurnOutput,
};
use crate::external_agents::session::live::{SessionLease, PROCESS_CONVERSATION};
use crate::settings::Settings;
use crate::state::AppState;

/// The visible history before the request being sent (everything before the last user message).
pub(crate) fn history_before_request(
    messages: &[crate::chat::types::ChatMessage],
) -> &[crate::chat::types::ChatMessage] {
    let end = messages
        .iter()
        .rposition(|message| message.role == "user")
        .unwrap_or(messages.len());
    &messages[..end]
}

pub(crate) async fn persist_visible_history_transition(
    app: &AppHandle,
    conversation: &Conversation,
    run_generation: u64,
    method: crate::chat::types::ExternalHistoryMethod,
) -> Result<Conversation, String> {
    use crate::chat::types::ExternalHistoryTransition;
    crate::chat::repository::repository(app)
        .mutate_expected(
            app,
            &conversation.id,
            Some(conversation.revision),
            |latest| {
                if !app
                    .state::<AppState>()
                    .chat_runtime()
                    .is_generation_active(&conversation.id, run_generation)
                    || latest.external_history != conversation.external_history
                {
                    return Err("External history transition changed".into());
                }
                let mut history = ExternalHistoryTransition::new(latest, method);
                history.through_message_id = history_before_request(&latest.messages)
                    .last()
                    .map(|message| message.id.clone());
                latest.external_history = Some(history);
                Ok(())
            },
        )
        .await
        .map_err(crate::chat::repository::repository_error)
}

pub(crate) struct ExternalRun<'a> {
    reply: ChatReplyGuard<'a>,
    delivering: AtomicBool,
    protocol: parking_lot::Mutex<Option<(String, RegisteredRunGuard)>>,
}

pub(crate) struct ExternalReplyStream {
    pub(crate) message_id: String,
    baseline: Option<
        crate::host::async_runtime::JoinHandle<Option<crate::chat::turn_diff::TurnDiffBaseline>>,
    >,
}

impl<'a> ExternalRun<'a> {
    fn new(reply: ChatReplyGuard<'a>) -> Self {
        Self {
            reply,
            delivering: AtomicBool::new(false),
            protocol: parking_lot::Mutex::new(None),
        }
    }

    pub(crate) fn generation(&self) -> u64 {
        self.reply.generation()
    }

    pub(crate) fn run_id(&self) -> &str {
        self.reply.run_id()
    }

    fn stage_protocol(
        &self,
        app: &AppHandle,
        conversation: &Conversation,
    ) -> Result<String, String> {
        let mut slot = self.protocol.lock();
        if let Some((message_id, _)) = slot.as_ref() {
            return Ok(message_id.clone());
        }
        let message_id = format!("msg_{}", Uuid::new_v4());
        let guard = self.reply.register_single(app, conversation, &message_id)?;
        *slot = Some((message_id.clone(), guard));
        Ok(message_id)
    }

    fn take_protocol_guard(&self) -> Option<(String, RegisteredRunGuard)> {
        self.protocol.lock().take()
    }

    fn settle_uncommitted(
        &self,
        app: &AppHandle,
        conversation_id: &str,
        revision: u64,
        reason: &str,
    ) {
        if let Some((message_id, mut guard)) = self.take_protocol_guard() {
            guard.defer_terminal();
            crate::chat::protocol::close_committed_run_journal(app, conversation_id, &message_id);
            crate::chat::protocol::finish_run(app, self.run_id(), reason, "", revision);
        }
    }

    pub(crate) fn open_stream(
        &self,
        app: &AppHandle,
        conversation: &Conversation,
        cwd: Option<&Path>,
    ) -> Result<ExternalReplyStream, String> {
        let message_id = self.stage_protocol(app, conversation)?;
        let baseline = cwd.and_then(|cwd| {
            crate::chat::turn_diff::spawn_baseline(
                &conversation.id,
                Some(cwd.to_owned()),
                conversation.worktree.is_some(),
            )
        });
        Ok(ExternalReplyStream {
            message_id,
            baseline,
        })
    }

    /// Once the adapter can deliver input, cancelling must drain its partial
    /// response and save it before releasing the reply and session leases.
    pub(crate) fn begin_delivery(&self) {
        self.delivering.store(true, Ordering::Release);
    }

    fn failed_before_delivery(&self, error: &str) -> bool {
        !self.delivering.load(Ordering::Acquire) && !is_cancellation(error)
    }

    /// None means preparation was interrupted. In that case the caller must
    /// drop the uncompleted session lease, even if a process was just spawned.
    async fn drive<T>(
        &self,
        state: &AppState,
        conversation_id: &str,
        lease: &SessionLease,
        run: impl std::future::Future<Output = T>,
    ) -> Option<T> {
        let runtime = state.chat_runtime();
        let generation = self.generation();
        tokio::pin!(run);
        tokio::select! {
            result = &mut run => return Some(result),
            _ = runtime.wait_for_generation_inactive(conversation_id, generation) => {},
            _ = lease.cancelled() => {},
        }
        lease.cancel();
        runtime.end_generation(conversation_id, generation);
        if !self.delivering.load(Ordering::Acquire) {
            return None;
        }
        Some(run.await)
    }
}

pub async fn run_external_cli_slash_command(
    app: &AppHandle,
    state: &State<'_, AppState>,
    conversation: &mut Conversation,
    slash_command: &str,
) -> Result<ExternalCliTurnOutcome, String> {
    if !is_cli_slash_input(slash_command) {
        return Err("外部 CLI slash 命令必须以 / 开头".to_string());
    }
    let trimmed_bot_id = conversation
        .bot_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty());
    let mut bot_activity = trimmed_bot_id
        .map(|bot_id| crate::bots::begin_activity(app, bot_id, &conversation.id))
        .transpose()?;
    let bot_guard = trimmed_bot_id.map(|id| (id.to_string(), conversation.id.clone()));
    if let Some((ref bot_id, ref conv_id)) = bot_guard {
        crate::bots::runtime::on_bot_turn_started(app, bot_id, conv_id);
    }
    let res = run_external_cli_reply(
        app,
        state,
        conversation,
        None,
        slash_command,
        &[],
        &[],
        None,
        AgentRunEntry::Send,
    )
    .await;
    if let Some((bot_id, conv_id)) = bot_guard {
        if let Some(activity) = bot_activity.take() {
            activity.release_for_emit();
        }
        let ok = matches!(res, Ok(ExternalCliTurnOutcome::Completed));
        crate::bots::runtime::on_bot_turn_finished(app, &bot_id, &conv_id, None, ok);
    }
    res
}

#[allow(clippy::too_many_arguments)]
pub async fn run_external_cli_reply(
    app: &AppHandle,
    state: &State<'_, AppState>,
    conversation: &mut Conversation,
    title_from_first_user: Option<&str>,
    latest_user_message: &str,
    image_paths: &[std::path::PathBuf],
    file_paths: &[std::path::PathBuf],
    active_skill_id: Option<&str>,
    entry: AgentRunEntry,
) -> Result<ExternalCliTurnOutcome, String> {
    run_external_cli_reply_in(
        app,
        state,
        conversation,
        title_from_first_user,
        latest_user_message,
        image_paths,
        file_paths,
        active_skill_id,
        entry,
        None,
        None,
        None,
    )
    .await
}

/// Automation steps share a workspace even though each CLI has its own session.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_external_cli_reply_in(
    app: &AppHandle,
    state: &State<'_, AppState>,
    conversation: &mut Conversation,
    title_from_first_user: Option<&str>,
    latest_user_message: &str,
    image_paths: &[std::path::PathBuf],
    file_paths: &[std::path::PathBuf],
    active_skill_id: Option<&str>,
    entry: AgentRunEntry,
    working_directory: Option<&std::path::Path>,
    model_override: Option<&str>,
    silent_terminal: Option<&SilentReplyTerminal<'_>>,
) -> Result<ExternalCliTurnOutcome, String> {
    let reply = ChatReplyGuard::admit(state, &conversation.id, |generation| {
        format!("ext-run-{generation}-{}", Uuid::new_v4())
    })?;
    let turn = ExternalRun::new(reply);
    let lease = crate::chat::repository::repository(app)
        .with_existing_conversation(app, &conversation.id, || {
            state.external_live_sessions().reserve(&conversation.id)
        })
        .await?;
    let cancellation = lease.cancel_on_drop();
    crate::chat::draft_journal::ensure_run_can_start(app, &conversation.id)?;
    turn.stage_protocol(app, conversation)?;
    let conversation_id = conversation.id.clone();
    let request_user_id = (entry == AgentRunEntry::Send
        && !is_cli_slash_input(latest_user_message))
    .then(|| {
        conversation
            .messages
            .iter()
            .rev()
            .find(|message| message.role == "user")
            .map(|message| message.id.clone())
    })
    .flatten();
    let run = PROCESS_CONVERSATION.scope(
        conversation_id.clone(),
        Box::pin(async {
            let settings = state.settings_read().clone();
            let output = execute_turn(
                app,
                state,
                conversation,
                &settings,
                latest_user_message,
                image_paths,
                file_paths,
                active_skill_id,
                entry,
                working_directory,
                model_override,
                &turn,
                &lease,
            )
            .await?;
            commit_external_reply(
                app,
                state,
                &settings,
                conversation,
                output,
                &turn,
                active_skill_id,
                title_from_first_user,
                entry,
                silent_terminal,
            )
            .await
        }),
    );
    let result = match turn.drive(state, &conversation_id, &lease, run).await {
        Some(Ok(outcome)) => Ok(outcome),
        Some(Err(err)) => {
            let reason = if is_cancellation(&err) {
                "cancelled"
            } else {
                err.as_str()
            };
            turn.settle_uncommitted(app, &conversation_id, conversation.revision, reason);
            Err(err)
        }
        None => {
            turn.settle_uncommitted(app, &conversation_id, conversation.revision, "cancelled");
            return Err("cancelled".to_owned());
        }
    };
    if result
        .as_ref()
        .is_err_and(|error| turn.failed_before_delivery(error))
    {
        if let Some(user_id) = request_user_id {
            crate::chat::repository::repository(app)
                .mutate_if(app, &conversation_id, None, |latest| {
                    let Some(message) = latest
                        .messages
                        .iter_mut()
                        .find(|message| message.id == user_id)
                    else {
                        return Ok(false);
                    };
                    message.external_possibly_sent = Some(false);
                    Ok(true)
                })
                .await
                .map_err(crate::chat::repository::repository_error)?;
        }
    }
    lease.complete();
    cancellation.disarm();
    result
}

#[allow(clippy::too_many_arguments)]
async fn commit_external_reply(
    app: &AppHandle,
    state: &State<'_, AppState>,
    settings: &Settings,
    conversation: &mut Conversation,
    output: ExternalTurnOutput,
    turn: &ExternalRun<'_>,
    active_skill_id: Option<&str>,
    title_from_first_user: Option<&str>,
    entry: AgentRunEntry,
    silent_terminal: Option<&SilentReplyTerminal<'_>>,
) -> Result<ExternalCliTurnOutcome, String> {
    let ExternalTurnOutput {
        stream,
        outcome,
        content,
        reasoning,
        mut tool_calls,
        segments,
        context,
        compactions,
        usage,
        duration_ms,
        history_attempt,
        possibly_sent,
        replayed_failures,
        checkpoint,
    } = output;
    let ExternalReplyStream {
        message_id,
        baseline,
    } = stream;
    let run_id = turn.run_id();
    let mut guard = turn
        .take_protocol_guard()
        .map(|(_, guard)| guard)
        .unwrap_or_else(|| RegisteredRunGuard::new(app, run_id, conversation.revision));
    let status = match &outcome {
        ExternalCliTurnOutcome::Completed => "completed",
        ExternalCliTurnOutcome::Cancelled => "cancelled",
        ExternalCliTurnOutcome::Failed(_) => "error",
    };
    let terminal_content = crate::chat::protocol::terminal_content(&content).to_owned();
    collect_run_tools(state, run_id, &mut tool_calls);
    let turn_diff =
        crate::chat::turn_diff::finish_turn_diff(app, &conversation.id, baseline, &tool_calls)
            .await;
    conversation.context_state = context;
    super::context::apply_run_compaction(conversation, compactions, None);
    push_assistant_message(
        app,
        state,
        settings,
        conversation,
        message_id,
        content,
        (!reasoning.is_empty()).then_some(reasoning),
        state.chat_protocol().take_cli_artifacts(run_id),
        tool_calls,
        vec![],
        segments,
        active_skill_id,
        title_from_first_user,
        Some(agent_run_entry_label(entry)),
        Some(status),
        duration_ms,
        usage,
        None,
        None,
        None,
        history_attempt.as_ref(),
        None,
        turn_diff,
        Some(ExternalTurnDelivery {
            possibly_sent,
            replayed_failures: &replayed_failures,
        }),
    )
    .await?;

    if let Some(checkpoint) = checkpoint {
        if let Err(error) = checkpoint.persist(app, conversation) {
            eprintln!("Could not checkpoint native handoff: {error}");
        }
    }
    publish_reply_terminal(
        app,
        &mut guard,
        run_id,
        status,
        &terminal_content,
        conversation.revision,
        silent_terminal,
    );
    Ok(outcome)
}

fn collect_run_tools(state: &AppState, run_id: &str, tool_calls: &mut Vec<ToolCallRecord>) {
    // A disconnected process may never send the final tool update after the user answered.
    for record in tool_calls.iter_mut().filter(|record| {
        matches!(
            record.status,
            ToolCallStatus::Running | ToolCallStatus::Pending
        )
    }) {
        if let Some(answer) = state
            .chat_interactions()
            .take_answered_ask_user(run_id, &record.id)
        {
            record.structured_content = Some(answer);
        }
    }
    merge_cli_messages(tool_calls, state.chat_protocol().take_cli_messages(run_id));
}

pub(in crate::chat) fn merge_cli_messages(
    tool_calls: &mut Vec<ToolCallRecord>,
    messages: Vec<ToolCallRecord>,
) {
    for mut message in messages {
        if let Some(call) = tool_calls.iter_mut().find(|call| {
            call.structured_content.as_ref().is_some_and(|value| {
                let receipt = &value["kivioMcpResult"];
                receipt["sent"].as_bool() == Some(true)
                    && receipt["message_id"].as_str() == Some(message.id.as_str())
            })
        }) {
            // Keep the CLI segment's position when the adapter returned the delivery receipt.
            message.id = std::mem::take(&mut call.id);
            message.started_at = call.started_at.or(message.started_at);
            message.completed_at = call.completed_at;
            message.round = call.round;
            *call = message;
        } else {
            tool_calls.push(message);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn turn<'a>(state: &'a AppState, id: &str) -> ExternalRun<'a> {
        ExternalRun::new(ChatReplyGuard::admit(state, id, |_| "cli-run".into()).unwrap())
    }

    #[tokio::test]
    async fn stopping_preparation_retires_the_generation_and_releases_both_slots() {
        let state = crate::state::test_app_state();
        let id = "conv_cli_preparation";
        let reply = turn(&state, id);
        assert!(reply.failed_before_delivery("spawn failed"));
        assert!(!reply.failed_before_delivery("cancelled"));
        let lease = state.external_live_sessions().reserve(id).unwrap();
        lease.cancel();
        let result = reply
            .drive(&state, id, &lease, std::future::pending::<()>())
            .await;
        assert_eq!(result, None);
        assert!(!state
            .chat_runtime()
            .is_generation_active(id, reply.generation()));
        drop(lease);
        drop(reply);
        assert!(state.external_live_sessions().reserve(id).is_ok());
        assert!(!state.chat_runtime().has_active_reply(id));
        let _retry = turn(&state, id);
    }

    #[tokio::test]
    async fn stopping_delivery_drains_partial_output_before_releasing_the_reply() {
        let state = crate::state::test_app_state();
        let id = "conv_cli_draining";
        let reply = turn(&state, id);
        let lease = state.external_live_sessions().reserve(id).unwrap();
        let run = reply.drive(&state, id, &lease, async {
            reply.begin_delivery();
            lease.cancelled().await;
            assert!(state.chat_runtime().has_active_reply(id));
            assert!(state.external_live_sessions().reserve(id).is_err());
            "partial answer"
        });
        tokio::pin!(run);
        assert!(futures::poll!(&mut run).is_pending());
        state.chat_runtime().cancel_conversation(id);
        assert_eq!(run.await, Some("partial answer"));
        assert!(!reply.failed_before_delivery("failed to save"));
    }

    fn conversation() -> Conversation {
        serde_json::from_value(json!({
            "id":"conv_cli_commit","title":"","provider_id":"fixture","model":"fixture",
            "created_at":1,"updated_at":1,"messages":[],"revision":1
        }))
        .unwrap()
    }

    #[test]
    fn interrupted_turn_keeps_receipts_and_answers_without_closing_background_tasks() {
        use crate::chat::protocol::ChatRunStatus;

        let dir = tempfile::tempdir().unwrap();
        let app = crate::host::AppHandle::new(dir.path().to_path_buf());
        app.manage(crate::state::test_app_state());
        let state = app.state::<AppState>();
        let chat = conversation();
        let reply = turn(&state, &chat.id);
        let run_id = reply.run_id();
        let message_id = format!("msg_{}", Uuid::new_v4());
        let guard = reply
            .reply
            .register_single(&app, &chat, &message_id)
            .unwrap();
        let record = |json| serde_json::from_value::<ToolCallRecord>(json).unwrap();
        let mut tools = vec![
            record(json!({"id":"receipt","name":"bot_send","status":"success",
                "round":3,"started_at":10,"completed_at":20,
                "structured_content":{"kivioMcpResult":{"sent":true,"message_id":"delivery"}}})),
            record(json!({"id":"answered","name":"ask_user","status":"running"})),
            record(
                json!({"id":"unanswered","name":"ask_user","status":"pending",
                "structured_content":{"askUser":{"phase":"awaiting"}}}),
            ),
            record(json!({"id":"active","name":"task","status":"running"})),
        ];
        state
            .chat_protocol()
            .stage_cli_message(
                &chat.id,
                run_id,
                record(json!({
                    "id":"delivery","name":"bot_send","status":"success","result_preview":"received"
                })),
            )
            .unwrap();
        let answer = json!({"askUser":{"phase":"answered","answers":{"q":"yes"}}});
        state.chat_interactions().remember_answered_ask_user(
            run_id,
            "answered".into(),
            answer.clone(),
        );
        collect_run_tools(&state, run_id, &mut tools);
        let message = super::super::messages::build_assistant_message(
            message_id.clone(),
            "partial".into(),
            None,
            vec![],
            tools,
            vec![],
            vec![],
            None,
            Some("send"),
            Some("cancelled"),
            None,
            None,
            None,
            None,
        );
        let tools = message.tool_calls;
        assert_eq!(tools.len(), 4);
        assert_eq!(tools[0].id, "receipt");
        assert_eq!(tools[0].result_preview.as_deref(), Some("received"));
        assert_eq!(
            (tools[0].round, tools[0].started_at, tools[0].completed_at),
            (3, Some(10), Some(20))
        );
        assert_eq!(tools[1].status, ToolCallStatus::Success);
        assert_eq!(tools[1].structured_content.as_ref(), Some(&answer));
        assert_eq!(tools[2].status, ToolCallStatus::Cancelled);
        assert_eq!(
            tools[2].structured_content.as_ref().unwrap()["askUser"]["phase"],
            "cancelled"
        );
        assert_eq!(tools[3].status, ToolCallStatus::Running);
        // A failed commit cannot leave a running snapshot or advertise success.
        drop(guard);
        assert_eq!(
            state.chat_protocol().run_status(&chat.id, run_id),
            Some((ChatRunStatus::Failed, message_id.clone()))
        );
        crate::chat::stream_journal::clear(&app, &chat.id, &message_id);
    }

    #[test]
    fn repeated_compaction_frames_count_once_and_never_move_the_timestamp_back() {
        let mut chat = conversation();
        let boundary = |id: &str, created_at| crate::chat::CompactionBoundaryRecord {
            id: id.into(),
            source_until_message_id: "user".into(),
            display_after_message_id: None,
            token_estimate_before: 100,
            token_estimate_after: 40,
            summary_content: String::new(),
            trigger: "auto".into(),
            created_at,
        };
        super::super::context::apply_run_compaction(
            &mut chat,
            vec![
                boundary("one", 10),
                boundary("two", 20),
                boundary("one", 10),
            ],
            None,
        );
        super::super::context::apply_run_compaction(&mut chat, vec![boundary("one", 10)], None);
        assert_eq!(chat.context_state.compression_count, 2);
        assert_eq!(chat.context_state.compaction_boundaries.len(), 2);
        assert_eq!(chat.context_state.last_compressed_at, Some(20));
    }
}
