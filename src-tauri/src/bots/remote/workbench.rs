//! A persistent link or a one-task introduction feeds the same destination
//! mailbox and reply watcher as a Bot-initiated request.
use super::{
    authorize, digest, dispatch_once, eligible, message_id, paired, reserve, validate, Request,
};
use crate::{
    bots::{service, store::BotStore},
    chat::{storage::load_conversation, Conversation},
    host::AppHandle,
    peer_handoff::ensure_service,
};
use rusqlite::{params, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "camelCase")]
pub enum HostTransferInput {
    List,
    Check {
        #[serde(flatten)]
        route: Route,
        #[serde(rename = "baseUrl")]
        base_url: Option<String>,
    },
    Prepare {
        #[serde(flatten)]
        route: Route,
        #[serde(rename = "baseUrl")]
        base_url: String,
        #[serde(rename = "sourceEnvironmentId")]
        source_environment_id: Uuid,
        #[serde(rename = "sourceKey")]
        source_key: String,
        body: String,
    },
    Status(Route),
    Send {
        #[serde(flatten)]
        route: Route,
        body: String,
        paired: Option<paired::Proof>,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Route {
    pub(super) request_id: Uuid,
    pub(super) bot_id: String,
    pub(super) home_conversation_id: String,
    pub(super) environment_id: Uuid,
    pub(super) to_bot_id: String,
    pub(super) to_home_conversation_id: String,
    pub(super) purpose: String,
}

impl Route {
    pub(super) fn operation(&self) -> String {
        digest(&["workbench", &self.request_id.to_string()])
    }

    fn matches(&self, receipt: &Value) -> bool {
        receipt["botId"] == self.bot_id
            && receipt["homeConversationId"] == self.home_conversation_id
            && receipt["environmentId"] == self.environment_id.to_string()
            && receipt["toBotId"] == self.to_bot_id
            && receipt["toHomeConversationId"] == self.to_home_conversation_id
            && receipt["purpose"] == self.purpose
    }
}

pub(super) fn same_home(store: &BotStore, bot: &str, home: &str) -> bool {
    store
        .get_bot(bot)
        .is_ok_and(|b| b.id == bot && b.home_conversation_id.as_deref() == Some(home))
}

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
        return lookup(store, &route);
    }
    let link = link.ok_or("Host transfer unavailable")?;
    if stage(store, &route, &link.linked_at, &body, None)? {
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

pub(super) const SUBJECT: &str = "跨设备工作台";

fn stage(
    store: &BotStore,
    route: &Route,
    linked_at: &str,
    body: &str,
    paired: Option<&paired::Outgoing>,
) -> Result<bool, String> {
    let operation = route.operation();
    let fingerprint = digest(&[
        &route.bot_id,
        &route.home_conversation_id,
        &route.environment_id.to_string(),
        linked_at,
        &route.to_bot_id,
        &route.to_home_conversation_id,
        &route.purpose,
        body,
    ]);
    store.with_conn(|conn| {
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let (fresh, _) = reserve(
            &tx,
            &operation,
            &fingerprint,
            route.environment_id,
            linked_at,
            &route.home_conversation_id,
            &route.bot_id,
            if paired.is_some() { "pending" } else { "ready" },
        )?;
        if fresh {
            if let Some(route) = paired {
                route.store(&tx, &operation)?;
            }
            tx.execute(
                "INSERT INTO bot_workbench_transfers
                    (request_id,operation,target_bot,target_home,purpose,original_body)
                 VALUES (?1,?2,?3,?4,?5,?6)",
                params![
                    route.request_id.to_string(),
                    operation,
                    route.to_bot_id,
                    route.to_home_conversation_id,
                    route.purpose,
                    body,
                ],
            )
            .map_err(|e| e.to_string())?;
        }
        tx.commit().map_err(|e| e.to_string())?;
        Ok(fresh)
    })
}

// A crash before this transaction commits leaves a recoverable ready row.
// After commit even a lost acknowledgement is resolved by lookup only.
fn claim(store: &BotStore, operation: &str) -> Result<Option<Request>, String> {
    store.with_conn(|conn| {
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let request = tx
            .query_row(
                "SELECT target_bot,target_home,purpose,original_body FROM bot_workbench_transfers w
             JOIN bot_remote_receipts r USING(operation)
             WHERE operation=?1 AND phase='ready' AND original_body IS NOT NULL",
                [operation],
                |row| {
                    Ok(Request::Send {
                        operation: operation.to_owned(),
                        to: row.get(0)?,
                        expected_home: Some(row.get(1)?),
                        purpose: row.get(2)?,
                        subject: SUBJECT.into(),
                        body: row.get(3)?,
                    })
                },
            )
            .optional()
            .map_err(|e| e.to_string())?;
        if request.is_some() {
            tx.execute(
                "UPDATE bot_remote_receipts SET phase='pending' WHERE operation=?1",
                [operation],
            )
            .map_err(|e| e.to_string())?;
        }
        tx.commit().map_err(|e| e.to_string())?;
        Ok(request)
    })
}

// The sender has never seen the user's manual handoff. Quote the exact request
// in the one return message, never send it as a separate turn.
pub(super) fn original_context(store: &BotStore, operation: &str) -> Result<String, String> {
    let original: String = store.with_conn(|db| {
        db.query_row(
            "SELECT original_body FROM bot_workbench_transfers WHERE operation=?1",
            [operation],
            |r| r.get(0),
        )
        .map_err(|e| e.to_string())
    })?;
    Ok(format!(
        "用户转交原文（仅供理解答复，请勿再次委派）：\n\n> {original}\n\n"
    ))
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

fn receipts(store: &BotStore, operation: Option<&str>) -> Result<Vec<Value>, String> {
    store.with_conn(|conn| {
        let mut stmt = conn.prepare(
            "SELECT request_id,operation,bot,conversation,environment,target_bot,target_home,purpose,created_at,phase
             FROM bot_workbench_transfers w JOIN bot_remote_receipts r USING(operation)
             WHERE ?1 IS NULL OR operation=?1 ORDER BY r.rowid DESC LIMIT 100"
        ).map_err(|e|e.to_string())?;
        let rows = stmt.query_map([operation], |r| {
            let op: String = r.get(1)?;
            let phase: String = r.get(9)?;
            let status = match phase.as_str() {
                "ready"|"pending" => "unconfirmed",
                "accepted" => "pending",
                "failed_queued" => "queued",
                other => other,
            };
            Ok(json!({
                "requestId":r.get::<_,String>(0)?, "operation": op,
                "botId":r.get::<_,String>(2)?, "homeConversationId":r.get::<_,String>(3)?,
                "environmentId":r.get::<_,String>(4)?, "toBotId":r.get::<_,String>(5)?,
                "toHomeConversationId":r.get::<_,String>(6)?, "purpose":r.get::<_,String>(7)?,
                "createdAt":r.get::<_,i64>(8)? * 1000, "status":status,
                "replyMessageId":message_id(&["reply",&op]),
            }))
        }).map_err(|e|e.to_string())?;
        rows.collect::<rusqlite::Result<Vec<_>>>().map_err(|e|e.to_string())
    })
}

fn lookup(store: &BotStore, route: &Route) -> Result<Value, String> {
    match receipts(store, Some(&route.operation()))?.pop() {
        Some(item) if route.matches(&item) => Ok(item),
        Some(_) => Err("Transfer address mismatch".into()),
        None => Ok(json!({"status":"unconfirmed"})),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn route() -> Route {
        Route {
            request_id: Uuid::new_v4(),
            bot_id: "sender".into(),
            home_conversation_id: "source".into(),
            environment_id: Uuid::new_v4(),
            to_bot_id: "receiver".into(),
            to_home_conversation_id: "destination".into(),
            purpose: "handoff".into(),
        }
    }

    #[test]
    fn workbench_commands_reject_incomplete_routes() {
        serde_json::from_value::<HostTransferInput>(json!({"action":"list"})).unwrap();
        for action in ["check", "prepare", "send", "status"] {
            let mut args = json!({
                "action":action,"requestId":Uuid::new_v4(),"botId":"b","homeConversationId":"h",
                "environmentId":Uuid::new_v4(),"toBotId":"b","toHomeConversationId":"h",
                "purpose":"question",
            });
            if action == "send" || action == "prepare" {
                assert!(serde_json::from_value::<HostTransferInput>(args.clone()).is_err());
                args["body"] = json!("request");
            }
            if action == "prepare" {
                assert!(serde_json::from_value::<HostTransferInput>(args.clone()).is_err());
                args["sourceEnvironmentId"] = json!(Uuid::new_v4());
                args["sourceKey"] = json!("source-key");
                args["baseUrl"] = json!("http://localhost");
            } else if action == "send" {
                serde_json::from_value::<HostTransferInput>(args.clone()).unwrap();
                args["paired"] = json!({"baseUrl":"http://localhost","targetKey":"target-key"});
                assert!(serde_json::from_value::<HostTransferInput>(args.clone()).is_err());
                args["paired"]["proof"] = json!("task-proof");
            }
            serde_json::from_value::<HostTransferInput>(args.clone()).unwrap();
            args["toHomeConversationId"] = Value::Null;
            assert!(serde_json::from_value::<HostTransferInput>(args).is_err());
        }
    }

    #[test]
    fn a_restart_recovers_only_unclaimed_work_and_never_replays_uncertain_delivery() {
        let temp = tempfile::tempdir().unwrap();
        let open = || BotStore::open(temp.path().to_path_buf()).unwrap();
        let route = route();
        let operation = route.operation();
        let store = open();
        assert!(stage(&store, &route, "link", "original text", None).unwrap());
        assert_eq!(lookup(&store, &route).unwrap()["status"], "unconfirmed");
        assert!(!receipts(&store, None).unwrap()[0]
            .to_string()
            .contains("original text"));
        drop(store);
        let store = open();
        let Some(Request::Send {
            body,
            expected_home,
            ..
        }) = claim(&store, &operation).unwrap()
        else {
            panic!("lost ready row");
        };
        assert_eq!(body, "original text");
        assert_eq!(expected_home.as_deref(), Some("destination"));
        drop(store);
        let store = open();
        assert!(!stage(&store, &route, "link", "original text", None).unwrap());
        assert!(claim(&store, &operation).unwrap().is_none());
        assert!(original_context(&store, &operation)
            .unwrap()
            .contains("> original text"));
        assert_eq!(lookup(&store, &route).unwrap()["status"], "unconfirmed");
        store.with_conn(|db| {
            let count: i64 = db.query_row("SELECT count(*) FROM bot_workbench_transfers WHERE original_body IS NOT NULL", [], |r| r.get(0)).unwrap();
            assert_eq!(count, 1);
            db.execute("UPDATE bot_remote_receipts SET phase='accepted',next_check=0", []).unwrap();
            Ok(())
        }).unwrap();
        let batch = super::super::pending(&store).unwrap();
        assert_eq!(batch.len(), 1);
        assert!(batch[0].workbench);
        assert_eq!(batch[0].operation, operation);
        let receipt = lookup(&store, &route).unwrap();
        assert_eq!(receipt["status"], "pending");
        assert_eq!(receipt["requestId"], route.request_id.to_string());
        assert_eq!(
            receipt["replyMessageId"],
            message_id(&["reply", &operation])
        );
    }

    fn due(store: &BotStore) -> super::super::Pending {
        store
            .with_conn(|db| {
                db.execute("UPDATE bot_remote_receipts SET next_check=0", [])
                    .unwrap();
                Ok(())
            })
            .unwrap();
        super::super::pending(store).unwrap().pop().unwrap()
    }

    #[test]
    fn failure_is_not_a_successful_delivery_and_stale_poll_cannot_roll_it_back() {
        let temp = tempfile::tempdir().unwrap();
        let store = BotStore::open(temp.path().to_path_buf()).unwrap();
        let route = route();
        stage(&store, &route, "link", "text", None).unwrap();
        let ready = due(&store);
        claim(&store, &route.operation()).unwrap().unwrap();
        super::super::update_receipt(&store, &ready, Some("revoked")).unwrap();
        let pending = due(&store);
        assert_eq!(pending.phase, "pending");
        super::super::update_receipt(&store, &pending, None).unwrap();
        assert_eq!(lookup(&store, &route).unwrap()["status"], "unconfirmed");
        super::super::update_receipt(&store, &pending, Some("failed_queued")).unwrap();
        assert_eq!(lookup(&store, &route).unwrap()["status"], "queued");
        super::super::update_receipt(&store, &due(&store), Some("failed")).unwrap();
        super::super::update_receipt(&store, &pending, Some("accepted")).unwrap();
        assert_eq!(lookup(&store, &route).unwrap()["status"], "failed");
        assert!(original_context(&store, &route.operation()).is_err());
        assert!(super::super::pending(&store).unwrap().is_empty());
    }

    #[test]
    fn revoking_link_before_first_attempt_discards_the_unsent_message() {
        let temp = tempfile::tempdir().unwrap();
        let store = BotStore::open(temp.path().to_path_buf()).unwrap();
        let route = route();
        stage(&store, &route, "link", "text", None).unwrap();
        super::super::update_receipt(&store, &due(&store), Some("revoked")).unwrap();
        assert_eq!(lookup(&store, &route).unwrap()["status"], "revoked");
        assert!(claim(&store, &route.operation()).unwrap().is_none());
        store
            .with_conn(|db| {
                assert!(db
                    .query_row(
                        "SELECT original_body IS NULL FROM bot_workbench_transfers",
                        [],
                        |r| r.get::<_, bool>(0)
                    )
                    .unwrap());
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn a_request_id_cannot_change_link_target_topic_or_content() {
        let temp = tempfile::tempdir().unwrap();
        let store = BotStore::open(temp.path().to_path_buf()).unwrap();
        let mut route = route();
        assert!(stage(&store, &route, "link", "original", None).unwrap());
        assert!(stage(&store, &route, "relinked", "original", None).is_err());
        assert!(stage(&store, &route, "link", "changed", None).is_err());
        route.to_home_conversation_id = "changed".into();
        assert!(lookup(&store, &route).is_err());
        assert!(stage(&store, &route, "link", "original", None).is_err());
        route.to_home_conversation_id = "destination".into();
        route.environment_id = Uuid::new_v4();
        assert!(stage(&store, &route, "link", "original", None).is_err());
        assert!(lookup(&store, &route).is_err());
        assert_eq!(receipts(&store, None).unwrap().len(), 1);
    }
}
