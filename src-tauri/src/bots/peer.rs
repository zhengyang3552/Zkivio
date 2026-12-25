//! Thin `src-tauri` host bridge & delivery worker for `kivio_work::bots::peer`.

use crate::host::{AppHandle, Emitter, Manager};
use rusqlite::{params, OptionalExtension};
use serde_json::json;

use crate::chat::orchestration::BOT_EVENT_OWNER;
use crate::chat::orchestration_queue::{OrchestrationQueue, QueueStatus};

pub use kivio_work::bots::peer::*;

use super::routing::{self, SendDestination};
use super::store::BotStore;

pub fn notify_changed(app: &AppHandle, request_id: &str) {
    super::service(app).notify_peer_mail_changed();
    let _ = app.emit(PEER_CHANGED_EVENT, request_id);
}

pub fn notify_queue_settled(app: &AppHandle, message_id: &str) {
    super::direct::finish_round(app, message_id);
    if super::group_mentions::is_bot_group_operation_id(message_id) {
        super::groups::on_queue_settled(app, message_id);
    }
    if message_id.starts_with(PEER_MESSAGE_PREFIX) {
        if let Some(bots) = super::try_service(app) {
            bots.notify_peer_mail_changed();
        }
    }
}

pub(crate) async fn dispatch_ci(
    app: &AppHandle,
    key: &str,
    bot: &str,
    source: &str,
    subject: String,
    body: String,
) -> Result<(), String> {
    let bots = super::try_service(app).ok_or("Bots unavailable")?;
    let args = PeerSendArgs {
        from_bot_id: None,
        from_label: Some("GitHub CI".into()),
        from_conversation_id: source.into(),
        triggering_message_id: None,
        to_target: bot.into(),
        purpose: "question".into(),
        subject,
        body,
        destination: SendDestination::Home,
    };
    dispatch(app, &bots.store, args, Some(key)).await?;
    Ok(())
}

// The queue can sit behind a busy Bot for hours. Revalidate after it becomes idle,
// including on restored queues. Replies must not wake a different workspace either.
pub(crate) async fn check_ci_delivery(
    app: &AppHandle,
    message: &str,
) -> Result<Option<String>, String> {
    if !message.starts_with(PEER_MESSAGE_PREFIX) {
        return Ok(None);
    }
    let bots = super::try_service(app).ok_or("Bots unavailable")?;
    let ci: Option<(String, bool)> = bots.store.with_conn(|conn| {
        conn.query_row(
            "SELECT r.send_key, m.kind = 'request' FROM bot_peer_mail m
         JOIN bot_work_requests r ON m.request_id = r.message_id
         WHERE m.message_id = ?1 AND r.send_key GLOB 'ci:*'",
            [message],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(|error| error.to_string())
    })?;
    if let Some((key, request)) = ci {
        return crate::app_mcp::developer::verify_ci_delivery(app, &key, request).await;
    }
    Ok(None)
}

pub(crate) async fn dispatch_peer_send(
    app: &AppHandle,
    store: &BotStore,
    args: PeerSendArgs,
) -> Result<PeerSendReceipt, String> {
    dispatch(app, store, args, None).await
}

async fn dispatch(
    app: &AppHandle,
    store: &BotStore,
    args: PeerSendArgs,
    ci_key: Option<&str>,
) -> Result<PeerSendReceipt, String> {
    let bots = super::service(app);
    let _send = bots.lock_peer_send().await;
    if let Some(key) = ci_key {
        let bot = store.get_bot(&args.to_target)?;
        if let Some(id) = ci_request(store, key)? {
            return Ok(PeerSendReceipt {
                receipt_kind: "work_request",
                status: "deduplicated",
                to_bot_id: bot.id,
                to_bot_name: bot.name,
                purpose: args.purpose,
                target_conversation_id: None,
                message_id: Some(id),
                note: "CI request already recorded".into(),
            });
        }
    }
    let mut admitted = match admit_peer_send(store, &args)? {
        Ok(admitted) => admitted,
        Err(receipt) => return Ok(receipt),
    };
    if app.try_state::<OrchestrationQueue>().is_none() {
        return Err("协作队列不可用".into());
    }

    if let Some(key) = ci_key {
        if admitted.to_bot_id != args.to_target {
            return Err("CI bot identity changed".into());
        }
        admitted.send_key = key.into();
    }
    let target_conversation_id = routing::resolve_destination(
        app,
        store,
        &admitted.to_bot_id,
        &args.destination,
        args.subject.trim(),
    )
    .await?
    .conversation_id;
    let message_id = new_message_id();
    record_peer_request(
        store,
        &message_id,
        &args.from_conversation_id,
        &target_conversation_id,
        &admitted,
    )?;
    bots.notify_peer_mail_changed();
    Ok(PeerSendReceipt {
        receipt_kind: "work_request",
        status: "queued",
        to_bot_id: admitted.to_bot_id,
        to_bot_name: admitted.to_bot_name,
        purpose: admitted.purpose,
        target_conversation_id: Some(target_conversation_id),
        message_id: Some(message_id),
        note: if is_automation_handoff_origin(&args.from_conversation_id) {
            "移交请求已保存并等待投递。回执可在本次自动化运行详情中查看。"
        } else {
            "协作请求已保存并等待投递。对方的答复会返回发起对话。"
        }
        .into(),
    })
}

pub(crate) fn build_work_reply_receipt(
    app: &AppHandle,
    store: &BotStore,
    request_id: &str,
    message_id: &str,
    reply_kind: &str,
) -> serde_json::Value {
    let (target_conv_id, fallback_label) = peer_request_sender_target(store, request_id)
        .ok()
        .flatten()
        .map(|(id, label)| (Some(id), label))
        .unwrap_or((None, None));
    let target_conv_id = target_conv_id.filter(|id| !external_origin(id));
    let target_title = target_conv_id
        .as_deref()
        .and_then(|id| crate::chat::storage::load_conversation(app, id).ok())
        .and_then(|c| {
            let t = c.title.trim();
            (!t.is_empty() && t != crate::chat::commands::title::PLACEHOLDER_CONVERSATION_TITLE)
                .then(|| t.to_string())
        })
        .or(fallback_label);
    json!({
        "receiptKind": "work_reply",
        "status": "saved",
        "requestId": request_id,
        "messageId": message_id,
        "replyKind": reply_kind,
        "targetConversationId": target_conv_id,
        "targetConversationTitle": target_title,
    })
}

pub(crate) fn restore_work_reply_receipt(
    app: &AppHandle,
    store: &BotStore,
    responder_chat: &str,
    request_id: &str,
) -> Option<serde_json::Value> {
    let (message_id, reply_kind) = store
        .with_conn(|conn| {
            conn.query_row(
                "SELECT message_id, kind FROM bot_peer_mail
                 WHERE request_id = ?1 AND source_conversation = ?2 AND kind <> 'request'
                 ORDER BY rowid DESC LIMIT 1",
                params![request_id, responder_chat],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()
            .map_err(|error| error.to_string())
        })
        .ok()
        .flatten()?;
    Some(build_work_reply_receipt(
        app,
        store,
        request_id,
        &message_id,
        &reply_kind,
    ))
}

async fn advance_mail(
    app: &AppHandle,
    store: &BotStore,
    queue: &OrchestrationQueue,
    mail: &PendingMail,
) -> Result<bool, String> {
    let request = mail.kind == "request";
    let job = queue.get(BOT_EVENT_OWNER, &mail.id).ok();
    if let Some(job) = &job {
        if job.status.is_pending() {
            let state = if job.status == QueueStatus::Running {
                "running"
            } else {
                "queued"
            };
            defer_mail(store, mail, state, None, mail.attempts, 2)?;
            return Ok(mail.state != state);
        }
        if job.status == QueueStatus::Completed {
            if request {
                finish_request_turn(store, mail, job.response.as_deref().unwrap_or_default())?;
                if super::remote::is_remote_message(&mail.request_id) {
                    super::direct::changed(app, &mail.request_id);
                }
            } else {
                finish_mail(store, mail, None)?;
            }
            return Ok(true);
        }
    }

    let conversation = crate::chat::storage::load_conversation(app, &mail.target_chat).ok();
    if let Some(conv) = conversation
        .as_ref()
        .filter(|conv| conv.bot_id.as_deref() == mail.target_bot.as_deref())
    {
        if let Some(position) = conv
            .messages
            .iter()
            .position(|message| message.id == mail.id)
        {
            if !request {
                // The reply itself is already in the transcript, even if the woken model failed.
                finish_mail(store, mail, None)?;
                return Ok(true);
            }
            let answer = conv.messages[position + 1..]
                .iter()
                .take_while(|message| message.role != "user")
                .filter(|message| {
                    message.role == "assistant"
                        && message.stream_outcome.as_deref() == Some("completed")
                })
                .last();
            if let Some(answer) = answer {
                finish_request_turn(store, mail, &answer.content)?;
                return Ok(true);
            }
            fail_mail(
                store,
                mail,
                job.as_ref()
                    .and_then(|job| job.error.as_deref())
                    .unwrap_or("请求已送达，接收方运行未完成"),
            )?;
            return Ok(true);
        }
    }

    if let Some(job) = job {
        fail_mail(
            store,
            mail,
            job.error.as_deref().unwrap_or("协作轮次已中断"),
        )?;
        return Ok(true);
    }
    match crate::chat::orchestration::enqueue_peer_bot_message(
        app,
        mail.target_bot.as_deref(),
        &mail.target_chat,
        &mail.body,
        &mail.id,
    )
    .await
    {
        Ok(_) => defer_mail(store, mail, "queued", None, mail.attempts, 2)?,
        Err(error) if mail.attempts + 1 < MAX_DELIVERY_ATTEMPTS => {
            let delay = 2_i64.pow((mail.attempts + 1) as u32).min(60);
            defer_mail(
                store,
                mail,
                "pending",
                Some(&error),
                mail.attempts + 1,
                delay,
            )?;
        }
        Err(error) => fail_mail(store, mail, &error)?,
    }
    Ok(true)
}

pub fn spawn_delivery_worker(app: AppHandle) {
    super::remote::watch_replies(app.clone());
    crate::host::async_runtime::spawn(async move {
        let Some(bots) = super::try_service(&app) else {
            return;
        };
        let Some(queue) = app.try_state::<OrchestrationQueue>() else {
            return;
        };
        loop {
            match bots.store.direct_pending(32) {
                Ok(batch) => {
                    for row in batch {
                        if let Err(error) =
                            super::direct::advance(&app, &bots.store, &queue, row).await
                        {
                            eprintln!("[bots] direct delivery: {error}");
                        }
                    }
                }
                Err(error) => eprintln!("[bots] read direct outbox: {error}"),
            }
            match pending_mail(&bots.store) {
                Ok(batch) => {
                    for mail in batch {
                        match advance_mail(&app, &bots.store, &queue, &mail).await {
                            Ok(true) => {
                                let _ = app.emit(PEER_CHANGED_EVENT, &mail.request_id);
                            }
                            Ok(false) => {}
                            Err(error) => {
                                eprintln!("[bots] could not settle peer mail {}: {error}", mail.id);
                                let _ = defer_mail(
                                    &bots.store,
                                    &mail,
                                    &mail.state,
                                    Some(&error),
                                    mail.attempts,
                                    30,
                                );
                                let _ = app.emit(PEER_CHANGED_EVENT, &mail.request_id);
                            }
                        }
                    }
                }
                Err(error) => eprintln!("[bots] could not read peer mail: {error}"),
            }
            let has_pending = bots.store.with_conn(|conn| {
                conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM bot_peer_mail m JOIN bot_work_requests r ON r.message_id = m.request_id
                      WHERE m.delivery IN ('pending','queued','running'))",
                    [],
                    |row| row.get::<_, bool>(0),
                ).map_err(|error| error.to_string())
            });
            if has_pending == Ok(false) && bots.store.direct_has_pending() == Ok(false) {
                bots.wait_peer_mail_changed().await;
            } else {
                tokio::select! {
                    _ = tokio::time::sleep(std::time::Duration::from_secs(2)) => {}
                    _ = bots.wait_peer_mail_changed() => {}
                }
            }
        }
    });
}
