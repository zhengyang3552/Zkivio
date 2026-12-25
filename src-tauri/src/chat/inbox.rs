//! The owner of a host records routing metadata only. Notifications grant no
//! right to operate on a turn. Readers must reopen the conversation normally.
use super::protocol::{ChatProtocolEvent, ChatRunEvent};
use crate::{
    host::{AppHandle, Emitter, Manager, Runtime},
    kivio_link::ownership::HostWritePermit,
    remote_web::push,
    scheduled_tasks::{
        types::{RunStatus, TaskRun},
        ScheduledTasks,
    },
    state::AppState,
};
use kivio_host_core::sqlite::{open_owned_rw, OwnedSqliteOptions};
use parking_lot::Mutex;
use rusqlite::{params, Connection};
use serde::Serialize;
use std::{
    collections::{HashMap, HashSet},
    path::Path,
    sync::Arc,
};
use uuid::Uuid;

const LIMIT: usize = 200;
const CHANGED: &str = "device-notifications-changed";
const VIEWED_PROMPT_PUSH_GRACE_MS: i64 = 12_000;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Inbox {
    items: Vec<Item>,
    unread: usize,
    notifications_enabled: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Item {
    id: String,
    conversation_id: String,
    kind: String,
    created_at: i64,
    read: bool,
    title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    interaction_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    message_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    run_id: Option<String>,
}

struct Store {
    db: Arc<Mutex<Connection>>,
    permit: HostWritePermit,
    pending: Mutex<Vec<Change>>,
}

struct Change {
    conversation: String,
    run: String,
    at: i64,
    action: Action,
}

enum Action {
    Start(String),
    Ask(String, &'static str),
    Resolve(String),
    Finish(Option<&'static str>),
}

fn now() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn initialize(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS notifications (
          id TEXT PRIMARY KEY, conversation TEXT NOT NULL, run TEXT NOT NULL,
          interaction TEXT NOT NULL, anchor TEXT, kind TEXT NOT NULL,
          created INTEGER NOT NULL, seen INTEGER NOT NULL DEFAULT 0,
          UNIQUE(run, interaction)
        );
        CREATE INDEX IF NOT EXISTS notification_order ON notifications(seen,created DESC);",
    )?;
    push::init_queue(db)
}

// 'anchor' is a message ID for a chat or a task ID for a scheduled run.
// Only in-flight rows need it. They are invisible until a terminal result.
fn apply(db: &Connection, change: &Change) -> rusqlite::Result<bool> {
    let Change {
        conversation,
        run,
        at,
        action,
    } = change;
    let insert = |interaction: &str, kind: &str, anchor: Option<&str>| {
        let id = Uuid::new_v4().to_string();
        db.execute(
            "INSERT INTO notifications(id, conversation, run, interaction, anchor, kind, created)
             SELECT ?1,?2,?3,?4,?5,?6,?7
             WHERE ?4='' OR NOT EXISTS (
               SELECT 1 FROM notifications WHERE run=?3 AND interaction='' AND kind<>'running'
             ) ON CONFLICT(run,interaction) DO NOTHING",
            params![id, conversation, run, interaction, anchor, kind, at],
        )
    };
    let changed = match action {
        Action::Start(anchor) => {
            insert("", "running", Some(anchor))?;
            return Ok(false);
        }
        Action::Ask(key, kind) => insert(key, kind, None)?,
        Action::Resolve(key) => db.execute(
            "DELETE FROM notifications WHERE run=?1 AND interaction=?2 AND interaction<>''",
            params![run, key],
        )?,
        Action::Finish(outcome) => {
            let cleared = db.execute(
                "DELETE FROM notifications WHERE run=?1 AND interaction<>''",
                [run],
            )?;
            let Some(kind) = outcome else {
                db.execute(
                    "DELETE FROM notifications WHERE run=?1 AND kind='running'",
                    [run],
                )?;
                return Ok(cleared != 0);
            };
            let updated = db.execute(
                "UPDATE notifications SET kind=?2, anchor=CASE WHEN run LIKE 'chat:%' THEN anchor END, created=?3 WHERE run=?1 AND kind='running'",
                params![run,kind,at],
            )?;
            if updated > 0 {
                updated
            } else {
                cleared + insert("", kind, None)?
            }
        }
    };
    Ok(changed > 0)
}

fn recover(
    db: &mut Connection,
    mut outcome: impl FnMut(&str, &str, &str) -> Option<&'static str>,
) -> rusqlite::Result<()> {
    let tx = db.transaction()?;
    // Approvals and questions only exist for the lifetime of their live run.
    tx.execute("DELETE FROM notifications WHERE interaction<>''", [])?;
    let pending = tx
        .prepare("SELECT conversation,run,anchor FROM notifications WHERE kind='running'")?
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (conversation, run, anchor) in pending {
        let result = outcome(&conversation, &run, &anchor);
        apply(
            &tx,
            &Change {
                conversation,
                run,
                at: now(),
                action: Action::Finish(result),
            },
        )?;
    }
    tx.commit()
}

fn task_outcome(status: RunStatus) -> Option<&'static str> {
    match status {
        RunStatus::Succeeded => Some("completed"),
        RunStatus::Failed => Some("failed"),
        RunStatus::Skipped => None,
        _ => Some("interrupted"),
    }
}

pub(crate) fn install(app: &AppHandle, root: &Path, permit: HostWritePermit) -> Result<(), String> {
    permit.check()?;
    let mut db = open_owned_rw(
        &root.join("device-notifications.sqlite3"),
        OwnedSqliteOptions::wal(),
    )
    .map_err(|e| e.to_string())?;
    initialize(&db).map_err(|e| e.to_string())?;
    // Draft recovery and scheduler reconciliation have already run. Recheck
    // their committed outcomes in case the process exited before the last edge.
    recover(&mut db, |conversation, run, anchor| {
        if let Some(id) = run.strip_prefix("task:") {
            let Some(tasks) = app.try_state::<ScheduledTasks>() else {
                return Some("interrupted");
            };
            return match tasks.runs(anchor) {
                Ok(runs) => runs
                    .iter()
                    .find(|r| r.id == id && r.conversation_id.as_deref() == Some(conversation))
                    .and_then(|r| task_outcome(r.status)),
                Err(_) => Some("interrupted"),
            };
        }
        let thread = super::storage::load_conversation(app, conversation).ok();
        let message = thread.as_ref().and_then(|thread| {
            thread
                .messages
                .iter()
                .find(|m| m.id == anchor && m.role == "assistant")
        });
        Some(match message.and_then(|m| m.stream_outcome.as_deref()) {
            Some("completed") => "completed",
            Some("error") => "failed",
            _ => "interrupted",
        })
    })
    .map_err(|e| e.to_string())?;
    // A queued task can be interrupted before Chat ever starts its turn.
    // Reuse the scheduler's reconciliation rather than scanning its history.
    if let Some(tasks) = app.try_state::<ScheduledTasks>() {
        permit.check()?;
        let tx = db.transaction().map_err(|e| e.to_string())?;
        for (id, conversation) in tasks.startup_interruptions() {
            apply(
                &tx,
                &Change {
                    conversation: conversation.clone(),
                    run: format!("task:{id}"),
                    at: now(),
                    action: Action::Finish(Some("interrupted")),
                },
            )
            .map_err(|e| e.to_string())?;
        }
        tx.commit().map_err(|e| e.to_string())?;
    }
    let db = Arc::new(Mutex::new(db));
    if push::install(app, root, permit.clone(), db.clone()).is_err() {
        eprintln!("Web Push unavailable. Device inbox remains enabled.");
    }
    app.manage(Store {
        db,
        permit,
        pending: Mutex::default(),
    });
    Ok(())
}

impl Store {
    fn flush_for<R: Runtime>(&self, app: &AppHandle<R>) -> Result<bool, String> {
        let changed = self.flush(&push::targets(app))?;
        if changed {
            push::wake(app);
        }
        Ok(changed)
    }

    // The protocol hub publishes under its own lock. Never wait for SQLite
    // there. All writers (including read receipts) drain in publication order.
    fn flush(&self, targets: &[(String, i64)]) -> Result<bool, String> {
        self.flush_with_viewing(targets, super::notification_viewing::is_viewing)
    }

    fn flush_with_viewing(
        &self,
        targets: &[(String, i64)],
        is_viewing: impl Fn(&str) -> bool,
    ) -> Result<bool, String> {
        let mut db = self.db.lock();
        let changes = std::mem::take(&mut *self.pending.lock());
        if changes.is_empty() {
            return Ok(false);
        }
        let result = (|| -> Result<bool, String> {
            self.permit.check()?;
            let tx = db.transaction().map_err(|e| e.to_string())?;
            let mut changed = false;
            for change in &changes {
                if !apply(&tx, change).map_err(|e| e.to_string())? {
                    continue;
                }
                changed = true;
                let viewing = !change.conversation.is_empty() && is_viewing(&change.conversation);
                // Only live edges get a push. Recovery and delivery retries never
                // rescan unread history or subscribe a new browser retroactively.
                // When a screen is actively viewing this conversation, terminal
                // outcomes land pre-read without buzzing phones; interactive
                // prompts stay pending in Triage and defer mobile push by 12s.
                match &change.action {
                    Action::Ask(key, _) => {
                        let due = if viewing {
                            change.at.saturating_add(VIEWED_PROMPT_PUSH_GRACE_MS)
                        } else {
                            change.at
                        };
                        push::enqueue_at(&tx, &change.run, key, change.at, due, targets)
                            .map_err(|e| e.to_string())?;
                    }
                    Action::Finish(Some(_)) => {
                        if viewing {
                            tx.execute(
                                "UPDATE notifications SET seen=1 WHERE run=?1 AND interaction='' AND seen=0",
                                [&change.run],
                            )
                            .map_err(|e| e.to_string())?;
                        } else {
                            push::enqueue(&tx, &change.run, "", change.at, targets)
                                .map_err(|e| e.to_string())?;
                        }
                    }
                    _ => continue,
                }
            }
            self.permit.check()?;
            tx.commit().map_err(|e| e.to_string())?;
            Ok(changed)
        })();
        if result.is_err() {
            self.pending.lock().splice(..0, changes);
        }
        result
    }
}

fn submit<R: Runtime>(app: &AppHandle<R>, change: Change) {
    let Some(store) = app.try_state::<Store>() else {
        return;
    };
    {
        let mut queue = store.pending.lock();
        queue.push(change);
        if queue.len() > 1 {
            return;
        }
    }
    flush_background(app.clone(), 1);
}

// Failed transactions put the whole batch back at the front. Retry without a
// connected viewer; stop if this host has lost ownership of the directory.
fn flush_background<R: Runtime>(app: AppHandle<R>, delay: u64) {
    crate::host::async_runtime::spawn_blocking(move || {
        let store = app.state::<Store>();
        match store.flush_for(&app) {
            Ok(true) => {
                let _ = app.emit(CHANGED, ());
            }
            Err(_) if store.permit.check().is_ok() => {
                if delay == 1 {
                    eprintln!("Device notification write pending");
                }
                crate::host::async_runtime::spawn(async move {
                    tokio::time::sleep(std::time::Duration::from_secs(delay)).await;
                    flush_background(app, (delay * 2).min(60));
                });
            }
            _ => (),
        }
    });
}

pub(super) fn observe<R: Runtime>(app: &AppHandle<R>, event: &ChatProtocolEvent) {
    let ChatProtocolEvent::Run(e) = event else {
        return;
    };
    if e.run_id.is_empty()
        || crate::bots::group_mentions::is_bot_group_seat_conversation_id(&e.conversation_id)
    {
        return;
    }
    let action = match &e.event {
        ChatRunEvent::RunStarted { .. } => Action::Start(e.message_id.clone()),
        ChatRunEvent::SessionConsentRequested => Action::Ask("consent".into(), "approval"),
        ChatRunEvent::SessionConsentResolved => Action::Resolve("consent".into()),
        ChatRunEvent::UserPromptRequested { interaction_id, .. } => {
            Action::Ask(format!("prompt:{interaction_id}"), "question")
        }
        ChatRunEvent::ToolApprovalRequested { interaction_id, .. } => {
            Action::Ask(format!("tool:{interaction_id}"), "approval")
        }
        ChatRunEvent::ToolApprovalWithdrawn { interaction_id } => {
            Action::Resolve(format!("tool:{interaction_id}"))
        }
        ChatRunEvent::UserPromptResolved { interaction_id } => {
            Action::Resolve(format!("prompt:{interaction_id}"))
        }
        ChatRunEvent::RunCompleted { withdrawn, .. } => {
            Action::Finish((*withdrawn != Some(true)).then_some("completed"))
        }
        ChatRunEvent::RunFailed { .. } => Action::Finish(Some("failed")),
        ChatRunEvent::RunCancelled { .. } => Action::Finish(Some("interrupted")),
        _ => return,
    };
    // The scheduler publishes its own final outcome, including precheck failures
    // and silent checks that never produce a user-visible chat turn.
    let action = if matches!(action, Action::Start(_) | Action::Finish(_))
        && app
            .try_state::<ScheduledTasks>()
            .is_some_and(|tasks| tasks.is_scheduled_conversation_busy(&e.conversation_id))
    {
        if matches!(action, Action::Start(_)) {
            return;
        }
        Action::Finish(None)
    } else {
        action
    };
    submit(
        app,
        Change {
            conversation: e.conversation_id.clone(),
            run: format!("chat:{}", e.run_id),
            action,
            at: now(),
        },
    );
}

pub(super) fn consent_resolved(app: &AppHandle, run_id: &str) {
    submit(
        app,
        Change {
            conversation: String::new(),
            run: format!("chat:{run_id}"),
            action: Action::Resolve("consent".into()),
            at: now(),
        },
    );
}

pub(crate) fn task_changed(app: &AppHandle, run: &TaskRun) {
    // Queued prechecks can be folded into an older skipped run. Their durable
    // queue and recovery already belong to the scheduler.
    if run.status == RunStatus::Queued {
        return;
    }
    let Some(conversation) = &run.conversation_id else {
        return;
    };
    let action = if run.status.is_terminal() {
        Action::Finish(task_outcome(run.status))
    } else {
        Action::Start(run.task_id.clone())
    };
    submit(
        app,
        Change {
            conversation: conversation.clone(),
            run: format!("task:{}", run.id),
            at: now(),
            action,
        },
    );
}

fn page(db: &Connection, offset: usize) -> rusqlite::Result<Vec<Item>> {
    let mut query = db.prepare(
        "SELECT id,conversation,kind,created,seen,interaction,run,
            (SELECT anchor FROM notifications n WHERE n.run=notifications.run AND n.interaction='' AND n.run LIKE 'chat:%')
         FROM notifications
         WHERE kind<>'running' ORDER BY seen,created DESC,rowid DESC LIMIT ?1 OFFSET ?2",
    )?;
    let rows = query.query_map([LIMIT as i64, offset as i64], |r| {
        Ok(Item {
            id: r.get(0)?,
            conversation_id: r.get(1)?,
            kind: r.get(2)?,
            created_at: r.get(3)?,
            read: r.get(4)?,
            title: String::new(),
            interaction_id: match r.get::<_, String>(5)?.as_str() {
                "consent" => r
                    .get::<_, String>(6)?
                    .strip_prefix("chat:")
                    .map(str::to_owned),
                key => key.split_once(':').map(|(_, id)| id.to_owned()),
            },
            run_id: r
                .get::<_, String>(6)?
                .strip_prefix("chat:")
                .map(str::to_owned),
            message_id: r.get(7)?,
        })
    })?;
    rows.collect()
}

pub(crate) fn visible_titles(
    app: &AppHandle,
    ids: &HashSet<String>,
) -> Result<HashMap<String, String>, String> {
    Ok(super::storage::index_rows_by_id(app, ids)?
        .into_iter()
        .filter(|row| {
            !row.archived
                && !crate::bots::group_mentions::is_bot_group_seat_conversation_id(&row.id)
        })
        .map(|row| (row.id, row.title))
        .collect())
}

// A page of removed or archived conversations must not obscure live items.
// Only request titles for IDs on the current page. Never copy titles to SQLite.
fn visible_items(
    db: &Connection,
    mut titles: impl FnMut(&HashSet<String>) -> Result<HashMap<String, String>, String>,
) -> Result<Vec<Item>, String> {
    let mut offset = 0;
    let mut items = Vec::new();
    loop {
        let batch = page(db, offset).map_err(|e| e.to_string())?;
        if batch.is_empty() {
            break;
        }
        let last = batch.len() < LIMIT;
        offset += batch.len();
        let ids = batch
            .iter()
            .map(|row| row.conversation_id.clone())
            .collect();
        let labels = titles(&ids)?;
        for mut item in batch {
            let Some(title) = labels.get(&item.conversation_id) else {
                continue;
            };
            item.title = title.clone();
            items.push(item);
            if items.len() == LIMIT {
                return Ok(items);
            }
        }
        if last {
            break;
        }
    }
    Ok(items)
}

fn acknowledge(db: &mut Connection, ids: &[String]) -> rusqlite::Result<bool> {
    let tx = db.transaction()?;
    let mut changed = false;
    for id in ids {
        changed |= tx.execute(
            "UPDATE notifications SET seen=1 WHERE id=?1 AND seen=0 AND kind<>'running'",
            [id],
        )? > 0;
    }
    if changed {
        tx.execute(
            "DELETE FROM notifications WHERE rowid IN (SELECT rowid FROM notifications WHERE seen=1 AND interaction='' ORDER BY created DESC,rowid DESC LIMIT -1 OFFSET ?1)", [LIMIT as i64]
        )?;
    }
    tx.commit()?;
    Ok(changed)
}

fn acknowledge_conversation(db: &mut Connection, conversation_id: &str) -> rusqlite::Result<bool> {
    if conversation_id.is_empty() {
        return Ok(false);
    }
    let tx = db.transaction()?;
    let changed = tx.execute(
        "UPDATE notifications SET seen=1 WHERE conversation=?1 AND seen=0 AND interaction='' AND kind<>'running'",
        [conversation_id],
    )? > 0;
    if changed {
        tx.execute(
            "DELETE FROM notifications WHERE rowid IN (SELECT rowid FROM notifications WHERE seen=1 AND interaction='' ORDER BY created DESC,rowid DESC LIMIT -1 OFFSET ?1)",
            [LIMIT as i64],
        )?;
    }
    tx.commit()?;
    Ok(changed)
}

pub(crate) fn mark_conversation_terminal_read(
    app: &AppHandle,
    conversation_id: &str,
) -> Result<bool, String> {
    let Some(store) = app.try_state::<Store>() else {
        return Ok(false);
    };
    let flushed = store.flush_for(app)?;
    let changed = {
        let mut db = store.db.lock();
        store.permit.check()?;
        acknowledge_conversation(&mut db, conversation_id).map_err(|e| e.to_string())?
    };
    if changed {
        push::wake(app);
    }
    if changed || flushed {
        let _ = app.emit(CHANGED, ());
    }
    Ok(changed)
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub(crate) fn device_notifications(app: AppHandle) -> Result<Inbox, String> {
    let store = app
        .try_state::<Store>()
        .ok_or("Notification host unavailable")?;
    store.permit.check()?;
    if store.flush_for(&app)? {
        let _ = app.emit(CHANGED, ());
    }
    let items = visible_items(&store.db.lock(), |ids| visible_titles(&app, ids))?;
    store.permit.check()?;
    let unread = items.iter().filter(|item| !item.read).count();
    let notifications_enabled = app
        .state::<AppState>()
        .settings_read()
        .chat_completion_notifications;
    Ok(Inbox {
        items,
        unread,
        notifications_enabled,
    })
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub(crate) fn device_notifications_read(app: AppHandle, ids: Vec<String>) -> Result<(), String> {
    if ids.len() > LIMIT {
        return Err("Too many notification IDs".into());
    }
    let store = app
        .try_state::<Store>()
        .ok_or("Notification host unavailable")?;
    let flushed = store.flush_for(&app)?;
    let changed = {
        let mut db = store.db.lock();
        store.permit.check()?;
        acknowledge(&mut db, &ids).map_err(|e| e.to_string())?
    };
    if changed {
        push::wake(&app);
    }
    if changed || flushed {
        let _ = app.emit(CHANGED, ());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(db: &Connection, run: &str, action: Action) -> bool {
        apply(
            db,
            &Change {
                conversation: "thread".into(),
                run: run.into(),
                at: 1234,
                action,
            },
        )
        .unwrap()
    }

    fn open() -> Connection {
        crate::host_wiring::install_all_hosts();
        let db = Connection::open_in_memory().unwrap();
        initialize(&db).unwrap();
        db
    }

    #[test]
    fn protocol_observer_records_only_routing_data_and_retires_live_approval() {
        use crate::chat::protocol::{
            ChatProtocolScope, ChatRunEventEnvelope, CHAT_PROTOCOL_VERSION,
        };
        use crate::kivio_link::ownership::ServerOwnershipGuard;
        let dir = tempfile::tempdir().unwrap();
        let owner = ServerOwnershipGuard::acquire(dir.path()).unwrap();
        let app = AppHandle::new(dir.path().to_owned());
        install(&app, dir.path(), owner.write_permit()).unwrap();
        let event = |seq, event| {
            ChatProtocolEvent::Run(ChatRunEventEnvelope {
                protocol_version: CHAT_PROTOCOL_VERSION,
                scope: ChatProtocolScope::Run,
                conversation_id: "conversation".into(),
                run_id: "r1".into(),
                message_id: "m1".into(),
                seq,
                base_revision: 0,
                event,
            })
        };
        let inbox = app.state::<Store>();
        let items = || {
            inbox.flush(&[]).unwrap();
            page(&inbox.db.lock(), 0).unwrap()
        };
        observe(&app, &event(1, ChatRunEvent::RunStarted { recovery: None }));
        observe(&app, &event(2, ChatRunEvent::SessionConsentRequested));
        let prompt = items();
        assert_eq!(prompt.len(), 1);
        assert_eq!(prompt[0].kind, "approval");
        assert_eq!(prompt[0].message_id.as_deref(), Some("m1"));
        assert_eq!(prompt[0].run_id.as_deref(), Some("r1"));
        assert_eq!(prompt[0].interaction_id.as_deref(), Some("r1"));
        consent_resolved(&app, "r1");
        assert!(items().is_empty());
        let complete = event(
            3,
            ChatRunEvent::RunFailed {
                error: "private diagnostic".into(),
                full: "private reply".into(),
                conversation_revision: 2,
            },
        );
        observe(&app, &complete);
        observe(&app, &complete);
        let failed = items();
        assert_eq!(failed.len(), 1);
        assert_eq!(failed[0].kind, "failed");
        assert!(!serde_json::to_string(&failed).unwrap().contains("private"));
        device_notifications_read(app.clone(), vec![failed[0].id.clone()]).unwrap();
        assert!(items()[0].read);
        drop(owner);
        assert!(device_notifications_read(app.clone(), vec![failed[0].id.clone()]).is_err());
    }

    #[test]
    fn scheduler_restart_recovers_an_interruption_before_the_first_chat_event() {
        use crate::kivio_link::ownership::ServerOwnershipGuard;
        let dir = tempfile::tempdir().unwrap();
        let owner = ServerOwnershipGuard::acquire(dir.path()).unwrap();
        let tasks =
            ScheduledTasks::load_owned(dir.path().join("scheduled_tasks"), owner.write_permit())
                .unwrap();
        let (task, _) = crate::scheduled_tasks::tests::start_running_job(&tasks);
        drop(tasks);
        for _ in 0..2 {
            let app = AppHandle::new(dir.path().to_owned());
            crate::host_lifecycle::install_host_work(&app, dir.path(), Some(&owner)).unwrap();
            install(&app, dir.path(), owner.write_permit()).unwrap();
            let rows = page(&app.state::<Store>().db.lock(), 0).unwrap();
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].kind, "interrupted");
            assert_eq!(rows[0].conversation_id, task.conversation_id);
        }
    }

    #[test]
    fn failed_transaction_retries_in_order_and_preserves_the_original_read_key() {
        use crate::kivio_link::ownership::ServerOwnershipGuard;
        let dir = tempfile::tempdir().unwrap();
        let owner = ServerOwnershipGuard::acquire(dir.path()).unwrap();
        let store = Store {
            db: Arc::new(Mutex::new(open())),
            permit: owner.write_permit(),
            pending: Mutex::default(),
        };
        let event = |action| Change {
            conversation: "thread".into(),
            run: "r".into(),
            action,
            at: 1,
        };
        store.db.lock().execute_batch("CREATE TRIGGER blocked BEFORE UPDATE ON notifications BEGIN SELECT RAISE(ABORT,'unavailable'); END;").unwrap();
        store.pending.lock().extend([
            event(Action::Start("m".into())),
            event(Action::Finish(Some("failed"))),
        ]);
        assert!(store.flush(&[]).is_err());
        assert_eq!(store.pending.lock().len(), 2);
        store
            .db
            .lock()
            .execute_batch("DROP TRIGGER blocked;")
            .unwrap();
        store
            .pending
            .lock()
            .push(event(Action::Finish(Some("completed"))));
        assert!(store.flush(&[]).unwrap());
        let rows = page(&store.db.lock(), 0).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].kind, "failed");
        let id = rows[0].id.clone();
        store
            .pending
            .lock()
            .push(event(Action::Finish(Some("failed"))));
        assert!(!store.flush(&[]).unwrap());
        assert_eq!(page(&store.db.lock(), 0).unwrap()[0].id, id);
    }

    #[test]
    fn replay_and_late_read_receipts_cannot_change_another_turn() {
        let mut db = open();
        let finish = || Action::Finish(Some("completed"));
        assert!(write(&db, "one", finish()));
        let first = page(&db, 0).unwrap().pop().unwrap();
        assert!(!write(&db, "one", finish()));
        assert!(write(&db, "two", finish()));
        let ids = [first.id.clone()];
        assert!(acknowledge(&mut db, &ids).unwrap());
        assert!(!acknowledge(&mut db, &ids).unwrap());
        assert!(!write(&db, "one", finish()));
        let rows = page(&db, 0).unwrap();
        assert_eq!(rows.len(), 2);
        assert!(!rows[0].read);
        assert_ne!(rows[0].id, first.id);
        assert!(rows[1].read);
        assert_eq!(rows[1].id, first.id);
    }

    #[test]
    fn resolving_one_interaction_does_not_remove_another_or_mark_the_result_read() {
        let mut db = open();
        write(&db, "run", Action::Start("message".into()));
        assert!(page(&db, 0).unwrap().is_empty());
        write(&db, "run", Action::Ask("tool:p".into(), "approval"));
        write(&db, "run", Action::Ask("prompt:p".into(), "question"));
        assert!(!write(
            &db,
            "run",
            Action::Ask("prompt:p".into(), "question")
        ));
        assert_eq!(page(&db, 0).unwrap().len(), 2);
        write(&db, "run", Action::Resolve("tool:p".into()));
        let rows = page(&db, 0).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].kind, "question");
        let ids = [rows[0].id.clone()];
        acknowledge(&mut db, &ids).unwrap();
        write(&db, "run", Action::Finish(Some("failed")));
        acknowledge(&mut db, &ids).unwrap();
        let rows = page(&db, 0).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].kind, "failed");
        assert!(!rows[0].read);
    }

    #[test]
    fn restart_keeps_seen_results_and_recovers_inflight_only_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("notifications.sqlite3");
        let mut db = Connection::open(&path).unwrap();
        initialize(&db).unwrap();
        write(&db, "done", Action::Finish(Some("completed")));
        let seen = page(&db, 0).unwrap().pop().unwrap().id;
        acknowledge(&mut db, &[seen]).unwrap();
        write(&db, "waiting", Action::Start("assistant-id".into()));
        write(&db, "waiting", Action::Ask("q".into(), "question"));
        write(&db, "task:run", Action::Start("task-id".into()));
        drop(db);
        let mut db = Connection::open(path).unwrap();
        initialize(&db).unwrap();
        recover(&mut db, |conversation, run, anchor| {
            assert_eq!(conversation, "thread");
            if run == "task:run" {
                assert_eq!(anchor, "task-id");
                return task_outcome(RunStatus::Skipped);
            }
            assert_eq!(anchor, "assistant-id");
            Some("interrupted")
        })
        .unwrap();
        recover(&mut db, |_, _, _| panic!("already recovered")).unwrap();
        let rows = page(&db, 0).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].kind, "interrupted");
        assert!(!rows[0].read);
        assert!(rows[1].read);
    }

    #[test]
    fn archived_rows_cannot_hide_visible_threads_and_silent_turns_leave_no_notice() {
        let db = open();
        write(&db, "silent", Action::Start("m".into()));
        write(&db, "silent", Action::Finish(None));
        assert!(page(&db, 0).unwrap().is_empty());
        write(&db, "old", Action::Finish(Some("completed")));
        for i in 0..LIMIT {
            apply(
                &db,
                &Change {
                    conversation: "archived".into(),
                    run: format!("gone-{i}"),
                    at: 1235,
                    action: Action::Finish(Some("failed")),
                },
            )
            .unwrap();
        }
        let items = visible_items(&db, |ids| {
            assert!(ids.len() <= LIMIT);
            Ok(HashMap::from([("thread".into(), "current title".into())]))
        })
        .unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].title, "current title");
    }

    #[test]
    fn push_is_transactional_and_never_replays_for_a_later_subscriber() {
        use crate::kivio_link::ownership::ServerOwnershipGuard;
        let dir = tempfile::tempdir().unwrap();
        let owner = ServerOwnershipGuard::acquire(dir.path()).unwrap();
        let store = Store {
            db: Arc::new(Mutex::new(open())),
            permit: owner.write_permit(),
            pending: Mutex::default(),
        };
        let targets = [("live".to_string(), 1), ("future".to_string(), 3)];
        let send = |action| {
            store.pending.lock().push(Change {
                conversation: "thread".into(),
                run: "turn".into(),
                at: 2,
                action,
            });
            store.flush(&targets)
        };
        let count = || {
            store
                .db
                .lock()
                .query_row("SELECT count(*) FROM push_deliveries", [], |r| {
                    r.get::<_, i64>(0)
                })
                .unwrap()
        };
        send(Action::Start("m".into())).unwrap();
        assert_eq!(count(), 0);
        send(Action::Ask("p".into(), "question")).unwrap();
        assert_eq!(count(), 1);
        send(Action::Resolve("p".into())).unwrap();
        assert_eq!(count(), 0);
        store.db.lock().execute_batch("CREATE TRIGGER blocked BEFORE INSERT ON push_deliveries BEGIN SELECT RAISE(ABORT,'unavailable'); END;").unwrap();
        assert!(send(Action::Finish(Some("failed"))).is_err());
        assert!(page(&store.db.lock(), 0).unwrap().is_empty());
        store
            .db
            .lock()
            .execute_batch("DROP TRIGGER blocked")
            .unwrap();
        store.flush(&targets).unwrap();
        assert_eq!(count(), 1);
        let items = page(&store.db.lock(), 0).unwrap();
        acknowledge(&mut store.db.lock(), &[items[0].id.clone()]).unwrap();
        assert_eq!(count(), 0);
        assert!(!send(Action::Ask("late".into(), "approval")).unwrap());
        assert!(!send(Action::Finish(Some("failed"))).unwrap());
        assert_eq!(count(), 0);
    }

    #[test]
    fn active_viewer_suppresses_terminal_pushes_delays_prompt_pushes_and_conversation_read_keeps_prompts(
    ) {
        use crate::kivio_link::ownership::ServerOwnershipGuard;
        let dir = tempfile::tempdir().unwrap();
        let owner = ServerOwnershipGuard::acquire(dir.path()).unwrap();
        let store = Store {
            db: Arc::new(Mutex::new(open())),
            permit: owner.write_permit(),
            pending: Mutex::default(),
        };
        let targets = [("mobile".to_string(), 1)];

        // 1. Terminal completion while actively viewing lands seen=1 with 0 push queued.
        store.pending.lock().push(Change {
            conversation: "conv_viewed".into(),
            run: "chat:r_viewed".into(),
            at: 1000,
            action: Action::Finish(Some("completed")),
        });
        store
            .flush_with_viewing(&targets, |cid| cid == "conv_viewed")
            .unwrap();
        let rows = page(&store.db.lock(), 0).unwrap();
        assert_eq!(rows.len(), 1);
        assert!(
            rows[0].read,
            "actively viewed completion must land pre-read"
        );
        let pushes: i64 = store
            .db
            .lock()
            .query_row("SELECT count(*) FROM push_deliveries", [], |r| r.get(0))
            .unwrap();
        assert_eq!(pushes, 0, "actively viewed completion must not buzz mobile");

        // 2. Interactive approval while actively viewing stays unread in Triage and delays push by 12s.
        store.pending.lock().push(Change {
            conversation: "conv_viewed".into(),
            run: "chat:r_ask".into(),
            at: 2000,
            action: Action::Ask("tool:t1".into(), "approval"),
        });
        store
            .flush_with_viewing(&targets, |cid| cid == "conv_viewed")
            .unwrap();
        let ask_due: i64 = store
            .db
            .lock()
            .query_row("SELECT due FROM push_deliveries", [], |r| r.get(0))
            .unwrap();
        assert_eq!(ask_due, 2000 + VIEWED_PROMPT_PUSH_GRACE_MS);

        // 3. Unviewed completion queues immediate push; `acknowledge_conversation` marks terminal
        // rows read without touching the live interactive approval!
        store.pending.lock().push(Change {
            conversation: "conv_viewed".into(),
            run: "chat:r_away".into(),
            at: 3000,
            action: Action::Finish(Some("completed")),
        });
        store.flush_with_viewing(&targets, |_| false).unwrap();
        assert!(acknowledge_conversation(&mut store.db.lock(), "conv_viewed").unwrap());
        let after = page(&store.db.lock(), 0).unwrap();
        let approval = after.iter().find(|r| r.kind == "approval").unwrap();
        assert!(
            !approval.read,
            "interactive approval must remain unread until answered"
        );
        assert!(
            after
                .iter()
                .filter(|r| r.kind == "completed")
                .all(|r| r.read),
            "all terminal completions for conversation must be marked read"
        );
    }

    #[tokio::test]
    async fn chat_get_conversation_honors_mark_viewed_false_for_unread_notifications() {
        use crate::kivio_link::ownership::ServerOwnershipGuard;
        let dir = tempfile::tempdir().unwrap();
        let owner = ServerOwnershipGuard::acquire(dir.path()).unwrap();
        let app = AppHandle::new(dir.path().to_owned());
        app.manage(crate::state::test_app_state());
        app.manage(crate::chat::repository::ConversationRepository::default());
        install(&app, dir.path(), owner.write_permit()).unwrap();

        let conv: crate::chat::Conversation = serde_json::from_value(serde_json::json!({
            "id": "conv_unread_probe",
            "title": "Unread probe",
            "provider_id": "",
            "model": "",
            "messages": [],
            "created_at": 1,
            "updated_at": 1
        }))
        .unwrap();
        crate::chat::repository::repository(&app)
            .create(&app, conv)
            .await
            .unwrap();

        let inbox = app.state::<Store>();
        inbox.pending.lock().push(Change {
            conversation: "conv_unread_probe".into(),
            run: "chat:r_unread_probe".into(),
            at: 1000,
            action: Action::Finish(Some("completed")),
        });
        inbox.flush_with_viewing(&[], |_| false).unwrap();

        crate::chat::commands::catalog::chat_get_conversation(
            app.clone(),
            "conv_unread_probe".into(),
            Some(false),
        )
        .await
        .unwrap();
        let after_probe = page(&inbox.db.lock(), 0).unwrap();
        assert_eq!(after_probe.len(), 1);
        assert!(
            !after_probe[0].read,
            "markViewed=false read must not mark unread terminal notifications as read"
        );

        crate::chat::commands::catalog::chat_get_conversation(
            app.clone(),
            "conv_unread_probe".into(),
            None,
        )
        .await
        .unwrap();
        let after_open = page(&inbox.db.lock(), 0).unwrap();
        assert_eq!(after_open.len(), 1);
        assert!(
            after_open[0].read,
            "default conversation open must mark terminal notifications as read"
        );
    }
}
