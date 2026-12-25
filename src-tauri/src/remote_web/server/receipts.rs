//! RPC admission belongs to the host. HTTP/WS disconnects and shell cursor
//! changes alone cannot tell us whether a command took effect.
use super::*;
use crate::kivio_link::shell::{CommandAdmission, CommandTarget, ShellStateStore};
use sha2::{Digest, Sha256};

type RpcResult = Result<(RpcBody, Option<u64>, bool), ApiError>;

fn digest(value: &impl Serialize) -> Result<String, ApiError> {
    let mut hash = Sha256::new();
    serde_json::to_writer(&mut hash, value).map_err(|_| ApiError::internal())?;
    Ok(format!("{:x}", hash.finalize()))
}

fn scoped_key(
    host: &str,
    session: &AuthenticatedEnvironmentSession,
    command_id: &str,
) -> Result<String, ApiError> {
    let origin = if session.is_local_admin() {
        "local-admin".to_string()
    } else if let Some(key) = &session.proof_key_thumbprint {
        format!("dpop:{key}")
    } else {
        format!("session:{}", session.session_id)
    };
    digest(&(host, origin, command_id))
}

fn fingerprint(cmd: &str, args: &Map<String, Value>) -> Result<String, ApiError> {
    // serde_json may be compiled with preserve_order by another dependency.
    let mut sorted = Value::Object(args.clone());
    sorted.sort_all_objects();
    digest(&(cmd, sorted))
}

fn conflict(reason: &str) -> ApiError {
    ApiError(StatusCode::CONFLICT, Value::String(reason.into()))
}

fn target_for(cmd: &str, args: &Map<String, Value>) -> Result<CommandTarget, ApiError> {
    let id = |camel: &str, snake: &str| {
        args.get(camel)
            .or_else(|| args.get(snake))
            .and_then(Value::as_str)
    };
    let mut target = CommandTarget::default();
    match cmd {
        "chat_create_conversation" => {
            target.conversation_id = Some(format!("conv_{}", Uuid::new_v4()));
        }
        "chat_send_message" => {
            let conversation = id("conversationId", "conversation_id")
                .filter(|s| !s.is_empty() && s.len() <= 256 && !s.contains(['/', '\\']))
                .ok_or_else(|| {
                    ApiError(StatusCode::BAD_REQUEST, "Invalid conversation id".into())
                })?;
            target.conversation_id = Some(conversation.to_owned());
            target.message_id = Some(match id("userMessageId", "user_message_id") {
                None => format!("msg_{}", Uuid::new_v4()),
                Some(s)
                    if s.strip_prefix("msg_")
                        .is_some_and(|s| Uuid::parse_str(s).is_ok()) =>
                {
                    s.to_owned()
                }
                _ => {
                    return Err(ApiError(
                        StatusCode::BAD_REQUEST,
                        "Invalid user message id".into(),
                    ))
                }
            });
        }
        _ => {}
    }
    Ok(target)
}

fn unavailable() -> ApiError {
    conflict("提交结果待确认，请刷新原设备核对执行状态。")
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct TaskRunRef {
    id: String,
    task_id: String,
}

impl TaskRunRef {
    fn parse(text: &str) -> Option<Self> {
        let ids: Self = serde_json::from_str(text).ok()?;
        Uuid::parse_str(ids.task_id.strip_prefix("sched_")?).ok()?;
        Uuid::parse_str(ids.id.strip_prefix("run_")?).ok()?;
        Some(ids)
    }

    fn reconcile(
        self,
        runs: Vec<crate::scheduled_tasks::types::TaskRun>,
    ) -> Result<String, ApiError> {
        let run = runs
            .into_iter()
            .find(|r| r.id == self.id && r.task_id == self.task_id)
            .ok_or_else(unavailable)?;
        serde_json::to_string(&run).map_err(|_| ApiError::internal())
    }
}

// Keep only receipts that need no transcript, attachment, token or application
// data. Successful chat results are reconstructed from the conversation owner.
fn compact_response(cmd: &str, text: Option<&str>) -> Option<String> {
    let text = text?;
    if cmd == "bot_group_post" {
        // Retain only the identifiers needed for reconciliation. Never persist
        // message text, membership, or the result of a full inbox query.
        #[derive(Deserialize, Serialize)]
        #[serde(rename_all = "camelCase")]
        struct GroupReceipt {
            id: Uuid,
            post_id: Uuid,
            bot_id: String,
            conversation_id: String,
        }
        let receipt: GroupReceipt = serde_json::from_str(text).ok()?;
        return serde_json::to_string(&receipt).ok();
    }
    if cmd == "scheduled_task_run_now" {
        return serde_json::to_string(&TaskRunRef::parse(text)?).ok();
    }
    if matches!(text, "null" | "true" | "false" | r#"{"success":true}"#) {
        return Some(text.to_string());
    }
    if !matches!(cmd, "chat_create_conversation" | "chat_send_message") {
        return None;
    }
    #[derive(Deserialize)]
    struct Summary {
        success: Option<bool>,
        id: Option<String>,
    }
    let summary = serde_json::from_str::<Summary>(text).ok()?;
    if summary.success == Some(false) {
        return Some(
            json!({"success":false, "error":"执行未成功，请在原对话查看结果。"}).to_string(),
        );
    }
    let id = summary.id?;
    if cmd == "chat_create_conversation" && id.starts_with("conv_") && id.len() <= 128 {
        return Some(json!({"id":id}).to_string());
    }
    None
}

async fn replay(
    shell: &ShellStateStore,
    app: Option<&AppHandle>,
    key: &str,
    cmd: &str,
    target: CommandTarget,
) -> RpcResult {
    let receipt = shell
        .get_command_receipt(key)
        .map_err(|_| ApiError::internal())?;
    let sequence = receipt.as_ref().map(|r| r.result_sequence);
    if let Some(stored) = &receipt {
        if stored.command_type != cmd {
            return Err(conflict("Command ID conflict"));
        }
        if stored.status == CommandReceiptStatus::Rejected {
            return Err(ApiError(
                StatusCode::BAD_REQUEST,
                "Command previously rejected".into(),
            ));
        }
        // Re-read the original host after a lost reply. Never journal a full
        // catalog or replay a package installation to reconstruct the result.
        if market_write(cmd) && stored.status == CommandReceiptStatus::Accepted {
            let app = app.cloned().ok_or_else(unavailable)?;
            let current = crate::market::market_snapshot(app)
                .await
                .map_err(|_| unavailable())?;
            return Ok((RpcBody::Json(current.to_string()), sequence, true));
        }
        if let Some(body) = &stored.response_json {
            if cmd == "scheduled_task_run_now" {
                let ids = TaskRunRef::parse(body).ok_or_else(unavailable)?;
                let app = app.cloned().ok_or_else(unavailable)?;
                let current = tokio::task::spawn_blocking(move || {
                    use crate::host::Manager;
                    let tasks = app
                        .try_state::<crate::scheduled_tasks::ScheduledTasks>()
                        .ok_or_else(unavailable)?;
                    let runs = tasks.runs(&ids.task_id).map_err(|_| unavailable())?;
                    ids.reconcile(runs)
                })
                .await
                .map_err(|_| unavailable())??;
                return Ok((RpcBody::Json(current), sequence, true));
            }
            return Ok((RpcBody::Json(body.clone()), sequence, true));
        }
    }
    // A durable user input proves admission only. It does not imply the model
    // finished, so never fabricate a successful turn from a pending reservation.
    let Some(conversation_id) = target.conversation_id.as_deref() else {
        return Err(if receipt.is_some() {
            conflict("操作已受理，请在原设备查看最新状态，勿重复提交。")
        } else {
            unavailable()
        });
    };
    let app = app.ok_or_else(unavailable)?;
    let id = receipt
        .as_ref()
        .map_or(conversation_id, |r| r.aggregate_id.as_str());
    let conversation = crate::chat::repository::repository(app)
        .get(app, id)
        .await
        .map_err(|_| unavailable())?;
    reconcile(id, target.message_id.as_deref(), sequence, conversation)
}

fn reconcile(
    id: &str,
    message_id: Option<&str>,
    sequence: Option<u64>,
    mut conversation: crate::chat::types::Conversation,
) -> RpcResult {
    if conversation.id != id {
        return Err(unavailable());
    }
    if let Some(input) = message_id {
        if !conversation
            .messages
            .iter()
            .any(|m| m.id == input && m.role == "user")
        {
            return Err(unavailable());
        }
        if sequence.is_none() {
            return Err(conflict("消息已保存，请在原对话确认执行状态，勿重复发送。"));
        }
    }
    crate::chat::commands::catalog::strip_transcripts_for_frontend(&mut conversation);
    let body = json!({"success": true, "conversation": conversation, "reconciled": true});
    Ok((RpcBody::Json(body.to_string()), sequence, true))
}

fn market_write(cmd: &str) -> bool {
    matches!(
        cmd,
        "market_refresh" | "market_install" | "market_uninstall" | "market_set_enabled"
    )
}

pub(super) async fn dispatch<B: RemoteBackend>(
    state: &ServerState<B>,
    session: &AuthenticatedEnvironmentSession,
    request: Rpc,
    lookup: bool,
) -> RpcResult {
    let Rpc {
        cmd,
        mut args,
        command_id,
    } = request;
    let development = development::Command::parse(&cmd);
    let allowed = if development.is_some() {
        development::owner(session).is_some()
    } else if session.is_local_admin() {
        local_admin_rpc_allowed(&cmd)
    } else {
        rpc_allowed(&cmd)
    };
    if !allowed {
        return Err(ApiError::forbidden());
    }

    let link = state.gateway.kivio_link();
    let shell = link.shell();
    let identifier = command_id.as_deref().or_else(|| {
        args.get("commandId")
            .or_else(|| args.get("command_id"))
            .and_then(Value::as_str)
    });
    if matches!(
        cmd.as_str(),
        "chat_stop_run" | "chat_consent_run" | "bot_group_post" | "automation_cancel_run"
    ) {
        if !session.has_full_environment_access() {
            return Err(ApiError::forbidden());
        }
        if identifier.is_none() {
            return Err(ApiError(
                StatusCode::BAD_REQUEST,
                "Command ID required".into(),
            ));
        }
    }
    if market_write(&cmd) && identifier.is_none() {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "Market command ID required".into(),
        ));
    }
    // A development mutation must be recoverable by its ID. Live PTY input,
    // resize and output are never journaled and cannot be replayed.
    if let Some(command) = development {
        if command.requires_receipt() != identifier.is_some() {
            return Err(ApiError(
                StatusCode::BAD_REQUEST,
                "Invalid development command ID".into(),
            ));
        }
    }
    let mut creation_id = None;
    let mut key = None;
    if let Some(id) = identifier {
        let id = id.trim();
        if id.is_empty() || id.len() > 256 {
            return Err(ApiError(
                StatusCode::BAD_REQUEST,
                "Invalid command ID".into(),
            ));
        }
        if !session.has_write_access() {
            return Err(ApiError::forbidden());
        }
        let scoped = scoped_key(link.descriptor_service().environment_id(), session, id)?;
        let target = target_for(&cmd, &args)?;
        match shell
            .admit_command(
                &scoped,
                id,
                &fingerprint(&cmd, &args)?,
                (!lookup).then_some(&target),
            )
            .map_err(|_| ApiError::internal())?
        {
            CommandAdmission::New => {
                if let Some(message_id) = target.message_id {
                    args.insert("userMessageId".into(), Value::String(message_id));
                } else {
                    creation_id = target.conversation_id;
                }
                key = Some(scoped);
            }
            CommandAdmission::Conflict => {
                return Err(conflict("Command ID reused with different arguments"))
            }
            CommandAdmission::Unknown => return Err(unavailable()),
            CommandAdmission::Existing(stored) => {
                return replay(shell, state.app.as_ref(), &scoped, &cmd, stored).await;
            }
        }
    } else if lookup {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "Command ID required".into(),
        ));
    }

    state
        .gateway
        .check_ownership()
        .map_err(|_| ApiError::forbidden())?;
    let result = tokio::select! {
        result = state.backend.rpc(cmd.clone(), Value::Object(args.clone()), session, creation_id) => result,
        _ = state.shutdown.cancelled() => return Err(unavailable()),
    };
    state
        .gateway
        .check_ownership()
        .map_err(|_| ApiError::forbidden())?;
    let response = match &result {
        Ok(RpcBody::Json(text)) => Some(text.as_str()),
        _ => None,
    };
    let (kind, id, mutation) = classify_rpc_command_for_shell(&cmd, &args, response);
    let mut sequence = None;
    if let Some(key) = key {
        let status = match &result {
            Ok(_) => CommandReceiptStatus::Accepted,
            Err(e) if e.0 == StatusCode::BAD_REQUEST => CommandReceiptStatus::Rejected,
            Err(_) => return result.map(|body| (body, None, false)),
        };
        let cached = compact_response(&cmd, response);
        // A concurrent mutation advancing the global cursor is not an acknowledgement
        // of this command. Publish an explicit, correlated invalidation on commit.
        let receipt = shell
            .record_command_outcome(
                &key,
                kind,
                &id,
                &cmd,
                status,
                cached.as_deref(),
                None,
                mutation,
            )
            .map_err(|_| unavailable())?;
        sequence = Some(receipt.result_sequence);
    } else if mutation && result.is_ok() {
        let deleted = cmd.contains("delete") || cmd.contains("remove");
        let event = if deleted { "deleted" } else { "patched" };
        let payload = json!({"id":id,"aggregateId":id,"deleted":deleted,"commandType":cmd});
        sequence = shell
            .record_event(
                kind,
                &id,
                &format!("{}.{event}", kind.as_str()),
                payload,
                false,
                false,
                true,
            )
            .ok()
            .map(|e| e.sequence);
    }
    result.map(|body| (body, sequence, false))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn group_receipt_recovers_identifiers_without_message_body() {
        let id = Uuid::new_v4();
        let post_id = Uuid::new_v4();
        let raw = json!({"id":id,"postId":post_id,"botId":"bot","conversationId":"conv","body":"private","members":["other"]});
        let receipt = compact_response("bot_group_post", Some(&raw.to_string())).unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&receipt).unwrap(),
            json!({"id":id,"postId":post_id,"botId":"bot","conversationId":"conv"})
        );
        assert!(compact_response("bot_group_post", Some("{}")).is_none());
    }

    #[test]
    fn manual_task_receipt_recovers_only_the_admitted_run_without_storing_output() {
        let run_id = format!("run_{}", Uuid::new_v4());
        let task_id = format!("sched_{}", Uuid::new_v4());
        let raw = json!({"id":run_id,"taskId":task_id, "status":"queued", "trigger":"manual",
            "createdAt":10, "outputSnapshot":"sensitive", "error":"details"});
        let receipt = compact_response("scheduled_task_run_now", Some(&raw.to_string())).unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&receipt).unwrap(),
            json!({"id":run_id,"taskId":task_id})
        );
        let mut run: crate::scheduled_tasks::types::TaskRun = serde_json::from_value(raw).unwrap();
        let ids = || TaskRunRef::parse(&receipt).unwrap();
        let mut other = run.clone();
        other.id = format!("run_{}", Uuid::new_v4());
        assert!(matches!(
            ids().reconcile(vec![other.clone()]),
            Err(ApiError(StatusCode::CONFLICT, _))
        ));
        run.status = crate::scheduled_tasks::types::RunStatus::Succeeded;
        let recovered = ids().reconcile(vec![other, run]).ok().unwrap();
        let current: Value = serde_json::from_str(&recovered).unwrap();
        assert_eq!(current["id"], run_id);
        assert_eq!(current["status"], "succeeded");
    }

    #[test]
    fn reconcile_after_chat_body_commit_without_reexecuting_input() {
        use crate::chat::storage::{read_conversation_file, write_conversation_file_at_path};

        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("conv_test.json");
        let original = serde_json::from_value(json!({
            "id":"conv_test","revision": 4,"title":"committed","provider_id":"provider",
            "model":"model","created_at":1,"updated_at":2,
            "messages":[{"id":"msg_test","role":"user","content":"hello","timestamp":1}]
        }))
        .unwrap();
        write_conversation_file_at_path(&path, original).unwrap();
        let saved = || read_conversation_file(&path, "conv_test").unwrap();
        assert!(matches!(
            reconcile("conv_test", None, None, saved()),
            Ok((_, None, true))
        ));
        assert!(
            matches!(reconcile("conv_test", Some("msg_test"), None, saved()),
            Err(ApiError(StatusCode::CONFLICT, detail)) if detail.as_str().unwrap().contains("已保存"))
        );
        assert!(matches!(
            reconcile("conv_test", Some("msg_test"), Some(9), saved()),
            Ok((_, Some(9), true))
        ));
        assert!(reconcile("conv_test", Some("msg_other"), Some(9), saved()).is_err());
        assert!(reconcile("conv_other", None, Some(9), saved()).is_err());
        assert_eq!(saved().messages.len(), 1);
    }

    #[test]
    fn command_scope_survives_renewal_but_not_host_or_device_changes() {
        let mut session = AuthenticatedEnvironmentSession {
            session_id: Uuid::new_v4(),
            subject: "paired".into(),
            scopes: vec!["access:write".into()],
            method: AuthSessionMethod::Dpop,
            proof_key_thumbprint: Some("first".into()),
            expires_at_ms: None,
        };
        let key =
            |host, s: &AuthenticatedEnvironmentSession| scoped_key(host, s, "cmd").ok().unwrap();
        let original = key("host", &session);
        session.session_id = Uuid::new_v4();
        assert_eq!(original, key("host", &session));
        assert_ne!(original, key("other", &session));
        session.proof_key_thumbprint = Some("other".into());
        assert_ne!(original, key("host", &session));
        session.proof_key_thumbprint = None;
        let cookie = key("host", &session);
        session.session_id = Uuid::new_v4();
        assert_ne!(cookie, key("host", &session));
    }

    #[test]
    fn canonical_payload_and_compact_replay_boundaries() {
        let hash = |value: Value| {
            fingerprint("chat_create_conversation", value.as_object().unwrap())
                .ok()
                .unwrap()
        };
        assert_eq!(
            hash(json!({"a": 2, "b": [{"first": 1, "second":2}]})),
            hash(json!({"b": [{"second": 2, "first":1}], "a": 2}))
        );
        assert_ne!(hash(json!({"a": 2})), hash(json!({"a": 3})));
        assert_eq!(
            compact_response("remote_web_reveal_master_token", Some("\"private\"")),
            None
        );
        assert_eq!(
            compact_response("save_settings", Some(r#"{"token":"private"}"#)),
            None
        );
        assert_eq!(
            compact_response(
                "chat_send_message",
                Some(r#"{"conversation":{"content":"private"},"success":true}"#)
            ),
            None
        );
        assert_eq!(
            compact_response(
                "chat_create_conversation",
                Some(r#"{"id":"conv_abc","secret":"private"}"#)
            )
            .as_deref(),
            Some(r#"{"id":"conv_abc"}"#)
        );
    }
}
