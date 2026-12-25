use std::sync::Barrier;

use super::*;
use crate::bots::types::{BotCreateInput, BotUpdateInput};

fn bot(store: &BotStore, name: &str) -> String {
    store
        .create_bot(BotCreateInput {
            name: name.into(),
            ..Default::default()
        })
        .unwrap()
        .0
        .id
}

fn source<'a>(bot_id: &'a str, chat: &'a str, operation_key: Option<&'a str>) -> DirectSource<'a> {
    DirectSource {
        bot_id,
        conversation_id: chat,
        scope_id: chat,
        operation_key,
    }
}

fn question<'a>(recipient: &'a str, body: &'a str) -> DirectSend<'a> {
    DirectSend {
        target: recipient,
        subject: "核对",
        body,
        kind: DirectKind::Question,
        destination: SendDestination::Home,
        causal_message_id: None,
    }
}

fn route<'a>(to_bot_id: &'a str, target_conversation_id: &'a str) -> DirectSendRoute<'a> {
    DirectSendRoute {
        to_bot_id,
        target_conversation_id,
        item_uid: None,
    }
}

fn prompt(message: &DirectMessage) -> Result<String, String> {
    Ok(format!("回复 {}：\n{}", message.message_id, message.body))
}

fn reply(
    store: &BotStore,
    sender: &DirectSource<'_>,
    reference: &DirectMessage,
    kind: DirectKind,
    cause: Option<&DirectMessage>,
) -> DirectMessage {
    store
        .direct_reply(
            sender,
            &DirectReply {
                reply_to: &reference.message_id,
                body: "追加核对结果",
                kind,
                causal_message_id: cause.map(|m| m.message_id.as_str()),
                required_thread_id: None,
            },
            prompt,
        )
        .unwrap()
}

fn page(bot_id: &str, peer_bot_id: &str) -> DirectPageQuery {
    DirectPageQuery {
        bot_id: bot_id.into(),
        peer_bot_id: peer_bot_id.into(),
        thread_id: None,
        message_id: None,
        before: None,
        after: None,
        limit: None,
    }
}

#[test]
fn opposite_sends_and_scoped_replays_share_one_pair_after_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let a_store = BotStore::open(dir.path().into()).unwrap();
    let a = bot(&a_store, "邮件小助");
    let b = bot(&a_store, "周报 小助");
    let a_home = source(&a, "mail-chat", Some("same-key"));
    let b_home = source(&b, "report-chat", Some("same-key"));
    let a_send = question("周报 小助", "相同原话");
    let b_send = question(&a, "相同原话");
    let b_store = BotStore::open(dir.path().into()).unwrap();
    let barrier = Barrier::new(2);

    let (a_first, b_first) = std::thread::scope(|scope| {
        let first = scope.spawn(|| {
            barrier.wait();
            a_store
                .direct_send(&a_home, &a_send, &route(&b, "report-chat"), prompt)
                .unwrap()
        });
        barrier.wait();
        let other = b_store
            .direct_send(&b_home, &b_send, &route(&a, "mail-chat"), prompt)
            .unwrap();
        (first.join().unwrap(), other)
    });
    assert_eq!(a_first.pair_id, b_first.pair_id);
    assert_ne!(a_first.thread_id, b_first.thread_id);
    assert_eq!(a_first.thread_id, a_first.message_id);
    drop(a_store);
    drop(b_store);

    let store = BotStore::open(dir.path().into()).unwrap();
    store
        .update_bot(
            &b,
            BotUpdateInput {
                name: Some("新的周报助理".into()),
                ..Default::default()
            },
        )
        .unwrap();
    assert!(store.find_bot_by_name_or_id(a_send.target).is_none());
    assert_eq!(
        store
            .direct_find_send(&a_home, &a_send)
            .unwrap()
            .unwrap()
            .message_id,
        a_first.message_id
    );
    for _ in 0..10 {
        let existing = store
            .direct_send(&a_home, &a_send, &route(&b, "unused-chat"), |_| {
                panic!("a replay builds no prompt")
            })
            .unwrap();
        assert_eq!(existing.message_id, a_first.message_id);
    }
    assert_eq!(store.direct_pending(10).unwrap().len(), 2);
    let conflict = store
        .direct_send(
            &a_home,
            &question("周报 小助", "不同原话"),
            &route(&b, "report-chat"),
            prompt,
        )
        .unwrap_err();
    assert!(conflict.contains("operation_key_conflict"));
    let oversized_key = "长".repeat(86);
    for invalid in [" \n", &oversized_key] {
        let err = store
            .direct_find_send(&source(&a, "mail-chat", Some(invalid)), &a_send)
            .unwrap_err();
        assert!(err.contains("operation_key"));
    }
    let second_scope = DirectSource {
        scope_id: "verified-workflow-turn",
        ..a_home
    };
    let second = store
        .direct_send(&second_scope, &a_send, &route(&b, "report-chat"), prompt)
        .unwrap();
    let third = store
        .direct_send(
            &source(&a, "mail-chat", Some("different-key")),
            &a_send,
            &route(&b, "report-chat"),
            prompt,
        )
        .unwrap();
    assert_eq!(third.body, second.body);
    assert_ne!(third.message_id, second.message_id);
    assert_ne!(second.message_id, a_first.message_id);
    assert_eq!(
        store
            .direct_operation_receipt("verified-workflow-turn", &a, "same-key")
            .unwrap()
            .unwrap()
            .message_id,
        second.message_id
    );

    let contacts = store.direct_contacts(&a).unwrap();
    assert_eq!(contacts.len(), 1);
    assert_eq!(contacts[0].bot_id, b);

    let anchor = store
        .direct_page(&DirectPageQuery {
            message_id: Some(a_first.message_id.clone()),
            thread_id: Some(a_first.thread_id.clone()),
            limit: Some(1),
            ..page(&a, &b)
        })
        .unwrap();
    assert_eq!(anchor.messages[0].message_id, a_first.message_id);
    assert!(!anchor.has_earlier && !anchor.has_later);
    let latest = store
        .direct_page(&DirectPageQuery {
            limit: Some(2),
            ..page(&b, &a)
        })
        .unwrap();
    assert_eq!(latest.messages.len(), 2);
    assert!(latest.has_earlier && !latest.has_later);
    let earlier = store
        .direct_page(&DirectPageQuery {
            before: Some(latest.messages[0].sequence),
            limit: Some(2),
            ..page(&b, &a)
        })
        .unwrap();
    assert_eq!(earlier.messages.len(), 2);
    assert!(earlier.messages[1].sequence < latest.messages[0].sequence);
    assert!(earlier.has_later && !earlier.has_earlier);
    assert!(store
        .direct_operation_receipt("verified-workflow-turn", &b, "same-key")
        .unwrap()
        .is_none());
    let b_workflow = DirectSource {
        scope_id: "verified-workflow-turn",
        ..b_home
    };
    let other_identity = store
        .direct_send(&b_workflow, &b_send, &route(&a, "mail-chat"), prompt)
        .unwrap();
    assert_eq!(
        store
            .direct_operation_receipt("verified-workflow-turn", &b, "same-key")
            .unwrap()
            .unwrap()
            .message_id,
        other_identity.message_id
    );
    assert_eq!(
        store
            .direct_operation_receipt("verified-workflow-turn", &a, "same-key")
            .unwrap()
            .unwrap()
            .message_id,
        second.message_id
    );
}

#[test]
fn bidirectional_wakes_inherit_cause_and_human_reset_keeps_the_pair_limit() {
    let dir = tempfile::tempdir().unwrap();
    let store = BotStore::open(dir.path().into()).unwrap();
    let a = bot(&store, "邮件小助");
    let b = bot(&store, "周报小助");
    let outsider = bot(&store, "值班小助");
    let a_home = source(&a, "mail-chat", None);
    let b_home = source(&b, "report-chat", None);

    let first = store
        .direct_send(
            &a_home,
            &question(&b, "查件"),
            &route(&b, "report-chat"),
            prompt,
        )
        .unwrap();
    let follow_up = reply(&store, &b_home, &first, DirectKind::FollowUp, Some(&first));
    assert_eq!(follow_up.target_conversation_id, "mail-chat");
    let silent = reply(
        &store,
        &a_home,
        &follow_up,
        DirectKind::Progress,
        Some(&follow_up),
    );
    assert_eq!(silent.delivery, DirectDelivery::Silent);
    let correction = reply(
        &store,
        &a_home,
        &first,
        DirectKind::Correction,
        Some(&follow_up),
    );
    assert_eq!(correction.thread_id, first.thread_id);
    assert_eq!(correction.target_conversation_id, "report-chat");
    let answer = reply(
        &store,
        &b_home,
        &correction,
        DirectKind::Answer,
        Some(&correction),
    );
    assert_eq!(answer.delivery, DirectDelivery::Pending);

    let other_topic = store
        .direct_send(
            &a_home,
            &DirectSend {
                causal_message_id: Some(&answer.message_id),
                ..question(&b, "新话题不能绕过当前唤醒")
            },
            &route(&b, "separate-report-chat"),
            prompt,
        )
        .unwrap();
    assert_eq!(other_topic.delivery, DirectDelivery::NeedsHuman);
    let held = reply(
        &store,
        &a_home,
        &answer,
        DirectKind::FollowUp,
        Some(&answer),
    );
    assert_eq!(held.delivery, DirectDelivery::NeedsHuman);
    assert!(store
        .direct_reset(&held.message_id, &a, "unrelated-topic")
        .is_err());
    assert!(store
        .direct_reset(&held.message_id, &outsider, "mail-chat")
        .is_err());
    assert!(store
        .direct_reply(
            &source(&a, "unrelated-topic", None),
            &DirectReply {
                reply_to: &answer.message_id,
                body: "带着正确 Bot 但来自无关话题",
                kind: DirectKind::Answer,
                causal_message_id: None,
                required_thread_id: None,
            },
            prompt,
        )
        .is_err());
    assert!(store
        .direct_reply(
            &source(&outsider, "mail-chat", None),
            &DirectReply {
                reply_to: &first.message_id,
                body: "伪造回复",
                kind: DirectKind::Answer,
                causal_message_id: None,
                required_thread_id: None,
            },
            prompt,
        )
        .is_err());
    assert!(store
        .direct_reply(
            &a_home,
            &DirectReply {
                reply_to: &other_topic.message_id,
                body: "遵守用户指定的往来",
                kind: DirectKind::Answer,
                causal_message_id: None,
                required_thread_id: Some(&first.thread_id),
            },
            prompt,
        )
        .is_err());
    assert!(store
        .direct_reset(&held.message_id, &a, "mail-chat")
        .unwrap());

    let restarted = reply(&store, &a_home, &held, DirectKind::Correction, None);
    assert_eq!(restarted.delivery, DirectDelivery::Pending);
    let next = reply(
        &store,
        &b_home,
        &restarted,
        DirectKind::Answer,
        Some(&restarted),
    );
    assert_eq!(next.delivery, DirectDelivery::Pending);
    let capped = reply(&store, &a_home, &next, DirectKind::FollowUp, Some(&next));
    assert_eq!(capped.delivery, DirectDelivery::NeedsHuman);
    assert!(capped.error.unwrap().contains("唤醒次数"));
    assert_eq!(store.direct_pending(100).unwrap().len(), 6);
    assert_eq!(
        store
            .direct_message(&held.message_id)
            .unwrap()
            .unwrap()
            .delivery,
        DirectDelivery::NeedsHuman
    );
    assert!(
        store
            .direct_message(&first.message_id)
            .unwrap()
            .unwrap()
            .has_reply
    );
}

#[test]
fn outbox_survives_restart_and_rebind_preserves_the_delivered_target() {
    let dir = tempfile::tempdir().unwrap();
    let store = BotStore::open(dir.path().into()).unwrap();
    let a = bot(&store, "邮件小助");
    let b = bot(&store, "周报小助");
    let a_home = source(&a, "mail-chat", None);
    let b_home = source(&b, "report-chat", None);
    store
        .update_bot(
            &b,
            BotUpdateInput {
                paused: Some(true),
                ..Default::default()
            },
        )
        .unwrap();
    let first = store
        .direct_send(
            &a_home,
            &question(&b, "确认中文邮件"),
            &route(&b, "report-chat"),
            prompt,
        )
        .unwrap();
    assert_eq!(first.delivery, DirectDelivery::WaitingPaused);
    store.direct_finish_round(&first.message_id).unwrap();
    assert!(
        !store
            .direct_message(&first.message_id)
            .unwrap()
            .unwrap()
            .round_finished
    );
    assert!(!store.direct_has_pending().unwrap());
    assert!(store.direct_pending(10).unwrap().is_empty());
    assert!(store
        .direct_send(
            &a_home,
            &question(&b, "超限"),
            &route(&b, "report-chat"),
            |_| { Err("最终 UTF-8 提示超限".into()) }
        )
        .is_err());
    assert_eq!(store.direct_page(&page(&a, &b)).unwrap().messages.len(), 1);
    drop(store);

    let store = BotStore::open(dir.path().into()).unwrap();
    store
        .update_bot(
            &b,
            BotUpdateInput {
                paused: Some(false),
                ..Default::default()
            },
        )
        .unwrap();
    assert!(store.direct_has_pending().unwrap());
    store.direct_resume(&b).unwrap();
    let due = store.direct_pending(10).unwrap();
    assert_eq!(due.len(), 1);
    assert_eq!(due[0].message.delivery, DirectDelivery::Pending);
    assert_eq!(
        due[0].prompt,
        format!("回复 {}：\n确认中文邮件", first.message_id)
    );
    assert!(store
        .direct_set_delivery(&first.message_id, 1, DirectDelivery::Delivered, None, 0)
        .unwrap());
    assert!(!store
        .direct_set_delivery(&first.message_id, 1, DirectDelivery::Pending, None, 0)
        .unwrap());
    store.direct_finish_round(&first.message_id).unwrap();
    assert!(
        store
            .direct_message(&first.message_id)
            .unwrap()
            .unwrap()
            .round_finished
    );

    let missed = reply(&store, &a_home, &first, DirectKind::Correction, None);
    assert!(store
        .direct_set_delivery(
            &missed.message_id,
            1,
            DirectDelivery::NeedsTopic,
            Some("已归档"),
            0
        )
        .unwrap());
    assert!(store
        .direct_rebind(&missed.message_id, 1, "new-report-chat")
        .unwrap());
    assert!(!store
        .direct_rebind(&missed.message_id, 1, "stale-report-chat")
        .unwrap());
    assert!(!store
        .direct_set_delivery(&missed.message_id, 1, DirectDelivery::Delivered, None, 0)
        .unwrap());
    let rebound = store.direct_outbox(&missed.message_id).unwrap().unwrap();
    assert_eq!(rebound.message.target_conversation_id, "new-report-chat");
    assert_eq!(rebound.message.binding_version, 2);
    assert_eq!(
        store
            .direct_message(&first.message_id)
            .unwrap()
            .unwrap()
            .target_conversation_id,
        "report-chat"
    );
    assert!(store
        .direct_check_quote(&first.message_id, &b, b_home.conversation_id)
        .is_err());
    assert!(store
        .direct_check_quote(&first.message_id, &b, "new-report-chat")
        .is_ok());
    assert!(store
        .direct_reply(
            &b_home,
            &DirectReply {
                reply_to: &first.message_id,
                body: "原话题重绑后不能回复",
                kind: DirectKind::Answer,
                causal_message_id: None,
                required_thread_id: None,
            },
            prompt,
        )
        .is_err());
    let future = reply(&store, &a_home, &first, DirectKind::Correction, None);
    assert_eq!(future.target_conversation_id, "new-report-chat");
    assert!(store
        .direct_set_delivery(
            &future.message_id,
            2,
            DirectDelivery::Failed,
            Some("接收中断"),
            0
        )
        .unwrap());
    assert!(store.direct_retry(&future.message_id, 2).unwrap());
    assert!(!store.direct_retry(&future.message_id, 2).unwrap());
    assert!(
        !store
            .direct_message(&future.message_id)
            .unwrap()
            .unwrap()
            .round_finished
    );
}

#[test]
fn targeted_topic_is_part_of_replay_identity_and_routes_replies() {
    let directory = tempfile::tempdir().unwrap();
    let store = BotStore::open(directory.path().into()).unwrap();
    let writer = bot(&store, "Writer");
    let reader = bot(&store, "Reader");
    let sender = source(&writer, "writer-topic", Some("operation"));
    let send = DirectSend {
        destination: SendDestination::Topic("reader-topic".into()),
        ..question(&reader, "Please check this")
    };
    assert!(store
        .direct_send(&sender, &send, &route(&reader, "reader-home"), prompt)
        .is_err());
    let original = store
        .direct_send(&sender, &send, &route(&reader, "reader-topic"), prompt)
        .unwrap();
    let replay = store.direct_find_send(&sender, &send).unwrap().unwrap();
    assert_eq!(original.message_id, replay.message_id);
    let changed = DirectSend {
        destination: SendDestination::Topic("other-topic".into()),
        ..send
    };
    assert!(store
        .direct_find_send(&sender, &changed)
        .unwrap_err()
        .contains("operation_key_conflict"));

    let response = reply(
        &store,
        &source(&reader, "reader-topic", None),
        &original,
        DirectKind::Answer,
        None,
    );
    assert_eq!(response.target_conversation_id, "writer-topic");
    assert_eq!(
        response.reply_to.as_deref(),
        Some(original.message_id.as_str())
    );
}

#[test]
fn an_unrelated_incoming_message_does_not_block_explicit_reply() {
    let directory = tempfile::tempdir().unwrap();
    let store = BotStore::open(directory.path().into()).unwrap();
    let author = bot(&store, "Author");
    let other = bot(&store, "Other");
    let responder = bot(&store, "Responder");
    let target = route(&responder, "shared-chat");
    let first = store
        .direct_send(
            &source(&author, "first-chat", None),
            &question(&responder, "First question"),
            &target,
            prompt,
        )
        .unwrap();
    let latest = store
        .direct_send(
            &source(&other, "other-chat", None),
            &question(&responder, "Unrelated question"),
            &target,
            prompt,
        )
        .unwrap();
    let answer = reply(
        &store,
        &source(&responder, "shared-chat", None),
        &first,
        DirectKind::Answer,
        Some(&latest),
    );
    assert_eq!(answer.reply_to.as_deref(), Some(first.message_id.as_str()));
    assert_eq!(answer.target_conversation_id, "first-chat");
    assert_eq!(answer.delivery, DirectDelivery::Pending);
}

#[test]
fn deleting_either_bot_removes_the_direct_history_and_outbox() {
    for delete_sender in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let store = BotStore::open(dir.path().into()).unwrap();
        let a = bot(&store, "邮件小助");
        let b = bot(&store, "周报小助");
        let sent = store
            .direct_send(
                &source(&a, "mail-chat", None),
                &question(&b, "新原话"),
                &route(&b, "report-chat"),
                prompt,
            )
            .unwrap();
        store
            .delete_bot(if delete_sender { &a } else { &b })
            .unwrap();
        assert!(store.direct_message(&sent.message_id).unwrap().is_none());
        assert!(store.direct_pending(10).unwrap().is_empty());
        assert!(store
            .direct_contacts(if delete_sender { &b } else { &a })
            .unwrap()
            .is_empty());
        let reopened = BotStore::open(dir.path().into()).unwrap();
        reopened
            .with_conn(|conn| {
                let fk_violation = conn
                    .query_row("PRAGMA foreign_key_check", [], |_| Ok(()))
                    .optional()
                    .unwrap();
                assert!(fk_violation.is_none());
                Ok(())
            })
            .unwrap();
    }
}

#[test]
fn settled_failed_round_records_error_and_clear_round_prepares_in_place_retry() {
    let dir = tempfile::tempdir().unwrap();
    let store = BotStore::open(dir.path().into()).unwrap();
    let a = bot(&store, "邮件小助");
    let b = bot(&store, "周报小助");
    let sent = store
        .direct_send(
            &source(&a, "mail-chat", None),
            &question(&b, "核对状态"),
            &route(&b, "report-chat"),
            prompt,
        )
        .unwrap();
    assert!(store
        .direct_set_delivery(
            &sent.message_id,
            sent.binding_version,
            DirectDelivery::Delivered,
            None,
            0,
        )
        .unwrap());
    store
        .direct_settle_round(&sent.message_id, Some("provider rate limit"))
        .unwrap();

    let settled = store.direct_message(&sent.message_id).unwrap().unwrap();
    assert_eq!(settled.delivery, DirectDelivery::Delivered);
    assert!(settled.round_finished);
    assert_eq!(settled.error.as_deref(), Some("provider rate limit"));
    assert!(store.direct_pending(10).unwrap().is_empty());

    assert!(store
        .direct_clear_round(&sent.message_id, sent.binding_version)
        .unwrap());
    let cleared = store.direct_message(&sent.message_id).unwrap().unwrap();
    assert_eq!(cleared.delivery, DirectDelivery::Delivered);
    assert!(!cleared.round_finished);
    assert!(cleared.error.is_none());
    assert_eq!(cleared.binding_version, sent.binding_version);

    // Direct round settlement handles interrupted status deterministically without OrchestrationQueue.
    crate::bots::direct::settle_round_status(
        &store,
        &sent.message_id,
        crate::bots::direct::DirectQueueStatus::Interrupted,
        Some("Kivio stopped before recording this turn's result"),
    )
    .unwrap();
    let settled = BotStore::open(dir.path().into())
        .unwrap()
        .direct_message(&sent.message_id)
        .unwrap()
        .unwrap();
    assert_eq!(settled.delivery, DirectDelivery::Delivered);
    assert!(settled.round_finished);
    assert_eq!(
        settled.error.as_deref(),
        Some("接收方回合已中断：Kivio stopped before recording this turn's result")
    );
}

#[test]
fn cross_device_exchanges_merge_into_direct_contacts_and_pages_including_legacy_inbound() {
    use crate::bots::peer::{
        admit_peer_send, record_peer_reply, record_peer_request, save_remote_sender_metadata,
        PeerReplyKind, PeerSendArgs, RemoteSenderMetadata,
    };
    use crate::bots::remote::{
        digest, message_id, portable_avatar, reserve, save_outbound_metadata, save_reply_metadata,
        update_target_bot_metadata,
    };
    use crate::bots::types::BotAvatar;

    let dir = tempfile::tempdir().unwrap();
    let store = BotStore::open(dir.path().into()).unwrap();
    let local_bot = bot(&store, "本地主力");
    store
        .set_home_conversation_id(&local_bot, "conv_local_home")
        .unwrap();

    // Portable avatar filtering omits local paths and keeps mascot/emoji/data:image/.
    assert!(portable_avatar(&BotAvatar::Mascot { id: "fox".into() }).is_some());
    assert!(portable_avatar(&BotAvatar::Image {
        data_url: "data:image/png;base64,AAAA".into()
    })
    .is_some());
    assert!(portable_avatar(&BotAvatar::Image {
        data_url: "/Users/alice/avatar.png".into()
    })
    .is_none());

    let env_id = Uuid::new_v4();
    let remote_bot_id = "bot_remote_ci";
    let op = digest(&["conv_local_home", &local_bot, "op-1"]);
    let fp = digest(&[&env_id.to_string(), "fp-1"]);
    store
        .with_conn(|conn| {
            reserve(
                conn,
                &op,
                &fp,
                env_id,
                "2026-01-01T00:00:00Z",
                "conv_local_home",
                &local_bot,
                "accepted",
            )?;
            save_outbound_metadata(
                conn,
                &op,
                remote_bot_id,
                Some("Host-B"),
                "question",
                "构建状态",
                "请帮我确认 Host-B 的构建是否绿色",
            )?;
            update_target_bot_metadata(
                conn,
                &op,
                Some(remote_bot_id),
                Some("CI 守护官"),
                Some(&BotAvatar::Emoji {
                    emoji: "🤖".into()
                }),
                Some("#3b82f6"),
            )?;
            Ok(())
        })
        .unwrap();
    save_reply_metadata(
        &store,
        &op,
        "全部 42 项测试已通过。",
        "completed",
        now_secs() + 5,
        Some(remote_bot_id),
        Some("CI 守护官"),
        None,
        None,
    )
    .unwrap();

    // Inbound request from the SAME remote bot with sender metadata -> merges into same contact!
    let origin_same = format!("remote_bot:{}", digest(&["link-1", "conv_remote_home"]));
    let in_id_same = message_id(&["request", &origin_same, &digest(&["in-op-1"])]);
    let admitted = admit_peer_send(
        &store,
        &PeerSendArgs {
            from_bot_id: None,
            from_label: Some("Host-B · CI 守护官".into()),
            from_conversation_id: origin_same.clone(),
            triggering_message_id: None,
            to_target: local_bot.clone(),
            purpose: "question".into(),
            subject: "同步日志".into(),
            body: "请提供最近一次发布日志".into(),
            destination: SendDestination::Home,
        },
    )
    .unwrap()
    .unwrap();
    record_peer_request(
        &store,
        &in_id_same,
        &origin_same,
        "conv_local_home",
        &admitted,
    )
    .unwrap();
    save_remote_sender_metadata(
        &store,
        &in_id_same,
        &RemoteSenderMetadata {
            sender_bot_id: Some(remote_bot_id),
            sender_bot_name: Some("CI 守护官"),
            sender_bot_avatar: Some(&BotAvatar::Emoji {
                emoji: "🤖".into()
            }),
            sender_bot_color: Some("#3b82f6"),
            sender_env_id: Some(&env_id.to_string()),
            sender_env_label: Some("Host-B"),
            subject: Some("同步日志"),
        },
    )
    .unwrap();
    record_peer_reply(
        &store,
        &in_id_same,
        "conv_local_home",
        &local_bot,
        PeerReplyKind::Completed,
        "发布日志已整理完毕。",
    )
    .unwrap();

    // Legacy inbound request WITHOUT sender_* columns -> accessible via `remote_bot:<hash>`!
    let legacy_origin = format!("remote_bot:{}", digest(&["legacy-link", "legacy-conv"]));
    let legacy_id = message_id(&["request", &legacy_origin, &digest(&["legacy-op"])]);
    let legacy_admitted = admit_peer_send(
        &store,
        &PeerSendArgs {
            from_bot_id: None,
            from_label: Some("ZHY-Dev · 老战友".into()),
            from_conversation_id: legacy_origin.clone(),
            triggering_message_id: None,
            to_target: local_bot.clone(),
            purpose: "handoff".into(),
            subject: "历史任务".into(),
            body: "历史跨设备消息正文".into(),
            destination: SendDestination::Home,
        },
    )
    .unwrap()
    .unwrap();
    record_peer_request(
        &store,
        &legacy_id,
        &legacy_origin,
        "conv_local_home",
        &legacy_admitted,
    )
    .unwrap();
    record_peer_reply(
        &store,
        &legacy_id,
        "conv_local_home",
        &local_bot,
        PeerReplyKind::Completed,
        "历史任务已完成",
    )
    .unwrap();

    // Contacts list includes both merged canonical remote peer and legacy remote_bot:* peer.
    let contacts = store.direct_contacts(&local_bot).unwrap();
    let canonical_key = format!("remote:{env_id}:{remote_bot_id}");
    assert_eq!(contacts.len(), 2);
    let ci_contact = contacts
        .iter()
        .find(|c| c.bot_id == canonical_key)
        .expect("canonical remote peer contact");
    assert_eq!(ci_contact.name, "CI 守护官");
    assert_eq!(ci_contact.remote, Some(true));
    assert_eq!(ci_contact.environment_label.as_deref(), Some("Host-B"));
    assert_eq!(ci_contact.peer_color.as_deref(), Some("#3b82f6"));

    let legacy_contact = contacts
        .iter()
        .find(|c| c.bot_id == legacy_origin)
        .expect("legacy remote_bot contact");
    assert_eq!(legacy_contact.name, "老战友");
    assert_eq!(legacy_contact.environment_label.as_deref(), Some("ZHY-Dev"));

    // Querying by canonical `remote:<env>:<bot_id>`, by inbound `origin_same`, OR by bare `remote_bot_id`
    // all return the merged 4-message transcript (outbound req + reply, inbound req + reply).
    for peer_query in [&canonical_key, &origin_same, remote_bot_id] {
        let p = store.direct_page(&page(&local_bot, peer_query)).unwrap();
        assert_eq!(p.messages.len(), 4, "query={peer_query}");
        assert!(p
            .messages
            .iter()
            .any(|m| m.body.contains("全部 42 项测试已通过")));
        assert!(p
            .messages
            .iter()
            .any(|m| m.body == "请提供最近一次发布日志"));
        assert!(p.messages.iter().any(|m| m.body == "发布日志已整理完毕。"));
        assert!(p
            .messages
            .iter()
            .all(|m| m.remote == Some(true) && !m.can_retry));
    }

    // Legacy inbound `remote_bot:<hash>` also loads cleanly with request + reply.
    let legacy_page = store
        .direct_page(&page(&local_bot, &legacy_origin))
        .unwrap();
    assert_eq!(legacy_page.messages.len(), 2);
    assert_eq!(legacy_page.messages[0].subject, "历史任务");
    assert_eq!(legacy_page.messages[0].body, "历史跨设备消息正文");
    assert_eq!(legacy_page.messages[1].body, "历史任务已完成");
}
