use kivio_host_core::{
    ownership::ServerOwnershipGuard,
    shell::{
        CommandAdmission, CommandReceiptStatus, CommandTarget, ShellAggregateKind, ShellStateStore,
    },
    turns::ChatRuntimeState,
};

#[tokio::test]
async fn released_worker_cannot_publish_into_the_replacement_host() {
    let dir = tempfile::tempdir().unwrap();
    let owner = ServerOwnershipGuard::acquire(dir.path()).unwrap();
    let permit = owner.write_permit();
    let shell = ShellStateStore::open(&owner).unwrap();
    let request = CommandTarget {
        conversation_id: Some("thread".into()),
        message_id: Some("prompt".into()),
    };
    assert_eq!(
        shell
            .admit_command("device/op", "op", "input", Some(&request))
            .unwrap(),
        CommandAdmission::New
    );
    let turns = ChatRuntimeState::default();
    assert!(turns.try_reserve_send("thread", "scheduled"));
    assert_eq!(
        turns.active_send_reservation("thread").as_deref(),
        Some("scheduled")
    );
    let (generation, run) = turns.admit_reply("thread", |_| "reply".into()).unwrap();
    assert!(turns.cancel_reserved_turn("thread", Some("scheduled")));
    assert!(turns.active_send_reservation("thread").is_none());
    assert!(!turns.is_generation_active("thread", generation));
    turns.finish_reply_generation("thread", &run, generation);
    turns.end_reply("thread", "scheduled");
    assert!(!turns.has_running_chats());

    drop(owner);
    assert!(!permit.wait_for_loss().await);
    let replacement = ServerOwnershipGuard::acquire(dir.path()).unwrap();
    let resumed = ShellStateStore::open(&replacement).unwrap();
    assert!(shell
        .admit_command("other", "other", "input", Some(&request))
        .is_err());
    assert!(shell
        .record_event(
            ShellAggregateKind::Conversation,
            "thread",
            "changed",
            serde_json::json!({}),
            false,
            false,
            false
        )
        .is_err());
    assert!(shell
        .record_command_outcome(
            "device/op",
            ShellAggregateKind::Conversation,
            "thread",
            "send",
            CommandReceiptStatus::Accepted,
            None,
            None,
            true
        )
        .is_err());
    assert_eq!(resumed.latest_sequence(), 0);
    assert!(resumed.get_command_receipt("device/op").unwrap().is_none());
    assert_eq!(
        resumed
            .admit_command("device/op", "op", "input", Some(&request))
            .unwrap(),
        CommandAdmission::Existing(request)
    );
}
