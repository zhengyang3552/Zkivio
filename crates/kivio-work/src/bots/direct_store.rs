use crate::bots::routing::SendDestination;

use rusqlite::{params, Connection, OptionalExtension, Row, TransactionBehavior};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::{now_secs, BotStore};
use crate::bots::peer::{MAX_PAIR_WAKEUPS_PER_WINDOW, MAX_PEER_CHAIN_DEPTH, PAIR_WINDOW_SECS};

#[path = "direct_groups.rs"]
pub mod groups;

pub const DIRECT_MESSAGE_PREFIX: &str = "msg_dm_";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DirectKind {
    Question,
    Handoff,
    FollowUp,
    Answer,
    Correction,
    Blocked,
    Progress,
    Acknowledged,
    Completed,
}

impl DirectKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Question => "question",
            Self::Handoff => "handoff",
            Self::FollowUp => "follow_up",
            Self::Answer => "answer",
            Self::Correction => "correction",
            Self::Blocked => "blocked",
            Self::Progress => "progress",
            Self::Acknowledged => "acknowledged",
            Self::Completed => "completed",
        }
    }

    pub fn is_first(self) -> bool {
        matches!(self, Self::Question | Self::Handoff)
    }

    fn is_silent(self) -> bool {
        matches!(self, Self::Progress | Self::Acknowledged)
    }

    fn from_row(row: &Row<'_>, column: usize) -> rusqlite::Result<Self> {
        match row.get::<_, String>(column)?.as_str() {
            "question" => Ok(Self::Question),
            "handoff" => Ok(Self::Handoff),
            "follow_up" => Ok(Self::FollowUp),
            "answer" => Ok(Self::Answer),
            "correction" => Ok(Self::Correction),
            "blocked" => Ok(Self::Blocked),
            "progress" => Ok(Self::Progress),
            "acknowledged" => Ok(Self::Acknowledged),
            "completed" => Ok(Self::Completed),
            _ => Err(rusqlite::Error::InvalidQuery),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DirectDelivery {
    Pending,
    WaitingPaused,
    NeedsTopic,
    Failed,
    Delivered,
    Silent,
    NeedsHuman,
}

impl DirectDelivery {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::WaitingPaused => "waiting_paused",
            Self::NeedsTopic => "needs_topic",
            Self::Failed => "failed",
            Self::Delivered => "delivered",
            Self::Silent => "silent",
            Self::NeedsHuman => "needs_human",
        }
    }

    fn from_row(row: &Row<'_>, column: usize) -> rusqlite::Result<Self> {
        match row.get::<_, String>(column)?.as_str() {
            "pending" => Ok(Self::Pending),
            "waiting_paused" => Ok(Self::WaitingPaused),
            "needs_topic" => Ok(Self::NeedsTopic),
            "failed" => Ok(Self::Failed),
            "delivered" => Ok(Self::Delivered),
            "silent" => Ok(Self::Silent),
            "needs_human" => Ok(Self::NeedsHuman),
            _ => Err(rusqlite::Error::InvalidQuery),
        }
    }
}

pub struct DirectSource<'a> {
    pub bot_id: &'a str,
    pub conversation_id: &'a str,
    pub scope_id: &'a str,
    pub operation_key: Option<&'a str>,
}

pub struct DirectSend<'a> {
    pub target: &'a str,
    pub subject: &'a str,
    pub body: &'a str,
    pub kind: DirectKind,
    pub destination: SendDestination,
    pub causal_message_id: Option<&'a str>,
}

pub struct DirectSendRoute<'a> {
    pub to_bot_id: &'a str,
    pub target_conversation_id: &'a str,
    pub item_uid: Option<&'a str>,
}

pub struct DirectReply<'a> {
    pub reply_to: &'a str,
    pub body: &'a str,
    pub kind: DirectKind,
    pub causal_message_id: Option<&'a str>,
    pub required_thread_id: Option<&'a str>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DirectMessage {
    pub message_id: String,
    pub thread_id: String,
    pub pair_id: String,
    pub reply_to: Option<String>,
    #[serde(rename = "senderBotId")]
    pub from_bot_id: String,
    #[serde(rename = "recipientBotId")]
    pub to_bot_id: String,
    pub source_conversation_id: String,
    pub target_conversation_id: String,
    pub subject: String,
    pub item_uid: Option<String>,
    pub body: String,
    pub kind: DirectKind,
    pub sequence: i64,
    pub created_at: i64,
    #[serde(rename = "deliveryState")]
    pub delivery: DirectDelivery,
    pub error: Option<String>,
    pub binding_version: i64,
    pub round_finished: bool,
    pub has_reply: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub can_retry: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remote: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub environment_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub environment_label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub peer_avatar: Option<crate::bots::types::BotAvatar>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub peer_color: Option<String>,
}

#[derive(Debug)]
pub struct DirectOutbox {
    pub message: DirectMessage,
    pub prompt: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DirectContact {
    pub bot_id: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remote: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub environment_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub environment_label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub peer_avatar: Option<crate::bots::types::BotAvatar>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub peer_color: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DirectPageQuery {
    pub bot_id: String,
    pub peer_bot_id: String,
    pub thread_id: Option<String>,
    pub message_id: Option<String>,
    pub before: Option<i64>,
    pub after: Option<i64>,
    pub limit: Option<u32>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DirectPage {
    pub messages: Vec<DirectMessage>,
    pub has_earlier: bool,
    pub has_later: bool,
}

pub const MESSAGE_FIELDS: &str = "m.message_id, m.thread_id, m.pair_id, m.reply_to, m.from_bot_id,
    m.to_bot_id, m.source_conversation_id, o.target_conversation_id, t.subject, t.item_uid,
    m.body, m.kind, m.sequence, m.created_at, o.state, o.error, o.binding_version, o.round_finished,
    EXISTS(SELECT 1 FROM bot_dm_messages r
           WHERE r.reply_to = m.message_id AND r.from_bot_id = m.to_bot_id)";

pub const MESSAGE_FROM: &str = "FROM bot_dm_messages m
    JOIN bot_dm_threads t ON t.thread_id = m.thread_id
    JOIN bot_dm_outbox o ON o.message_id = m.message_id";

const PENDING_FILTER: &str =
    "(o.state = 'pending' OR (o.state = 'waiting_paused' AND b.paused = 0))";

pub fn read_message(row: &Row<'_>) -> rusqlite::Result<DirectMessage> {
    Ok(DirectMessage {
        message_id: row.get(0)?,
        thread_id: row.get(1)?,
        pair_id: row.get(2)?,
        reply_to: row.get(3)?,
        from_bot_id: row.get(4)?,
        to_bot_id: row.get(5)?,
        source_conversation_id: row.get(6)?,
        target_conversation_id: row.get(7)?,
        subject: row.get(8)?,
        item_uid: row.get(9)?,
        body: row.get(10)?,
        kind: DirectKind::from_row(row, 11)?,
        sequence: row.get(12)?,
        created_at: row.get(13)?,
        delivery: DirectDelivery::from_row(row, 14)?,
        error: row.get(15)?,
        binding_version: row.get(16)?,
        round_finished: row.get(17)?,
        has_reply: row.get(18)?,
        can_retry: false,
        remote: None,
        environment_id: None,
        environment_label: None,
        peer_avatar: None,
        peer_color: None,
    })
}

fn read_outbox(row: &Row<'_>) -> rusqlite::Result<DirectOutbox> {
    Ok(DirectOutbox {
        message: read_message(row)?,
        prompt: row.get("prompt")?,
    })
}

pub fn sql_error(error: rusqlite::Error) -> String {
    format!("读取或保存 Bot 私聊失败：{error}")
}

pub fn init_schema(conn: &Connection) -> Result<(), String> {
    conn.execute_batch(
        "BEGIN IMMEDIATE;
         CREATE TABLE IF NOT EXISTS bot_dm_pairs (
             pair_id    TEXT PRIMARY KEY,
             low_bot_id TEXT NOT NULL REFERENCES bots(id) ON DELETE CASCADE,
             high_bot_id TEXT NOT NULL REFERENCES bots(id) ON DELETE CASCADE,
             CHECK(low_bot_id < high_bot_id),
             UNIQUE(low_bot_id, high_bot_id)
         );
         CREATE INDEX IF NOT EXISTS idx_bot_dm_pairs_high ON bot_dm_pairs(high_bot_id);
         CREATE TABLE IF NOT EXISTS bot_dm_threads (
             thread_id TEXT PRIMARY KEY,
             pair_id   TEXT NOT NULL REFERENCES bot_dm_pairs(pair_id) ON DELETE CASCADE,
             subject   TEXT NOT NULL,
             item_uid  TEXT REFERENCES bot_items(uid) ON DELETE SET NULL
         );
         CREATE INDEX IF NOT EXISTS idx_bot_dm_threads_pair ON bot_dm_threads(pair_id);
         CREATE TABLE IF NOT EXISTS bot_dm_bindings (
             thread_id TEXT NOT NULL REFERENCES bot_dm_threads(thread_id) ON DELETE CASCADE,
             bot_id    TEXT NOT NULL REFERENCES bots(id) ON DELETE CASCADE,
             conversation_id TEXT NOT NULL,
             version INTEGER NOT NULL DEFAULT 1,
             reset_sequence INTEGER NOT NULL DEFAULT 0,
             PRIMARY KEY(thread_id, bot_id)
         );
         CREATE TABLE IF NOT EXISTS bot_dm_messages (
             sequence INTEGER PRIMARY KEY AUTOINCREMENT,
             message_id TEXT NOT NULL UNIQUE,
             thread_id TEXT NOT NULL REFERENCES bot_dm_threads(thread_id) ON DELETE CASCADE,
             pair_id TEXT NOT NULL REFERENCES bot_dm_pairs(pair_id) ON DELETE CASCADE,
             reply_to TEXT REFERENCES bot_dm_messages(message_id) ON DELETE CASCADE,
             from_bot_id TEXT NOT NULL REFERENCES bots(id) ON DELETE CASCADE,
             to_bot_id TEXT NOT NULL REFERENCES bots(id) ON DELETE CASCADE,
             source_conversation_id TEXT NOT NULL,
             kind TEXT NOT NULL CHECK(kind IN
                 ('question','handoff','follow_up','answer','correction','blocked','progress','acknowledged','completed')),
             body TEXT NOT NULL,
             created_at INTEGER NOT NULL,
             operation_scope_id TEXT NOT NULL,
             operation_key TEXT,
             operation_fingerprint TEXT,
             hop INTEGER NOT NULL,
             wake_charged INTEGER NOT NULL CHECK(wake_charged IN (0,1)),
             CHECK(from_bot_id <> to_bot_id),
             CHECK((operation_key IS NULL) = (operation_fingerprint IS NULL))
         );
         CREATE UNIQUE INDEX IF NOT EXISTS idx_bot_dm_operation
             ON bot_dm_messages(operation_scope_id, operation_key, from_bot_id)
             WHERE operation_key IS NOT NULL;
         CREATE INDEX IF NOT EXISTS idx_bot_dm_message_pair ON bot_dm_messages(pair_id, sequence);
         CREATE INDEX IF NOT EXISTS idx_bot_dm_message_thread ON bot_dm_messages(thread_id, sequence);
         CREATE INDEX IF NOT EXISTS idx_bot_dm_reply ON bot_dm_messages(reply_to, from_bot_id);
         CREATE INDEX IF NOT EXISTS idx_bot_dm_wakes
             ON bot_dm_messages(pair_id, created_at) WHERE wake_charged = 1;
         CREATE TABLE IF NOT EXISTS bot_dm_outbox (
             message_id TEXT PRIMARY KEY REFERENCES bot_dm_messages(message_id) ON DELETE CASCADE,
             target_conversation_id TEXT NOT NULL,
             binding_version INTEGER NOT NULL,
             prompt TEXT NOT NULL,
             state TEXT NOT NULL CHECK(state IN
                 ('pending','waiting_paused','needs_topic','failed','delivered','silent','needs_human')),
             error TEXT,
             next_attempt_at INTEGER NOT NULL DEFAULT 0,
             round_finished INTEGER NOT NULL DEFAULT 0 CHECK(round_finished IN (0,1))
         );
         CREATE INDEX IF NOT EXISTS idx_bot_dm_outbox_due
             ON bot_dm_outbox(next_attempt_at) WHERE state IN ('pending','waiting_paused');
         CREATE TABLE IF NOT EXISTS bot_group_posts (
             post_id TEXT PRIMARY KEY,
             group_id TEXT NOT NULL,
             source_bot TEXT NOT NULL REFERENCES bots(id) ON DELETE CASCADE,
             source_conversation TEXT NOT NULL,
             title TEXT NOT NULL,
             members TEXT NOT NULL,
             purpose TEXT NOT NULL,
             signature TEXT NOT NULL,
             created_at INTEGER NOT NULL
         );
         CREATE INDEX IF NOT EXISTS idx_bot_group_owner ON bot_group_posts(source_bot,group_id);
         COMMIT;",
    )
    .map_err(sql_error)
}

pub enum Intent<'a> {
    Send(&'a DirectSend<'a>, &'a DirectSendRoute<'a>),
    Reply(&'a DirectReply<'a>),
}

fn send_fingerprint(send: &DirectSend<'_>) -> String {
    let fields = (
        "send",
        send.target,
        send.subject,
        send.body,
        send.kind.as_str(),
        send.destination.item_number(),
        send.destination == SendDestination::NewTopic,
    );
    match send.destination.topic_id() {
        Some(topic_id) => sha256_json(&(fields, topic_id)),
        None => sha256_json(&fields),
    }
}

fn sha256_json(value: &impl Serialize) -> String {
    let data = serde_json::to_vec(value).expect("Bot DM operation fields serialize");
    format!("{:x}", Sha256::digest(data))
}

pub fn validate_operation_key(key: Option<&str>) -> Result<(), String> {
    if key.is_some_and(|key| key.trim().is_empty() || key.len() > 256) {
        return Err("operation_key 必须非空，且不能超过 256 个 UTF-8 字节。".into());
    }
    Ok(())
}

fn operation_result(
    conn: &Connection,
    source: &DirectSource<'_>,
    fingerprint: &str,
) -> Result<Option<DirectMessage>, String> {
    let Some(key) = source.operation_key else {
        return Ok(None);
    };
    match find_operation(conn, source.scope_id, source.bot_id, key)? {
        Some((_, stored)) if stored != fingerprint => {
            Err("operation_key_conflict：此操作键已用于另一条 Bot 私聊消息。".into())
        }
        Some((message, _)) => Ok(Some(message)),
        None => Ok(None),
    }
}

fn find_operation(
    conn: &Connection,
    scope_id: &str,
    bot_id: &str,
    operation_key: &str,
) -> Result<Option<(DirectMessage, String)>, String> {
    let sql = format!(
        "SELECT {MESSAGE_FIELDS}, m.operation_fingerprint {MESSAGE_FROM}
         WHERE m.operation_scope_id = ?1 AND m.operation_key = ?2 AND m.from_bot_id = ?3"
    );
    conn.query_row(&sql, params![scope_id, operation_key, bot_id], |row| {
        Ok((
            read_message(row)?,
            row.get::<_, String>("operation_fingerprint")?,
        ))
    })
    .optional()
    .map_err(sql_error)
}

struct Destination {
    thread_id: String,
    pair_id: String,
    bot_id: String,
    conversation_id: String,
    binding_version: i64,
    subject: String,
    item_uid: Option<String>,
    reply_to: Option<String>,
    inherited_hop: i64,
}

fn sorted_pair<'a>(a: &'a str, b: &'a str) -> (&'a str, &'a str) {
    if a < b {
        (a, b)
    } else {
        (b, a)
    }
}

fn start_thread(
    tx: &Connection,
    source: &DirectSource<'_>,
    send: &DirectSend<'_>,
    thread_id: &str,
    route: &DirectSendRoute<'_>,
) -> Result<Destination, String> {
    if !send.kind.is_first() || source.bot_id == route.to_bot_id {
        return Err("需要向另一位 Bot 发起提问或移交。".into());
    }
    if send
        .destination
        .topic_id()
        .is_some_and(|id| id != route.target_conversation_id)
    {
        return Err("接收话题与指定话题不一致".into());
    }
    if let Some(number) = send.destination.item_number() {
        let owned = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM bot_items WHERE uid = ?1 AND owner_bot_id = ?2 AND number = ?3 AND conversation_id = ?4)",
                params![route.item_uid, route.to_bot_id, number, route.target_conversation_id],
                |row| row.get::<_, bool>(0),
            )
            .map_err(sql_error)?;
        if !owned {
            return Err("找不到属于收件 Bot 的事项。".into());
        }
    }
    let (low, high) = sorted_pair(source.bot_id, route.to_bot_id);
    tx.execute(
        "INSERT INTO bot_dm_pairs(pair_id, low_bot_id, high_bot_id) VALUES (?1, ?2, ?3)
         ON CONFLICT(low_bot_id, high_bot_id) DO NOTHING",
        params![format!("dm_pair_{}", Uuid::new_v4()), low, high],
    )
    .map_err(sql_error)?;
    let pair_id: String = tx
        .query_row(
            "SELECT pair_id FROM bot_dm_pairs WHERE low_bot_id = ?1 AND high_bot_id = ?2",
            params![low, high],
            |row| row.get(0),
        )
        .map_err(sql_error)?;
    tx.execute(
        "INSERT INTO bot_dm_threads(thread_id, pair_id, subject, item_uid) VALUES (?1, ?2, ?3, ?4)",
        params![thread_id, pair_id, send.subject, route.item_uid],
    )
    .map_err(sql_error)?;
    tx.execute(
        "INSERT INTO bot_dm_bindings(thread_id, bot_id, conversation_id) VALUES (?1, ?2, ?3), (?1, ?4, ?5)",
        params![thread_id, source.bot_id, source.conversation_id, route.to_bot_id, route.target_conversation_id],
    )
    .map_err(sql_error)?;
    Ok(Destination {
        thread_id: thread_id.into(),
        pair_id,
        bot_id: route.to_bot_id.into(),
        conversation_id: route.target_conversation_id.into(),
        binding_version: 1,
        subject: send.subject.into(),
        item_uid: route.item_uid.map(str::to_owned),
        reply_to: None,
        inherited_hop: 0,
    })
}

fn reply_destination(
    tx: &Connection,
    source: &DirectSource<'_>,
    reply: &DirectReply<'_>,
) -> Result<Destination, String> {
    if reply.kind.is_first() {
        return Err("请选择有效的私聊回复类型。".into());
    }
    tx.query_row(
        "SELECT m.thread_id, m.pair_id, target.bot_id, target.conversation_id, target.version,
                t.subject, t.item_uid, CASE WHEN m.sequence > origin.reset_sequence THEN m.hop ELSE 0 END
         FROM bot_dm_messages m
         JOIN bot_dm_threads t ON t.thread_id = m.thread_id
         JOIN bot_dm_bindings origin ON origin.thread_id = t.thread_id AND origin.bot_id = ?2
         JOIN bot_dm_bindings target ON target.thread_id = t.thread_id AND target.bot_id <> ?2
         WHERE m.message_id = ?1 AND origin.conversation_id = ?3
           AND (?4 IS NULL OR m.thread_id = ?4)",
        params![reply.reply_to, source.bot_id, source.conversation_id, reply.required_thread_id],
        |row| {
            Ok(Destination {
                thread_id: row.get(0)?,
                pair_id: row.get(1)?,
                bot_id: row.get(2)?,
                conversation_id: row.get(3)?,
                binding_version: row.get(4)?,
                subject: row.get(5)?,
                item_uid: row.get(6)?,
                reply_to: Some(reply.reply_to.to_owned()),
                inherited_hop: row.get(7)?,
            })
        },
    )
    .optional()
    .map_err(sql_error)?
    .ok_or_else(|| "这条 Bot 私聊消息未绑定到当前话题或选中的往来。".into())
}

fn causal_hop(
    tx: &Connection,
    source: &DirectSource<'_>,
    causal_message_id: Option<&str>,
    reply_thread_id: Option<&str>,
) -> Result<i64, String> {
    let Some(id) = causal_message_id else {
        return Ok(0);
    };
    Ok(tx
        .query_row(
            "SELECT m.hop FROM bot_dm_messages m JOIN bot_dm_outbox o USING (message_id)
         WHERE m.message_id = ?1 AND m.to_bot_id = ?2 AND o.target_conversation_id = ?3
           AND (?4 IS NULL OR m.thread_id = ?4)",
            params![id, source.bot_id, source.conversation_id, reply_thread_id],
            |row| row.get(0),
        )
        .optional()
        .map_err(sql_error)?
        .unwrap_or(0))
}

fn quote_thread(
    conn: &Connection,
    id: &str,
    bot_id: &str,
    conversation_id: &str,
) -> Result<String, String> {
    conn.query_row(
        "SELECT m.thread_id FROM bot_dm_messages m JOIN bot_dm_bindings b USING (thread_id)
         WHERE m.message_id = ?1 AND b.bot_id = ?2 AND b.conversation_id = ?3",
        params![id, bot_id, conversation_id],
        |row| row.get(0),
    )
    .optional()
    .map_err(sql_error)?
    .ok_or_else(|| "这条 Bot 私聊消息未绑定到当前话题。".into())
}

fn wake_delivery(
    tx: &Connection,
    destination: &Destination,
    kind: DirectKind,
    hop: i64,
    now: i64,
) -> Result<(DirectDelivery, Option<String>), String> {
    if kind.is_silent() {
        return Ok((DirectDelivery::Silent, None));
    }
    if hop > MAX_PEER_CHAIN_DEPTH {
        return Ok((
            DirectDelivery::NeedsHuman,
            Some("已达到自动往返上限，请在原话题中继续。".into()),
        ));
    }
    let wakes: i64 = tx
        .query_row(
            "SELECT count(*) FROM bot_dm_messages
             WHERE pair_id = ?1 AND wake_charged = 1 AND created_at >= ?2",
            params![destination.pair_id, now - PAIR_WINDOW_SECS],
            |row| row.get(0),
        )
        .map_err(sql_error)?;
    if wakes >= MAX_PAIR_WAKEUPS_PER_WINDOW {
        return Ok((
            DirectDelivery::NeedsHuman,
            Some("双方的唤醒次数已达上限，请在稍后继续。".into()),
        ));
    }
    let paused = tx
        .query_row(
            "SELECT paused FROM bots WHERE id = ?1",
            [&destination.bot_id],
            |row| row.get::<_, bool>(0),
        )
        .map_err(sql_error)?;
    Ok((
        if paused {
            DirectDelivery::WaitingPaused
        } else {
            DirectDelivery::Pending
        },
        None,
    ))
}

impl BotStore {
    pub fn direct_find_send(
        &self,
        source: &DirectSource<'_>,
        send: &DirectSend<'_>,
    ) -> Result<Option<DirectMessage>, String> {
        validate_operation_key(source.operation_key)?;
        if source.operation_key.is_none() {
            return Ok(None);
        }
        self.with_conn(|conn| operation_result(conn, source, &send_fingerprint(send)))
    }

    pub fn direct_send(
        &self,
        source: &DirectSource<'_>,
        send: &DirectSend<'_>,
        route: &DirectSendRoute<'_>,
        build_prompt: impl FnOnce(&DirectMessage) -> Result<String, String>,
    ) -> Result<DirectMessage, String> {
        self.direct_write(source, Intent::Send(send, route), build_prompt)
    }

    pub fn direct_reply(
        &self,
        source: &DirectSource<'_>,
        reply: &DirectReply<'_>,
        build_prompt: impl FnOnce(&DirectMessage) -> Result<String, String>,
    ) -> Result<DirectMessage, String> {
        self.direct_write(source, Intent::Reply(reply), build_prompt)
    }

    fn direct_write(
        &self,
        source: &DirectSource<'_>,
        intent: Intent<'_>,
        build_prompt: impl FnOnce(&DirectMessage) -> Result<String, String>,
    ) -> Result<DirectMessage, String> {
        validate_operation_key(source.operation_key)?;
        self.with_conn(|conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(sql_error)?;
            let message = Self::write_in_transaction(&tx, source, intent, build_prompt)?;
            tx.commit().map_err(sql_error)?;
            Ok(message)
        })
    }

    // Group posts reuse all direct-mail routing, wake budgets and outbox rules.
    fn write_in_transaction(
        tx: &Connection,
        source: &DirectSource<'_>,
        intent: Intent<'_>,
        build_prompt: impl FnOnce(&DirectMessage) -> Result<String, String>,
    ) -> Result<DirectMessage, String> {
        let (kind, body, fingerprint, causal_message_id) = match &intent {
            Intent::Send(send, _) => (
                send.kind,
                send.body,
                send_fingerprint(send),
                send.causal_message_id,
            ),
            Intent::Reply(reply) => (
                reply.kind,
                reply.body,
                sha256_json(&("reply", reply.reply_to, reply.body, reply.kind.as_str())),
                reply.causal_message_id,
            ),
        };
        if let Some(message) = operation_result(tx, source, &fingerprint)? {
            return Ok(message);
        }
        let message_id = format!("{DIRECT_MESSAGE_PREFIX}{}", Uuid::new_v4());
        let destination = match intent {
            Intent::Send(send, route) => start_thread(tx, source, send, &message_id, route)?,
            Intent::Reply(reply) => reply_destination(tx, source, reply)?,
        };
        let reply_thread_id = destination
            .reply_to
            .as_ref()
            .map(|_| destination.thread_id.as_str());
        let hop = destination.inherited_hop.max(causal_hop(
            tx,
            source,
            causal_message_id,
            reply_thread_id,
        )?) + i64::from(!kind.is_silent());
        let now = now_secs();
        let (delivery, error) = wake_delivery(tx, &destination, kind, hop, now)?;
        let wake_charged = matches!(
            delivery,
            DirectDelivery::Pending | DirectDelivery::WaitingPaused
        );
        tx.execute(
            "INSERT INTO bot_dm_messages
             (message_id, thread_id, pair_id, reply_to, from_bot_id, to_bot_id, source_conversation_id,
              kind, body, created_at, operation_scope_id, operation_key, operation_fingerprint, hop, wake_charged)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
            params![message_id, destination.thread_id, destination.pair_id, destination.reply_to,
                source.bot_id, destination.bot_id, source.conversation_id, kind.as_str(), body, now,
                source.scope_id, source.operation_key, source.operation_key.map(|_| &fingerprint), hop, wake_charged],
        )
        .map_err(sql_error)?;
        let message = DirectMessage {
            message_id,
            thread_id: destination.thread_id,
            pair_id: destination.pair_id,
            reply_to: destination.reply_to,
            from_bot_id: source.bot_id.into(),
            to_bot_id: destination.bot_id,
            source_conversation_id: source.conversation_id.into(),
            target_conversation_id: destination.conversation_id,
            subject: destination.subject,
            item_uid: destination.item_uid,
            body: body.into(),
            kind,
            sequence: tx.last_insert_rowid(),
            created_at: now,
            delivery,
            error,
            binding_version: destination.binding_version,
            round_finished: false,
            has_reply: false,
            can_retry: false,
            remote: None,
            environment_id: None,
            environment_label: None,
            peer_avatar: None,
            peer_color: None,
        };
        let prompt = build_prompt(&message)?;
        tx.execute(
            "INSERT INTO bot_dm_outbox(message_id, target_conversation_id, binding_version, prompt, state, error)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![message.message_id, message.target_conversation_id, message.binding_version, prompt,
                message.delivery.as_str(), message.error],
        )
        .map_err(sql_error)?;
        Ok(message)
    }

    pub fn direct_message(&self, id: &str) -> Result<Option<DirectMessage>, String> {
        self.with_conn(|conn| {
            conn.query_row(
                &format!("SELECT {MESSAGE_FIELDS} {MESSAGE_FROM} WHERE m.message_id = ?1"),
                [id],
                read_message,
            )
            .optional()
            .map_err(sql_error)
        })
    }

    pub fn direct_operation_receipt(
        &self,
        scope_id: &str,
        bot_id: &str,
        operation_key: &str,
    ) -> Result<Option<DirectMessage>, String> {
        self.with_conn(|conn| {
            Ok(find_operation(conn, scope_id, bot_id, operation_key)?.map(|(message, _)| message))
        })
    }

    pub fn direct_outbox(&self, id: &str) -> Result<Option<DirectOutbox>, String> {
        self.with_conn(|conn| {
            conn.query_row(
                &format!(
                    "SELECT {MESSAGE_FIELDS}, o.prompt {MESSAGE_FROM} WHERE m.message_id = ?1"
                ),
                [id],
                read_outbox,
            )
            .optional()
            .map_err(sql_error)
        })
    }

    pub fn direct_pending(&self, limit: u32) -> Result<Vec<DirectOutbox>, String> {
        self.with_conn(|conn| {
            let mut stmt = conn
                .prepare_cached(&format!(
                    "SELECT {MESSAGE_FIELDS}, o.prompt {MESSAGE_FROM}
                 JOIN bots b ON b.id = m.to_bot_id
                 WHERE o.state IN ('pending','waiting_paused') AND {PENDING_FILTER}
                   AND o.next_attempt_at <= ?1
                 ORDER BY o.next_attempt_at, m.sequence LIMIT ?2"
                ))
                .map_err(sql_error)?;
            let rows = stmt
                .query_map(params![now_secs(), limit], read_outbox)
                .map_err(sql_error)?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
                .map_err(sql_error)
        })
    }

    pub fn direct_has_pending(&self) -> Result<bool, String> {
        self.with_conn(|conn| {
            conn.query_row(
                &format!(
                    "SELECT EXISTS(SELECT 1 FROM bot_dm_outbox o
                     JOIN bot_dm_messages m USING (message_id) JOIN bots b ON b.id = m.to_bot_id
                     WHERE {PENDING_FILTER})"
                ),
                [],
                |row| row.get(0),
            )
            .map_err(sql_error)
        })
    }

    pub fn direct_resume(&self, bot_id: &str) -> Result<(), String> {
        self.with_conn(|conn| {
            conn.execute(
                "UPDATE bot_dm_outbox SET state = 'pending', next_attempt_at = 0
                 WHERE state = 'waiting_paused' AND message_id IN (
                     SELECT m.message_id FROM bot_dm_messages m JOIN bots b ON b.id = m.to_bot_id
                     WHERE m.to_bot_id = ?1 AND b.paused = 0
                 )",
                [bot_id],
            )
            .map(|_| ())
            .map_err(sql_error)
        })
    }

    pub fn direct_set_delivery(
        &self,
        id: &str,
        expected_version: i64,
        state: DirectDelivery,
        error: Option<&str>,
        next_attempt_at: i64,
    ) -> Result<bool, String> {
        if matches!(state, DirectDelivery::Silent | DirectDelivery::NeedsHuman) {
            return Err("该私聊状态只能在保存消息时设置。".into());
        }
        self.with_conn(|conn| {
            conn.execute(
                "UPDATE bot_dm_outbox SET state = ?3, error = ?4, next_attempt_at = ?5
                 WHERE message_id = ?1 AND binding_version = ?2 AND state IN ('pending','waiting_paused')",
                params![id, expected_version, state.as_str(), error, next_attempt_at],
            )
            .map(|updated| updated == 1)
            .map_err(sql_error)
        })
    }

    pub fn direct_settle_round(&self, id: &str, error: Option<&str>) -> Result<(), String> {
        self.with_conn(|conn| {
            conn.execute(
                "UPDATE bot_dm_outbox SET round_finished = 1, error = ?2
                 WHERE message_id = ?1 AND state = 'delivered' AND (round_finished = 0 OR error IS NOT ?2)",
                params![id, error],
            )
            .map(|_| ())
            .map_err(sql_error)
        })
    }

    pub fn direct_finish_round(&self, id: &str) -> Result<(), String> {
        self.direct_settle_round(id, None)
    }

    pub fn direct_clear_round(&self, id: &str, expected_version: i64) -> Result<bool, String> {
        self.with_conn(|conn| {
            conn.execute(
                "UPDATE bot_dm_outbox SET error = NULL, round_finished = 0
                 WHERE message_id = ?1 AND binding_version = ?2 AND state = 'delivered'",
                params![id, expected_version],
            )
            .map(|updated| updated == 1)
            .map_err(sql_error)
        })
    }

    pub fn direct_retry(&self, id: &str, expected_version: i64) -> Result<bool, String> {
        self.with_conn(|conn| {
            conn.execute(
                "UPDATE bot_dm_outbox SET state = 'pending', error = NULL, next_attempt_at = 0, round_finished = 0
                 WHERE message_id = ?1 AND binding_version = ?2 AND state = 'failed'",
                params![id, expected_version],
            )
            .map(|updated| updated == 1)
            .map_err(sql_error)
        })
    }

    pub fn direct_rebind(
        &self,
        id: &str,
        expected_version: i64,
        new_chat: &str,
    ) -> Result<bool, String> {
        self.with_conn(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(sql_error)?;
            let blocked = tx.query_row(
                "SELECT m.thread_id, m.to_bot_id FROM bot_dm_messages m JOIN bot_dm_outbox o USING (message_id)
                 WHERE m.message_id = ?1 AND o.binding_version = ?2 AND o.state = 'needs_topic'",
                params![id, expected_version],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()
            .map_err(sql_error)?;
            let Some((thread_id, bot_id)) = blocked else {
                return Ok(false);
            };
            let updated = tx.execute(
                "UPDATE bot_dm_bindings SET conversation_id = ?4, version = version + 1, reset_sequence = 0
                 WHERE thread_id = ?1 AND bot_id = ?2 AND version = ?3",
                params![thread_id, bot_id, expected_version, new_chat],
            )
            .map_err(sql_error)?;
            if updated != 1 {
                return Ok(false);
            }
            tx.execute(
                "UPDATE bot_dm_outbox
                 SET target_conversation_id = ?4, binding_version = binding_version + 1,
                     state = 'pending', error = NULL, next_attempt_at = 0, round_finished = 0
                 WHERE binding_version = ?3 AND state IN ('needs_topic','pending','waiting_paused','failed')
                   AND message_id IN (SELECT message_id FROM bot_dm_messages WHERE thread_id = ?1 AND to_bot_id = ?2)",
                params![thread_id, bot_id, expected_version, new_chat],
            )
            .map_err(sql_error)?;
            tx.commit().map_err(sql_error)?;
            Ok(true)
        })
    }

    pub fn direct_check_quote(
        &self,
        id: &str,
        bot_id: &str,
        conversation_id: &str,
    ) -> Result<(), String> {
        self.with_conn(|conn| quote_thread(conn, id, bot_id, conversation_id).map(|_| ()))
    }

    pub fn direct_reset(
        &self,
        id: &str,
        bot_id: &str,
        conversation_id: &str,
    ) -> Result<bool, String> {
        self.with_conn(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(sql_error)?;
            let thread_id = quote_thread(&tx, id, bot_id, conversation_id)?;
            let updated = tx.execute(
                "UPDATE bot_dm_bindings AS b
                 SET reset_sequence = (SELECT max(sequence) FROM bot_dm_messages WHERE thread_id = b.thread_id)
                 WHERE b.thread_id = ?1 AND b.bot_id = ?2",
                params![thread_id, bot_id],
            )
            .map_err(sql_error)?;
            tx.commit().map_err(sql_error)?;
            Ok(updated == 1)
        })
    }

    pub fn direct_contacts(&self, bot_id: &str) -> Result<Vec<DirectContact>, String> {
        self.with_conn(|conn| {
            let mut stmt = conn
                .prepare_cached(
                    "SELECT b.id, b.name FROM (
                     SELECT high_bot_id AS id FROM bot_dm_pairs WHERE low_bot_id = ?1
                     UNION ALL
                     SELECT low_bot_id AS id FROM bot_dm_pairs WHERE high_bot_id = ?1
                 ) p JOIN bots b USING (id) ORDER BY b.name COLLATE NOCASE, b.id",
                )
                .map_err(sql_error)?;
            let rows = stmt
                .query_map([bot_id], |row| {
                    Ok(DirectContact {
                        bot_id: row.get(0)?,
                        name: row.get(1)?,
                        remote: None,
                        environment_id: None,
                        environment_label: None,
                        peer_avatar: None,
                        peer_color: None,
                    })
                })
                .map_err(sql_error)?;
            let mut contacts = rows
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(sql_error)?;
            contacts.extend(remote_direct_contacts(conn, bot_id)?);
            Ok(contacts)
        })
    }

    pub fn direct_page(&self, query: &DirectPageQuery) -> Result<DirectPage, String> {
        if query.before.is_some() && query.after.is_some() {
            return Err("请选择向前或向后加载私聊消息。".into());
        }
        let limit = query.limit.unwrap_or(50).clamp(1, 100);
        self.with_conn(|conn| {
            let tx = conn.transaction().map_err(sql_error)?;
            let (low, high) = sorted_pair(&query.bot_id, &query.peer_bot_id);
            let pair_id = tx
                .query_row(
                    "SELECT pair_id FROM bot_dm_pairs WHERE low_bot_id = ?1 AND high_bot_id = ?2",
                    params![low, high],
                    |row| row.get::<_, String>(0),
                )
                .optional()
                .map_err(sql_error)?;
            let Some(pair_id) = pair_id else {
                if let Some(remote_page) = remote_direct_page(&tx, query, limit)? {
                    return Ok(remote_page);
                }
                if query.message_id.is_some() || query.thread_id.is_some() {
                    return Err("找不到双方的私聊记录。".into());
                }
                return Ok(DirectPage {
                    messages: Vec::new(),
                    has_earlier: false,
                    has_later: false,
                });
            };
            let scope = PageScope { pair_id: &pair_id, thread_id: query.thread_id.as_deref() };
            let anchor = query.message_id.as_deref().map(|id| {
                tx.query_row(
                    &format!("SELECT m.sequence FROM bot_dm_messages m WHERE {} AND m.message_id = ?3", scope.filter()),
                    params![scope.pair_id, scope.thread_id, id],
                    |row| row.get::<_, i64>(0),
                )
                .optional()
                .map_err(sql_error)?
                .ok_or_else(|| "找不到此私聊中的指定消息。".to_owned())
            })
            .transpose()?;
            let messages = if let Some(before) = query.before {
                page_slice(&tx, &scope, before, false, limit)?
            } else if let Some(after) = query.after {
                page_slice(&tx, &scope, after, true, limit)?
            } else if let Some(anchor) = anchor {
                let mut earlier = page_slice(&tx, &scope, anchor, false, limit / 2)?;
                let remaining = limit - earlier.len() as u32;
                earlier.extend(page_slice(&tx, &scope, anchor - 1, true, remaining)?);
                earlier
            } else {
                page_slice(&tx, &scope, i64::MAX, false, limit)?
            };
            let has_earlier = if let Some(message) = messages.first() {
                has_page(&tx, &scope, message.sequence, false)?
            } else {
                false
            };
            let has_later = if let Some(message) = messages.last() {
                has_page(&tx, &scope, message.sequence, true)?
            } else {
                false
            };
            Ok(DirectPage { messages, has_earlier, has_later })
        })
    }
}

struct PageScope<'a> {
    pair_id: &'a str,
    thread_id: Option<&'a str>,
}

impl PageScope<'_> {
    fn filter(&self) -> &'static str {
        if self.thread_id.is_some() {
            "m.pair_id = ?1 AND m.thread_id = ?2"
        } else {
            "m.pair_id = ?1 AND ?2 IS NULL"
        }
    }
}

fn page_slice(
    tx: &Connection,
    scope: &PageScope<'_>,
    cursor: i64,
    after: bool,
    limit: u32,
) -> Result<Vec<DirectMessage>, String> {
    let (comparison, order) = if after { (">", "ASC") } else { ("<", "DESC") };
    let mut stmt = tx
        .prepare_cached(&format!(
            "SELECT {MESSAGE_FIELDS} {MESSAGE_FROM}
         WHERE {} AND m.sequence {comparison} ?3 ORDER BY m.sequence {order} LIMIT ?4",
            scope.filter()
        ))
        .map_err(sql_error)?;
    let rows = stmt
        .query_map(
            params![scope.pair_id, scope.thread_id, cursor, limit],
            read_message,
        )
        .map_err(sql_error)?;
    let mut messages = rows
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(sql_error)?;
    if !after {
        messages.reverse();
    }
    Ok(messages)
}

fn has_page(
    tx: &Connection,
    scope: &PageScope<'_>,
    cursor: i64,
    after: bool,
) -> Result<bool, String> {
    let comparison = if after { ">" } else { "<" };
    tx.query_row(
        &format!(
            "SELECT EXISTS(SELECT 1 FROM bot_dm_messages m WHERE {} AND m.sequence {comparison} ?3)",
            scope.filter()
        ),
        params![scope.pair_id, scope.thread_id, cursor],
        |row| row.get(0),
    )
    .map_err(sql_error)
}

#[derive(Clone)]
struct RemotePeerMeta {
    peer_key: String,
    remote_bot_id: Option<String>,
    name: String,
    environment_id: Option<String>,
    environment_label: Option<String>,
    avatar: Option<crate::bots::types::BotAvatar>,
    color: Option<String>,
}

impl RemotePeerMeta {
    fn merge_from(&mut self, other: RemotePeerMeta) {
        if self.name.is_empty()
            || self.name == self.peer_key
            || self.remote_bot_id.as_deref() == Some(self.name.as_str())
        {
            if !other.name.is_empty() && other.name != other.peer_key {
                self.name = other.name;
            }
        }
        if self.remote_bot_id.is_none() {
            self.remote_bot_id = other.remote_bot_id;
        }
        if self.environment_id.is_none() {
            self.environment_id = other.environment_id;
        }
        if self.environment_label.is_none() {
            self.environment_label = other.environment_label;
        }
        if self.avatar.is_none() {
            self.avatar = other.avatar;
        }
        if self.color.is_none() {
            self.color = other.color;
        }
    }
}

struct OutboundRemoteRow {
    operation: String,
    environment: String,
    conversation: String,
    phase: String,
    created_at: i64,
    to_bot_id: Option<String>,
    to_bot_name: Option<String>,
    to_bot_avatar: Option<crate::bots::types::BotAvatar>,
    to_bot_color: Option<String>,
    peer_label: Option<String>,
    purpose: Option<String>,
    subject: Option<String>,
    body: Option<String>,
    reply_body: Option<String>,
    reply_kind: Option<String>,
    replied_at: Option<i64>,
}

struct InboundRemoteRow {
    message_id: String,
    source_conversation: String,
    target_conversation: String,
    purpose: String,
    created_at: i64,
    request_body: String,
    delivery: String,
    error: Option<String>,
    sender_bot_id: Option<String>,
    sender_bot_name: Option<String>,
    sender_bot_avatar: Option<crate::bots::types::BotAvatar>,
    sender_bot_color: Option<String>,
    sender_env_id: Option<String>,
    sender_env_label: Option<String>,
    subject: Option<String>,
}

fn parse_inbound_header_fields(body: &str) -> (Option<String>, Option<String>, Option<String>) {
    let head = body.lines().next().unwrap_or_default();
    let label = head
        .split_once("来自对话「")
        .and_then(|(_, rest)| rest.split_once('」'))
        .map(|(name, _)| name.trim())
        .filter(|s| !s.is_empty());
    let (env_label, bot_name) = match label {
        Some(full) => match full.split_once(" · ") {
            Some((env, name)) => (
                (!env.trim().is_empty()).then(|| env.trim().to_string()),
                (!name.trim().is_empty()).then(|| name.trim().to_string()),
            ),
            None => (None, Some(full.to_string())),
        },
        None => (None, None),
    };
    let subject = head
        .split_once("主题：")
        .map(|(_, rest)| rest.trim_end_matches(']').trim())
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    (env_label, bot_name, subject)
}

fn extract_inbound_request_body(raw: &str) -> String {
    if let Some(inner) = kivio_chat_core::util::extract_xml_tag_body(raw, "peer_bot_message") {
        if !inner.is_empty() {
            return inner.to_string();
        }
    }
    raw.trim().to_string()
}

fn load_outbound_remote_rows(
    conn: &Connection,
    bot_id: &str,
) -> Result<Vec<OutboundRemoteRow>, String> {
    let mut stmt = conn
        .prepare(
            "SELECT operation, environment, conversation, phase, created_at,
                    to_bot_id, to_bot_name, to_bot_avatar, to_bot_color,
                    peer_label, purpose, subject, body, reply_body, reply_kind, replied_at
             FROM bot_remote_receipts
             WHERE bot = ?1
               AND (to_bot_id IS NOT NULL OR subject IS NOT NULL OR body IS NOT NULL)
             ORDER BY created_at ASC, rowid ASC",
        )
        .map_err(sql_error)?;
    let rows = stmt
        .query_map([bot_id], |row| {
            let avatar_raw: Option<String> = row.get(7)?;
            Ok(OutboundRemoteRow {
                operation: row.get(0)?,
                environment: row.get(1)?,
                conversation: row.get(2)?,
                phase: row.get(3)?,
                created_at: row.get(4)?,
                to_bot_id: row.get(5)?,
                to_bot_name: row.get(6)?,
                to_bot_avatar: crate::bots::remote::portable_avatar_from_json_str(
                    avatar_raw.as_deref(),
                ),
                to_bot_color: row.get(8)?,
                peer_label: row.get(9)?,
                purpose: row.get(10)?,
                subject: row.get(11)?,
                body: row.get(12)?,
                reply_body: row.get(13)?,
                reply_kind: row.get(14)?,
                replied_at: row.get(15)?,
            })
        })
        .map_err(sql_error)?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .map_err(sql_error)
}

fn load_inbound_remote_rows(
    conn: &Connection,
    bot_id: &str,
) -> Result<Vec<InboundRemoteRow>, String> {
    let mut stmt = conn
        .prepare(
            "SELECT r.message_id, m.source_conversation, m.target_conversation, r.purpose,
                    r.created_at, m.body, m.delivery, m.error,
                    r.sender_bot_id, r.sender_bot_name, r.sender_bot_avatar, r.sender_bot_color,
                    r.sender_env_id, r.sender_env_label, r.subject
             FROM bot_requests r
             JOIN bot_peer_mail m ON m.message_id = r.message_id
             WHERE r.to_bot_id = ?1
               AND m.kind = 'request'
               AND m.source_conversation LIKE 'remote_bot:%'
             ORDER BY r.created_at ASC, r.rowid ASC",
        )
        .map_err(sql_error)?;
    let rows = stmt
        .query_map([bot_id], |row| {
            let avatar_raw: Option<String> = row.get(10)?;
            Ok(InboundRemoteRow {
                message_id: row.get(0)?,
                source_conversation: row.get(1)?,
                target_conversation: row.get(2)?,
                purpose: row.get(3)?,
                created_at: row.get(4)?,
                request_body: row.get(5)?,
                delivery: row.get(6)?,
                error: row.get(7)?,
                sender_bot_id: row.get(8)?,
                sender_bot_name: row.get(9)?,
                sender_bot_avatar: crate::bots::remote::portable_avatar_from_json_str(
                    avatar_raw.as_deref(),
                ),
                sender_bot_color: row.get(11)?,
                sender_env_id: row.get(12)?,
                sender_env_label: row.get(13)?,
                subject: row.get(14)?,
            })
        })
        .map_err(sql_error)?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .map_err(sql_error)
}

fn outbound_peer_meta(row: &OutboundRemoteRow) -> Option<RemotePeerMeta> {
    let remote_bot_id = row
        .to_bot_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let key_bot = remote_bot_id.as_deref().unwrap_or("unknown");
    let peer_key = crate::bots::remote::remote_peer_key(&row.environment, key_bot);
    let name = row
        .to_bot_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or(remote_bot_id.as_deref())
        .or_else(|| {
            row.peer_label
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .unwrap_or("远端 Bot")
        .to_string();
    Some(RemotePeerMeta {
        peer_key,
        remote_bot_id,
        name,
        environment_id: Some(row.environment.clone()),
        environment_label: row
            .peer_label
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        avatar: row.to_bot_avatar.clone(),
        color: row
            .to_bot_color
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
    })
}

fn inbound_peer_meta(row: &InboundRemoteRow) -> RemotePeerMeta {
    let (parsed_env_label, parsed_bot_name, _) = parse_inbound_header_fields(&row.request_body);
    let sender_env_id = row
        .sender_env_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let sender_bot_id = row
        .sender_bot_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let peer_key = match (sender_env_id.as_deref(), sender_bot_id.as_deref()) {
        (Some(env_id), Some(bot_id)) => crate::bots::remote::remote_peer_key(env_id, bot_id),
        _ => row.source_conversation.clone(),
    };
    let name = row
        .sender_bot_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or(parsed_bot_name)
        .or_else(|| sender_bot_id.clone())
        .unwrap_or_else(|| "远端 Bot".to_string());
    let environment_label = row
        .sender_env_label
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or(parsed_env_label);
    RemotePeerMeta {
        peer_key,
        remote_bot_id: sender_bot_id,
        name,
        environment_id: sender_env_id,
        environment_label,
        avatar: row.sender_bot_avatar.clone(),
        color: row
            .sender_bot_color
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
    }
}

fn remote_direct_contacts(conn: &Connection, bot_id: &str) -> Result<Vec<DirectContact>, String> {
    let outbound = load_outbound_remote_rows(conn, bot_id)?;
    let inbound = load_inbound_remote_rows(conn, bot_id)?;
    let mut by_key = std::collections::BTreeMap::<String, RemotePeerMeta>::new();
    for row in outbound.iter().rev() {
        if let Some(meta) = outbound_peer_meta(row) {
            by_key
                .entry(meta.peer_key.clone())
                .and_modify(|existing| existing.merge_from(meta.clone()))
                .or_insert(meta);
        }
    }
    for row in inbound.iter().rev() {
        let meta = inbound_peer_meta(row);
        by_key
            .entry(meta.peer_key.clone())
            .and_modify(|existing| existing.merge_from(meta.clone()))
            .or_insert(meta);
    }
    let mut list: Vec<DirectContact> = by_key
        .into_values()
        .map(|meta| DirectContact {
            bot_id: meta.peer_key,
            name: meta.name,
            remote: Some(true),
            environment_id: meta.environment_id,
            environment_label: meta.environment_label,
            peer_avatar: meta.avatar,
            peer_color: meta.color,
        })
        .collect();
    list.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.bot_id.cmp(&b.bot_id))
    });
    Ok(list)
}

fn remote_direct_page(
    tx: &Connection,
    query: &DirectPageQuery,
    limit: u32,
) -> Result<Option<DirectPage>, String> {
    let outbound = load_outbound_remote_rows(tx, &query.bot_id)?;
    let inbound = load_inbound_remote_rows(tx, &query.bot_id)?;
    if outbound.is_empty() && inbound.is_empty() {
        return Ok(None);
    }

    let mut peers = std::collections::BTreeMap::<String, RemotePeerMeta>::new();
    let mut origin_to_key = std::collections::HashMap::<String, String>::new();
    for row in outbound.iter().rev() {
        if let Some(meta) = outbound_peer_meta(row) {
            peers
                .entry(meta.peer_key.clone())
                .and_modify(|existing| existing.merge_from(meta.clone()))
                .or_insert(meta);
        }
    }
    for row in inbound.iter().rev() {
        let meta = inbound_peer_meta(row);
        origin_to_key
            .entry(row.source_conversation.clone())
            .or_insert_with(|| meta.peer_key.clone());
        peers
            .entry(meta.peer_key.clone())
            .and_modify(|existing| existing.merge_from(meta.clone()))
            .or_insert(meta);
    }

    let requested = query.peer_bot_id.trim();
    let target_key = if peers.contains_key(requested) {
        Some(requested.to_string())
    } else if let Some(mapped) = origin_to_key.get(requested) {
        Some(mapped.clone())
    } else if !requested.starts_with("remote:") && !requested.starts_with("remote_bot:") {
        let mut matched: Vec<String> = peers
            .values()
            .filter(|meta| meta.remote_bot_id.as_deref() == Some(requested))
            .map(|meta| meta.peer_key.clone())
            .collect();
        matched.sort();
        matched.dedup();
        (matched.len() == 1).then(|| matched.pop().unwrap())
    } else {
        None
    };

    let Some(target_key) = target_key else {
        return Ok(None);
    };
    let peer_meta = peers.get(&target_key).cloned();
    let pair_id = format!("remote_pair_{}_{}", query.bot_id, target_key);
    let mut synthetic: Vec<(i64, u8, DirectMessage)> = Vec::new();

    for row in &outbound {
        let Some(meta) = outbound_peer_meta(row) else {
            continue;
        };
        if meta.peer_key != target_key {
            continue;
        }
        let merged_meta = peer_meta.as_ref().unwrap_or(&meta);
        let thread_id = format!("remote_thread_{}", row.operation);
        let out_id = format!(
            "{}{}",
            crate::bots::remote::REMOTE_OUT_MESSAGE_PREFIX,
            row.operation
        );
        let has_reply = row
            .reply_body
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());
        let delivery = match row.phase.as_str() {
            "delivered" | "queued" | "accepted" => DirectDelivery::Delivered,
            "pending" | "ready" => DirectDelivery::Pending,
            "failed" | "failed_queued" | "revoked" | "detached" | "unconfirmed" => {
                DirectDelivery::Failed
            }
            _ => DirectDelivery::Delivered,
        };
        let error = match row.phase.as_str() {
            "failed" | "failed_queued" => Some("远端协作执行或回执投递失败".to_string()),
            "revoked" => Some("跨设备连接已撤销或失效".to_string()),
            "detached" => Some("跨设备发起话题或目标 Bot 已变更".to_string()),
            "unconfirmed" => Some("未能确认对端是否受理该请求".to_string()),
            _ => None,
        };
        let round_finished = has_reply
            || matches!(
                row.phase.as_str(),
                "delivered" | "failed" | "revoked" | "detached" | "unconfirmed"
            );
        let subject = row.subject.clone().unwrap_or_default();
        let body = row.body.clone().unwrap_or_default();
        let kind = match row.purpose.as_deref() {
            Some("handoff") => DirectKind::Handoff,
            _ => DirectKind::Question,
        };
        synthetic.push((
            row.created_at,
            0,
            DirectMessage {
                message_id: out_id.clone(),
                thread_id: thread_id.clone(),
                pair_id: pair_id.clone(),
                reply_to: None,
                from_bot_id: query.bot_id.clone(),
                to_bot_id: target_key.clone(),
                source_conversation_id: row.conversation.clone(),
                target_conversation_id: row.conversation.clone(),
                subject: subject.clone(),
                item_uid: None,
                body,
                kind,
                sequence: 0,
                created_at: row.created_at,
                delivery,
                error,
                binding_version: 0,
                round_finished,
                has_reply,
                can_retry: false,
                remote: Some(true),
                environment_id: merged_meta.environment_id.clone(),
                environment_label: merged_meta.environment_label.clone(),
                peer_avatar: merged_meta.avatar.clone(),
                peer_color: merged_meta.color.clone(),
            },
        ));
        if let Some(reply_body) = row.reply_body.as_deref().filter(|s| !s.trim().is_empty()) {
            let reply_id = format!(
                "{}{}",
                crate::bots::remote::REMOTE_IN_MESSAGE_PREFIX,
                row.operation
            );
            let reply_kind = match row.reply_kind.as_deref() {
                Some("completed") => DirectKind::Completed,
                Some("failed") => DirectKind::Blocked,
                Some("needs_input") => DirectKind::Question,
                _ => DirectKind::Answer,
            };
            let reply_ts = row
                .replied_at
                .unwrap_or_else(|| row.created_at.saturating_add(1));
            let reply_delivery = if row.reply_kind.as_deref() == Some("failed") {
                DirectDelivery::Failed
            } else {
                DirectDelivery::Delivered
            };
            synthetic.push((
                reply_ts,
                1,
                DirectMessage {
                    message_id: reply_id,
                    thread_id,
                    pair_id: pair_id.clone(),
                    reply_to: Some(out_id),
                    from_bot_id: target_key.clone(),
                    to_bot_id: query.bot_id.clone(),
                    source_conversation_id: row.conversation.clone(),
                    target_conversation_id: row.conversation.clone(),
                    subject,
                    item_uid: None,
                    body: reply_body.to_string(),
                    kind: reply_kind,
                    sequence: 0,
                    created_at: reply_ts,
                    delivery: reply_delivery,
                    error: None,
                    binding_version: 0,
                    round_finished: true,
                    has_reply: false,
                    can_retry: false,
                    remote: Some(true),
                    environment_id: merged_meta.environment_id.clone(),
                    environment_label: merged_meta.environment_label.clone(),
                    peer_avatar: merged_meta.avatar.clone(),
                    peer_color: merged_meta.color.clone(),
                },
            ));
        }
    }

    for row in &inbound {
        let meta = inbound_peer_meta(row);
        if meta.peer_key != target_key {
            continue;
        }
        let merged_meta = peer_meta.as_ref().unwrap_or(&meta);
        let (_, _, parsed_subject) = parse_inbound_header_fields(&row.request_body);
        let subject = row
            .subject
            .clone()
            .filter(|s| !s.trim().is_empty())
            .or(parsed_subject)
            .unwrap_or_default();
        let body = extract_inbound_request_body(&row.request_body);
        let kind = match row.purpose.as_str() {
            "handoff" => DirectKind::Handoff,
            _ => DirectKind::Question,
        };
        let mut reply_stmt = tx
            .prepare(
                "SELECT message_id, kind, body, delivery, error
                 FROM bot_peer_mail
                 WHERE request_id = ?1 AND kind <> 'request'
                 ORDER BY rowid ASC",
            )
            .map_err(sql_error)?;
        let replies: Vec<(String, String, String, String, Option<String>)> = reply_stmt
            .query_map([&row.message_id], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })
            .map_err(sql_error)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(sql_error)?;
        let has_reply = !replies.is_empty();
        let delivery = match row.delivery.as_str() {
            "delivered" => DirectDelivery::Delivered,
            "failed" => DirectDelivery::Failed,
            _ => DirectDelivery::Pending,
        };
        let thread_id = row.message_id.clone();
        synthetic.push((
            row.created_at,
            0,
            DirectMessage {
                message_id: row.message_id.clone(),
                thread_id: thread_id.clone(),
                pair_id: pair_id.clone(),
                reply_to: None,
                from_bot_id: target_key.clone(),
                to_bot_id: query.bot_id.clone(),
                source_conversation_id: row.source_conversation.clone(),
                target_conversation_id: row.target_conversation.clone(),
                subject: subject.clone(),
                item_uid: None,
                body,
                kind,
                sequence: 0,
                created_at: row.created_at,
                delivery,
                error: row.error.clone(),
                binding_version: 0,
                round_finished: has_reply,
                has_reply,
                can_retry: false,
                remote: Some(true),
                environment_id: merged_meta.environment_id.clone(),
                environment_label: merged_meta.environment_label.clone(),
                peer_avatar: merged_meta.avatar.clone(),
                peer_color: merged_meta.color.clone(),
            },
        ));
        for (idx, (reply_id, r_kind, r_body, r_delivery, r_error)) in
            replies.into_iter().enumerate()
        {
            let mapped_kind = match r_kind.as_str() {
                "completed" => DirectKind::Completed,
                "failed" => DirectKind::Blocked,
                "needs_input" => DirectKind::Question,
                "progress" => DirectKind::Progress,
                "accepted" => DirectKind::Acknowledged,
                _ => DirectKind::Answer,
            };
            let mapped_delivery = match r_delivery.as_str() {
                "delivered" => DirectDelivery::Delivered,
                "failed" => DirectDelivery::Failed,
                _ => DirectDelivery::Pending,
            };
            let reply_ts = row.created_at.saturating_add((idx + 1) as i64);
            synthetic.push((
                reply_ts,
                1,
                DirectMessage {
                    message_id: reply_id,
                    thread_id: thread_id.clone(),
                    pair_id: pair_id.clone(),
                    reply_to: Some(row.message_id.clone()),
                    from_bot_id: query.bot_id.clone(),
                    to_bot_id: target_key.clone(),
                    source_conversation_id: row.target_conversation.clone(),
                    target_conversation_id: row.target_conversation.clone(),
                    subject: subject.clone(),
                    item_uid: None,
                    body: r_body,
                    kind: mapped_kind,
                    sequence: 0,
                    created_at: reply_ts,
                    delivery: mapped_delivery,
                    error: r_error,
                    binding_version: 0,
                    round_finished: true,
                    has_reply: false,
                    can_retry: false,
                    remote: Some(true),
                    environment_id: merged_meta.environment_id.clone(),
                    environment_label: merged_meta.environment_label.clone(),
                    peer_avatar: merged_meta.avatar.clone(),
                    peer_color: merged_meta.color.clone(),
                },
            ));
        }
    }

    synthetic.sort_by(|(ts_a, ord_a, msg_a), (ts_b, ord_b, msg_b)| {
        ts_a.cmp(ts_b)
            .then_with(|| ord_a.cmp(ord_b))
            .then_with(|| msg_a.message_id.cmp(&msg_b.message_id))
    });
    let mut all: Vec<DirectMessage> = synthetic
        .into_iter()
        .enumerate()
        .map(|(i, (_, _, mut m))| {
            m.sequence = (i + 1) as i64;
            m
        })
        .collect();
    if let Some(thread_id) = query.thread_id.as_deref() {
        all.retain(|m| m.thread_id == thread_id);
    }

    let limit = limit as usize;
    let slice: Vec<DirectMessage> = if let Some(before) = query.before {
        let mut earlier: Vec<DirectMessage> = all
            .iter()
            .filter(|m| m.sequence < before)
            .cloned()
            .collect();
        if earlier.len() > limit {
            earlier = earlier.split_off(earlier.len() - limit);
        }
        earlier
    } else if let Some(after) = query.after {
        all.iter()
            .filter(|m| m.sequence > after)
            .take(limit)
            .cloned()
            .collect()
    } else if let Some(anchor_id) = query.message_id.as_deref() {
        let Some(pos) = all.iter().position(|m| m.message_id == anchor_id) else {
            return Err("找不到此私聊中的指定消息。".into());
        };
        let half = limit / 2;
        let start = pos.saturating_sub(half);
        let end = (start + limit).min(all.len());
        all[start..end].to_vec()
    } else if all.len() > limit {
        all[all.len() - limit..].to_vec()
    } else {
        all.clone()
    };

    let has_earlier = slice
        .first()
        .is_some_and(|first| all.iter().any(|m| m.sequence < first.sequence));
    let has_later = slice
        .last()
        .is_some_and(|last| all.iter().any(|m| m.sequence > last.sequence));
    Ok(Some(DirectPage {
        messages: slice,
        has_earlier,
        has_later,
    }))
}

#[cfg(test)]
#[path = "direct_store_tests.rs"]
mod tests;
