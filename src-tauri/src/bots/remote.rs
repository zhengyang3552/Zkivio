//! Thin `src-tauri` host bridge for `kivio_work::bots::remote`.

use super::{peer, routing, store::now_secs, tools::BotSendCallArgs};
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
use rusqlite::params;
use serde_json::{json, Value};
use uuid::Uuid;

pub use kivio_work::bots::remote::{
    build_remote_send_receipt, digest, eligible, has_pending, is_remote_message, load_receipt_meta,
    message_id, pending, portable_avatar, portable_avatar_from_value, public_status_and_note,
    reserve, save_outbound_metadata, save_reply_metadata, update_receipt,
    update_target_bot_metadata, validate, Pending, Request, REMOTE_IN_MESSAGE_PREFIX,
    REMOTE_OUT_MESSAGE_PREFIX,
};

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

fn missing_full_link_error(
    app: &AppHandle,
    thread: &Conversation,
    svc: &peer_handoff::PeerHandoffService,
    env: Uuid,
    args: &BotSendCallArgs,
) -> String {
    if let Some(link) = svc.store().get_outgoing(env) {
        let now_ms = chrono::Utc::now().timestamp_millis();
        if peer_handoff::parse_rfc3339_ms(&link.expires_at).is_none_or(|exp| exp <= now_ms) {
            return format!(
                "该设备没有可用的完整宿主连接：与「{}」的持久连接已过期，请在设置中重新配对（请勿继续重试）。",
                link.label
            );
        }
        if link.access != PeerAccessLevel::FullAccess {
            return format!(
                "该设备没有可用的完整宿主连接：与「{}」的连接权限为 {}，跨设备 Bot 协作需要完全访问（Full Access）持久连接（请勿继续重试）。",
                link.label, link.access
            );
        }
        if link.repeatable_task.is_some() {
            return format!(
                "该设备没有可用的完整宿主连接：与「{}」的连接仅限预先授权任务，不能用于 Bot 跨设备协作（请勿继续重试）。",
                link.label
            );
        }
    }
    if let Some(local_bot) = args
        .to
        .as_deref()
        .and_then(|to| super::service(app).store.find_bot_by_name_or_id(to))
    {
        return format!(
            "该设备没有可用的完整宿主连接。「{}」是本机数字员工，给本机 Bot 发信请省略 environment_id 参数直接调用 bot_send（请勿继续带此 environment_id 重试）。",
            local_bot.name
        );
    }
    if available(app, thread).is_empty() {
        return "该设备没有可用的完整宿主连接：当前主机没有已建立的完全访问持久宿主连接，请勿重复重试。如需联系本机 Bot 请省略 environment_id；如需跨设备协作请先在「设置 → 远程访问」建立完全访问持久连接。".into();
    }
    format!(
        "该设备没有可用的完整宿主连接：environment_id「{env}」不在当前已授权的 linkedEnvironments 中，请先调用不带 environment_id 的 bot_send(action=\"list\") 确认本机 Bot 或有效远端设备（请勿继续带此 environment_id 重试）。"
    )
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
        .ok_or_else(|| missing_full_link_error(app, thread, &svc, env, args))?;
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
    let caller = store.get_bot(&bot)?;
    let (fresh, mut phase) = store.with_conn(|conn| {
        let (fresh, phase) = reserve(
            conn,
            &operation,
            &fingerprint,
            env,
            &link.linked_at,
            &thread.id,
            &bot,
            "pending",
        )?;
        save_outbound_metadata(
            conn,
            &operation,
            &to,
            Some(&link.label),
            &purpose,
            &subject,
            &body,
        )?;
        Ok((fresh, phase))
    })?;
    if fresh {
        super::service(app).notify_remote_receipts_changed();
        phase = dispatch_once(
            app,
            thread,
            env,
            &operation,
            Request::Send {
                operation: operation.clone(),
                to: to.clone(),
                expected_home: None,
                purpose: purpose.clone(),
                subject: subject.clone(),
                body: body.clone(),
                from_bot_id: Some(caller.id.clone()),
                from_bot_name: Some(caller.name.clone()),
                from_bot_avatar: portable_avatar(&caller.avatar),
                from_bot_color: (!caller.color.trim().is_empty()).then(|| caller.color.clone()),
            },
        )
        .await?;
    }
    let meta = store
        .with_conn(|conn| load_receipt_meta(conn, &operation))
        .ok()
        .flatten();
    let reply_id = message_id(&["reply", &operation]);
    let reply_delivered = thread.messages.iter().any(|m| m.id == reply_id);
    // A local reservation (including older pending rows) proves no admission.
    // Keep the public 'pending' status for acknowledged work awaiting a reply.
    let (status, note) = public_status_and_note(&phase, reply_delivered);
    super::direct::changed(app, &format!("{REMOTE_OUT_MESSAGE_PREFIX}{operation}"));
    Ok(build_remote_send_receipt(
        &operation,
        status,
        note,
        &env.to_string(),
        Some(&link.label),
        &to,
        &purpose,
        &subject,
        meta.as_ref(),
    ))
}

/// Restore a rich `remote_bot_send` receipt for an ACP tool call whose output was omitted.
pub(crate) fn restore_remote_send_receipt(
    app: &AppHandle,
    store: &super::store::BotStore,
    conversation_id: &str,
    bot_id: &str,
    operation: &str,
    fallback_to: &str,
    fallback_purpose: &str,
    fallback_subject: &str,
) -> Option<Value> {
    let meta = store
        .with_conn(|conn| load_receipt_meta(conn, operation))
        .ok()
        .flatten()?;
    if meta.conversation != conversation_id || meta.bot != bot_id {
        return None;
    }
    let reply_id = message_id(&["reply", operation]);
    let reply_delivered = load_conversation(app, conversation_id)
        .ok()
        .is_some_and(|thread| thread.messages.iter().any(|m| m.id == reply_id));
    let (status, note) = public_status_and_note(&meta.phase, reply_delivered);
    let fallback_env_label = ensure_service(app)
        .ok()
        .and_then(|svc| {
            meta.environment
                .parse::<Uuid>()
                .ok()
                .and_then(|env| svc.store().get_outgoing(env))
        })
        .map(|link| link.label);
    Some(build_remote_send_receipt(
        operation,
        status,
        note,
        &meta.environment,
        fallback_env_label.as_deref(),
        fallback_to,
        fallback_purpose,
        fallback_subject,
        Some(&meta),
    ))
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
    let resp_ok = response.as_ref().ok();
    let next = match resp_ok.and_then(|r| r["phase"].as_str()) {
        Some("queued") => "accepted",
        Some("detached") => "detached",
        Some("failed") => "failed",
        _ => "pending",
    };
    let resp_bot_id = resp_ok.and_then(|r| r["botId"].as_str());
    let resp_bot_name = resp_ok.and_then(|r| r["botName"].as_str());
    let resp_bot_avatar = resp_ok
        .and_then(|r| r.get("botAvatar"))
        .and_then(portable_avatar_from_value);
    let resp_bot_color = resp_ok.and_then(|r| r["botColor"].as_str());
    super::service(app).store.with_conn(|conn| {
        let _ = update_target_bot_metadata(
            conn,
            operation,
            resp_bot_id,
            resp_bot_name,
            resp_bot_avatar.as_ref(),
            resp_bot_color,
        );
        conn.query_row(
            "UPDATE bot_remote_receipts SET phase = CASE WHEN phase = 'pending'
               THEN ?2 ELSE phase END WHERE operation=?1 RETURNING phase",
            params![operation, next],
            |row| row.get(0),
        )
        .map_err(|e| e.to_string())
    })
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
        link.peer_environment_id.map(|id| id.to_string()),
        Some(link.peer_label.clone()),
        operation.clone(),
        request,
        active,
    )
    .await
}

fn attach_target_bot_fields(payload: &mut Value, bot: Option<&super::types::Bot>) {
    let Some(bot) = bot else {
        return;
    };
    payload["botId"] = json!(bot.id);
    payload["botName"] = json!(bot.name);
    if let Some(avatar) = portable_avatar(&bot.avatar) {
        payload["botAvatar"] = json!(avatar);
    }
    if !bot.color.trim().is_empty() {
        payload["botColor"] = json!(bot.color);
    }
}

async fn receive_request(
    app: &AppHandle,
    origin: String,
    label: &str,
    sender_env_id: Option<String>,
    sender_env_label: Option<String>,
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
        from_bot_id,
        from_bot_name,
        from_bot_avatar,
        from_bot_color,
        ..
    } = request
    else {
        let status = peer::request_status(store, &id, Some(&origin))?;
        return Ok(match status {
            Some(s) => {
                let mut payload = json!({"phase":s.phase,"detail":s.detail});
                let bot = peer_request_target_bot(store, &id);
                attach_target_bot_fields(&mut payload, bot.as_ref());
                payload
            }
            None => json!({"phase":"unconfirmed"}),
        });
    };
    validate(&to, &purpose, &subject, &body)?;
    let _lock = bots.lock_peer_send().await;
    active()?;
    // The operation key belongs to this authenticated source and request.
    // An acknowledgement lost after commit cannot cause a second queue entry.
    if peer::request_status(store, &id, Some(&origin))?.is_some() {
        let mut payload = json!({"phase":"queued"});
        let bot = peer_request_target_bot(store, &id).or_else(|| store.find_bot_by_name_or_id(&to));
        attach_target_bot_fields(&mut payload, bot.as_ref());
        return Ok(payload);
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
    let clean_label: String = label
        .chars()
        .filter(|c| !c.is_control() && !matches!(c, '<' | '>' | '"'))
        .take(120)
        .collect();
    let args = peer::PeerSendArgs {
        from_bot_id: None,
        from_label: Some(clean_label),
        from_conversation_id: origin.clone(),
        triggering_message_id: None,
        to_target: target.id.clone(),
        purpose,
        subject: subject.clone(),
        body,
        destination: routing::SendDestination::Home,
    };
    let admitted = peer::admit_peer_send(store, &args)?.map_err(|_| "Unexpected duplicate")?;
    if admitted.to_bot_id != target.id {
        return Err("Bot changed".into());
    }
    active()?;
    peer::record_peer_request(store, &id, &origin, home, &admitted)?;
    let _ = peer::save_remote_sender_metadata(
        store,
        &id,
        &peer::RemoteSenderMetadata {
            sender_bot_id: from_bot_id.as_deref(),
            sender_bot_name: from_bot_name.as_deref(),
            sender_bot_avatar: from_bot_avatar.as_ref(),
            sender_bot_color: from_bot_color.as_deref(),
            sender_env_id: sender_env_id.as_deref(),
            sender_env_label: sender_env_label.as_deref(),
            subject: Some(&subject),
        },
    );
    super::direct::changed(app, &id);
    bots.notify_peer_mail_changed();
    let mut payload = json!({"phase":"queued"});
    attach_target_bot_fields(&mut payload, Some(&target));
    Ok(payload)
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
            return route.binding == item.linked_at && paired::outgoing_active(route, app);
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
        paired::poll(route, app, env, &item.operation).await?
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
    let raw_detail = result["detail"].as_str().unwrap_or("目标未能完成请求");
    let text = raw_detail.replace("</peer_bot_reply", "</peer_bot\u{2060}_reply");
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
    let resp_avatar = result.get("botAvatar").and_then(portable_avatar_from_value);
    let _ = save_reply_metadata(
        &super::service(app).store,
        &item.operation,
        raw_detail,
        phase,
        now_secs(),
        result["botId"].as_str(),
        result["botName"].as_str(),
        resp_avatar.as_ref(),
        result["botColor"].as_str(),
    );
    super::direct::changed(
        app,
        &format!("{REMOTE_IN_MESSAGE_PREFIX}{}", item.operation),
    );
    let context = if item.workbench {
        workbench::original_context(&super::service(app).store, &item.operation)?
    } else {
        String::new()
    };
    let message = format_remote_reply_message(
        phase,
        &item.environment,
        &item.operation,
        result["botName"].as_str(),
        result["botId"].as_str(),
        &context,
        &text,
    );
    orchestration::enqueue_peer_bot_message(app, Some(&item.bot), &item.thread, &message, &id)
        .await?;
    Ok(match phase {
        "needs_input" => "accepted",
        "failed" => "failed_queued",
        _ => "queued",
    })
}

fn peer_request_target_bot(
    store: &super::store::BotStore,
    request_id: &str,
) -> Option<super::types::Bot> {
    let bot_id: String = store
        .with_conn(|conn| {
            conn.query_row(
                "SELECT to_bot_id FROM bot_work_requests WHERE message_id = ?1",
                [request_id],
                |row| row.get(0),
            )
            .map_err(|e| e.to_string())
        })
        .ok()?;
    store.get_bot(&bot_id).ok()
}

fn sanitize_peer_label(raw: &str) -> String {
    raw.chars()
        .filter(|c| !c.is_control() && !matches!(c, '<' | '>' | '"' | '「' | '」' | '[' | ']'))
        .take(120)
        .collect::<String>()
        .trim()
        .to_string()
}

fn sanitize_peer_id(raw: &str) -> String {
    raw.chars()
        .filter(|c| !c.is_control() && !matches!(c, '`' | '<' | '>' | '"' | '[' | ']'))
        .take(120)
        .collect::<String>()
        .trim()
        .to_string()
}

fn format_remote_reply_message(
    phase: &str,
    environment: &str,
    operation: &str,
    peer_name: Option<&str>,
    peer_bot_id: Option<&str>,
    context: &str,
    text: &str,
) -> String {
    let peer_name = peer_name.map(sanitize_peer_label).filter(|s| !s.is_empty());
    let peer_bot_id = peer_bot_id.map(sanitize_peer_id).filter(|s| !s.is_empty());
    let header_peer = match (peer_name.as_deref(), peer_bot_id.as_deref()) {
        (Some(name), Some(id)) => format!(" · 来自「{name}」(id: `{id}`)"),
        (Some(name), None) => format!(" · 来自「{name}」"),
        (None, Some(id)) => format!(" · (id: `{id}`)"),
        (None, None) => String::new(),
    };
    let instruction = if phase == "needs_input" {
        "以下是对方的协作回执（需要补充信息，如需继续请通过跨设备 send 回复），请结合原任务继续处理。"
    } else {
        "以下是对方的协作回执（已自动结项，无需再发确认消息），请结合原任务继续处理。"
    };
    let open_tag = match peer_name.as_deref() {
        Some(name) => format!("<peer_bot_reply from=\"{name}\">"),
        None => "<peer_bot_reply>".to_string(),
    };
    format!(
        "[跨设备 Bot 协作回执 · {phase}{header_peer} · {environment} · {operation}]\n{context}{instruction}\n\n{open_tag}\n{text}\n</peer_bot_reply>"
    )
}

pub(super) fn watch_replies(app: AppHandle) {
    crate::host::async_runtime::spawn(async move {
        let Some(bots) = super::try_service(&app) else {
            return;
        };
        let mut next_cleanup = 0;
        loop {
            if now_secs() >= next_cleanup {
                paired::expire(&bots.store);
                next_cleanup = now_secs() + 300;
            }
            if let Ok(batch) = pending(&bots.store) {
                if !batch.is_empty() {
                    use futures::{stream, StreamExt};
                    let mut receipts = stream::FuturesUnordered::new();
                    for item in &batch {
                        let host = &app;
                        receipts.push(async move { (item, settle(host, item).await) });
                    }
                    while let Some((item, outcome)) = receipts.next().await {
                        if matches!(update_receipt(&bots.store, item, outcome.ok()), Ok(true)) {
                            super::direct::changed(
                                &app,
                                &format!("{REMOTE_OUT_MESSAGE_PREFIX}{}", item.operation),
                            );
                        }
                    }
                }
            }
            if has_pending(&bots.store) == Ok(false) {
                bots.wait_remote_receipts_changed().await;
            } else {
                tokio::select! {
                    _ = tokio::time::sleep(std::time::Duration::from_secs(2)) => {}
                    _ = bots.wait_remote_receipts_changed() => {}
                }
            }
        }
    });
}

pub(crate) mod paired {
    use super::{
        digest,
        workbench::{self, Route},
        Request,
    };
    use crate::{
        bots::{service, store::now_secs},
        host::{AppHandle, Manager},
        kivio_link::crypto::{decode_pem_or_b64_ed25519_public_key, EnvironmentSigningKey},
        peer_handoff::ensure_service,
        remote_web::{full_session_active, RemoteWebGateway},
    };
    use rusqlite::params;
    use serde_json::{json, Value};
    use std::{sync::Arc, time::Duration};
    use uuid::Uuid;

    pub use kivio_work::bots::remote::paired::*;

    fn identity(app: &AppHandle) -> Result<(Uuid, EnvironmentSigningKey), String> {
        let gateway = app.try_state::<Arc<RemoteWebGateway>>().ok_or(DENIED)?;
        Ok((
            ensure_service(app)?.store().environment_id(),
            gateway.kivio_link().connector().signing_key().clone(),
        ))
    }

    pub(super) fn identify(app: &AppHandle) -> Result<Value, String> {
        let (env, key) = identity(app)?;
        Ok(json!({"status":"paired","sourceEnvironmentId":env,"sourceKey":key.public_key_pem()}))
    }

    fn valid(app: &AppHandle, session: Option<Uuid>, expires: i64) -> bool {
        now_secs() < expires && session.is_none_or(|id| full_session_active(app, id))
    }

    pub(super) fn prepare(
        app: &AppHandle,
        route: &Route,
        session: Option<Uuid>,
        source: Uuid,
        source_key: &str,
        url: &str,
        body: &str,
    ) -> Result<Value, String> {
        let (env, key) = identity(app)?;
        let base = origin(url)?;
        let store = &service(app).store;
        if env != route.environment_id
            || source == env
            || !workbench::same_home(store, &route.to_bot_id, &route.to_home_conversation_id)
            || source_key.len() > 512
            || decode_pem_or_b64_ed25519_public_key(source_key).is_err()
        {
            return Err(DENIED.into());
        }
        let target_key = key.public_key_pem();
        let hash = binding(route, source, source_key, target_key, &base, body);
        let operation = route.operation();
        let expiry = now_secs() + TTL;
        let expires=store.with_conn(|db|{
        db.execute("INSERT INTO bot_transfer_grants(operation,binding,source_environment,source_key_hash,target_bot,target_home,purpose,session_id,expires_at,original_body)
            VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10) ON CONFLICT(operation) DO NOTHING",
            params![operation,hash,source.to_string(),digest(&[source_key]),route.to_bot_id,route.to_home_conversation_id,route.purpose,session.map(|s|s.to_string()),expiry,body])
            .map_err(|e|e.to_string())?;
        db.query_row("SELECT expires_at FROM bot_transfer_grants WHERE operation=?1 AND binding=?2 AND session_id IS ?3",
            params![operation,hash,session.map(|s|s.to_string())], |r|r.get(0)).map_err(|_|DENIED.into())
    })?;
        if !valid(app, session, expires) {
            return Err(DENIED.into());
        }
        let proof = signed(
            &key,
            INTRO,
            env,
            source,
            &operation,
            json!({"binding":hash,"expires":expires}),
        )?;
        Ok(json!({"targetKey":target_key,"proof":proof}))
    }

    pub(super) fn authorize_route(
        app: &AppHandle,
        route: &Route,
        session: Option<Uuid>,
        body: &str,
        proof: Proof,
    ) -> Result<Outgoing, String> {
        let (source, key) = identity(app)?;
        let base = origin(&proof.base_url)?;
        let hash = binding(
            route,
            source,
            key.public_key_pem(),
            &proof.target_key,
            &base,
            body,
        );
        let (signed, id) = verify(
            &proof.proof,
            &proof.target_key,
            INTRO,
            route.environment_id,
            source,
        )?;
        let expires = signed["expires"].as_i64().ok_or(DENIED)?;
        if id != route.operation()
            || signed["binding"] != hash
            || expires > now_secs() + TTL + 30
            || !valid(app, session, expires)
        {
            return Err(DENIED.into());
        }
        Ok(Outgoing {
            origin: base,
            key_hash: digest(&[&proof.target_key]),
            binding: hash,
            session,
            expires,
        })
    }

    pub(super) fn outgoing_active(out: &Outgoing, app: &AppHandle) -> bool {
        valid(app, out.session, out.expires)
    }

    pub(super) async fn poll(
        out: &Outgoing,
        app: &AppHandle,
        target: Uuid,
        operation: &str,
    ) -> Result<Value, String> {
        let (source, key) = identity(app)?;
        let base = origin(&out.origin)?;
        let (private, public) = ephemeral()?;
        let nonce = Uuid::new_v4().to_string();
        let proof = signed(
            &key,
            POLL,
            source,
            target,
            &nonce,
            json!({"binding":out.binding,"ephemeral":public}),
        )?;
        let mut response = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(10))
            .build()
            .map_err(|_| DENIED)?
            .post(format!("{base}/api/v1/bots/transfer"))
            .header("x-remote-client", "1")
            .header("Origin", &base)
            .json(&json!({"operation":operation,"proof":proof,"sourceKey":key.public_key_pem()}))
            .send()
            .await
            .map_err(|_| "Task destination offline")?;
        if !response.status().is_success() {
            return Err(DENIED.into());
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| DENIED)? {
            if bytes.len() + chunk.len() > 512 * 1024 {
                return Err(DENIED.into());
            }
            bytes.extend_from_slice(&chunk);
        }
        let reply: Value = serde_json::from_slice(&bytes).map_err(|_| DENIED)?;
        let target_key = reply["targetKey"].as_str().ok_or(DENIED)?;
        if digest(&[target_key]) != out.key_hash {
            return Err(DENIED.into());
        }
        let (payload, id) = verify(
            reply["proof"].as_str().ok_or(DENIED)?,
            target_key,
            RESULT,
            target,
            source,
        )?;
        if id != nonce {
            return Err(DENIED.into());
        }
        open(private, &payload, &nonce)
    }

    pub(crate) async fn exchange(app: &AppHandle, payload: Value) -> Result<Value, String> {
        let op = payload["operation"]
            .as_str()
            .filter(|s| s.len() == 64)
            .ok_or(DENIED)?;
        let key = payload["sourceKey"].as_str().ok_or(DENIED)?;
        let bots = service(app);
        let grant=bots.store.with_conn(|db|{
        db.query_row("SELECT binding,source_environment,source_key_hash,target_bot,target_home,purpose,session_id,expires_at,original_body,closed_reason
            FROM bot_transfer_grants WHERE operation=?1",[op],|r|Ok(Grant{
                binding:r.get(0)?,source:r.get(1)?,key_hash:r.get(2)?,bot:r.get(3)?,home:r.get(4)?,
                purpose:r.get(5)?,session_id:r.get(6)?,expires:r.get(7)?,body:r.get(8)?,closed_reason:r.get(9)?,
            })).map_err(|_|DENIED.to_owned())
    })?;
        if grant.key_hash != digest(&[key]) {
            return Err(DENIED.into());
        }
        let (target, signer) = identity(app)?;
        let source = grant.source.parse().map_err(|_| DENIED)?;
        let (request, nonce) = verify(
            payload["proof"].as_str().ok_or(DENIED)?,
            key,
            POLL,
            source,
            target,
        )?;
        if request["binding"] != grant.binding {
            return Err(DENIED.into());
        }
        let other = request["ephemeral"].as_str().ok_or(DENIED)?;
        let session = session(grant.session_id)?;
        let active = || {
            valid(app, session, grant.expires)
                .then_some(())
                .ok_or(DENIED)
        };
        let result = if active().is_err() {
            json!({"phase":"revoked"})
        } else if let Some(reason) = grant.closed_reason {
            json!({"phase":reason})
        } else {
            let origin = format!("remote_bot:{}", grant.binding);
            let intent = match grant.body {
                Some(body) => Request::Send {
                    operation: op.to_owned(),
                    to: grant.bot,
                    expected_home: Some(grant.home),
                    purpose: grant.purpose,
                    subject: workbench::SUBJECT.into(),
                    body,
                    from_bot_id: None,
                    from_bot_name: None,
                    from_bot_avatar: None,
                    from_bot_color: None,
                },
                None => Request::Status {
                    operation: op.to_owned(),
                },
            };
            super::receive_request(
                app,
                origin,
                "用户转交",
                Some(source.to_string()),
                None,
                op.to_owned(),
                intent,
                active,
            )
            .await?
        };
        // Mail is committed first. A crash here is safe because the recipient
        // derives one immutable message ID before accepting a request.
        if let Some(phase @ ("queued" | "detached" | "revoked")) = result["phase"].as_str() {
            // A lost acknowledgement after detachment must replay the same refusal.
            // Recreating a topic cannot release its predecessor's staged request.
            let reason = (phase != "queued").then_some(phase);
            bots.store.with_conn(|db| {
                db.execute(
                    "UPDATE bot_transfer_grants SET original_body=NULL,closed_reason=?2
                 WHERE operation=?1 AND original_body IS NOT NULL",
                    params![op, reason],
                )
                .map(|_| ())
                .map_err(|e| e.to_string())
            })?;
        }
        let sealed = seal(other, &result, &nonce)?;
        let proof = signed(&signer, RESULT, target, source, &nonce, sealed)?;
        Ok(json!({"proof":proof,"targetKey":signer.public_key_pem()}))
    }
}

pub(crate) mod workbench {
    use super::{authorize, dispatch_once, eligible, paired, validate};
    use crate::{
        bots::service,
        chat::{storage::load_conversation, Conversation},
        host::AppHandle,
        peer_handoff::ensure_service,
    };
    use serde_json::{json, Value};
    use uuid::Uuid;

    pub use kivio_work::bots::remote::workbench::*;

    pub(crate) async fn execute(
        app: &AppHandle,
        input: HostTransferInput,
        session: Option<Uuid>,
    ) -> Result<Value, String> {
        let bots = service(app);
        let store = &bots.store;
        let (route, submission, base_url) = match input {
            HostTransferInput::List => return Ok(json!({"items":receipts(store, None)?})),
            HostTransferInput::Status(route) => return lookup(store, &route),
            HostTransferInput::Check { route, base_url } => (route, None, base_url),
            HostTransferInput::Prepare {
                route,
                source_environment_id,
                source_key,
                base_url,
                body,
            } => {
                validate(&route.to_bot_id, &route.purpose, SUBJECT, &body)?;
                return paired::prepare(
                    app,
                    &route,
                    session,
                    source_environment_id,
                    &source_key,
                    &base_url,
                    &body,
                );
            }
            HostTransferInput::Send {
                route,
                body,
                paired,
            } => (route, Some((body, paired)), None),
        };
        let svc = ensure_service(app)?;
        let env = route.environment_id;
        if env == svc.store().environment_id() || route.to_home_conversation_id.trim().is_empty() {
            return Err("Invalid host transfer target".into());
        }
        if !same_home(store, &route.bot_id, &route.home_conversation_id) {
            return Err("Source Bot home changed".into());
        }
        let thread = load_conversation(app, &route.home_conversation_id)?;
        let link = svc.store().get_outgoing(env).filter(eligible);
        let authorized = authorize(app, &thread).is_ok_and(|bot| bot == route.bot_id);
        let Some((body, proof)) = submission else {
            if authorized && link.is_some() {
                return Ok(json!({"status":"available"}));
            }
            if authorized
                && base_url
                    .as_deref()
                    .is_some_and(|url| paired::origin(url).is_ok())
            {
                return paired::identify(app);
            }
            return Ok(json!({"status":"unavailable"}));
        };
        if !authorized {
            return Err("Host transfer unavailable".into());
        }
        validate(&route.to_bot_id, &route.purpose, SUBJECT, &body)?;
        if let Some(proof) = proof {
            let outbound = paired::authorize_route(app, &route, session, &body, proof)?;
            // The first signed poll consumes this exact pre-authorized work item.
            // A crash before the first poll or an interrupted RPC needs no client retry.
            stage(store, &route, &outbound.binding, &body, Some(&outbound))?;
            bots.notify_remote_receipts_changed();
            return lookup(store, &route);
        }
        let link = link.ok_or("Host transfer unavailable")?;
        if stage(store, &route, &link.linked_at, &body, None)? {
            bots.notify_remote_receipts_changed();
            // The watcher also claims ready rows after a restart or an abandoned RPC.
            // A concurrent replay only reads the existing receipt.
            // The task outlives a cancelled WebSocket/HTTP request.
            let host = app.clone();
            let operation = route.operation();
            crate::host::async_runtime::spawn(async move {
                dispatch(&host, &thread, env, &operation).await
            })
            .await
            .map_err(|e| e.to_string())??;
        }
        lookup(store, &route)
    }

    pub(super) async fn dispatch(
        app: &AppHandle,
        thread: &Conversation,
        env: Uuid,
        operation: &str,
    ) -> Result<(), String> {
        authorize(app, thread)?;
        if let Some(request) = claim(&service(app).store, operation)? {
            dispatch_once(app, thread, env, operation, request).await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_reply_message_preserves_phase_prefix_and_embeds_peer_identity() {
        let completed = format_remote_reply_message(
            "completed",
            "5dd3652c-3870-46c7-8000-c3ed6a33bd99",
            "deadbeef",
            Some("PR 与 CI 守护官"),
            Some("bot_ci"),
            "",
            "CI 全绿",
        );
        assert!(completed.starts_with(
            "[跨设备 Bot 协作回执 · completed · 来自「PR 与 CI 守护官」(id: `bot_ci`) · "
        ));
        assert!(completed.contains("已自动结项，无需再发确认消息"));
        assert!(completed
            .contains("<peer_bot_reply from=\"PR 与 CI 守护官\">\nCI 全绿\n</peer_bot_reply>"));

        let failed = format_remote_reply_message(
            "failed",
            "5dd3652c-3870-46c7-8000-c3ed6a33bd99",
            "deadbeef",
            Some("Host-B 联调助手"),
            None,
            "",
            "执行失败",
        );
        // Must keep the exact failed prefix checked during crash-recovery in `settle`.
        assert!(failed.starts_with("[跨设备 Bot 协作回执 · failed ·"));
        assert!(failed.contains("<peer_bot_reply from=\"Host-B 联调助手\">"));

        let needs_input = format_remote_reply_message(
            "needs_input",
            "5dd3652c-3870-46c7-8000-c3ed6a33bd99",
            "deadbeef",
            None,
            None,
            "",
            "请确认目标分支",
        );
        assert!(needs_input.starts_with(
            "[跨设备 Bot 协作回执 · needs_input · 5dd3652c-3870-46c7-8000-c3ed6a33bd99 · deadbeef]"
        ));
        assert!(needs_input.contains("需要补充信息"));
        assert!(needs_input.contains("<peer_bot_reply>\n请确认目标分支\n</peer_bot_reply>"));
    }
}
