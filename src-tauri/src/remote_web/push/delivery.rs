//! Durable, single-consumer delivery. The only routing value in SQLite is an
//! opaque generation. It stops resolving immediately on rotation or revocation.
use super::{crypto, enabled, Service};
use crate::host::{async_runtime, AppHandle, Manager};
use chrono::Utc;
use futures::{stream, StreamExt};
use parking_lot::Mutex;
use reqwest::{
    header::{HeaderValue, AUTHORIZATION, RETRY_AFTER},
    Client, StatusCode,
};
use rusqlite::{params, Connection};
use serde_json::json;
use std::{sync::Arc, time::Duration};
use uuid::Uuid;

const LIFETIME: i64 = 300_000;
type Database = Arc<Mutex<Connection>>;

pub(crate) fn init_queue(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "PRAGMA foreign_keys=ON;
         CREATE TABLE IF NOT EXISTS push_deliveries(
           notice TEXT NOT NULL REFERENCES notifications(id) ON DELETE CASCADE,
           generation TEXT NOT NULL, due INTEGER NOT NULL,attempts INTEGER NOT NULL DEFAULT 0,
           PRIMARY KEY(notice,generation)
         );
         CREATE INDEX IF NOT EXISTS push_due ON push_deliveries(due);
         CREATE TRIGGER IF NOT EXISTS push_mark_read AFTER UPDATE OF seen ON notifications
         WHEN NEW.seen=1 BEGIN DELETE FROM push_deliveries WHERE notice=NEW.id; END;",
    )
}

pub(crate) fn enqueue(
    db: &Connection,
    run: &str,
    interaction: &str,
    created: i64,
    targets: &[(String, i64)],
) -> rusqlite::Result<()> {
    for (generation, since) in targets {
        if *since > created {
            continue;
        }
        db.execute(
            "INSERT OR IGNORE INTO push_deliveries(notice,generation,due)
             SELECT id,?3,?4 FROM notifications WHERE run=?1 AND interaction=?2
               AND seen=0 AND kind<>'running' AND created=?4",
            params![run, interaction, generation, created],
        )?;
    }
    Ok(())
}

pub(super) fn client() -> reqwest::Result<Client> {
    Client::builder()
        .https_only(true)
        .no_proxy()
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
        "SELECT d.notice,d.generation,n.kind,n.created,d.attempts,n.conversation FROM push_deliveries d
         JOIN notifications n ON n.id=d.notice WHERE d.due<=?1 ORDER BY d.due LIMIT 16",
    )?;
    let rows = query.query_map([now], |row| {
        Ok(Job {
            id: row.get(0)?,
            generation: row.get(1)?,
            kind: row.get(2)?,
            created: row.get(3)?,
            attempts: row.get(4)?,
            conversation: row.get(5)?,
        })
    })?;
    rows.collect()
}

fn finish(db: &Connection, job: &Job, outcome: Outcome, now: i64) -> rusqlite::Result<()> {
    if let Outcome::Retry(retry_after) = outcome {
        let delay = (2000i64 << job.attempts.clamp(0, 5)).max(retry_after);
        let next = now.saturating_add(delay);
        if next < job.created.saturating_add(LIFETIME) {
            db.execute(
                "UPDATE push_deliveries SET due=?3,attempts=attempts+1 WHERE notice=?1 AND generation=?2",
                params![job.id,job.generation,next])?;
            return Ok(());
        }
    }
    db.execute(
        "DELETE FROM push_deliveries WHERE notice=?1 AND generation=?2",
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
    app: &AppHandle,
    db: &Database,
    client: &Client,
    job: &Job,
) -> Result<reqwest::RequestBuilder, Outcome> {
    let service = app.state::<Service>();
    let now = Utc::now().timestamp_millis();
    let ttl = job.created.saturating_add(LIFETIME).saturating_sub(now) / 1000;
    if ttl <= 0 || ttl > LIFETIME / 1000 || !enabled(app) {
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
    if sub.expiration_time.is_some_and(|expiry| expiry <= now) || job.created < device.registered_at
    {
        return Err(Outcome::Done);
    }
    let visible = crate::chat::inbox::visible_titles(app, &[job.conversation.clone()].into())
        .map_err(|_| Outcome::Retry(0))?;
    if visible.is_empty() {
        return Err(Outcome::Done);
    }
    if sub.unified_push == Some(false) && job.kind == "completed" {
        return Err(Outcome::Done);
    }
    let url = sub.target().map_err(|_| Outcome::Done)?;
    let ciphertext = crypto::seal(&sub.keys, &message(&service.environment, job, device.zh))
        .map_err(|_| Outcome::Retry(0))?;
    // A read or resolved prompt may have overtaken this batch.
    let queued = db
        .lock()
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM push_deliveries WHERE notice=?1 AND generation=?2)",
            params![job.id, job.generation],
            |r| r.get::<_, bool>(0),
        )
        .map_err(|_| Outcome::Retry(0))?;
    if !queued
        || service.permit.check().is_err()
        || !device.active(app)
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
        let gateway = app
            .try_state::<Arc<super::RemoteWebGateway>>()
            .ok_or(Outcome::Done)?;
        return gateway
            .kivio_link()
            .connector()
            .mobile_notification(&sub.endpoint, owner, &job.id, &job.kind, ttl, &ciphertext)
            .ok_or(Outcome::Done);
    }
    let auth = crypto::vapid(&secret, &url.origin().ascii_serialization(), now / 1000)
        .map_err(|_| Outcome::Retry(0))?;
    let mut header = HeaderValue::from_str(&auth).map_err(|_| Outcome::Retry(0))?;
    header.set_sensitive(true);
    Ok(client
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
        .body(ciphertext))
}

async fn deliver(app: AppHandle, db: Database, client: Client, job: Job) {
    let request = {
        let app = app.clone();
        let db = db.clone();
        async_runtime::spawn_blocking(move || (prepare(&app, &db, &client, &job), job)).await
    };
    let Ok((request, job)) = request else { return };
    let outcome = match request {
        Ok(request) => match request.send().await {
            Ok(response) => result(response.status(), response.headers().get(RETRY_AFTER)),
            Err(_) => Outcome::Retry(0),
        },
        Err(outcome) => outcome,
    };
    let _ = async_runtime::spawn_blocking(move || {
        let service = app.state::<Service>();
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
        if finish(&db.lock(), &job, outcome, Utc::now().timestamp_millis()).is_err() {
            eprintln!("Web Push receipt write failed");
        }
    })
    .await;
}

pub(super) async fn worker(app: AppHandle, db: Database, client: Client) {
    let service = app.state::<Service>();
    let mut last_pruned = 0;
    loop {
        let now = Utc::now().timestamp_millis();
        let prune = now.saturating_sub(last_pruned) >= 60_000;
        if prune {
            last_pruned = now;
        }
        let batch = {
            let app = app.clone();
            let db = db.clone();
            async_runtime::spawn_blocking(move || {
                let service = app.state::<Service>();
                service.permit.check().ok()?;
                if prune {
                    let _ = service.edit(|file| {
                        file.prune(now, |device| device.active(&app));
                        Ok(())
                    });
                }
                let db = db.lock();
                let jobs = due(&db, now).unwrap_or_default();
                let next: Option<i64> = db
                    .query_row("SELECT MIN(due) FROM push_deliveries", [], |row| row.get(0))
                    .unwrap_or(None);
                Some((jobs, next))
            })
            .await
        };
        let Ok(Some((jobs, next))) = batch else { break };
        let wait = next.map_or(60_000, |at| at.saturating_sub(now).clamp(250, 60_000));
        stream::iter(jobs)
            .for_each_concurrent(4, |job| {
                deliver(app.clone(), db.clone(), client.clone(), job)
            })
            .await;
        tokio::select! {
            _=service.permit.wait_for_loss()=>break,
            _=service.wake.notified()=>(),
            _=tokio::time::sleep(Duration::from_millis(wait as u64))=>(),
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
}
