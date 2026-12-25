//! Pure helpers for Bot-to-Bot direct mail framing, receipts, and round settlement.

use kivio_chat_core::types::ChatMessage;
use serde_json::{json, Value};

use super::store::{
    direct::{DirectDelivery, DirectKind, DirectMessage, DirectReply, DirectSource},
    BotStore,
};

pub use super::store::direct::DIRECT_MESSAGE_PREFIX as PREFIX;
pub const CHANGED: &str = "bot-direct-message-changed";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DirectQueueStatus {
    Pending,
    Completed,
    Failed,
    Interrupted,
    Cancelled,
}

pub fn reference(m: &DirectMessage) -> Value {
    json!({
        "messageId": m.message_id,
        "threadId": m.thread_id,
        "senderBotId": m.from_bot_id,
        "recipientBotId": m.to_bot_id,
    })
}

pub fn receipt(store: &BotStore, m: &DirectMessage) -> Result<Value, String> {
    Ok(json!({
        "status": "saved",
        "messageId": m.message_id,
        "threadId": m.thread_id,
        "message_id": m.message_id,
        "thread_id": m.thread_id,
        "botDirectMessage": reference(m),
        "toBotId": m.to_bot_id,
        "toBotName": store.get_bot(&m.to_bot_id)?.name,
        "fromBotName": store.get_bot(&m.from_bot_id)?.name,
        "targetConversationId": m.target_conversation_id,
        "deliveryState": m.delivery,
        "error": m.error,
        "subject": m.subject,
    }))
}

pub fn prompt(sender: &str, subject: &str, body: &str, id: &str) -> Result<String, String> {
    let quoted = format!("来自「{sender}」 · {subject}\n{body}").replace('\n', "\n> ");
    let text = format!(
        "[Bot 私聊]\n> {quoted}\n\n本条消息 ID：{id}。请用 bot_send(action=reply, reply_to=本条消息 ID, kind=answer|completed|follow_up|correction|blocked|progress|acknowledged, body=正文) 显式回复（kind 省略时默认 answer）。progress 和 acknowledged 只记录。内置运行时可读取 tool://bot_send，本地 CLI 可用 tool_search 查找 bot_send。每次新发信使用独立 operation_key，重试复用同一键。"
    );
    let host = crate::host::host();
    host.validate_queue_submission(&text)
        .map_err(|e| format!("私聊提示无法投递，请缩短消息后重试：{e}"))?;
    host.validate_automation_prompt(&text)?;
    Ok(text)
}

/// Auto-return fallback for local Bot↔Bot DM questions:
/// when the recipient Bot finished a `DirectKind::Question` round with a non-empty final text
/// reply without calling `bot_send(action="reply")`, automatically record an `Answer` reply so
/// the asking Bot's originating topic is woken instead of silently dropping the answer.
///
/// Strict loop-prevention: ONLY `DirectKind::Question` triggers auto-return; auto-returned
/// `DirectKind::Answer` (and `Handoff`, `Acknowledged`, `Completed`, etc.) NEVER trigger another
/// auto-return, and `operation_key = "auto-reply:<message_id>"` guarantees idempotency.
pub fn try_auto_return_direct_question(
    store: &BotStore,
    message_id: &str,
    response_text: &str,
) -> Result<Option<DirectMessage>, String> {
    if super::connector::should_suppress_outbound_reply(response_text) {
        return Ok(None);
    }
    let Some(incoming) = store.direct_message(message_id)? else {
        return Ok(None);
    };
    if incoming.kind != DirectKind::Question
        || incoming.has_reply
        || incoming.round_finished
        || incoming.delivery != DirectDelivery::Delivered
    {
        return Ok(None);
    }
    let responder = match store.get_bot(&incoming.to_bot_id) {
        Ok(bot) => bot,
        Err(_) => return Ok(None),
    };
    let mut body = super::peer::automatic_reply_body(response_text, false);
    // Ensure the rendered DM prompt fits within the queue byte limit even with long subjects.
    let probe_id = format!("{PREFIX}{}", uuid::Uuid::nil());
    if prompt(&responder.name, &incoming.subject, &body, &probe_id).is_err() {
        let envelope_len = prompt(&responder.name, &incoming.subject, "", &probe_id)
            .map(|s| s.len())
            .unwrap_or(1024);
        let suffix = "\n\n［完整答复见来源对话］";
        let budget = (16 * 1024usize)
            .saturating_sub(envelope_len)
            .saturating_sub(suffix.len())
            .saturating_sub(256);
        let end = body.floor_char_boundary(body.len().min(budget));
        body.truncate(end);
        body.push_str(suffix);
    }
    let op_key = format!("auto-reply:{message_id}");
    let origin = DirectSource {
        bot_id: &incoming.to_bot_id,
        conversation_id: &incoming.target_conversation_id,
        scope_id: &incoming.target_conversation_id,
        operation_key: Some(&op_key),
    };
    let build = |m: &DirectMessage| prompt(&responder.name, &m.subject, &m.body, &m.message_id);
    let reply = store.direct_reply(
        &origin,
        &DirectReply {
            reply_to: &incoming.message_id,
            body: &body,
            kind: DirectKind::Answer,
            causal_message_id: Some(&incoming.message_id),
            required_thread_id: Some(&incoming.thread_id),
        },
        build,
    )?;
    Ok(Some(reply))
}

pub fn saved_input_id(message: &ChatMessage) -> Option<&str> {
    let id = message
        .bot_direct_message
        .as_ref()?
        .get("messageId")?
        .as_str()?;
    (message.role == "user" && id == message.id).then_some(id)
}

pub fn round_result_for_status(
    status: DirectQueueStatus,
    error: Option<&str>,
) -> Option<Result<(), String>> {
    match status {
        DirectQueueStatus::Completed => Some(Ok(())),
        DirectQueueStatus::Failed => Some(Err(error
            .map(str::to_owned)
            .unwrap_or_else(|| "接收方回合执行失败".into()))),
        DirectQueueStatus::Interrupted => Some(Err(match error {
            Some(reason) => format!("接收方回合已中断：{reason}"),
            None => "接收方回合已中断".into(),
        })),
        DirectQueueStatus::Cancelled => Some(Err("接收方回合已取消".into())),
        DirectQueueStatus::Pending => None,
    }
}

pub fn settle_round_status(
    store: &BotStore,
    message_id: &str,
    status: DirectQueueStatus,
    error: Option<&str>,
) -> Result<(), String> {
    if let Some(result) = round_result_for_status(status, error) {
        store.direct_settle_round(message_id, result.err().as_deref())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn direct_prompt_preserves_chinese_at_the_queue_byte_limit_and_rejects_overflow() {
        let id = format!("{PREFIX}{}", uuid::Uuid::nil());
        let envelope = prompt("邮件管家", "工作邮箱", "", &id).unwrap().len();
        let body_bytes = 16 * 1024 - envelope;
        let body = "信".repeat(body_bytes / 3) + &"a".repeat(body_bytes % 3);
        let text = prompt("邮件管家", "工作邮箱", &body, &id).unwrap();
        assert_eq!(text.len(), 16 * 1024);
        assert!(text.contains(&body));
        let error = prompt("邮件管家", "工作邮箱", &(body + "信"), &id).unwrap_err();
        assert!(error.contains("缩短消息"));
    }

    #[test]
    fn direct_question_auto_returns_answer_and_never_ping_pongs() {
        use crate::bots::routing::SendDestination;
        use crate::bots::store::direct::{DirectSend, DirectSendRoute};
        use crate::bots::types::BotCreateInput;

        let dir = tempfile::tempdir().unwrap();
        let store = BotStore::open(dir.path().to_path_buf()).unwrap();
        let (asker, _) = store
            .create_bot(BotCreateInput {
                name: "提问喵".into(),
                ..Default::default()
            })
            .unwrap();
        let (responder, _) = store
            .create_bot(BotCreateInput {
                name: "值班喵".into(),
                ..Default::default()
            })
            .unwrap();
        store
            .set_home_conversation_id(&asker.id, "conv_asker")
            .unwrap();
        store
            .set_home_conversation_id(&responder.id, "conv_responder")
            .unwrap();

        let question = store
            .direct_send(
                &DirectSource {
                    bot_id: &asker.id,
                    conversation_id: "conv_asker",
                    scope_id: "conv_asker",
                    operation_key: Some("q1"),
                },
                &DirectSend {
                    target: &responder.id,
                    subject: "巡检状态",
                    body: "目前服务是否正常？",
                    kind: DirectKind::Question,
                    destination: SendDestination::Home,
                    causal_message_id: None,
                },
                &DirectSendRoute {
                    to_bot_id: &responder.id,
                    target_conversation_id: "conv_responder",
                    item_uid: None,
                },
                |m| prompt(&asker.name, &m.subject, &m.body, &m.message_id),
            )
            .unwrap();

        // Mark question as delivered to responder's topic.
        store
            .direct_set_delivery(
                &question.message_id,
                question.binding_version,
                DirectDelivery::Delivered,
                None,
                0,
            )
            .unwrap();

        // Empty or NO_REPLY output must NOT auto-return.
        assert!(
            try_auto_return_direct_question(&store, &question.message_id, "   ")
                .unwrap()
                .is_none()
        );
        assert!(
            try_auto_return_direct_question(&store, &question.message_id, "NO_REPLY")
                .unwrap()
                .is_none()
        );

        // Non-empty text response auto-returns an Answer targeting the asking Bot's topic.
        let auto_reply =
            try_auto_return_direct_question(&store, &question.message_id, "所有服务均正常。")
                .unwrap()
                .expect("should auto-return Answer for Question");
        assert_eq!(auto_reply.kind, DirectKind::Answer);
        assert_eq!(auto_reply.from_bot_id, responder.id);
        assert_eq!(auto_reply.to_bot_id, asker.id);
        assert_eq!(auto_reply.target_conversation_id, "conv_asker");
        assert_eq!(
            auto_reply.reply_to.as_deref(),
            Some(question.message_id.as_str())
        );
        assert_eq!(auto_reply.body, "所有服务均正常。");
        assert_eq!(auto_reply.delivery, DirectDelivery::Pending);

        // Second invocation on the same question is a no-op (has_reply is now true).
        assert!(
            try_auto_return_direct_question(&store, &question.message_id, "重复回答")
                .unwrap()
                .is_none()
        );

        // Mark auto-returned Answer delivered to asker, then finish asker's turn:
        // Answer MUST NEVER trigger another auto-return (zero infinite ping-pong!).
        store
            .direct_set_delivery(
                &auto_reply.message_id,
                auto_reply.binding_version,
                DirectDelivery::Delivered,
                None,
                0,
            )
            .unwrap();
        assert!(
            try_auto_return_direct_question(&store, &auto_reply.message_id, "收到谢谢！")
                .unwrap()
                .is_none()
        );

        // Handoff (non-Question) also must NOT auto-return.
        let handoff = store
            .direct_send(
                &DirectSource {
                    bot_id: &asker.id,
                    conversation_id: "conv_asker",
                    scope_id: "conv_asker",
                    operation_key: Some("h1"),
                },
                &DirectSend {
                    target: &responder.id,
                    subject: "移交发布",
                    body: "请接手发布流程",
                    kind: DirectKind::Handoff,
                    destination: SendDestination::Home,
                    causal_message_id: None,
                },
                &DirectSendRoute {
                    to_bot_id: &responder.id,
                    target_conversation_id: "conv_responder",
                    item_uid: None,
                },
                |m| prompt(&asker.name, &m.subject, &m.body, &m.message_id),
            )
            .unwrap();
        store
            .direct_set_delivery(
                &handoff.message_id,
                handoff.binding_version,
                DirectDelivery::Delivered,
                None,
                0,
            )
            .unwrap();
        assert!(
            try_auto_return_direct_question(&store, &handoff.message_id, "已接手")
                .unwrap()
                .is_none()
        );
    }
}
