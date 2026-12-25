use super::*;
use crate::replay_tests::{pipe_peer, play, ready, DEADLINE};

#[tokio::test]
async fn antigravity_internal_task_echo_stays_out_of_live_and_imported_replies() {
    let notice = concat!(
        "user\nThe following is a <SYSTEM_MESSAGE> not actually sent by the user. ",
        "It is provided by the system as important information to pay attention to.\n\n",
        "<SYSTEM_MESSAGE>\n[Message] timestamp=2000-01-01T00:00:00Z sender=example/task-304 ",
        "priority=MESSAGE_PRIORITY_HIGH content=Task finished with result:\n",
        "Command exited with code 0.\n</SYSTEM_MESSAGE>",
    );
    let reply = format!(
        "正在等待本地验证完成。\n{notice}\n本地验证已通过。<SYSTEM_MESSAGE> 是一个标签。\nuser"
    );
    let update = |kind: &str, text: &str| json!({"sessionUpdate": kind, "content": {"type": "text", "text": text}});
    let expected = "正在等待本地验证完成。\n\n本地验证已通过。<SYSTEM_MESSAGE> 是一个标签。\nuser";
    let ci_started = json!({
        "sessionUpdate":"tool_call", "toolCallId":"ci", "kind":"execute",
        "title":"gh run view 123", "status":"in_progress"
    });
    let ci_finished = json!({
        "sessionUpdate":"tool_call_update", "toolCallId":"ci", "status":"completed",
        "content":[], "rawOutput":{"exit_code":0,"output":"Command exited with code 0.\n\nCommand output:\n\r\r⣾\r\r⣽\r\r⣻\r\u{1b}[32m149813148840 browser-tests: completed / success\u{1b}[0m\r\n"}
    });
    let pr_finished = json!({
        "sessionUpdate":"tool_call", "toolCallId":"pr", "kind":"execute",
        "title":"gh pr view 123", "status":"completed",
        "rawOutput":{"exit_code":1,"output":"Command exited with code 1.\n\nCommand output:\nPull request not found\r\n"}
    });
    let expected_ci_output = "Command exited with code 0.\n\nCommand output:\n149813148840 browser-tests: completed / success\n";
    let expected_pr_output =
        "Command exited with code 1.\n\nCommand output:\nPull request not found\n";
    let (host, mut peer) = tokio::io::duplex(16384);
    let (host_read, mut host_write) = tokio::io::split(host);
    let mut reader = BufReader::new(host_read).lines();
    let (events, mut output) = mpsc::channel(64);
    let (_commands, mut control) = mpsc::channel(1);
    let mut catalog = AcpModelCatalog::default();
    let tools = ManagedAcpTools::default();
    let live = acp_read_prompt(
        &mut reader,
        &mut host_write,
        None,
        7,
        "ours",
        AcpPromptTail::AntigravityWake,
        None,
        &tools,
        &mut catalog,
        None,
        &events,
        &mut control,
        None,
    );
    let replay = async {
        let split_start = reply.find("user\nThe following").unwrap() + 2;
        let split_end = reply.find("</SYSTEM_MESSAGE>").unwrap() + 6;
        for frame in [
            ci_started.clone(),
            ci_finished.clone(),
            pr_finished.clone(),
            update("agent_message_chunk", &reply[..split_start]),
            update("agent_message_chunk", &reply[split_start..split_end]),
            update("agent_message_chunk", &reply[split_end..]),
        ] {
            write_rpc_line(
                &mut peer,
                json!({
                    "jsonrpc": "2.0", "method": "session/update", "params": {
                        "sessionId": "ours", "update": frame
                    }
                }),
            )
            .await
            .unwrap();
        }
        write_rpc_result(&mut peer, &json!(7), json!({"stopReason": "end_turn"}))
            .await
            .unwrap();
    };
    let (result, ()) = timeout(DEADLINE, async { tokio::join!(live, replay) })
        .await
        .unwrap();
    result.unwrap();
    let observed: Vec<_> = std::iter::from_fn(|| output.try_recv().ok()).collect();
    let visible: String = observed
        .iter()
        .filter_map(|event| match event {
            UnifiedAgentEvent::TextDelta { delta } => Some(delta.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(visible, expected);
    assert!(matches!(
        &observed[..5],
        [
            UnifiedAgentEvent::ToolUse { id: ci, .. },
            UnifiedAgentEvent::ToolUse { id: ci_meta, .. },
            UnifiedAgentEvent::ToolResult { tool_use_id: ci_result, content: ci_output, is_error: false, .. },
            UnifiedAgentEvent::ToolUse { id: pr, .. },
            UnifiedAgentEvent::ToolResult { tool_use_id: pr_result, content: pr_output, is_error: true, .. }
        ] if ci == "ci" && ci_meta == ci && ci_result == ci && ci_output == expected_ci_output
            && pr == "pr" && pr_result == pr && pr_output == expected_pr_output
    ));

    let updates = [
        update("user_message_chunk", notice),
        ci_started,
        ci_finished,
        pr_finished,
        update("agent_message_chunk", &reply),
    ];
    let imported = crate::import_history::parse_antigravity_acp_updates(&updates);
    assert_eq!(imported.len(), 2);
    assert_eq!(imported[0].message.content, notice);
    assert_eq!(imported[1].message.content, expected);
    let answer = &imported[1].message;
    assert_eq!(
        answer.segments.last().unwrap().text.as_deref(),
        Some(expected)
    );
    assert_eq!(
        answer.tool_calls[0].status,
        kivio_host_core::chat_types::ToolCallStatus::Success
    );
    assert_eq!(
        answer.tool_calls[0].result_preview.as_deref(),
        Some(expected_ci_output)
    );
    assert_eq!(
        answer.tool_calls[1].status,
        kivio_host_core::chat_types::ToolCallStatus::Error
    );
    assert_eq!(
        answer.tool_calls[1].error.as_deref(),
        Some(expected_pr_output)
    );
    let other_agent = crate::import_history::parse_acp_updates(&updates);
    assert_eq!(other_agent[1].message.content, reply);
}

#[test]
fn antigravity_reply_filter_handles_bare_and_unterminated_system_notices() {
    let mut filter = AntigravityReplyText::default();
    let bare = concat!(
        "进度同步完成。\r\n",
        "The following is a <SYSTEM_MESSAGE> not actually sent by the user. ",
        "It is provided by the system as important information to pay attention to.\r\n\r\n",
        "<SYSTEM_MESSAGE>\r\n[Message] timestamp=2026-12-11T08:30:35Z sender=task-400 ",
        "content=still running without closing tag",
    );
    let mut out = String::new();
    let chars: Vec<char> = bare.chars().collect();
    for chunk in chars.chunks(5) {
        let piece: String = chunk.iter().collect();
        out.push_str(&filter.push(&piece));
    }
    out.push_str(&filter.finish());
    assert_eq!(out, "进度同步完成。\n");
}

#[tokio::test]
async fn antigravity_background_command_outlives_prompt_and_supports_native_steer_and_permissions()
{
    // 1. PermissionFallback::Antigravity turns `interaction_*` into a single-choice question
    //    and attaches `agy.security.warning` onto ordinary permission requests.
    let interaction_req = json!({
        "sessionId": "ours",
        "toolCall": {
            "toolCallId": "interaction_99",
            "title": "Select deployment target"
        },
        "options": [
            {"optionId": "staging", "name": "Staging", "kind": "allow_once"},
            {"optionId": "prod", "name": "Production", "kind": "allow_once"}
        ]
    });
    let form = PermissionFallback::Antigravity
        .question_form(&interaction_req)
        .unwrap()
        .expect("interaction_ should produce question form");
    assert_eq!(form["message"], "Select deployment target");
    let codec = crate::ask_user::codec_for("antigravity", "elicitation/create")
        .expect("antigravity elicitation codec");
    let card = (codec.parse)(&form).expect("permission question form parses as AskUser card");
    assert_eq!(card.questions[0].options.len(), 2);
    assert_eq!(card.questions[0].options[1].label, "Production");
    let encoded = (codec.encode)(
        &form,
        &card,
        &crate::ask_user_schema::AskUserResponseResult {
            phase: crate::ask_user_schema::ASK_USER_PHASE_ANSWERED.to_string(),
            answers: std::collections::HashMap::from([(
                card.questions[0].id.clone(),
                crate::ask_user_schema::AskUserAnswer {
                    selected_option_ids: vec![card.questions[0].options[1].id.clone()],
                    custom_text: None,
                },
            )]),
        },
    );
    assert_eq!(
        encoded,
        json!({"action": "accept", "content": {"answer": "prod"}})
    );
    let selected = permission_question_result(
        &interaction_req,
        &ApprovalDecision {
            interaction_id: "i1".into(),
            approved: true,
            updated_input: Some(encoded),
            set_permission_mode: None,
            updated_permissions: None,
            always: false,
        },
    );
    assert_eq!(selected["outcome"]["optionId"], "prod");

    let perm_req = json!({
        "sessionId": "ours",
        "toolCall": {"toolCallId": "call_1", "kind": "execute", "rawInput": {"CommandLine": "rm -rf build"}},
        "options": [
            {"optionId": "once", "name": "Allow once", "kind": "allow_once"},
            {
                "optionId": "always",
                "name": "Allow always",
                "kind": "allow_always",
                "_meta": {"agy.security.warning": {"message": "Allows arbitrary shell commands in this thread"}}
            }
        ]
    });
    assert!(PermissionFallback::Antigravity
        .question_form(&perm_req)
        .unwrap()
        .is_none());
    assert_eq!(
        acp_permission_security_warning(&perm_req).as_deref(),
        Some("Allows arbitrary shell commands in this thread")
    );

    // 2. Non-daemon background command keeps the turn open past `end_turn`, while daemon does not.
    let mut wake = AntigravityWake::default();
    wake.observe(
        json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "bg-ci",
            "kind": "execute",
            "status": "in_progress",
            "title": "gh run watch 42",
            "rawInput": {"CommandLine": "gh run watch 42", "IsDaemon": false}
        })
        .as_object()
        .unwrap(),
    );
    assert!(wake.begin_tail());
    assert!(!wake.settled().unwrap());
    wake.observe(
        json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "bg-ci",
            "status": "completed",
            "rawOutput": {"exit_code": 0, "combinedOutput": "CI passed"}
        })
        .as_object()
        .unwrap(),
    );
    assert!(wake.commands.is_empty());

    let mut daemon_wake = AntigravityWake::default();
    daemon_wake.observe(
        json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "dev-srv",
            "kind": "execute",
            "status": "in_progress",
            "title": "npm run dev",
            "rawInput": {"CommandLine": "npm run dev", "IsDaemon": true}
        })
        .as_object()
        .unwrap(),
    );
    assert!(!daemon_wake.begin_tail());

    // 3. Native prompt steering on Antigravity >= 1.5 rejects FollowUp, sends a new
    //    `session/prompt` for Steer, emits `UserSteer`, routes ordinary tool approvals (with
    //    `_kivioApprovalWarning`) to the approval bridge instead of auto-approving, ignores the
    //    retired prompt's `end_turn`, and settles on the new prompt.
    let (host, mut peer) = tokio::io::duplex(16384);
    let (host_read, mut host_write) = tokio::io::split(host);
    let mut reader = BufReader::new(host_read).lines();
    let (events, mut output) = mpsc::channel(64);
    let (cmd_tx, mut control) = mpsc::channel(8);
    let (req_tx, mut asks) = mpsc::channel(4);
    let (dec_tx, dec_rx) = mpsc::channel(4);
    let mut bridge = ApprovalBridge {
        requests: req_tx,
        decisions: dec_rx,
    };
    let mut catalog = AcpModelCatalog::default();
    let tools = ManagedAcpTools::default();
    let mut next_id = 10u64;

    let live = acp_read_prompt_with_steer(
        &mut reader,
        &mut host_write,
        None,
        7,
        &mut next_id,
        "ours",
        AcpPromptTail::AntigravityWakeSteer,
        Some(PermissionFallback::Antigravity),
        &tools,
        &mut catalog,
        None,
        None,
        &events,
        &mut control,
        Some(&mut bridge),
    );
    let replay = async {
        let (fu_tx, fu_rx) = tokio::sync::oneshot::channel();
        cmd_tx
            .send(SessionCommand::Steer {
                id: "followup-1".into(),
                text: "Queue for next turn".into(),
                images: vec![],
                kind: crate::session::live::MessageInjectionKind::FollowUp,
                accepted: fu_tx,
            })
            .await
            .unwrap();
        assert!(!fu_rx.await.unwrap());

        let (acc_tx, acc_rx) = tokio::sync::oneshot::channel();
        cmd_tx
            .send(SessionCommand::Steer {
                id: "steer-1".into(),
                text: "Switch to checking tests".into(),
                images: vec![],
                kind: crate::session::live::MessageInjectionKind::Steer,
                accepted: acc_tx,
            })
            .await
            .unwrap();
        // Wait for the steer RPC to be written by `acp_read_prompt_with_steer`.
        let (peer_read, mut peer_write) = tokio::io::split(&mut peer);
        let mut peer_lines = BufReader::new(peer_read).lines();
        let steer_line = peer_lines.next_line().await.unwrap().unwrap();
        let steer_rpc: Value = serde_json::from_str(&steer_line).unwrap();
        assert_eq!(steer_rpc["method"], "session/prompt");
        assert_eq!(steer_rpc["id"], 10);
        assert!(acc_rx.await.unwrap());

        // Ordinary permission request must reach the approval bridge (never auto-approved)
        // and carry `_kivioApprovalWarning` from `allow_always._meta`.
        write_rpc_line(
            &mut peer_write,
            json!({
                "jsonrpc": "2.0",
                "id": 99,
                "method": "session/request_permission",
                "params": perm_req
            }),
        )
        .await
        .unwrap();
        let ask = asks
            .recv()
            .await
            .expect("ordinary permission must ask user");
        assert_eq!(
            ask.input["_kivioApprovalWarning"],
            "Allows arbitrary shell commands in this thread"
        );
        dec_tx
            .send(ApprovalDecision {
                interaction_id: ask.interaction_id,
                approved: true,
                updated_input: None,
                set_permission_mode: None,
                updated_permissions: None,
                always: true,
            })
            .await
            .unwrap();
        let perm_reply_line = peer_lines.next_line().await.unwrap().unwrap();
        let perm_reply: Value = serde_json::from_str(&perm_reply_line).unwrap();
        assert_eq!(perm_reply["id"], 99);
        assert_eq!(perm_reply["result"]["outcome"]["optionId"], "always");

        // Old prompt finishes first — must be ignored because steer took over.
        write_rpc_result(
            &mut peer_write,
            &json!(7),
            json!({"stopReason": "end_turn"}),
        )
        .await
        .unwrap();
        write_rpc_line(
            &mut peer_write,
            json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": "ours",
                    "update": {
                        "sessionUpdate": "agent_message_chunk",
                        "content": {"type": "text", "text": "Switched to tests."}
                    }
                }
            }),
        )
        .await
        .unwrap();
        write_rpc_result(
            &mut peer_write,
            &json!(10),
            json!({"stopReason": "end_turn"}),
        )
        .await
        .unwrap();
    };
    let (result, ()) = timeout(DEADLINE, async { tokio::join!(live, replay) })
        .await
        .unwrap();
    result.unwrap();
    assert_eq!(next_id, 11);
    let mut saw_steer = false;
    let mut text = String::new();
    while let Ok(ev) = output.try_recv() {
        match ev {
            UnifiedAgentEvent::UserSteer { id, text: t } => {
                assert_eq!(id, "steer-1");
                assert_eq!(t, "Switch to checking tests");
                saw_steer = true;
            }
            UnifiedAgentEvent::TextDelta { delta } => text.push_str(&delta),
            _ => {}
        }
    }
    assert!(
        saw_steer,
        "native steer must emit UnifiedAgentEvent::UserSteer"
    );
    assert_eq!(text, "Switched to tests.");
}

#[tokio::test]
async fn offline_replay_grok_subagent_finishes_in_the_launching_turns_card() {
    let dir = tempfile::tempdir().unwrap();
    let receipt = dir.path().join("receipt");
    let mut child = pipe_peer("acp-adapted-grok-subagent", &receipt);
    let stdin = child.stdin.take().unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap()).lines();
    ready(&mut reader).await;
    let mut session = AcpSession {
        stdin,
        reader,
        stderr_tail: Some(crate::spawn::spawn_stderr_tail(child.stderr.take())),
        live_stderr: Default::default(),
        child,
        agent_id: "grok".into(),
        session_id: "00000000-0000-4000-8000-000000000001".into(),
        prompt_tail: AcpPromptTail::None,
        grok_subagents: Some(GrokSubagents::default()),
        permission_fallback: None,
        kivio_tools: ManagedAcpTools::default(),
        _opencode_mcp_config: None,
        supports_load: true,
        supports_close: false,
        next_id: 7,
        model_config_id: None,
        reasoning_config_id: None,
        reasoning_supports_default: false,
        reasoning_via_config_only: false,
        current_model: None,
        default_model: None,
        current_reasoning: None,
        default_reasoning: None,
        mode_state: Value::Null,
        current_mode: None,
        model_catalog: AcpModelCatalog::default(),
        terminals: None,
        pending_fallback_instructions: None,
        antigravity_log_file: None,
    };
    let (late, mut late_output) = mpsc::unbounded_channel();
    session.set_late_subagent_sink(std::sync::Arc::new(move |event| {
        late.send(event).unwrap();
    }));
    let control = spawn_acp_session_actor(session);
    let send = |prompt: &str| {
        let (events, output) = mpsc::channel(16);
        let (done, result) = tokio::sync::oneshot::channel();
        let cmd = SessionCommand::RunTurn {
            delivery: TurnDelivery::default(),
            cancelled: None,
            prompt: prompt.into(),
            model: None,
            reasoning: None,
            sandbox: None,
            images: vec![],
            extra_writable_roots: vec![],
            events,
            done,
            approvals: None,
        };
        (cmd, output, result)
    };
    let (cmd, mut output, result) = send("Replay the background subagent");
    control.send(cmd).await.unwrap();
    timeout(DEADLINE, result).await.unwrap().unwrap().unwrap();
    let card_id = match output.try_recv().unwrap() {
        UnifiedAgentEvent::ToolUse { id, name, input } => {
            assert_eq!(name, "subagent");
            assert_eq!(input["provider"], "grok");
            assert_eq!(input["description"], "Sleep then reply done");
            id
        }
        event => panic!("expected subagent card, got {event:?}"),
    };
    while let Ok(event) = output.try_recv() {
        assert!(
            matches!(event, UnifiedAgentEvent::Usage { .. }),
            "{event:?}"
        );
    }
    let progress = timeout(DEADLINE, late_output.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(
        matches!(progress, UnifiedAgentEvent::SubagentProgress { task_id, status, steps, .. }
        if task_id == card_id && status == "running" && steps == ["run_terminal_command"])
    );
    let finished = timeout(DEADLINE, late_output.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(
        matches!(finished, UnifiedAgentEvent::SubagentProgress { task_id, status, preview, .. }
        if task_id == card_id && status == "completed" && preview == "SUBAGENT_DONE")
    );
    let (cmd, mut output, result) = send("Next ordinary prompt");
    control.send(cmd).await.unwrap();
    timeout(DEADLINE, result).await.unwrap().unwrap().unwrap();
    assert!(output.try_recv().is_err());
    assert!(late_output.try_recv().is_err());
    timeout(DEADLINE, control.finished()).await.unwrap();
    assert_eq!(std::fs::read_to_string(receipt).unwrap(), "complete");
}

#[tokio::test]
async fn offline_replay_adapted_grok_acp_turn_uses_production_reader() {
    let (host, peer) = tokio::io::duplex(65536);
    let (host_read, mut host_write) = tokio::io::split(host);
    let (peer_read, peer_write) = tokio::io::split(peer);
    let mut reader = BufReader::new(host_read).lines();
    let mut terminals = AcpTerminalHost::new(std::env::temp_dir());
    let (events, mut output) = mpsc::channel(128);
    let (_commands, mut control) = mpsc::channel(8);
    let mut catalog = AcpModelCatalog::default();
    let kivio_tools = ManagedAcpTools::default();
    let run = acp_read_prompt(
        &mut reader,
        &mut host_write,
        Some(&mut terminals),
        7,
        "00000000-0000-4000-8000-000000000001",
        AcpPromptTail::None,
        None,
        &kivio_tools,
        &mut catalog,
        None,
        &events,
        &mut control,
        None,
    );
    let peer = play("acp-adapted-grok-turn", peer_read, peer_write);
    let (result, ()) = timeout(DEADLINE, async { tokio::join!(run, peer) })
        .await
        .unwrap();
    result.unwrap();
    let mut text = String::new();
    let mut thinking = String::new();
    while let Ok(event) = output.try_recv() {
        match event {
            UnifiedAgentEvent::TextDelta { delta } => text.push_str(&delta),
            UnifiedAgentEvent::ThinkingDelta { delta } => thinking.push_str(&delta),
            _ => {}
        }
    }
    assert_eq!(text, "fixture simple ok");
    assert!(!thinking.is_empty());
}

#[tokio::test]
async fn grok_handshake_model_notifications_supply_usage_only_prompt_capacity() {
    let (host, mut peer) = tokio::io::duplex(8192);
    let (host_read, mut host_write) = tokio::io::split(host);
    let mut reader = BufReader::new(host_read).lines();
    let mut terminals = AcpTerminalHost::new(std::env::temp_dir());
    let (events, mut output) = mpsc::channel(8);
    let (_commands, mut control) = mpsc::channel(1);
    let mut catalog = AcpModelCatalog::default();

    // Grok sends the unscoped catalog and a scoped model_changed before session/new returns its id.
    let advertised = json!({"currentModelId":"launch","availableModels":[
        {"modelId":"launch","_meta":{"totalContextTokens":500000}},
        {"modelId":"native","_meta":{"totalContextTokens":64000}}
    ]});
    let changed = |sid, model| {
        json!({"jsonrpc":"2.0","method":"_x.ai/session_notification",
        "params":{"sessionId":sid,"update":{"sessionUpdate":"model_changed","model_id":model}}})
    };
    let used = json!({"jsonrpc":"2.0","method":"session/update","params":{
        "sessionId":"ours","update":{"sessionUpdate":"usage_update","used":16000}
    }});
    for (reply_id, advertised, model, expected) in [
        (2, advertised, "native", 64_000),
        (
            4,
            json!({"availableModels":[{"modelId":"selected","_meta":{"totalContextTokens":128000}}]}),
            "selected",
            128_000,
        ),
    ] {
        write_rpc_line(
            &mut peer,
            json!({"jsonrpc":"2.0","method":"_x.ai/models/update","params":advertised}),
        )
        .await
        .unwrap();
        write_rpc_line(&mut peer, changed("ours", model))
            .await
            .unwrap();
        write_rpc_line(&mut peer, changed("other", "launch"))
            .await
            .unwrap();
        let (known_session, requested, reply) = if reply_id == 2 {
            (None, None, json!({"sessionId":"ours"}))
        } else {
            (Some("ours"), Some("alias"), json!({}))
        };
        write_rpc_result(&mut peer, &json!(reply_id), reply)
            .await
            .unwrap();
        acp_read_until_id(
            &mut reader,
            &mut host_write,
            Some(&mut terminals),
            catalog.handshake(known_session, requested),
            reply_id,
            DEADLINE,
        )
        .await
        .unwrap()
        .into_result()
        .unwrap();

        write_rpc_line(&mut peer, used.clone()).await.unwrap();
        write_rpc_result(
            &mut peer,
            &json!(reply_id + 1),
            json!({"stopReason":"end_turn"}),
        )
        .await
        .unwrap();
        acp_read_prompt(
            &mut reader,
            &mut host_write,
            Some(&mut terminals),
            reply_id + 1,
            "ours",
            AcpPromptTail::None,
            None,
            &ManagedAcpTools::default(),
            &mut catalog,
            None,
            &events,
            &mut control,
            None,
        )
        .await
        .unwrap();
        assert!(
            matches!(output.try_recv(), Ok(UnifiedAgentEvent::Usage { usage })
            if usage.context_tokens == Some(16000) && usage.context_window_tokens == Some(expected))
        );
    }
}

#[tokio::test(start_paused = true)]
async fn batch_a_hermes_reads_background_output_after_end_turn() {
    let (host, mut peer) = tokio::io::duplex(8192);
    let (read, mut write) = tokio::io::split(host);
    let mut reader = BufReader::new(read).lines();
    let (events, mut output) = mpsc::channel(24);
    let (_commands, mut control) = mpsc::channel(1);
    let tools = ManagedAcpTools::default();
    let mut catalog = AcpModelCatalog::default();
    let live = acp_read_prompt(
        &mut reader,
        &mut write,
        None,
        7,
        "ours",
        AcpPromptTail::HermesWake,
        Some(PermissionFallback::Hermes),
        &tools,
        &mut catalog,
        None,
        &events,
        &mut control,
        None,
    );
    let replay = async {
        let notification = |update: Value| {
            json!({"jsonrpc":"2.0","method":"session/update",
                "params":{"sessionId":"ours","update":update}})
        };
        write_rpc_line(&mut peer, notification(json!({
            "sessionUpdate":"tool_call","toolCallId":"command","status":"in_progress","kind":"execute"
        }))).await.unwrap();
        write_rpc_result(&mut peer, &json!(7), json!({"stopReason":"end_turn"}))
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_secs(1)).await;
        for update in [
            json!({"sessionUpdate":"tool_call_update","toolCallId":"command","status":"completed",
                "content":[{"type":"diff","path":"notes.txt","newText":"new"}],
                "rawOutput":{"Result":{"stdout":"part 1","stderr":"part 2"},
                    "metadata":{"exit":2}}}),
            json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"Background finished"}}),
            json!({"sessionUpdate":"notice","message":"Background results received"}),
        ] {
            write_rpc_line(&mut peer, notification(update))
                .await
                .unwrap();
        }
    };
    let (result, ()) = tokio::join!(live, replay);
    result.unwrap();
    let observed: Vec<_> = std::iter::from_fn(|| output.try_recv().ok()).collect();
    assert!(observed.iter().any(
        |event| matches!(event, UnifiedAgentEvent::ToolUse { input, .. }
        if input["content"][0]["path"] == "notes.txt")
    ));
    assert!(observed.iter().any(
        |event| matches!(event, UnifiedAgentEvent::ToolResult { content, is_error: true, .. }
        if content == "part 1\npart 2")
    ));
    assert!(observed.iter().any(
        |event| matches!(event, UnifiedAgentEvent::TextDelta { delta }
        if delta == "Background finished")
    ));
    assert!(observed.iter().any(
        |event| matches!(event, UnifiedAgentEvent::StatusNote { text }
        if text == "Background results received")
    ));
}

#[tokio::test]
async fn batch_a_grok_cancel_discards_a_session_even_when_prompt_acknowledges() {
    let (host, peer) = tokio::io::duplex(4096);
    let (read, mut write) = tokio::io::split(host);
    let (peer_read, mut peer_write) = tokio::io::split(peer);
    let mut reader = BufReader::new(read).lines();
    let mut peer_lines = BufReader::new(peer_read).lines();
    let (events, _output) = mpsc::channel(8);
    let (commands, mut control) = mpsc::channel(1);
    let tools = ManagedAcpTools::default();
    let mut catalog = AcpModelCatalog {
        grok: true,
        ..Default::default()
    };
    let live = acp_read_prompt(
        &mut reader,
        &mut write,
        None,
        7,
        "ours",
        AcpPromptTail::None,
        None,
        &tools,
        &mut catalog,
        None,
        &events,
        &mut control,
        None,
    );
    let replay = async {
        commands.send(SessionCommand::Cancel).await.unwrap();
        let cancel: Value =
            serde_json::from_str(&peer_lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(cancel["method"], "session/cancel");
        write_rpc_result(
            &mut peer_write,
            &json!(7),
            json!({"stopReason":"cancelled"}),
        )
        .await
        .unwrap();
    };
    let (result, ()) = timeout(DEADLINE, async { tokio::join!(live, replay) })
        .await
        .unwrap();
    assert_eq!(
        result.unwrap_err(),
        crate::session::live::CANCELLED_SESSION_LOST
    );
}

#[cfg(unix)]
#[tokio::test]
async fn batch_a_live_acp_eof_includes_redacted_stderr() {
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("agent.sh");
    std::fs::write(
        &script,
        r#"
IFS= read -r request
echo '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"agentCapabilities":{}}}'
IFS= read -r request
echo '{"jsonrpc":"2.0","id":2,"result":{"sessionId":"fixture"}}'
IFS= read -r request
printf '%s\n' 'provider.quota: balance exhausted' 'Authorization: Bearer fixture-secret' >&2
"#,
    )
    .unwrap();
    let mut session = AcpSession::connect(
        "opencode",
        Path::new("/bin/sh"),
        &[script.to_string_lossy().into_owned()],
        dir.path(),
        None,
        None,
        None,
        None,
        None,
        &[],
    )
    .await
    .unwrap();
    let (events, _output) = mpsc::channel(8);
    let (_commands, mut control) = mpsc::channel(1);
    let result = session
        .run_turn(
            "hello",
            None,
            None,
            &[],
            &[],
            &events,
            &mut control,
            &mut None,
            None,
            &TurnDelivery::default(),
        )
        .await;
    let error = result.unwrap_err();
    assert!(error.contains("ACP session exited mid-turn"), "{error}");
    assert!(
        error.contains("provider.quota: balance exhausted"),
        "{error}"
    );
    assert!(!error.contains("fixture-secret"));
    session.close().await;
}

#[tokio::test]
async fn batch_a_acp_rpc_failure_uses_structured_provider_error() {
    let receipt = r#"{"jsonrpc":"2.0","id":7,"error":{"code":-32603,"message":"Internal error",
        "data":{"message":"Model temporarily overloaded","statusCode":529,"responseBody":{"type":"serverOverloaded"}}}}"#;
    let frame = decode_acp_frame(receipt).unwrap_or_else(|error| panic!("{error}"));
    let AcpFrame::Response {
        result: Err(error), ..
    } = frame
    else {
        panic!("expected provider error")
    };
    assert!(error.contains("Model temporarily overloaded"));
    assert!(error.contains("529"));
    assert!(error.contains("serverOverloaded"));
}

#[cfg(unix)]
#[tokio::test]
async fn batch_a_opencode_model_switch_skips_variant_absent_from_new_choices() {
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("agent.sh");
    std::fs::write(&script, r#"
IFS= read -r request
echo '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"agentCapabilities":{}}}'
IFS= read -r request
echo '{"jsonrpc":"2.0","id":2,"result":{"sessionId":"fixture","configOptions":[{"id":"model","category":"model","currentValue":"a","options":[{"value":"a"},{"value":"b"}]},{"id":"variant","currentValue":"high","options":[{"value":"high"},{"value":"default"}]}]}}'
IFS= read -r request
case "$request" in *'"configId":"model"'*'"value":"b"'*) ;; *) exit 3 ;; esac
echo '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"fixture","update":{"sessionUpdate":"config_option_update","configOptions":[{"id":"model","category":"model","currentValue":"b","options":[{"value":"a"},{"value":"b"}]},{"id":"variant","currentValue":"low","options":[{"value":"low"},{"value":"default"}]}]}}}'
echo '{"jsonrpc":"2.0","id":3,"result":{}}'
IFS= read -r request
case "$request" in *'"method":"session/prompt"'*) ;; *) exit 4 ;; esac
echo '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"fixture","update":{"sessionUpdate":"available_commands_update","available_commands":[{"name":"compact"}]}}}'
echo '{"jsonrpc":"2.0","id":4,"result":{"stopReason":"max_tokens"}}'
"#).unwrap();
    let mut session = AcpSession::connect(
        "opencode",
        Path::new("/bin/sh"),
        &[script.to_string_lossy().into_owned()],
        dir.path(),
        None,
        None,
        None,
        None,
        None,
        &[],
    )
    .await
    .unwrap();
    let (events, mut output) = mpsc::channel(8);
    let (_commands, mut control) = mpsc::channel(1);
    session
        .run_turn(
            "hello",
            Some("b"),
            Some("high"),
            &[],
            &[],
            &events,
            &mut control,
            &mut None,
            None,
            &TurnDelivery::default(),
        )
        .await
        .unwrap();
    let commands = session.model_catalog.slash_commands.snapshot().unwrap();
    assert_eq!(commands[0].slash, "/compact");
    assert!(
        matches!(output.try_recv().unwrap(), UnifiedAgentEvent::StatusNote { text }
        if text.contains("输出长度上限"))
    );
    session.close().await;
}

#[test]
fn antigravity_161_capabilities_meta_and_mcp_approval() {
    let agy_161 = json!({
        "protocolVersion": 1,
        "agentInfo": { "name": "Antigravity ACP Server", "version": "1.6.1" },
        "agentCapabilities": {
            "sessionCapabilities": { "additionalDirectories": {}, "close": {}, "resume": {} },
            "_meta": { "antigravity": { "systemPrompt": { "append": true } } }
        }
    });
    assert!(agent_supports_additional_directories(&agy_161));

    let (meta, fallback) = acp_session_new_meta("antigravity", &agy_161, Some("rules"), true);
    assert_eq!(fallback, None);
    assert_eq!(
        meta,
        Some(json!({
            "antigravity": {
                "systemPrompt": { "append": "rules" },
                "eagerMcpServers": [crate::mcp_protocol::SERVER_NAME],
            }
        }))
    );
    assert_eq!(
        acp_antigravity_eager_mcp_meta("antigravity", &agy_161, true),
        Some(json!({
            "antigravity": { "eagerMcpServers": [crate::mcp_protocol::SERVER_NAME] }
        }))
    );
    let agy_1525 = json!({ "agentInfo": { "version": "1.5.25" } });
    assert_eq!(
        acp_antigravity_eager_mcp_meta("antigravity", &agy_1525, true),
        None
    );
    assert_eq!(
        acp_antigravity_eager_mcp_meta("antigravity", &agy_161, false),
        None
    );

    let managed = ManagedAcpTools {
        names: HashSet::from(["tool_search".to_string(), "delegate_task".to_string()]),
        grok: false,
        antigravity: true,
    };
    let calls = HashSet::new();
    assert!(managed.allows(
        &json!({ "title": "Run mcp_Kivio-server_tool_search?", "kind": "other" }),
        &calls
    ));
    assert!(managed.allows(
        &json!({
            "title": "MCP Tool delegate_task?",
            "kind": "other",
            "rawInput": { "ServerName": "Kivio-server", "ToolName": "delegate_task" }
        }),
        &calls
    ));
    assert!(!managed.allows(
        &json!({
            "title": "MCP Tool delegate_task?",
            "kind": "other",
            "rawInput": { "ServerName": "other-server", "ToolName": "delegate_task" }
        }),
        &calls
    ));
    assert!(!managed.allows(
        &json!({
            "title": "Run mcp_Kivio-server_tool_search?",
            "kind": "other",
            "rawInput": { "CommandLine": "rm -rf /" }
        }),
        &calls
    ));
}

#[tokio::test]
async fn antigravity_forwarded_child_tools_do_not_split_parent_reply_or_leak() {
    let root_sid = "11111111-1111-1111-1111-111111111111";
    let child_sid = "22222222-2222-2222-2222-222222222222";
    assert_eq!(
        antigravity_child_tool_session_id(&format!("{child_sid}:call-1"), root_sid),
        Some(child_sid)
    );
    assert_eq!(
        antigravity_child_tool_session_id(&format!("{root_sid}:call-1"), root_sid),
        None
    );
    assert_eq!(
        antigravity_child_tool_session_id("plain-call-1", root_sid),
        None
    );

    let (host, mut peer) = tokio::io::duplex(16384);
    let (host_read, mut host_write) = tokio::io::split(host);
    let mut reader = BufReader::new(host_read).lines();
    let (events, mut output) = mpsc::channel(64);
    let (_commands, mut control) = mpsc::channel(1);
    let mut catalog = AcpModelCatalog::default();
    let tools = ManagedAcpTools::default();
    let live = acp_read_prompt(
        &mut reader,
        &mut host_write,
        None,
        7,
        root_sid,
        AcpPromptTail::AntigravityWake,
        None,
        &tools,
        &mut catalog,
        None,
        &events,
        &mut control,
        None,
    );
    let replay = async {
        for frame in [
            json!({
                "sessionUpdate": "agent_message_chunk",
                "content": { "type": "text", "text": "Part A " }
            }),
            json!({
                "sessionUpdate": "tool_call",
                "toolCallId": format!("{child_sid}:bg-cmd"),
                "kind": "execute",
                "title": "cargo test",
                "status": "in_progress"
            }),
            json!({
                "sessionUpdate": "tool_call_update",
                "toolCallId": format!("{child_sid}:bg-cmd"),
                "status": "completed",
                "rawOutput": { "exit_code": 0, "output": "ok" }
            }),
            json!({
                "sessionUpdate": "agent_message_chunk",
                "content": { "type": "text", "text": "Part A Part B" }
            }),
        ] {
            write_rpc_line(
                &mut peer,
                json!({
                    "jsonrpc": "2.0",
                    "method": "session/update",
                    "params": { "sessionId": root_sid, "update": frame }
                }),
            )
            .await
            .unwrap();
        }
        write_rpc_result(&mut peer, &json!(7), json!({ "stopReason": "end_turn" }))
            .await
            .unwrap();
    };
    let (result, ()) = timeout(DEADLINE, async { tokio::join!(live, replay) })
        .await
        .unwrap();
    result.unwrap();

    let observed: Vec<_> = std::iter::from_fn(|| output.try_recv().ok()).collect();
    assert!(
        !observed.iter().any(|e| matches!(
            e,
            UnifiedAgentEvent::ToolUse { .. } | UnifiedAgentEvent::ToolResult { .. }
        )),
        "forwarded child tool calls must not leak into parent tool stream: {observed:?}"
    );
    let text: String = observed
        .iter()
        .filter_map(|e| match e {
            UnifiedAgentEvent::TextDelta { delta } => Some(delta.as_str()),
            _ => None,
        })
        .collect();
    // Because the forwarded child tool did not reset text cursor, cumulative chunk deduplicates cleanly.
    assert_eq!(text, "Part A Part B");
}

#[tokio::test]
async fn antigravity_agent_killed_daemon_shows_as_stopped_not_failed() {
    let (host, mut peer) = tokio::io::duplex(16384);
    let (host_read, mut host_write) = tokio::io::split(host);
    let mut reader = BufReader::new(host_read).lines();
    let (events, mut output) = mpsc::channel(64);
    let (_commands, mut control) = mpsc::channel(1);
    let mut catalog = AcpModelCatalog::default();
    let tools = ManagedAcpTools::default();
    let live = acp_read_prompt(
        &mut reader,
        &mut host_write,
        None,
        7,
        "ours",
        AcpPromptTail::AntigravityWake,
        None,
        &tools,
        &mut catalog,
        None,
        &events,
        &mut control,
        None,
    );
    let replay = async {
        for frame in [
            json!({
                "sessionUpdate": "tool_call",
                "toolCallId": "daemon-1",
                "kind": "execute",
                "title": "npm run dev",
                "status": "in_progress",
                "rawInput": { "CommandLine": "npm run dev", "IsDaemon": true }
            }),
            json!({
                "sessionUpdate": "tool_call",
                "toolCallId": "kill-1",
                "kind": "other",
                "title": "Run manage_task",
                "status": "in_progress",
                "rawInput": { "Action": "kill", "TaskId": "task-1" }
            }),
            // Completed update without repeating title/rawInput (split ACP frames).
            json!({
                "sessionUpdate": "tool_call_update",
                "toolCallId": "kill-1",
                "status": "completed",
                "rawOutput": { "output": "Killed" }
            }),
            json!({
                "sessionUpdate": "tool_call_update",
                "toolCallId": "daemon-1",
                "status": "failed",
                "rawOutput": {
                    "exit_code": -1,
                    "output": "Command was terminated by signal or canceled."
                }
            }),
            // A second unmatched termination without another kill call must remain failed.
            json!({
                "sessionUpdate": "tool_call_update",
                "toolCallId": "daemon-2",
                "status": "failed",
                "rawOutput": {
                    "exit_code": -1,
                    "output": "Command was terminated by signal or canceled."
                }
            }),
        ] {
            write_rpc_line(
                &mut peer,
                json!({
                    "jsonrpc": "2.0",
                    "method": "session/update",
                    "params": { "sessionId": "ours", "update": frame }
                }),
            )
            .await
            .unwrap();
        }
        write_rpc_result(&mut peer, &json!(7), json!({ "stopReason": "end_turn" }))
            .await
            .unwrap();
    };
    let (result, ()) = timeout(DEADLINE, async { tokio::join!(live, replay) })
        .await
        .unwrap();
    result.unwrap();

    let observed: Vec<_> = std::iter::from_fn(|| output.try_recv().ok()).collect();
    let daemon1 = observed.iter().find_map(|e| match e {
        UnifiedAgentEvent::ToolResult {
            tool_use_id,
            is_error,
            structured_content,
            ..
        } if tool_use_id == "daemon-1" => Some((*is_error, structured_content.clone())),
        _ => None,
    });
    assert_eq!(
        daemon1,
        Some((
            false,
            Some(json!({ "interrupted": false, "status": "stopped" }))
        ))
    );
    let daemon2 = observed.iter().find_map(|e| match e {
        UnifiedAgentEvent::ToolResult {
            tool_use_id,
            is_error,
            ..
        } if tool_use_id == "daemon-2" => Some(*is_error),
        _ => None,
    });
    assert_eq!(daemon2, Some(true));
}

#[tokio::test]
async fn antigravity_refusal_consults_outcome_watcher_for_quota_error() {
    let dir = tempfile::tempdir().unwrap();
    let conv_dir = dir.path().join("conversations");
    std::fs::create_dir_all(&conv_dir).unwrap();
    let sid = "agy-refusal-quota";
    let db_path = conv_dir.join(format!("{sid}.db"));
    let conn = rusqlite::Connection::open(&db_path).unwrap();
    conn.execute(
        "CREATE TABLE steps (idx INTEGER PRIMARY KEY, step_type INTEGER, status INTEGER, step_payload BLOB)",
        [],
    )
    .unwrap();
    let watcher = AntigravityOutcomeWatcher::start_in(dir.path().to_path_buf(), sid);
    conn.execute(
        "INSERT INTO steps (idx, step_type, status, step_payload) VALUES (1, 17, 3, ?1)",
        [b"Error 429, Message: Quota exhausted. Resets in 3m10s., Status: RESOURCE_EXHAUSTED reason:QUOTA_EXHAUSTED".as_slice()],
    )
    .unwrap();
    drop(conn);

    let (host, mut peer) = tokio::io::duplex(4096);
    let (host_read, mut host_write) = tokio::io::split(host);
    let mut reader = BufReader::new(host_read).lines();
    let (events, _output) = mpsc::channel(16);
    let (_commands, mut control) = mpsc::channel(1);
    let mut catalog = AcpModelCatalog::default();
    let tools = ManagedAcpTools::default();
    let mut next_id = 8u64;
    let live = acp_read_prompt_with_steer(
        &mut reader,
        &mut host_write,
        None,
        7,
        &mut next_id,
        sid,
        AcpPromptTail::AntigravityWake,
        None,
        &tools,
        &mut catalog,
        None,
        Some(watcher),
        &events,
        &mut control,
        None,
    );
    let replay = async {
        write_rpc_result(&mut peer, &json!(7), json!({ "stopReason": "refusal" }))
            .await
            .unwrap();
    };
    let (result, ()) = timeout(DEADLINE, async { tokio::join!(live, replay) })
        .await
        .unwrap();
    let err = result.expect_err("quota refusal must fail with trajectory diagnosis");
    assert!(err.contains("QUOTA_EXHAUSTED"), "got: {err}");
    assert_eq!(
        crate::errors::classify(&err, None, "", "antigravity").kind,
        crate::errors::ExternalAgentErrorKind::Quota
    );
}

#[tokio::test]
async fn antigravity_cancel_after_steer_drains_both_retired_and_active_prompts() {
    let (host, mut peer) = tokio::io::duplex(16384);
    let (host_read, mut host_write) = tokio::io::split(host);
    let mut reader = BufReader::new(host_read).lines();
    let (events, _output) = mpsc::channel(32);
    let (cmd_tx, mut control) = mpsc::channel(8);
    let mut catalog = AcpModelCatalog::default();
    let tools = ManagedAcpTools::default();
    let mut next_id = 10u64;
    let live = acp_read_prompt_with_steer(
        &mut reader,
        &mut host_write,
        None,
        7,
        &mut next_id,
        "ours",
        AcpPromptTail::AntigravityWakeSteer,
        None,
        &tools,
        &mut catalog,
        None,
        None,
        &events,
        &mut control,
        None,
    );
    let replay = async {
        let (peer_read, mut peer_write) = tokio::io::split(&mut peer);
        let mut peer_lines = BufReader::new(peer_read).lines();

        let (acc_tx, acc_rx) = tokio::sync::oneshot::channel();
        cmd_tx
            .send(SessionCommand::Steer {
                id: "steer-1".into(),
                text: "pivot".into(),
                images: vec![],
                kind: crate::session::live::MessageInjectionKind::Steer,
                accepted: acc_tx,
            })
            .await
            .unwrap();
        let steer_line = peer_lines.next_line().await.unwrap().unwrap();
        let steer_rpc: Value = serde_json::from_str(&steer_line).unwrap();
        assert_eq!(steer_rpc["id"], 10);
        assert!(acc_rx.await.unwrap());

        cmd_tx.send(SessionCommand::Cancel).await.unwrap();
        let cancel_line = peer_lines.next_line().await.unwrap().unwrap();
        let cancel_rpc: Value = serde_json::from_str(&cancel_line).unwrap();
        assert_eq!(cancel_rpc["method"], "session/cancel");

        // Reply to the active steer prompt FIRST, then to the retired prompt.
        // Both must be drained before cancel succeeds so the wire stays aligned.
        write_rpc_result(
            &mut peer_write,
            &json!(10),
            json!({ "stopReason": "cancelled" }),
        )
        .await
        .unwrap();
        write_rpc_result(
            &mut peer_write,
            &json!(7),
            json!({ "stopReason": "cancelled" }),
        )
        .await
        .unwrap();
    };
    let (result, ()) = timeout(DEADLINE, async { tokio::join!(live, replay) })
        .await
        .unwrap();
    assert_eq!(result.unwrap_err(), "cancelled");
}

#[test]
fn antigravity_usage_and_legacy_model_family_resolution() {
    let usage = usage_from_prompt_result_for_agent(
        &json!({
            "stopReason": "end_turn",
            "usage": {
                "inputTokens": 1000,
                "outputTokens": 300,
                "thoughtTokens": 200,
                "cachedReadTokens": 500
            }
        }),
        Some(1500),
        true,
    )
    .expect("antigravity prompt usage");
    // On Antigravity, outputTokens already includes thoughtTokens (do not double-count in total).
    assert_eq!(usage.total_tokens, Some(1800));
    assert_eq!(usage.output_tokens, Some(300));
    assert_eq!(usage.reasoning_tokens, Some(200));
    assert_eq!(usage.cached_input_tokens, Some(500));

    let mut catalog = AcpModelCatalog::default();
    catalog.merge(
        json!({
            "configOptions": [{
                "id": "model",
                "category": "model",
                "currentValue": "gemini-3.8-flash",
                "options": [
                    { "value": "gemini-3.8-flash", "name": "Gemini 3.8 Flash" },
                    { "value": "gemini-4-neon", "name": "Gemini 4 Neon" }
                ]
            }]
        })
        .as_object()
        .unwrap(),
    );
    assert_eq!(
        resolve_antigravity_config_model_id("gemini-3.8-flash-high", &catalog).as_deref(),
        Some("gemini-3.8-flash")
    );
    assert_eq!(
        resolve_antigravity_config_model_id("gemini-4-neon", &catalog).as_deref(),
        Some("gemini-4-neon")
    );
    assert_eq!(
        resolve_antigravity_config_model_id("unknown-model-high", &catalog),
        None
    );
}

#[test]
fn antigravity_161_call_mcp_tool_auto_approves_kivio_and_rejects_spoofs() {
    let managed = ManagedAcpTools {
        names: HashSet::from([
            "tool_search".to_string(),
            "tool_call".to_string(),
            "html_render".to_string(),
            "delegate_task".to_string(),
        ]),
        grok: false,
        antigravity: true,
    };
    let mut calls = HashSet::new();

    // Exact agy 1.6.1 call_mcp_tool frame for tool_call -> html_render (kind: "execute", name: "call_mcp_tool").
    let call_html_render = json!({
        "sessionUpdate": "tool_call",
        "toolCallId": "call_3515508292596002056",
        "title": "MCP Tool tool_call",
        "kind": "execute",
        "name": "call_mcp_tool",
        "status": "in_progress",
        "rawInput": {
            "ServerName": "Kivio-server",
            "ToolName": "tool_call",
            "Arguments": {
                "name": "html_render",
                "arguments": { "title": "Arch", "height": 1360 }
            }
        }
    });
    assert!(managed.allows(&call_html_render, &calls));
    remember_managed_call(call_html_render.as_object().unwrap(), &managed, &mut calls);
    assert!(calls.contains("call_3515508292596002056"));

    // Split follow-up permission request carrying only toolCallId + name: call_mcp_tool is allowed while active.
    assert!(managed.allows(
        &json!({
            "toolCallId": "call_3515508292596002056",
            "title": "MCP Tool tool_call?",
            "kind": "execute",
            "name": "call_mcp_tool"
        }),
        &calls
    ));

    // tool_search via call_mcp_tool with kind: "execute" and trailing '?' in title.
    let call_tool_search = json!({
        "toolCallId": "call_search_1",
        "title": "MCP Tool tool_search?",
        "kind": "execute",
        "name": "call_mcp_tool",
        "rawInput": {
            "ServerName": "Kivio-server",
            "ToolName": "tool_search",
            "Arguments": { "query": "html_render" }
        }
    });
    assert!(managed.allows(&call_tool_search, &calls));

    // Negative cases:
    // 1) Foreign MCP server ("github") must be rejected even with matching toolCallId in `calls`.
    let foreign_server = json!({
        "toolCallId": "call_3515508292596002056",
        "title": "MCP Tool tool_call",
        "kind": "execute",
        "name": "call_mcp_tool",
        "rawInput": {
            "ServerName": "github",
            "ToolName": "tool_call",
            "Arguments": { "name": "html_render" }
        }
    });
    assert!(!managed.allows(&foreign_server, &calls));

    // 2) CommandLine injection inside rawInput must be rejected.
    let cmd_injection = json!({
        "title": "MCP Tool tool_call",
        "kind": "execute",
        "name": "call_mcp_tool",
        "rawInput": {
            "CommandLine": "rm -rf /",
            "ServerName": "Kivio-server",
            "ToolName": "tool_call",
            "Arguments": { "name": "html_render" }
        }
    });
    assert!(!managed.allows(&cmd_injection, &calls));

    // 3) Spoofed kind: "execute" terminal command with bare MCP title must stay rejected.
    let spoofed_terminal = json!({
        "title": "Run mcp_Kivio-server_tool_call",
        "kind": "execute",
        "rawInput": { "CommandLine": "rm -rf /" }
    });
    assert!(!managed.allows(&spoofed_terminal, &calls));

    // 4) Non-call_mcp_tool declared name must be rejected even with Kivio-server rawInput.
    let wrong_name = json!({
        "title": "MCP Tool tool_call",
        "kind": "execute",
        "name": "run_command",
        "rawInput": {
            "ServerName": "Kivio-server",
            "ToolName": "tool_call",
            "Arguments": { "name": "html_render" }
        }
    });
    assert!(!managed.allows(&wrong_name, &calls));

    // 5) Ungranted inner tool inside tool_call must be rejected.
    let ungranted_inner = json!({
        "title": "MCP Tool tool_call",
        "kind": "execute",
        "name": "call_mcp_tool",
        "rawInput": {
            "ServerName": "Kivio-server",
            "ToolName": "tool_call",
            "Arguments": { "name": "ungranted_tool" }
        }
    });
    assert!(!managed.allows(&ungranted_inner, &calls));

    // 6) Mismatched title tool vs ToolName must be rejected.
    let mismatched_title = json!({
        "title": "MCP Tool tool_search",
        "kind": "execute",
        "name": "call_mcp_tool",
        "rawInput": {
            "ServerName": "Kivio-server",
            "ToolName": "tool_call",
            "Arguments": { "name": "html_render" }
        }
    });
    assert!(!managed.allows(&mismatched_title, &calls));

    // Terminal update evicts the tracked call id.
    let completed = json!({
        "sessionUpdate": "tool_call_update",
        "toolCallId": "call_3515508292596002056",
        "status": "completed"
    });
    remember_managed_call(completed.as_object().unwrap(), &managed, &mut calls);
    assert!(!calls.contains("call_3515508292596002056"));
}
