//! Bot-to-Bot requests over persistent links or a single authorized task. The destination owns
//! execution and reply text. After settlement the source keeps only receipt metadata.
pub mod paired;
pub mod workbench;

use super::{
    store::{now_secs, BotStore},
    types::BotAvatar,
};
use crate::peer_handoff::{self, PeerAccessLevel};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use uuid::Uuid;

pub const REMOTE_OUT_MESSAGE_PREFIX: &str = "msg_remote_out_";
pub const REMOTE_IN_MESSAGE_PREFIX: &str = "msg_remote_in_";

/// Return a portable avatar safe to transmit across devices (mascot, emoji, or bounded `data:image/` URI).
pub fn portable_avatar(avatar: &BotAvatar) -> Option<BotAvatar> {
    match avatar {
        BotAvatar::Mascot { id } if !id.trim().is_empty() => Some(avatar.clone()),
        BotAvatar::Emoji { emoji } if !emoji.trim().is_empty() => Some(avatar.clone()),
        BotAvatar::Image { data_url }
            if data_url.trim().starts_with("data:image/") && data_url.len() <= 256 * 1024 =>
        {
            Some(avatar.clone())
        }
        _ => None,
    }
}

pub fn portable_avatar_from_value(value: &Value) -> Option<BotAvatar> {
    let parsed: BotAvatar = serde_json::from_value(value.clone()).ok()?;
    portable_avatar(&parsed)
}

pub fn portable_avatar_from_json_str(raw: Option<&str>) -> Option<BotAvatar> {
    let raw = raw?.trim();
    if raw.is_empty() {
        return None;
    }
    let parsed: BotAvatar = serde_json::from_str(raw).ok()?;
    portable_avatar(&parsed)
}

pub fn remote_peer_key(environment: &str, remote_bot_id: &str) -> String {
    format!("remote:{environment}:{remote_bot_id}")
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    Directory,
    Send {
        operation: String,
        to: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expected_home: Option<String>,
        purpose: String,
        subject: String,
        body: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from_bot_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from_bot_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from_bot_avatar: Option<BotAvatar>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from_bot_color: Option<String>,
    },
    Status {
        operation: String,
    },
}

pub fn digest(parts: &[&str]) -> String {
    format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(parts).expect("strings serialize"))
    )
}

// Chat accepts host-issued msg_peer_<UUID> only. Local mail uses random v4
// IDs. Use custom v8 UUIDs for deterministic, loop-detectable remote mail.
pub fn message_id(parts: &[&str]) -> String {
    let digest = Sha256::digest(serde_json::to_vec(parts).expect("strings serialize"));
    let mut bytes = [0; 16];
    bytes.copy_from_slice(&digest[..16]);
    let uuid = uuid::Builder::from_bytes(bytes)
        .with_variant(uuid::Variant::RFC4122)
        .with_version(uuid::Version::Custom)
        .into_uuid();
    format!("msg_peer_{uuid}")
}

pub fn is_remote_message(id: &str) -> bool {
    id.strip_prefix("msg_peer_")
        .and_then(|value| Uuid::parse_str(value).ok())
        .is_some_and(|id| id.get_version_num() == 8)
}

pub fn is_origin(id: &str) -> bool {
    id.strip_prefix("remote_bot:")
        .is_some_and(|key| key.len() == 64 && key.bytes().all(|b| b.is_ascii_hexdigit()))
}

pub fn eligible(link: &peer_handoff::PeerLinkRecord) -> bool {
    link.access == PeerAccessLevel::FullAccess
        && link.repeatable_task.is_none()
        && peer_handoff::parse_rfc3339_ms(&link.expires_at)
            .is_some_and(|expiry| expiry > chrono::Utc::now().timestamp_millis())
}

pub fn validate(to: &str, purpose: &str, subject: &str, body: &str) -> Result<(), String> {
    if !matches!(purpose, "question" | "handoff")
        || to.trim().is_empty()
        || to.len() > 256
        || subject.trim().is_empty()
        || subject.chars().count() > 200
        || body.trim().is_empty()
        || body.len() > 32 * 1024
    {
        return Err("无效的跨设备请求".into());
    }
    Ok(())
}

pub fn reserve(
    conn: &rusqlite::Connection,
    operation: &str,
    fingerprint: &str,
    env: Uuid,
    linked_at: &str,
    thread: &str,
    bot: &str,
    phase: &str,
) -> Result<(bool, String), String> {
    let now = now_secs();
    let fresh = conn.execute("INSERT OR IGNORE INTO bot_remote_receipts
            (operation,fingerprint,environment,linked_at,conversation,bot,phase,next_check,created_at)
            VALUES (?1,?2,?3,?4,?5,?6,?9,?7,?8)",
            params![operation, fingerprint, env.to_string(), linked_at, thread, bot, now+2, now,phase],
        ).map_err(|e| e.to_string())? > 0;
    let phase = conn
        .query_row(
            "SELECT phase FROM bot_remote_receipts WHERE operation=?1 AND fingerprint=?2",
            params![operation, fingerprint],
            |r| r.get::<_, String>(0),
        )
        .optional()
        .map_err(|e| e.to_string())?
        .ok_or("operation_key 已用于不同的协作请求")?;
    Ok((fresh, phase))
}

pub struct Pending {
    pub operation: String,
    pub environment: String,
    pub linked_at: String,
    pub thread: String,
    pub bot: String,
    pub created: i64,
    pub phase: String,
    pub workbench: bool,
}
pub fn pending(store: &BotStore) -> Result<Vec<Pending>, String> {
    store.with_conn(|conn| {
        let mut stmt = conn
            .prepare(
                "SELECT operation,environment,linked_at,conversation,bot,created_at,phase,
                    EXISTS(SELECT 1 FROM bot_workbench_transfers w WHERE w.operation = r.operation)
             FROM bot_remote_receipts r WHERE phase IN ('ready','pending','accepted','queued','failed_queued') AND next_check<=?1
             ORDER BY next_check LIMIT 8",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([now_secs()], |r| {
                Ok(Pending {
                    operation: r.get(0)?,
                    environment: r.get(1)?,
                    linked_at: r.get(2)?,
                    thread: r.get(3)?,
                    bot: r.get(4)?,
                    created: r.get(5)?,
                    phase: r.get(6)?,
                    workbench: r.get(7)?,
                })
            })
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())
    })
}

pub fn has_pending(store: &BotStore) -> Result<bool, String> {
    store.with_conn(|conn| {
        conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM bot_remote_receipts WHERE phase IN ('ready','pending','accepted','queued','failed_queued'))",
            [],
            |r| r.get::<_, bool>(0),
        )
        .map_err(|e| e.to_string())
    })
}

pub fn update_receipt(
    store: &BotStore,
    item: &Pending,
    outcome: Option<&str>,
) -> Result<bool, String> {
    let now = now_secs();
    let delay = if matches!(outcome.unwrap_or(&item.phase), "queued" | "failed_queued") {
        2
    } else if outcome.is_none() || now - item.created > 120 {
        15
    } else {
        3
    };
    let phase_changed = outcome.is_some_and(|next| next != item.phase);
    store.with_conn(|c| {
        let updated = c
            .execute(
                "UPDATE bot_remote_receipts SET phase=COALESCE(?1,phase),next_check=?2
                 WHERE operation=?3 AND phase=?4",
                params![outcome, now + delay, item.operation, item.phase],
            )
            .map_err(|e| e.to_string())?;
        Ok(phase_changed && updated > 0)
    })
}

#[derive(Debug, Clone)]
pub struct RemoteReceiptMeta {
    pub operation: String,
    pub environment: String,
    pub conversation: String,
    pub bot: String,
    pub phase: String,
    pub created_at: i64,
    pub to_bot_id: Option<String>,
    pub to_bot_name: Option<String>,
    pub to_bot_avatar: Option<BotAvatar>,
    pub to_bot_color: Option<String>,
    pub peer_label: Option<String>,
    pub purpose: Option<String>,
    pub subject: Option<String>,
    pub body: Option<String>,
    pub reply_body: Option<String>,
    pub reply_kind: Option<String>,
    pub replied_at: Option<i64>,
}

pub fn save_outbound_metadata(
    conn: &rusqlite::Connection,
    operation: &str,
    to_bot_id: &str,
    peer_label: Option<&str>,
    purpose: &str,
    subject: &str,
    body: &str,
) -> Result<(), String> {
    conn.execute(
        "UPDATE bot_remote_receipts
         SET to_bot_id = COALESCE(to_bot_id, ?2),
             peer_label = COALESCE(peer_label, ?3),
             purpose = COALESCE(purpose, ?4),
             subject = COALESCE(subject, ?5),
             body = COALESCE(body, ?6)
         WHERE operation = ?1",
        params![operation, to_bot_id, peer_label, purpose, subject, body],
    )
    .map(|_| ())
    .map_err(|e| e.to_string())
}

pub fn update_target_bot_metadata(
    conn: &rusqlite::Connection,
    operation: &str,
    to_bot_id: Option<&str>,
    to_bot_name: Option<&str>,
    to_bot_avatar: Option<&BotAvatar>,
    to_bot_color: Option<&str>,
) -> Result<(), String> {
    let avatar_json = to_bot_avatar
        .and_then(portable_avatar)
        .and_then(|a| serde_json::to_string(&a).ok());
    let to_bot_id = to_bot_id.map(str::trim).filter(|s| !s.is_empty());
    let to_bot_name = to_bot_name.map(str::trim).filter(|s| !s.is_empty());
    let to_bot_color = to_bot_color.map(str::trim).filter(|s| !s.is_empty());
    conn.execute(
        "UPDATE bot_remote_receipts
         SET to_bot_id = COALESCE(?2, to_bot_id),
             to_bot_name = COALESCE(?3, to_bot_name),
             to_bot_avatar = COALESCE(?4, to_bot_avatar),
             to_bot_color = COALESCE(?5, to_bot_color)
         WHERE operation = ?1",
        params![operation, to_bot_id, to_bot_name, avatar_json, to_bot_color],
    )
    .map(|_| ())
    .map_err(|e| e.to_string())
}

pub fn save_reply_metadata(
    store: &BotStore,
    operation: &str,
    reply_body: &str,
    reply_kind: &str,
    replied_at: i64,
    to_bot_id: Option<&str>,
    to_bot_name: Option<&str>,
    to_bot_avatar: Option<&BotAvatar>,
    to_bot_color: Option<&str>,
) -> Result<(), String> {
    let avatar_json = to_bot_avatar
        .and_then(portable_avatar)
        .and_then(|a| serde_json::to_string(&a).ok());
    let to_bot_id = to_bot_id.map(str::trim).filter(|s| !s.is_empty());
    let to_bot_name = to_bot_name.map(str::trim).filter(|s| !s.is_empty());
    let to_bot_color = to_bot_color.map(str::trim).filter(|s| !s.is_empty());
    store.with_conn(|conn| {
        conn.execute(
            "UPDATE bot_remote_receipts
             SET reply_body = ?2,
                 reply_kind = ?3,
                 replied_at = ?4,
                 to_bot_id = COALESCE(?5, to_bot_id),
                 to_bot_name = COALESCE(?6, to_bot_name),
                 to_bot_avatar = COALESCE(?7, to_bot_avatar),
                 to_bot_color = COALESCE(?8, to_bot_color)
             WHERE operation = ?1",
            params![
                operation,
                reply_body,
                reply_kind,
                replied_at,
                to_bot_id,
                to_bot_name,
                avatar_json,
                to_bot_color
            ],
        )
        .map(|_| ())
        .map_err(|e| e.to_string())
    })
}

pub fn load_receipt_meta(
    conn: &rusqlite::Connection,
    operation: &str,
) -> Result<Option<RemoteReceiptMeta>, String> {
    conn.query_row(
        "SELECT operation, environment, conversation, bot, phase, created_at,
                to_bot_id, to_bot_name, to_bot_avatar, to_bot_color,
                peer_label, purpose, subject, body, reply_body, reply_kind, replied_at
         FROM bot_remote_receipts WHERE operation = ?1",
        [operation],
        |row| {
            let avatar_raw: Option<String> = row.get(8)?;
            Ok(RemoteReceiptMeta {
                operation: row.get(0)?,
                environment: row.get(1)?,
                conversation: row.get(2)?,
                bot: row.get(3)?,
                phase: row.get(4)?,
                created_at: row.get(5)?,
                to_bot_id: row.get(6)?,
                to_bot_name: row.get(7)?,
                to_bot_avatar: portable_avatar_from_json_str(avatar_raw.as_deref()),
                to_bot_color: row.get(9)?,
                peer_label: row.get(10)?,
                purpose: row.get(11)?,
                subject: row.get(12)?,
                body: row.get(13)?,
                reply_body: row.get(14)?,
                reply_kind: row.get(15)?,
                replied_at: row.get(16)?,
            })
        },
    )
    .optional()
    .map_err(|e| e.to_string())
}

pub fn public_status_and_note(
    phase: &str,
    reply_delivered_in_thread: bool,
) -> (&'static str, &'static str) {
    let status = match phase {
        "pending" | "ready" => "unconfirmed",
        "accepted" => "pending",
        "failed_queued" => "queued",
        "queued" => {
            if reply_delivered_in_thread {
                "delivered"
            } else {
                "queued"
            }
        }
        "delivered" => "delivered",
        "failed" => "failed",
        "revoked" => "revoked",
        "detached" => "detached",
        "unconfirmed" => "unconfirmed",
        _ => "detached",
    };
    let note = match status {
        "pending" => "对端已受理，结果会自动返回本话题，请结束本轮等待。",
        "unconfirmed" => "未确认对端是否已受理，请勿重复发送或报告完成。",
        "queued" => "答复正在排队送回本话题，请等待回执。",
        "delivered" => "答复已进入本话题，请查看回执。",
        "failed" => "协作或答复投递失败，请查看本话题和目标设备。",
        _ => "协作已停止，连接或发起话题已变更。",
    };
    (status, note)
}

pub fn build_remote_send_receipt(
    operation: &str,
    status: &str,
    note: &str,
    env: &str,
    fallback_env_label: Option<&str>,
    fallback_to: &str,
    fallback_purpose: &str,
    fallback_subject: &str,
    meta: Option<&RemoteReceiptMeta>,
) -> Value {
    let to_bot_id = meta
        .and_then(|m| m.to_bot_id.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(fallback_to);
    let to_bot_name = meta
        .and_then(|m| m.to_bot_name.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(to_bot_id);
    let env_label = meta
        .and_then(|m| m.peer_label.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| fallback_env_label.map(str::trim).filter(|s| !s.is_empty()));
    let purpose = meta
        .and_then(|m| m.purpose.as_deref())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(fallback_purpose);
    let subject = meta
        .and_then(|m| m.subject.as_deref())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(fallback_subject);
    let peer_bot_id = remote_peer_key(env, to_bot_id);
    let mut receipt = json!({
        "receiptKind": "remote_bot_send",
        "operation": operation,
        "status": status,
        "environment_id": env,
        "environmentId": env,
        "toBotId": to_bot_id,
        "toBotName": to_bot_name,
        "peerBotId": peer_bot_id,
        "messageId": format!("{REMOTE_OUT_MESSAGE_PREFIX}{operation}"),
        "purpose": purpose,
        "subject": subject,
        "note": note,
    });
    if let Some(label) = env_label {
        receipt["environmentLabel"] = json!(label);
    }
    if let Some(avatar) = meta.and_then(|m| m.to_bot_avatar.as_ref()) {
        receipt["toBotAvatar"] = json!(avatar);
    }
    if let Some(color) = meta
        .and_then(|m| m.to_bot_color.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        receipt["toBotColor"] = json!(color);
    }
    receipt
}
