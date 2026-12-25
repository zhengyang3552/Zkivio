//! Bot-to-Bot requests over persistent links or a single authorized task. The destination owns
//! execution and reply text. After settlement the source keeps only receipt metadata.
pub(crate) mod paired;
pub(crate) mod workbench;

use super::{
    peer, routing,
    store::{now_secs, BotStore},
    tools::BotSendCallArgs,
};
use crate::{
    app_mcp::peers::{infer_caller_mode_limit, post_persistent_peer_action, Action},
    chat::{
        orchestration, orchestration_queue::OrchestrationQueue, storage::load_conversation,
        Conversation,
    },
    host::{AppHandle, Manager},
    peer_handoff::{
        self, ensure_service, AuthenticatedIncomingLink, LinkedSenderThread, PeerAccessLevel,
    },
};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use uuid::Uuid;

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Request {
    Directory,
    Send {
        operation: String,
        to: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expected_home: Option<String>,
        purpose: String,
        subject: String,
        body: String,
    },
    Status {
        operation: String,
    },
}

fn digest(parts: &[&str]) -> String {
    format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(parts).expect("strings serialize"))
    )
}

// Chat accepts host-issued msg_peer_<UUID> only. Local mail uses random v4
// IDs. Use custom v8 UUIDs for deterministic, loop-detectable remote mail.
fn message_id(parts: &[&str]) -> String {
    let digest = Sha256::digest(serde_json::to_vec(parts).expect("strings serialize"));
    let mut bytes = [0; 16];
    bytes.copy_from_slice(&digest[..16]);
    let uuid = uuid::Builder::from_bytes(bytes)
        .with_variant(uuid::Variant::RFC4122)
        .with_version(uuid::Version::Custom)
        .into_uuid();
    format!("msg_peer_{uuid}")
}

pub(crate) fn is_remote_message(id: &str) -> bool {
    id.strip_prefix("msg_peer_")
        .and_then(|value| Uuid::parse_str(value).ok())
        .is_some_and(|id| id.get_version_num() == 8)
}

pub(super) fn is_origin(id: &str) -> bool {
    id.strip_prefix("remote_bot:")
        .is_some_and(|key| key.len() == 64 && key.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn eligible(link: &peer_handoff::PeerLinkRecord) -> bool {
    link.access == PeerAccessLevel::FullAccess
        && link.repeatable_task.is_none()
        && peer_handoff::parse_rfc3339_ms(&link.expires_at)
            .is_some_and(|expiry| expiry > chrono::Utc::now().timestamp_millis())
}

fn authorize(app: &AppHandle, thread: &Conversation) -> Result<String, String> {
    let bot = thread.bot_id.as_deref().ok_or("跨设备发信需要 Bot 会话")?;
    if thread.archived
        || infer_caller_mode_limit(app, thread) != PeerAccessLevel::FullAccess
        || app
            .try_state::<OrchestrationQueue>()
            .is_none_or(|q| q.owner(&thread.id).is_some())
        || super::service(app).store.get_bot(bot)?.paused
    {
        return Err("当前会话没有跨设备发信权限".into());
    }
    peer_handoff::assert_not_fenced(
        peer_handoff::resolve_fencing_origin_in_app(app, &thread.id)?.as_ref(),
        "use linked Bots",
    )?;
    Ok(bot.to_owned())
}

pub(super) fn available(app: &AppHandle, thread: &Conversation) -> Vec<Value> {
    if thread.bot_id.is_none() || authorize(app, thread).is_err() {
        return vec![];
    }
    let Ok(svc) = ensure_service(app) else {
        return vec![];
    };
    svc.store()
        .outgoing_names()
        .into_iter()
        .filter_map(|(id, label)| {
            let link = svc.store().get_outgoing(id)?;
            eligible(&link).then(|| json!({"environment_id":id,"label":label}))
        })
        .collect()
}

async fn post(
    app: &AppHandle,
    thread: &Conversation,
    env: Uuid,
    req: Request,
) -> Result<Value, String> {
    let bot = authorize(app, thread)?;
    let service = ensure_service(app)?;
    let sender = LinkedSenderThread {
        environment_id: service.store().environment_id().to_string(),
        thread_id: thread.id.clone(),
        title: super::service(app).store.get_bot(&bot)?.name,
    };
    post_persistent_peer_action(
        service.store(),
        env,
        &Action::Bot { request: req },
        Some(infer_caller_mode_limit(app, thread)),
        Some(&sender),
    )
    .await
}

pub(super) async fn call(
    app: &AppHandle,
    thread: &Conversation,
    env: Uuid,
    args: &BotSendCallArgs,
) -> Result<Value, String> {
    let bot = authorize(app, thread)?;
    let svc = ensure_service(app)?;
    let link = svc
        .store()
        .get_outgoing(env)
        .filter(eligible)
        .ok_or("该设备没有可用的完整宿主连接")?;
    if args.action == "list" {
        return post(app, thread, env, Request::Directory).await;
    }
    if args.action != "send" || args.destination()? != routing::SendDestination::Home {
        return Err("跨设备仅支持 list 和向 Bot 主话题 send".into());
    }
    let last = thread.messages.iter().rev().find(|m| m.role == "user");
    if last.is_some_and(|m| is_remote_message(&m.id)) {
        return Err("请直接答复本次跨设备协作，避免循环转交".into());
    }
    let required = |v: &Option<String>| {
        v.clone()
            .filter(|s| !s.trim().is_empty())
            .ok_or("缺少目标 ID、用途、主题、正文或 operation_key")
    };
    let (to, purpose, subject, body, key) = (
        required(&args.to)?,
        required(&args.purpose)?,
        required(&args.subject)?,
        required(&args.body)?,
        required(&args.operation_key)?,
    );
    validate(&to, &purpose, &subject, &body)?;
    let operation = digest(&[&thread.id, &bot, &key]);
    let fingerprint = digest(&[
        &env.to_string(),
        &link.linked_at,
        &to,
        &purpose,
        &subject,
        &body,
    ]);
    let store = &super::service(app).store;
    let (fresh, mut phase) = store.with_conn(|conn| {
        reserve(
            conn,
            &operation,
            &fingerprint,
            env,
            &link.linked_at,
            &thread.id,
            &bot,
            "pending",
        )
    })?;
    if fresh {
        phase = dispatch_once(
            app,
            thread,
            env,
            &operation,
            Request::Send {
                operation: operation.clone(),
                to,
                expected_home: None,
                purpose,
                subject,
                body,
            },
        )
        .await?;
    }
    // A local reservation (including older pending rows) proves no admission.
    // Keep the public 'pending' status for acknowledged work awaiting a reply.
    let status = match phase.as_str() {
        "pending" => "unconfirmed",
        "accepted" => "pending",
        "failed_queued" => "queued",
        "queued" => {
            let reply = message_id(&["reply", &operation]);
            if thread.messages.iter().any(|m| m.id == reply) {
                "delivered"
            } else {
                "queued"
            }
        }
        other => other,
    };
    let note = match status {
        "pending" => "对端已受理，结果会自动返回本话题，请结束本轮等待。",
        "unconfirmed" => "未确认对端是否已受理，请勿重复发送或报告完成。",
        "queued" => "答复正在排队送回本话题，请等待回执。",
        "delivered" => "答复已进入本话题，请查看回执。",
        "failed" => "协作或答复投递失败，请查看本话题和目标设备。",
        _ => "协作已停止，连接或发起话题已变更。",
    };
    Ok(json!({"operation":operation,"status":status,"environment_id":env,"note":note}))
}

// Only a positive receipt proves admission. After a transport failure the
// watcher asks for status by the same operation ID and never resubmits.
async fn dispatch_once(
    app: &AppHandle,
    thread: &Conversation,
    env: Uuid,
    operation: &str,
    request: Request,
) -> Result<String, String> {
    let response = post(app, thread, env, request).await;
    let next = match response.as_ref().ok().and_then(|r| r["phase"].as_str()) {
        Some("queued") => "accepted",
        Some("detached") => "detached",
        Some("failed") => "failed",
        _ => "pending",
    };
    super::service(app).store.with_conn(|conn| {
        conn.query_row(
            "UPDATE bot_remote_receipts SET phase = CASE WHEN phase = 'pending'
               THEN ?2 ELSE phase END WHERE operation=?1 RETURNING phase",
            params![operation, next],
            |row| row.get(0),
        )
        .map_err(|e| e.to_string())
    })
}

fn validate(to: &str, purpose: &str, subject: &str, body: &str) -> Result<(), String> {
    if !matches!(purpose, "question" | "handoff")
        || to.trim().is_empty()
        || to.len() > 256
        || subject.trim().is_empty()
        || subject.chars().count() > 200
        || body.trim().is_empty()
        || body.len() > 32 * 1024
    {
        return Err("无效的跨设备请求".into());
    }
    Ok(())
}

pub(crate) async fn receive(
    app: &AppHandle,
    link: &AuthenticatedIncomingLink,
    request: Request,
) -> Result<Value, String> {
    let sender = link.sender_thread.as_ref().ok_or("Missing sender")?;
    if link.effective_access != PeerAccessLevel::FullAccess
        || link.link_access != PeerAccessLevel::FullAccess
        || link.repeatable_task.is_some()
        || link.anchor_thread_id.is_some()
        || sender.thread_id.is_empty()
        || link.peer_environment_id.is_none()
        || sender.environment_id.parse::<Uuid>().ok() != link.peer_environment_id
    {
        return Err("Bot messaging requires an unrestricted host link".into());
    }
    let bots = super::try_service(app).ok_or("Bots unavailable")?;
    let svc = ensure_service(app)?;
    let active = || {
        if svc.store().is_incoming_active(link.link_id) {
            Ok(())
        } else {
            Err("Link revoked")
        }
    };
    active()?;
    let store = &bots.store;
    let operation = match &request {
        Request::Directory => {
            let entries: Vec<_> = store
                .list_bots()
                .into_iter()
                .filter(|bot| bot.home_conversation_id.is_some())
                .map(|bot| json!({"id":bot.id, "name":bot.name, "paused":bot.paused}))
                .collect();
            return Ok(json!({"bots":entries}));
        }
        Request::Send { operation, .. } | Request::Status { operation } => operation,
    };
    if operation.len() != 64 || !operation.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err("Invalid operation".into());
    }
    let origin = format!(
        "remote_bot:{}",
        digest(&[&link.link_id.to_string(), &sender.thread_id])
    );
    receive_request(
        app,
        origin,
        &format!("{} · {}", link.peer_label, sender.title),
        operation.clone(),
        request,
        active,
    )
    .await
}

async fn receive_request(
    app: &AppHandle,
    origin: String,
    label: &str,
    operation: String,
    request: Request,
    active: impl Fn() -> Result<(), &'static str>,
) -> Result<Value, String> {
    let bots = super::try_service(app).ok_or("Bots unavailable")?;
    let store = &bots.store;
    let id = message_id(&["request", &origin, &operation]);
    let Request::Send {
        to,
        expected_home,
        purpose,
        subject,
        body,
        ..
    } = request
    else {
        let status = peer::request_status(store, &id, Some(&origin))?;
        return Ok(match status {
            Some(s) => json!({"phase":s.phase,"detail":s.detail}),
            None => json!({"phase":"unconfirmed"}),
        });
    };
    validate(&to, &purpose, &subject, &body)?;
    let _lock = bots.peer_send_lock.lock().await;
    active()?;
    // The operation key belongs to this authenticated source and request.
    // An acknowledgement lost after commit cannot cause a second queue entry.
    if peer::request_status(store, &id, Some(&origin))?.is_some() {
        return Ok(json!({"phase":"queued"}));
    }
    let target = match store.get_bot(&to) {
        Ok(bot) if bot.id == to => bot,
        _ if expected_home.is_some() => return Ok(json!({"phase":"detached"})),
        _ => return Err("Bot unavailable".into()),
    };
    if expected_home.is_some() && target.home_conversation_id != expected_home {
        return Ok(json!({"phase":"detached"}));
    }
    let home = target
        .home_conversation_id
        .as_deref()
        .ok_or("No home topic")?;
    bots.ensure_available(&target.id)?;
    routing::validate_receiving_topic(app, &load_conversation(app, home)?, &target.id)?;
    let label = label
        .chars()
        .filter(|c| !c.is_control() && !matches!(c, '<' | '>' | '"'))
        .take(120)
        .collect();
    let args = peer::PeerSendArgs {
        from_bot_id: None,
        from_label: Some(label),
        from_conversation_id: origin.clone(),
        triggering_message_id: None,
        to_target: target.id.clone(),
        purpose,
        subject,
        body,
        destination: routing::SendDestination::Home,
    };
    let admitted = peer::admit_peer_send(store, &args)?.map_err(|_| "Unexpected duplicate")?;
    if admitted.to_bot_id != target.id {
        return Err("Bot changed".into());
    }
    active()?;
    peer::record_peer_request(store, &id, &origin, home, &admitted)?;
    bots.peer_mail_changed.notify_one();
    Ok(json!({"phase":"queued"}))
}

fn reserve(
    conn: &rusqlite::Connection,
    operation: &str,
    fingerprint: &str,
    env: Uuid,
    linked_at: &str,
    thread: &str,
    bot: &str,
    phase: &str,
) -> Result<(bool, String), String> {
    let now = now_secs();
    let fresh = conn.execute("INSERT OR IGNORE INTO bot_remote_receipts
            (operation,fingerprint,environment,linked_at,conversation,bot,phase,next_check,created_at)
            VALUES (?1,?2,?3,?4,?5,?6,?9,?7,?8)",
            params![operation, fingerprint, env.to_string(), linked_at, thread, bot, now+2, now,phase],
        ).map_err(|e| e.to_string())? > 0;
    let phase = conn
        .query_row(
            "SELECT phase FROM bot_remote_receipts WHERE operation=?1 AND fingerprint=?2",
            params![operation, fingerprint],
            |r| r.get::<_, String>(0),
        )
        .optional()
        .map_err(|e| e.to_string())?
        .ok_or("operation_key 已用于不同的协作请求")?;
    Ok((fresh, phase))
}

struct Pending {
    operation: String,
    environment: String,
    linked_at: String,
    thread: String,
    bot: String,
    created: i64,
    phase: String,
    workbench: bool,
}
fn pending(store: &BotStore) -> Result<Vec<Pending>, String> {
    store.with_conn(|conn| {
        let mut stmt = conn
            .prepare(
                "SELECT operation,environment,linked_at,conversation,bot,created_at,phase,
                    EXISTS(SELECT 1 FROM bot_workbench_transfers w WHERE w.operation = r.operation)
             FROM bot_remote_receipts r WHERE phase IN ('ready','pending','accepted','queued','failed_queued') AND next_check<=?1
             ORDER BY next_check LIMIT 8",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([now_secs()], |r| {
                Ok(Pending {
                    operation: r.get(0)?,
                    environment: r.get(1)?,
                    linked_at: r.get(2)?,
                    thread: r.get(3)?,
                    bot: r.get(4)?,
                    created: r.get(5)?,
                    phase: r.get(6)?,
                    workbench: r.get(7)?,
                })
            })
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())
    })
}

async fn settle(app: &AppHandle, item: &Pending) -> Result<&'static str, String> {
    // The local queue owns delivery after admission. A disconnected or
    // revoked link can no longer alter whether that delivery was committed.
    if item.workbench && !workbench::same_home(&super::service(app).store, &item.bot, &item.thread)
    {
        return Ok("detached");
    }
    let thread = load_conversation(app, &item.thread)?;
    if thread.archived || thread.bot_id.as_deref() != Some(&item.bot) {
        return Ok("detached");
    }
    let id = message_id(&["reply", &item.operation]);
    if let Some(reply) = thread.messages.iter().find(|m| m.id == id) {
        // May have crashed between enqueue and updating the receipt.
        return Ok(
            if item.phase == "failed_queued"
                || reply.content.starts_with("[跨设备 Bot 协作回执 · failed ·")
            {
                "failed"
            } else {
                "delivered"
            },
        );
    }
    if matches!(item.phase.as_str(), "queued" | "failed_queued") {
        let queue = app
            .try_state::<OrchestrationQueue>()
            .ok_or("Queue unavailable")?;
        let job = queue.get(orchestration::BOT_EVENT_OWNER, &id)?;
        if job.thread_id != item.thread {
            return Ok("detached");
        }
        if job.status.is_pending()
            || job.status == crate::chat::orchestration_queue::QueueStatus::Completed
        {
            // The job may have finished just after we read the transcript.
            return Err("Awaiting persisted reply".into());
        }
        return Ok("failed");
    }
    let env = item
        .environment
        .parse::<Uuid>()
        .map_err(|e| e.to_string())?;
    let svc = ensure_service(app)?;
    let route = paired::outgoing(&super::service(app).store, &item.operation)?;
    let still_linked = || {
        if let Some(route) = &route {
            return route.binding == item.linked_at && route.active(app);
        }
        svc.store()
            .get_outgoing(env)
            .is_some_and(|l| l.linked_at == item.linked_at && eligible(&l))
    };
    if !still_linked() {
        return Ok("revoked");
    }
    if item.phase == "ready" {
        workbench::dispatch(app, &thread, env, &item.operation).await?;
        // dispatch owns the ready -> pending -> accepted transitions.
        return Ok("ready");
    }
    let result = if let Some(route) = route.as_ref() {
        if authorize(app, &thread)? != item.bot {
            return Ok("detached");
        }
        route.poll(app, env, &item.operation).await?
    } else {
        post(
            app,
            &thread,
            env,
            Request::Status {
                operation: item.operation.clone(),
            },
        )
        .await?
    };
    let phase = result["phase"].as_str().unwrap_or_default();
    match phase {
        "revoked" => return Ok("revoked"),
        "detached" => return Ok("detached"),
        "completed" | "failed" | "needs_input" => {}
        "queued" | "working" | "waiting" | "reply_pending" => return Ok("accepted"),
        // Missing history is not proof that an accepted request failed.
        "unconfirmed" if item.phase == "pending" && now_secs() - item.created >= 90 => {
            return Ok("unconfirmed");
        }
        "unconfirmed" => return Err("Remote receipt not yet available".into()),
        _ => return Err("Unexpected remote Bot receipt".into()),
    }
    if !still_linked() {
        return Ok("revoked");
    }
    let source = load_conversation(app, &item.thread)?;
    if authorize(app, &source)? != item.bot
        || (item.workbench
            && !workbench::same_home(&super::service(app).store, &item.bot, &item.thread))
    {
        return Ok("detached");
    }
    let text = result["detail"]
        .as_str()
        .unwrap_or("目标未能完成请求")
        .replace("</peer_bot_reply", "</peer_bot\u{2060}_reply");
    let asking = phase == "needs_input";
    let id = if asking {
        let question_id = message_id(&["question", &item.operation, &text]);
        if source.messages.iter().any(|m| m.id == question_id) {
            return Ok("accepted");
        }
        question_id
    } else {
        id
    };
    let context = if item.workbench {
        workbench::original_context(&super::service(app).store, &item.operation)?
    } else {
        String::new()
    };
    let message = format!("[跨设备 Bot 协作回执 · {phase} · {} · {}]\n{context}以下是对方的回复，请结合原任务继续处理。\n\n<peer_bot_reply>\n{text}\n</peer_bot_reply>",
        item.environment, item.operation,
    );
    orchestration::enqueue_peer_bot_message(app, Some(&item.bot), &item.thread, &message, &id)
        .await?;
    Ok(match phase {
        "needs_input" => "accepted",
        "failed" => "failed_queued",
        _ => "queued",
    })
}

fn update_receipt(store: &BotStore, item: &Pending, outcome: Option<&str>) -> Result<(), String> {
    let now = now_secs();
    let delay = if matches!(outcome.unwrap_or(&item.phase), "queued" | "failed_queued") {
        2
    } else if outcome.is_none() || now - item.created > 120 {
        15
    } else {
        3
    };
    store.with_conn(|c| {
        c.execute(
            "UPDATE bot_remote_receipts SET phase=COALESCE(?1,phase),next_check=?2
             WHERE operation=?3 AND phase=?4",
            params![outcome, now + delay, item.operation, item.phase],
        )
        .map(|_| ())
        .map_err(|e| e.to_string())
    })
}

pub(super) fn watch_replies(app: AppHandle) {
    crate::host::async_runtime::spawn(async move {
        let Some(bots) = super::try_service(&app) else {
            return;
        };
        let mut next_cleanup = 0;
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
            if now_secs() >= next_cleanup {
                paired::expire(&bots.store);
                next_cleanup = now_secs() + 300;
            }
            let Ok(batch) = pending(&bots.store) else {
                continue;
            };
            use futures::{stream, StreamExt};
            let mut receipts = stream::FuturesUnordered::new();
            for item in &batch {
                let host = &app;
                receipts.push(async move { (item, settle(host, item).await) });
            }
            while let Some((item, outcome)) = receipts.next().await {
                let _ = update_receipt(&bots.store, item, outcome.ok());
            }
        }
    });
}
