//! Durable, single-consumer delivery. The only routing value in SQLite is an
//! opaque generation. It stops resolving immediately on rotation or revocation.
use std::{sync::Arc, time::Duration};

use chrono::Utc;
use futures::{stream, StreamExt};
use parking_lot::Mutex;
use reqwest::{
    header::{HeaderValue, AUTHORIZATION, RETRY_AFTER},
    Client, StatusCode,
};
use rusqlite::{params, Connection};
use serde_json::json;
use uuid::Uuid;

use super::{crypto, PushService};

const LIFETIME: i64 = 300_000;
const SENT_NATIVE_RETENTION_MS: i64 = 86_400_000;
type Database = Arc<Mutex<Connection>>;

pub fn init_queue(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "PRAGMA foreign_keys=ON;
         CREATE TABLE IF NOT EXISTS push_deliveries(
           notice TEXT NOT NULL REFERENCES notifications(id) ON DELETE CASCADE,
           generation TEXT NOT NULL, due INTEGER NOT NULL,attempts INTEGER NOT NULL DEFAULT 0,
           PRIMARY KEY(notice,generation)
         );
         CREATE INDEX IF NOT EXISTS push_due ON push_deliveries(due);
         CREATE TABLE IF NOT EXISTS push_sent_native(
           notice TEXT NOT NULL,
           generation TEXT NOT NULL,
           sent_at INTEGER NOT NULL,
           PRIMARY KEY(notice,generation)
         );
         CREATE TABLE IF NOT EXISTS push_dismissals(
           notice TEXT NOT NULL,
           generation TEXT NOT NULL,
           due INTEGER NOT NULL,
           attempts INTEGER NOT NULL DEFAULT 0,
           created INTEGER NOT NULL,
           PRIMARY KEY(notice,generation)
         );
         CREATE INDEX IF NOT EXISTS push_dismiss_due ON push_dismissals(due);
         CREATE TRIGGER IF NOT EXISTS push_mark_read AFTER UPDATE OF seen ON notifications
         WHEN NEW.seen=1 BEGIN DELETE FROM push_deliveries WHERE notice=NEW.id; END;
         CREATE TRIGGER IF NOT EXISTS push_read_dismiss AFTER UPDATE OF seen ON notifications
         WHEN OLD.seen=0 AND NEW.seen=1 BEGIN
           INSERT OR IGNORE INTO push_dismissals(notice, generation, due, created)
             SELECT NEW.id, s.generation, (CAST(strftime('%s','now') AS INTEGER) * 1000),
                    (CAST(strftime('%s','now') AS INTEGER) * 1000)
             FROM push_sent_native s WHERE s.notice = NEW.id;
           DELETE FROM push_sent_native WHERE notice = NEW.id;
         END;
         CREATE TRIGGER IF NOT EXISTS push_resolve_dismiss AFTER DELETE ON notifications
         WHEN OLD.interaction<>'' BEGIN
           INSERT OR IGNORE INTO push_dismissals(notice, generation, due, created)
             SELECT OLD.id, s.generation, (CAST(strftime('%s','now') AS INTEGER) * 1000),
                    (CAST(strftime('%s','now') AS INTEGER) * 1000)
             FROM push_sent_native s WHERE s.notice = OLD.id;
           DELETE FROM push_sent_native WHERE notice = OLD.id;
         END;",
    )
}

pub fn enqueue(
    db: &Connection,
    run: &str,
    interaction: &str,
    created: i64,
    targets: &[(String, i64)],
) -> rusqlite::Result<()> {
    enqueue_at(db, run, interaction, created, created, targets)
}

pub fn enqueue_at(
    db: &Connection,
    run: &str,
    interaction: &str,
    created: i64,
    due: i64,
    targets: &[(String, i64)],
) -> rusqlite::Result<()> {
    for (generation, since) in targets {
        if *since > created {
            continue;
        }
        db.execute(
            "INSERT OR IGNORE INTO push_deliveries(notice,generation,due)
             SELECT id,?3,?5 FROM notifications WHERE run=?1 AND interaction=?2
               AND seen=0 AND kind<>'running' AND created=?4",
            params![run, interaction, generation, created, due],
        )?;
    }
    Ok(())
}

pub(super) fn client() -> reqwest::Result<Client> {
    crate::network::http_client_builder()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .timeout(Duration::from_secs(12))
        .build()
}

struct Job {
    id: String,
    generation: String,
    kind: String,
    created: i64,
    attempts: i64,
    conversation: String,
    dismiss: bool,
}

enum Outcome {
    Done,
    Expired,
    Retry(i64),
}

fn result(status: StatusCode, after: Option<&HeaderValue>) -> Outcome {
    if matches!(status, StatusCode::NOT_FOUND | StatusCode::GONE) {
        return Outcome::Expired;
    }
    if status.is_server_error()
        || matches!(
            status,
            StatusCode::TOO_MANY_REQUESTS | StatusCode::REQUEST_TIMEOUT
        )
    {
        let wait = after
            .and_then(|v| v.to_str().ok())
            .and_then(|v| {
                v.parse::<i64>().ok().or_else(|| {
                    chrono::DateTime::parse_from_rfc2822(v)
                        .ok()
                        .map(|date| date.timestamp() - Utc::now().timestamp())
                })
            })
            .unwrap_or_default()
            .max(0);
        return Outcome::Retry(wait.saturating_mul(1000));
    }
    // Other 4xx and redirects cannot be repaired by replaying the request.
    Outcome::Done
}

fn due(db: &Connection, now: i64) -> rusqlite::Result<Vec<Job>> {
    let mut query = db.prepare(
        "SELECT d.notice,d.generation,n.kind,n.created,d.attempts,n.conversation,0,d.due
           FROM push_deliveries d JOIN notifications n ON n.id=d.notice WHERE d.due<=?1
         UNION ALL
         SELECT x.notice,x.generation,'dismiss',x.created,x.attempts,'',1,x.due
           FROM push_dismissals x WHERE x.due<=?1
         ORDER BY 8 ASC LIMIT 16",
    )?;
    let rows = query.query_map([now], |row| {
        Ok(Job {
            id: row.get(0)?,
            generation: row.get(1)?,
            kind: row.get(2)?,
            created: row.get(3)?,
            attempts: row.get(4)?,
            conversation: row.get(5)?,
            dismiss: row.get::<_, i64>(6)? != 0,
        })
    })?;
    rows.collect()
}

fn finish(db: &Connection, job: &Job, outcome: Outcome, now: i64) -> rusqlite::Result<()> {
    let table = if job.dismiss {
        "push_dismissals"
    } else {
        "push_deliveries"
    };
    if let Outcome::Retry(retry_after) = outcome {
        let delay = (2000i64 << job.attempts.clamp(0, 5)).max(retry_after);
        let next = now.saturating_add(delay);
        if next < job.created.saturating_add(LIFETIME) {
            db.execute(
                &format!(
                    "UPDATE {table} SET due=?3,attempts=attempts+1 WHERE notice=?1 AND generation=?2"
                ),
                params![job.id, job.generation, next],
            )?;
            return Ok(());
        }
    }
    db.execute(
        &format!("DELETE FROM {table} WHERE notice=?1 AND generation=?2"),
        params![job.id, job.generation],
    )?;
    Ok(())
}

fn message(environment: &str, job: &Job, zh: bool) -> Vec<u8> {
    json!({"id":job.id,"environmentId":environment,"kind":job.kind,"zh":zh})
        .to_string()
        .into_bytes()
}

fn prepare(
    service: &PushService,
    db: &Database,
    client: &Client,
    job: &Job,
) -> Result<(reqwest::RequestBuilder, bool), Outcome> {
    let now = Utc::now().timestamp_millis();
    let ttl = job.created.saturating_add(LIFETIME).saturating_sub(now) / 1000;
    if ttl <= 0 || ttl > LIFETIME / 1000 || !service.host.notifications_enabled() {
        return Err(Outcome::Done);
    }
    let (secret, device) = {
        let data = service.data.lock();
        let device = data
            .devices
            .iter()
            .find(|d| d.generation == job.generation)
            .ok_or(Outcome::Done)?;
        (data.signing_key.clone(), device.clone())
    };
    let sub = &device.subscription;
    let is_native_link = sub.route_owner.is_some();
    // Standard browser WebPush requires every delivered event to display a visible
    // alert (WebKit userVisibleOnly); silent dismissals are sent only to native mobile routes.
    if job.dismiss && !is_native_link {
        return Err(Outcome::Done);
    }
    if sub.expiration_time.is_some_and(|expiry| expiry <= now)
        || (!job.dismiss && job.created < device.registered_at)
    {
        return Err(Outcome::Done);
    }
    if !job.dismiss {
        let visible = service
            .host
            .conversation_is_visible(&job.conversation)
            .map_err(|_| Outcome::Retry(0))?;
        if !visible {
            return Err(Outcome::Done);
        }
        if sub.unified_push == Some(false) && job.kind == "completed" {
            return Err(Outcome::Done);
        }
    }
    let url = sub.target().map_err(|_| Outcome::Done)?;
    let ciphertext = crypto::seal(&sub.keys, &message(&service.environment, job, device.zh))
        .map_err(|_| Outcome::Retry(0))?;
    // A read or resolved prompt may have overtaken this batch.
    let table = if job.dismiss {
        "push_dismissals"
    } else {
        "push_deliveries"
    };
    let queued = db
        .lock()
        .query_row(
            &format!("SELECT EXISTS(SELECT 1 FROM {table} WHERE notice=?1 AND generation=?2)"),
            params![job.id, job.generation],
            |r| r.get::<_, bool>(0),
        )
        .map_err(|_| Outcome::Retry(0))?;
    if !queued
        || service.permit.check().is_err()
        || !device.active(&service.gateway)
        || !service
            .data
            .lock()
            .devices
            .iter()
            .any(|d| d.generation == job.generation)
    {
        return Err(Outcome::Done);
    }
    if let Some(owner) = &sub.route_owner {
        return service
            .gateway
            .kivio_link()
            .connector()
            .mobile_notification(&sub.endpoint, owner, &job.id, &job.kind, ttl, &ciphertext)
            .map(|req| (req, true))
            .ok_or(Outcome::Done);
    }
    let auth = crypto::vapid(&secret, &url.origin().ascii_serialization(), now / 1000)
        .map_err(|_| Outcome::Retry(0))?;
    let mut header = HeaderValue::from_str(&auth).map_err(|_| Outcome::Retry(0))?;
    header.set_sensitive(true);
    Ok((
        client
            .post(url)
            .header(AUTHORIZATION, header)
            .header("Content-Encoding", "aes128gcm")
            .header("Content-Type", "application/octet-stream")
            .header("TTL", ttl.to_string())
            .header(
                "Topic",
                Uuid::parse_str(&job.id)
                    .map_err(|_| Outcome::Done)?
                    .simple()
                    .to_string(),
            )
            .body(ciphertext),
        false,
    ))
}

async fn deliver(service: Arc<PushService>, db: Database, client: Client, job: Job) {
    let request = {
        let service = Arc::clone(&service);
        let db = db.clone();
        tokio::task::spawn_blocking(move || (prepare(&service, &db, &client, &job), job)).await
    };
    let Ok((request, job)) = request else { return };
    let (outcome, sent_native) = match request {
        Ok((request, is_native_link)) => match request.send().await {
            Ok(response) => {
                let status = response.status();
                let out = result(status, response.headers().get(RETRY_AFTER));
                (out, is_native_link && !job.dismiss && status.is_success())
            }
            Err(_) => (Outcome::Retry(0), false),
        },
        Err(outcome) => (outcome, false),
    };
    let _ = tokio::task::spawn_blocking(move || {
        if service.permit.check().is_err() {
            return;
        }
        if matches!(outcome, Outcome::Expired) {
            let _ = service.edit(|file| {
                file.devices
                    .retain(|device| device.generation != job.generation);
                Ok(())
            });
        }
        let now_ms = Utc::now().timestamp_millis();
        let guard = db.lock();
        if sent_native {
            let _ = guard.execute(
                "INSERT OR REPLACE INTO push_sent_native(notice, generation, sent_at) VALUES (?1, ?2, ?3)",
                params![job.id, job.generation, now_ms],
            );
        }
        if finish(&guard, &job, outcome, now_ms).is_err() {
            eprintln!("Web Push receipt write failed");
        }
    })
    .await;
}

pub(super) async fn worker(service: Arc<PushService>, db: Database, client: Client) {
    let mut last_pruned = 0;
    loop {
        let now = Utc::now().timestamp_millis();
        let prune = now.saturating_sub(last_pruned) >= 60_000;
        if prune {
            last_pruned = now;
        }
        let batch = {
            let service = Arc::clone(&service);
            let db = db.clone();
            tokio::task::spawn_blocking(move || {
                service.permit.check().ok()?;
                if prune {
                    let _ = service.edit(|file| {
                        file.prune(now, |device| device.active(&service.gateway));
                        Ok(())
                    });
                }
                let db = db.lock();
                if prune {
                    let _ = db.execute(
                        "DELETE FROM push_sent_native WHERE sent_at < ?1",
                        [now.saturating_sub(SENT_NATIVE_RETENTION_MS)],
                    );
                }
                let jobs = due(&db, now).unwrap_or_default();
                let next: Option<i64> = db
                    .query_row(
                        "SELECT MIN(due) FROM (SELECT due FROM push_deliveries UNION ALL SELECT due FROM push_dismissals)",
                        [],
                        |row| row.get(0),
                    )
                    .unwrap_or(None);
                Some((jobs, next))
            })
            .await
        };
        let Ok(Some((jobs, next))) = batch else { break };
        let wait = next.map_or(60_000, |at| at.saturating_sub(now).clamp(250, 60_000));
        stream::iter(jobs)
            .for_each_concurrent(4, |job| {
                deliver(Arc::clone(&service), db.clone(), client.clone(), job)
            })
            .await;
        tokio::select! {
            _ = service.permit.wait_for_loss() => break,
            _ = service.wake.notified() => (),
            _ = tokio::time::sleep(Duration::from_millis(wait as u64)) => (),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_survives_restart_and_never_exceeds_the_notification_lifetime() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("queue");
        let db = Connection::open(&path).unwrap();
        db.execute_batch("CREATE TABLE notifications (id TEXT PRIMARY KEY, kind TEXT, created INTEGER,seen INTEGER,conversation TEXT);
          INSERT INTO notifications VALUES('n','approval',1,0,'private-thread');").unwrap();
        init_queue(&db).unwrap();
        db.execute(
            "INSERT INTO push_deliveries VALUES('n','generation',1,0)",
            [],
        )
        .unwrap();
        let job = due(&db, 1).unwrap().pop().unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&message("env", &job, false)).unwrap(),
            json!({"id":"n","kind":"approval","environmentId":"env","zh":false})
        );
        finish(&db, &job, result(StatusCode::SERVICE_UNAVAILABLE, None), 1).unwrap();
        drop(db);
        let db = Connection::open(&path).unwrap();
        assert!(due(&db, 2000).unwrap().is_empty());
        let job = due(&db, 2001).unwrap().pop().unwrap();
        assert_eq!(job.attempts, 1);
        finish(
            &db,
            &job,
            result(
                StatusCode::TOO_MANY_REQUESTS,
                Some(&HeaderValue::from_static("15")),
            ),
            2001,
        )
        .unwrap();
        assert!(due(&db, 17000).unwrap().is_empty());
        let job = due(&db, 17001).unwrap().pop().unwrap();
        assert_eq!(job.attempts, 2);
        finish(&db, &job, Outcome::Retry(0), LIFETIME - 1).unwrap();
        assert!(due(&db, i64::MAX).unwrap().is_empty());
        for status in [StatusCode::NOT_FOUND, StatusCode::GONE] {
            assert!(matches!(result(status, None), Outcome::Expired));
        }
        for status in [
            StatusCode::CREATED,
            StatusCode::TEMPORARY_REDIRECT,
            StatusCode::BAD_REQUEST,
        ] {
            assert!(matches!(result(status, None), Outcome::Done));
        }
    }

    #[test]
    fn native_sent_pushes_enqueue_e2ee_dismissal_on_read_or_resolve_without_affecting_browser_webpush(
    ) {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE notifications (
               id TEXT PRIMARY KEY, kind TEXT, created INTEGER,
               seen INTEGER, conversation TEXT, interaction TEXT NOT NULL DEFAULT ''
             );
             INSERT INTO notifications VALUES('n_done','completed',100,0,'conv_1','');
             INSERT INTO notifications VALUES('n_ask','approval',200,0,'conv_1','tool:1');",
        )
        .unwrap();
        init_queue(&db).unwrap();
        // Record native delivery only for `native_gen` (browser_gen never enters push_sent_native).
        db.execute(
            "INSERT INTO push_sent_native VALUES('n_done','native_gen',105), ('n_ask','native_gen',205)",
            [],
        )
        .unwrap();

        // 1. Marking terminal notice seen enqueues one `dismiss` job for `native_gen`.
        db.execute("UPDATE notifications SET seen=1 WHERE id='n_done'", [])
            .unwrap();
        // 2. Resolving interactive approval deletes the row and enqueues `dismiss` for `native_gen`.
        db.execute("DELETE FROM notifications WHERE id='n_ask'", [])
            .unwrap();

        let jobs = due(&db, i64::MAX).unwrap();
        assert_eq!(jobs.len(), 2);
        assert!(jobs
            .iter()
            .all(|j| j.dismiss && j.kind == "dismiss" && j.generation == "native_gen"));
        let ids: std::collections::HashSet<&str> = jobs.iter().map(|j| j.id.as_str()).collect();
        assert!(ids.contains("n_done") && ids.contains("n_ask"));
    }
}
