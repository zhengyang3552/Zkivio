//! Host runtime bridge for Kivio Bot Group Rooms (`kivio_work::bots::group_rooms`).
//! Coordinates member seat `Conversation` creation/retirement, `OrchestrationQueue` turn dispatch,
//! `/compact` execution, turn-end settlement, `@Name` follow-up handoffs, and pause/stop lifecycles.

use std::collections::HashSet;

use serde::Serialize;
use serde_json::Value;

use crate::chat::{
    commands::catalog::create_chat_conversation_configured,
    orchestration::{enqueue_peer_bot_message, BOT_EVENT_OWNER},
    orchestration_queue::{OrchestrationQueue, QueueStatus},
    storage::load_conversation,
};
use crate::host::{AppHandle, Emitter, Manager};
use crate::state::AppState;

pub use kivio_work::bots::group_mentions::BotGroupReplyMode;
pub use kivio_work::bots::group_mentions::{
    is_bot_group_operation_id, is_bot_group_seat_conversation_id,
};
pub use kivio_work::bots::group_rooms::{
    mint_group_seat_conversation_id, BotGroupAuthor, BotGroupCreateInput, BotGroupLatest,
    BotGroupMemberSeat, BotGroupMessage, BotGroupMessageKind, BotGroupRoom, BotGroupSendInput,
    BotGroupThread, BotGroupTranscriptPage, BotGroupTurn, BotGroupTurnStatus, BotGroupUpdateInput,
    PreparedGroupTurnDelivery,
};

pub const GROUP_ROOM_CHANGED_EVENT: &str = "bot-group-room-changed";

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BotGroupThreadCreated {
    pub room: BotGroupRoom,
    pub thread: BotGroupThread,
}

pub fn emit_group_changed(app: &AppHandle, group_id: &str) {
    let _ = app.emit(GROUP_ROOM_CHANGED_EVENT, group_id);
    super::emit_changed(app);
}

async fn ensure_seat_conversation(
    app: &AppHandle,
    bot_id: &str,
    conv_id: &str,
    room_title: &str,
) -> Result<(), String> {
    if let Ok(existing) = load_conversation(app, conv_id) {
        if existing.archived {
            let _ = crate::chat::repository::repository(app)
                .mutate_if(app, conv_id, None, |conv| {
                    conv.archived = false;
                    Ok(true)
                })
                .await;
        }
        return Ok(());
    }
    let bot = super::service(app).store.get_bot(bot_id)?;
    let title = format!("群席位 · {room_title}");
    let (provider_id, model, launch) =
        super::effective_conversation_launch_for_bot(app, &bot, conv_id.to_string(), title)?;
    let state = app.state::<AppState>();
    create_chat_conversation_configured(
        app,
        state.inner(),
        provider_id,
        model,
        None,
        None,
        None,
        None,
        false,
        Some(launch),
    )
    .await
    .map(|_| ())
}

async fn retire_seat_conversations(app: &AppHandle, conv_ids: &[String]) {
    if conv_ids.is_empty() {
        return;
    }
    let state = app.state::<AppState>();
    let set: HashSet<String> = conv_ids.iter().cloned().collect();
    for cid in &set {
        state.cancel_chat_generation(cid);
    }
    for cid in &set {
        let _ = state
            .external_live_sessions()
            .retire_conversation(cid)
            .await;
        crate::external_agents::session::clear_live_handle(app, cid);
        let _ = state.forget_chat_conversation_runtime(cid).await;
    }
    crate::chat::orchestration::forget_deleted_conversations(app, &set);
    let repo = crate::chat::repository::repository(app);
    for cid in &set {
        let _ = repo
            .mutate_if(app, cid, None, |conv| {
                if conv.archived {
                    return Ok(false);
                }
                conv.archived = true;
                Ok(true)
            })
            .await;
    }
    if let Some(bots) = super::try_service(app) {
        bots.context_cache.evict_conversations(&set);
    }
}

pub async fn create_room(
    app: &AppHandle,
    input: BotGroupCreateInput,
) -> Result<BotGroupRoom, String> {
    let room = super::service(app)
        .store
        .create_group_room(input, |_| mint_group_seat_conversation_id())?;
    for member in &room.members {
        if let Err(err) =
            ensure_seat_conversation(app, &member.bot_id, &member.conversation_id, &room.name).await
        {
            let _ = super::service(app).store.delete_group_room(&room.id);
            let created: Vec<String> = room
                .members
                .iter()
                .map(|m| m.conversation_id.clone())
                .collect();
            retire_seat_conversations(app, &created).await;
            return Err(err);
        }
    }
    emit_group_changed(app, &room.id);
    Ok(room)
}

pub async fn update_room(
    app: &AppHandle,
    input: BotGroupUpdateInput,
) -> Result<BotGroupRoom, String> {
    let (room, created_seats, retired_convs) = super::service(app)
        .store
        .update_group_room(input, |_| mint_group_seat_conversation_id())?;
    for (bot_id, conv_id) in &created_seats {
        let _ = ensure_seat_conversation(app, bot_id, conv_id, &room.name).await;
    }
    if !retired_convs.is_empty() {
        retire_seat_conversations(app, &retired_convs).await;
    }
    emit_group_changed(app, &room.id);
    Ok(room)
}

pub fn reorder_rooms(app: &AppHandle, ordered_ids: Vec<String>) -> Result<(), String> {
    super::service(app)
        .store
        .reorder_group_rooms(&ordered_ids)?;
    super::emit_changed(app);
    Ok(())
}

pub async fn delete_room(app: &AppHandle, group_id: &str) -> Result<(), String> {
    let conv_ids = super::service(app).store.delete_group_room(group_id)?;
    retire_seat_conversations(app, &conv_ids).await;
    emit_group_changed(app, group_id);
    Ok(())
}

pub async fn create_thread(
    app: &AppHandle,
    group_id: &str,
    title: Option<String>,
) -> Result<BotGroupThreadCreated, String> {
    let (room, thread) =
        super::service(app)
            .store
            .create_group_thread(group_id, title.as_deref(), |_| {
                mint_group_seat_conversation_id()
            })?;
    let display = room.display_title(Some(&thread.id));
    for member in &thread.members {
        let _ =
            ensure_seat_conversation(app, &member.bot_id, &member.conversation_id, &display).await;
    }
    emit_group_changed(app, &room.id);
    Ok(BotGroupThreadCreated { room, thread })
}

pub fn rename_thread(
    app: &AppHandle,
    group_id: &str,
    thread_id: &str,
    title: &str,
) -> Result<BotGroupRoom, String> {
    let room = super::service(app)
        .store
        .rename_group_thread(group_id, thread_id, title)?;
    emit_group_changed(app, &room.id);
    Ok(room)
}

pub async fn delete_thread(
    app: &AppHandle,
    group_id: &str,
    thread_id: &str,
) -> Result<BotGroupRoom, String> {
    let (room, conv_ids) = super::service(app)
        .store
        .delete_group_thread(group_id, thread_id)?;
    retire_seat_conversations(app, &conv_ids).await;
    emit_group_changed(app, &room.id);
    Ok(room)
}

pub async fn send_owner_post(
    app: &AppHandle,
    input: BotGroupSendInput,
) -> Result<BotGroupMessage, String> {
    let (msg, deliveries) = super::service(app).store.commit_owner_group_post(input)?;
    emit_group_changed(app, &msg.group_id);
    if !deliveries.is_empty() {
        let app_clone = app.clone();
        crate::host::async_runtime::spawn(async move {
            dispatch_deliveries(&app_clone, deliveries).await;
        });
    }
    Ok(msg)
}

pub async fn continue_paused_handoff(
    app: &AppHandle,
    group_id: &str,
    message_id: &str,
) -> Result<(), String> {
    let deliveries = super::service(app)
        .store
        .continue_paused_group_handoff(group_id, message_id)?;
    emit_group_changed(app, group_id);
    if !deliveries.is_empty() {
        let app_clone = app.clone();
        crate::host::async_runtime::spawn(async move {
            dispatch_deliveries(&app_clone, deliveries).await;
        });
    }
    Ok(())
}

pub fn stop_room(
    app: &AppHandle,
    group_id: &str,
    thread_id: Option<&str>,
    bot_id: Option<&str>,
) -> Result<BotGroupRoom, String> {
    let (room, stopped_convs, cancelled_ops) = super::service(app)
        .store
        .stop_group_room(group_id, thread_id, bot_id)?;
    if let Some(queue) = app.try_state::<OrchestrationQueue>() {
        for op_id in &cancelled_ops {
            let _ = queue.cancel(BOT_EVENT_OWNER, op_id);
        }
    }
    if let Some(state) = app.try_state::<AppState>() {
        for cid in &stopped_convs {
            state.cancel_chat_generation(cid);
        }
    }
    emit_group_changed(app, group_id);
    Ok(room)
}

pub async fn dispatch_deliveries(app: &AppHandle, deliveries: Vec<PreparedGroupTurnDelivery>) {
    for d in deliveries {
        if d.waiting_paused {
            continue;
        }
        let room_title = super::try_service(app)
            .and_then(|b| b.store.get_group_room(&d.group_id).ok())
            .map(|r| r.display_title(d.thread_id.as_deref()))
            .unwrap_or_else(|| "群聊".to_string());

        if let Err(err) =
            ensure_seat_conversation(app, &d.bot_id, &d.conversation_id, &room_title).await
        {
            if let Some(bots) = super::try_service(app) {
                let _ = bots.store.settle_group_turn_and_plan_handoffs(
                    &d.operation_id,
                    BotGroupTurnStatus::Failed,
                    None,
                    None,
                    Some(&err),
                );
            }
            emit_group_changed(app, &d.group_id);
            continue;
        }

        if d.is_compact {
            let app_c = app.clone();
            crate::host::async_runtime::spawn(async move {
                if let Some(bots) = super::try_service(&app_c) {
                    let _ = bots.store.mark_group_turn_running(&d.operation_id);
                }
                let _ = app_c.emit(GROUP_ROOM_CHANGED_EVENT, &d.group_id);
                let started = std::time::Instant::now();
                let res = crate::chat::commands::context::chat_compress_context(
                    app_c.clone(),
                    app_c.state::<AppState>(),
                    d.conversation_id.clone(),
                )
                .await;
                let elapsed = started.elapsed().as_millis() as u64;
                if let Some(bots) = super::try_service(&app_c) {
                    match res {
                        Ok(_) => {
                            let _ = bots.store.settle_group_turn_and_plan_handoffs(
                                &d.operation_id,
                                BotGroupTurnStatus::Completed,
                                Some("已完成本房间席位会话的上下文摘要压缩。"),
                                Some(elapsed),
                                None,
                            );
                        }
                        Err(err) => {
                            let _ = bots.store.settle_group_turn_and_plan_handoffs(
                                &d.operation_id,
                                BotGroupTurnStatus::Failed,
                                None,
                                Some(elapsed),
                                Some(&err),
                            );
                        }
                    }
                }
                emit_group_changed(&app_c, &d.group_id);
            });
            continue;
        }

        // Skip re-enqueue if already queued/running in OrchestrationQueue (startup replay idempotency).
        if app.try_state::<OrchestrationQueue>().is_some_and(|q| {
            q.lookup_request(BOT_EVENT_OWNER, &format!("bot-peer:{}", d.operation_id))
                .is_some_and(|j| j.status.is_pending())
        }) {
            continue;
        }

        if let Err(err) = enqueue_peer_bot_message(
            app,
            Some(&d.bot_id),
            &d.conversation_id,
            &d.prompt,
            &d.operation_id,
        )
        .await
        {
            if let Some(bots) = super::try_service(app) {
                let is_paused = bots
                    .store
                    .get_bot(&d.bot_id)
                    .map(|b| b.paused)
                    .unwrap_or(false);
                if !is_paused {
                    let _ = bots.store.settle_group_turn_and_plan_handoffs(
                        &d.operation_id,
                        BotGroupTurnStatus::Failed,
                        None,
                        None,
                        Some(&err),
                    );
                }
            }
            emit_group_changed(app, &d.group_id);
        }
    }
}

/// Called from `send.rs` right when the queued `bgt_op_*` user message is committed to the seat conversation.
pub(crate) fn on_input_saved(app: &AppHandle, operation_id: &str) {
    if !is_bot_group_operation_id(operation_id) {
        return;
    }
    if let Some(bots) = super::try_service(app) {
        if let Ok(Some(group_id)) = bots.store.mark_group_turn_running(operation_id) {
            let _ = app.emit(GROUP_ROOM_CHANGED_EVENT, group_id);
        }
    }
}

/// Called from `OrchestrationQueue` / `bots::peer::notify_queue_settled` when a `bgt_op_*` turn settles.
pub(crate) fn on_queue_settled(app: &AppHandle, operation_id: &str) {
    if !is_bot_group_operation_id(operation_id) {
        return;
    }
    let Some(bots) = super::try_service(app) else {
        return;
    };
    let job = app
        .try_state::<OrchestrationQueue>()
        .and_then(|q| q.lookup_request(BOT_EVENT_OWNER, &format!("bot-peer:{operation_id}")));

    let conv_id = job.as_ref().map(|j| j.thread_id.clone());
    let (conv_reply, conv_duration, conv_outcome) = conv_id
        .as_deref()
        .and_then(|cid| load_conversation(app, cid).ok())
        .and_then(|conv| {
            let pos = conv.messages.iter().position(|m| m.id == operation_id)?;
            let assistant = conv.messages[pos + 1..]
                .iter()
                .take_while(|m| m.role != "user")
                .filter(|m| m.role == "assistant")
                .last()?;
            Some((
                (!assistant.content.trim().is_empty()).then(|| assistant.content.clone()),
                assistant.run_duration_ms,
                assistant.stream_outcome.clone(),
            ))
        })
        .unwrap_or((None, None, None));

    let (status, reply_text, error_text, duration_ms) = match job.as_ref() {
        Some(j) => {
            let dur = conv_duration.or_else(|| {
                j.started_at
                    .zip(j.finished_at)
                    .map(|(s, f)| (f - s).max(0) as u64)
            });
            match j.status {
                QueueStatus::Completed => {
                    let reply = conv_reply.or_else(|| {
                        j.response
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned)
                    });
                    (BotGroupTurnStatus::Completed, reply, None, dur)
                }
                QueueStatus::Cancelled | QueueStatus::Interrupted => {
                    (BotGroupTurnStatus::Stopped, conv_reply, None, dur)
                }
                QueueStatus::Failed => {
                    if conv_outcome.as_deref() == Some("cancelled") {
                        (BotGroupTurnStatus::Stopped, conv_reply, None, dur)
                    } else {
                        (
                            BotGroupTurnStatus::Failed,
                            conv_reply,
                            Some(
                                j.error
                                    .clone()
                                    .unwrap_or_else(|| "回合执行失败".to_string()),
                            ),
                            dur,
                        )
                    }
                }
                _ => return,
            }
        }
        None => (
            BotGroupTurnStatus::Failed,
            conv_reply,
            Some("群席位回合未能入队执行".to_string()),
            conv_duration,
        ),
    };

    match bots.store.settle_group_turn_and_plan_handoffs(
        operation_id,
        status,
        reply_text.as_deref(),
        duration_ms,
        error_text.as_deref(),
    ) {
        Ok(Some((group_id, follow_up_deliveries))) => {
            emit_group_changed(app, &group_id);
            if !follow_up_deliveries.is_empty() {
                let app_clone = app.clone();
                crate::host::async_runtime::spawn(async move {
                    dispatch_deliveries(&app_clone, follow_up_deliveries).await;
                });
            }
        }
        Ok(None) => {}
        Err(err) => eprintln!("[bots] settle group turn {operation_id} failed: {err}"),
    }
}

pub(crate) async fn on_bot_unpaused(app: &AppHandle, bot_id: &str) {
    let Some(bots) = super::try_service(app) else {
        return;
    };
    if let Ok(deliveries) = bots.store.claim_paused_group_turns_for_bot(bot_id) {
        if !deliveries.is_empty() {
            let group_ids: HashSet<String> =
                deliveries.iter().map(|d| d.group_id.clone()).collect();
            for gid in &group_ids {
                let _ = app.emit(GROUP_ROOM_CHANGED_EVENT, gid);
            }
            dispatch_deliveries(app, deliveries).await;
        }
    }
}

pub(crate) async fn on_bot_deleted(app: &AppHandle, bot_id: &str) {
    let Some(bots) = super::try_service(app) else {
        return;
    };
    if let Ok(retired_convs) = bots.store.remove_bot_from_all_group_rooms(bot_id) {
        if !retired_convs.is_empty() {
            retire_seat_conversations(app, &retired_convs).await;
        }
    }
}

pub(crate) async fn resume_pending_on_startup(app: &AppHandle) {
    let Some(bots) = super::try_service(app) else {
        return;
    };
    if let Ok(pending) = bots.store.pending_group_turn_deliveries() {
        if !pending.is_empty() {
            dispatch_deliveries(app, pending).await;
        }
    }
}

pub(super) async fn in_group_peer_send(
    app: &AppHandle,
    caller_conversation_id: &str,
    args: &super::tools::BotSendCallArgs,
) -> Result<Value, String> {
    let to = args.to.as_deref().ok_or("send 需要传入目标队友 to")?;
    let purpose = match args.purpose.as_deref() {
        Some("question") => "question",
        Some("handoff") => "handoff",
        _ => return Err("群内协作 send 请指定 purpose 为 question 或 handoff".into()),
    };
    let subject = args
        .subject
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or("send 需要传入简要主题 subject")?;
    let body = args
        .body
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or("send 需要传入正文 body")?;
    let forbid_outside = args.new_topic == Some(true)
        || args
            .conversation_id
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
        || args.item_number.is_some();

    let (receipt, delivery) = super::service(app).store.commit_in_group_peer_send(
        caller_conversation_id,
        to,
        purpose,
        subject,
        body,
        forbid_outside,
    )?;
    if let Some(gid) = receipt["groupId"].as_str() {
        emit_group_changed(app, gid);
    }
    if let Some(d) = delivery {
        let app_clone = app.clone();
        crate::host::async_runtime::spawn(async move {
            dispatch_deliveries(&app_clone, vec![d]).await;
        });
    }
    Ok(receipt)
}

pub(super) async fn in_group_peer_reply(
    app: &AppHandle,
    caller_conversation_id: &str,
    args: &super::tools::BotSendCallArgs,
) -> Result<Value, String> {
    let reply_to = args
        .reply_to
        .as_deref()
        .or(args.request_id.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or("reply 需要传入 reply_to（同群请求消息 ID）")?;
    let body = args
        .body
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or("reply 需要传入答复正文 body")?;

    let (receipt, delivery) = super::service(app).store.commit_in_group_peer_reply(
        caller_conversation_id,
        reply_to,
        body,
    )?;
    if let Some(gid) = receipt["groupId"].as_str() {
        emit_group_changed(app, gid);
    }
    if let Some(d) = delivery {
        let app_clone = app.clone();
        crate::host::async_runtime::spawn(async move {
            dispatch_deliveries(&app_clone, vec![d]).await;
        });
    }
    Ok(receipt)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bots::tools::{execute_bot_tool, BOT_SEND_TOOL};
    use crate::bots::types::{BotCreateInput, BotUpdateInput};
    use crate::bots::Bots;
    use crate::chat::repository::{repository, ConversationRepository};
    use crate::chat::storage::{ConversationLibraryQuery, ConversationSearchScope};
    use serde_json::json;

    #[tokio::test]
    async fn group_room_host_runtime_isolates_seats_routes_bot_send_and_handles_paused_handoffs() {
        crate::host_wiring::install_all_hosts();
        let dir = tempfile::tempdir().unwrap();
        let app = crate::host::AppHandle::new(dir.path().join("app"));
        app.manage(crate::state::test_app_state());
        app.manage(ConversationRepository::default());
        app.manage(Bots::load(dir.path().join("bots")).unwrap());

        let (bot_a, home_a) = crate::bots::create_bot_and_home_chat_with_kickoff(
            &app,
            BotCreateInput {
                name: "架构师".into(),
                include_schedules: Some(false),
                ..Default::default()
            },
            false,
        )
        .await
        .unwrap();
        let (bot_b, _home_b) = crate::bots::create_bot_and_home_chat_with_kickoff(
            &app,
            BotCreateInput {
                name: "审查员".into(),
                include_schedules: Some(false),
                ..Default::default()
            },
            false,
        )
        .await
        .unwrap();
        let (bot_c, _home_c) = crate::bots::create_bot_and_home_chat_with_kickoff(
            &app,
            BotCreateInput {
                name: "测试员".into(),
                include_schedules: Some(false),
                ..Default::default()
            },
            false,
        )
        .await
        .unwrap();

        // 1. Create a real group room and verify real seat conversations exist on disk
        let room = create_room(
            &app,
            BotGroupCreateInput {
                name: "核心研发群".into(),
                bot_ids: vec![
                    bot_a.bot.id.clone(),
                    bot_b.bot.id.clone(),
                    bot_c.bot.id.clone(),
                ],
                reply_mode: Some(BotGroupReplyMode::All),
            },
        )
        .await
        .unwrap();
        assert_eq!(room.members.len(), 3);
        let seat_a_id = room.members[0].conversation_id.clone();
        let seat_b_id = room.members[1].conversation_id.clone();
        let seat_c_id = room.members[2].conversation_id.clone();
        assert!(is_bot_group_seat_conversation_id(&seat_a_id));

        let seat_a_conv = load_conversation(&app, &seat_a_id).unwrap();
        assert_eq!(seat_a_conv.bot_id.as_deref(), Some(bot_a.bot.id.as_str()));
        assert!(!seat_a_conv.archived);

        // 2. Active seat conversation cannot be deleted/archived directly
        let guard_err =
            crate::bots::ensure_not_bot_home_conversation(&app, &seat_a_conv, "删除").unwrap_err();
        assert!(guard_err.contains("核心研发群"));

        // 3. Seat conversations MUST NOT leak into repository.list, search, query_library, single-Bot topics, or inbox visible_titles
        let listed = repository(&app)
            .list(&app, 0, 100, None, None, None)
            .await
            .unwrap();
        assert!(listed.iter().any(|c| c.id == home_a.id));
        assert!(!listed
            .iter()
            .any(|c| is_bot_group_seat_conversation_id(&c.id)));

        let searched = repository(&app)
            .search(
                &app,
                "main",
                "群席位",
                50,
                ConversationSearchScope::default(),
            )
            .await
            .unwrap();
        assert!(!searched
            .iter()
            .any(|h| is_bot_group_seat_conversation_id(&h.item.id)));

        let library = repository(&app)
            .query_library(
                &app,
                ConversationLibraryQuery {
                    limit: 50,
                    shelf: "all".into(),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert!(!library
            .items
            .iter()
            .any(|h| is_bot_group_seat_conversation_id(&h.item.id)));

        let topics_a = crate::bots::routing::list_topics(&app, &bot_a.bot)
            .await
            .unwrap();
        assert_eq!(topics_a.len(), 1);
        assert_eq!(topics_a[0].id, home_a.id);

        let check_ids: HashSet<String> =
            [home_a.id.clone(), seat_a_id.clone()].into_iter().collect();
        let inbox_titles = crate::chat::inbox::visible_titles(&app, &check_ids).unwrap();
        assert!(inbox_titles.contains_key(&home_a.id));
        assert!(!inbox_titles.contains_key(&seat_a_id));

        // 4. Native `bot_send` tool inside a group seat routes within the room & forbids `create`
        let list_res = execute_bot_tool(
            &app,
            &seat_a_id,
            BOT_SEND_TOOL,
            &json!({ "action": "list" }),
        )
        .await
        .unwrap();
        assert_eq!(list_res["currentGroup"]["id"], room.id);
        assert!(list_res["bots"]
            .as_array()
            .unwrap()
            .iter()
            .all(|entry| entry["inCurrentGroup"] == true));

        let create_err = execute_bot_tool(
            &app,
            &seat_a_id,
            BOT_SEND_TOOL,
            &json!({ "action": "create", "name": "临时助手" }),
        )
        .await
        .unwrap_err();
        assert!(create_err.contains("群聊席位会话内不支持直接创建新 Bot"));

        // Commit an owner post first so seat_a has an active turn context
        let (owner_msg, owner_deliveries) = crate::bots::service(&app)
            .store
            .commit_owner_group_post(BotGroupSendInput {
                group_id: room.id.clone(),
                thread_id: None,
                revision: room.revision,
                message_id: "bgm_host_test_1".into(),
                text: "@架构师 评估方案并向审查员确认".into(),
            })
            .unwrap();
        assert_eq!(owner_deliveries.len(), 1);
        let op_a = owner_deliveries[0].operation_id.clone();

        // `bot_send(action="send")` inside seat_a creates a `PeerAsk` to seat_b
        let send_receipt = execute_bot_tool(
            &app,
            &seat_a_id,
            BOT_SEND_TOOL,
            &json!({
                "action": "send",
                "to": "审查员",
                "purpose": "question",
                "subject": "索引设计",
                "body": "复合索引顺序是否合理？"
            }),
        )
        .await
        .unwrap();
        let peer_ask_id = send_receipt["messageId"].as_str().unwrap().to_string();
        assert!(peer_ask_id.starts_with("gpeer_"));

        // `bot_send(action="reply")` inside seat_b attaches `peerAnswer` and wakes seat_a
        let reply_receipt = execute_bot_tool(
            &app,
            &seat_b_id,
            BOT_SEND_TOOL,
            &json!({
                "action": "reply",
                "reply_to": peer_ask_id,
                "body": "复合索引 (group_id, thread_id, sequence) 完全合理。"
            }),
        )
        .await
        .unwrap();
        assert!(reply_receipt["messageId"]
            .as_str()
            .unwrap()
            .starts_with("greply_"));

        // 5. Pause `测试员`, settle `架构师` turn mentioning BOTH `@审查员` (already mailed via bot_send!) and `@测试员` (paused)
        crate::bots::update_bot_and_sync(
            &app,
            &bot_c.bot.id,
            BotUpdateInput {
                paused: Some(true),
                ..Default::default()
            },
        )
        .await
        .unwrap();

        let (_, handoffs) = crate::bots::service(&app)
            .store
            .settle_group_turn_and_plan_handoffs(
                &op_a,
                BotGroupTurnStatus::Completed,
                Some("已汇总 @审查员 的意见，接下来请 @测试员 补齐回归用例。"),
                Some(850),
                None,
            )
            .unwrap()
            .unwrap();
        // `@审查员` must NOT be double-woken because `mailed_json` recorded the in-group `bot_send`!
        // `@测试员` IS woken as `waiting_paused: true` so unpausing delivers it!
        assert_eq!(handoffs.len(), 1);
        assert_eq!(handoffs[0].bot_id, bot_c.bot.id);
        assert!(handoffs[0].waiting_paused);

        let claimed = crate::bots::service(&app)
            .store
            .claim_paused_group_turns_for_bot(&bot_c.bot.id)
            .unwrap();
        assert_eq!(claimed.len(), 1);
        assert_eq!(claimed[0].bot_id, bot_c.bot.id);
        assert!(!claimed[0].waiting_paused);

        // 6. Create a sub-thread and verify independent seat conversations; then remove `测试员` and verify seat retirement
        let sub = create_thread(&app, &room.id, Some("压测子话题".into()))
            .await
            .unwrap();
        assert_eq!(sub.thread.members.len(), 3);
        let sub_seat_c = sub.thread.members[2].conversation_id.clone();
        assert_ne!(sub_seat_c, seat_c_id);
        assert!(!load_conversation(&app, &sub_seat_c).unwrap().archived);

        let updated_room = update_room(
            &app,
            BotGroupUpdateInput {
                group_id: room.id.clone(),
                revision: sub.room.revision,
                name: None,
                bot_ids: Some(vec![bot_a.bot.id.clone(), bot_b.bot.id.clone()]),
                reply_mode: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(updated_room.members.len(), 2);
        assert!(load_conversation(&app, &seat_c_id).unwrap().archived);
        assert!(load_conversation(&app, &sub_seat_c).unwrap().archived);
        // Retired seat is no longer blocked by active seat guard
        assert!(crate::bots::ensure_not_bot_home_conversation(
            &app,
            &load_conversation(&app, &seat_c_id).unwrap(),
            "删除"
        )
        .is_ok());

        let page = crate::bots::service(&app)
            .store
            .read_group_room_page(&room.id, None, None, Some(20))
            .unwrap();
        assert!(page.messages.iter().any(|m| m.id == owner_msg.id));
    }
}
