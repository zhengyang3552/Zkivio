//! Native Messages transport. The Apple database is only opened for reading.

#[cfg(target_os = "macos")]
mod automation;

#[cfg(target_os = "macos")]
pub use native::{spawn, test_connection, test_without_prompt};

#[cfg(target_os = "macos")]
mod native {
    use std::{
        collections::{HashMap, VecDeque},
        ffi::OsStr,
        path::{Path, PathBuf},
        sync::Arc,
        time::{Duration, Instant},
    };

    use kivio_host_core::sqlite::open_external_readonly;
    use parking_lot::Mutex as SyncMutex;
    use rusqlite::{Connection, ErrorCode};
    use serde_json::Value;
    use tokio::{process::Command, sync::mpsc};
    use tokio_util::sync::CancellationToken;

    use super::super::super::{
        format::{markdown_to_plain_text, outbound_markdown_chunks},
        types::{
            ImChannelStatus, ImInboundAttachment, ImInboundMessage, ImOutboundTarget,
            ImPendingAttachment, ImPlatform, ImPlatformOptions, ImTestResult,
        },
    };
    use super::super::{
        emit_connected, read_local_media, save_pending_attachment, ws, AdapterEvent, BoxFuture,
        ChannelRuntimeContext, ImOutboundClient, IM_MAX_ATTACHMENT_BYTES,
    };

    const CURSOR_KEY: &str = "imessage_rowid";
    const DISPLAY_NAME: &str = "macOS Messages";
    const POLL_INTERVAL: Duration = Duration::from_millis(1500);
    const OSASCRIPT_TIMEOUT: Duration = Duration::from_secs(30);
    const ATTACHMENT_GRACE_WINDOW: Duration = Duration::from_secs(15);
    const ECHO_TTL: Duration = Duration::from_secs(30);
    const ECHO_CAPACITY: usize = 64;
    const DISK_ACCESS: &str = "无法打开「信息」数据库。请先登录「信息」，在「完全磁盘访问权限」中添加并开启当前使用的 Kivio 应用，然后退出并重新打开它。";

    fn automation_denied(product_name: &str) -> String {
        format!("未获授权。请在「隐私与安全性 → 自动化」中展开 {product_name}，开启「信息」后重试。若没有此项，请确认使用的是新版应用且系统允许自动化。")
    }

    const SEND_SCRIPT: &str = r#"on run argv
        set targetId to item 1 of argv
        set payload to item 2 of argv
        set serviceName to item 3 of argv
        set buddyId to targetId
        set dmMarker to offset of ";-;" in targetId
        if dmMarker > 0 then set buddyId to text (dmMarker + 3) thru -1 of targetId
        if sendFile then set payload to (POSIX file payload) as alias
        tell application id "com.apple.MobileSMS"
            if exists (chat id targetId) then
                set recipient to chat id targetId
            else if my allowBuddyFallback then
                if serviceName is "SMS" then
                    set messagingService to first service whose service type is SMS
                else
                    set messagingService to first service whose service type is iMessage
                end if
                set recipient to buddy buddyId of messagingService
            else
                error "找不到指定的 Messages 群聊。"
            end if
            send payload to recipient
        end tell
    end run"#;

    #[derive(Clone, PartialEq, Eq)]
    enum EchoKind {
        Text(String),
        File(String),
    }

    struct SentEcho {
        chat_id: String,
        kind: EchoKind,
        sent_at: Instant,
    }

    #[derive(Default)]
    struct EchoTracker {
        entries: VecDeque<SentEcho>,
    }

    impl EchoTracker {
        fn prune(&mut self, now: Instant) {
            while self
                .entries
                .front()
                .is_some_and(|entry| now.saturating_duration_since(entry.sent_at) > ECHO_TTL)
            {
                self.entries.pop_front();
            }
        }

        fn record(&mut self, chat_id: &str, kind: EchoKind) {
            let now = Instant::now();
            self.prune(now);
            if self.entries.len() == ECHO_CAPACITY {
                self.entries.pop_front();
            }
            self.entries.push_back(SentEcho {
                chat_id: chat_id.to_owned(),
                kind,
                sent_at: now,
            });
        }

        /// 单 Apple ID 自聊时，Messages 会写入一条 is_from_me=0 的回声消息，匹配后吞掉防死循环。
        fn consume_if_echo(&mut self, msg: &ImInboundMessage) -> bool {
            let now = Instant::now();
            self.prune(now);
            let trimmed_text = msg.text.trim();
            if !trimmed_text.is_empty() {
                if let Some(pos) = self.entries.iter().position(|entry| {
                    entry.chat_id == msg.chat_id
                        && matches!(&entry.kind, EchoKind::Text(t) if t == trimmed_text)
                }) {
                    self.entries.remove(pos);
                    return true;
                }
            } else if msg.pending_attachments.len() == 1 {
                let file_name = &msg.pending_attachments[0].file_name;
                if let Some(pos) = self.entries.iter().position(|entry| {
                    entry.chat_id == msg.chat_id
                        && matches!(&entry.kind, EchoKind::File(name) if name == file_name)
                }) {
                    self.entries.remove(pos);
                    return true;
                }
            }
            false
        }
    }

    struct Imessage {
        service: &'static str,
        product_name: String,
        attachment_root: Option<PathBuf>,
        osascript: PathBuf,
        sent_echoes: Arc<SyncMutex<EchoTracker>>,
    }

    pub fn spawn(
        ctx: ChannelRuntimeContext,
        events: mpsc::UnboundedSender<AdapterEvent>,
        cancel: CancellationToken,
    ) -> Arc<dyn ImOutboundClient> {
        let service = if ctx.config.platform_options.imessage_service.as_deref() == Some("SMS") {
            "SMS"
        } else {
            "iMessage"
        };
        let product_name = ctx.host.product_name().to_owned();
        let runtime = ctx.host.runtime_handle();
        let attachment_root = attachment_root(&ctx.config.platform_options);
        let sent_echoes = Arc::new(SyncMutex::new(EchoTracker::default()));
        let poll_echoes = Arc::clone(&sent_echoes);
        runtime.spawn(async move {
            tokio::select! {
                _ = cancel.cancelled() => {}
                _ = events.closed() => {}
                _ = async {
                    if let Err(error) = poll_messages(ctx, &events, &poll_echoes).await {
                        emit_error(&events, error);
                    }
                } => {}
            }
        });
        Arc::new(Imessage {
            service,
            product_name,
            attachment_root,
            osascript: "/usr/bin/osascript".into(),
            sent_echoes,
        })
    }

    pub async fn test_connection(options: &ImPlatformOptions, product_name: &str) -> ImTestResult {
        check_permissions(options, product_name, || {
            super::automation::messages_access(true)
        })
        .await
    }

    /// An RPC caller can check the host's existing access, never request user consent.
    pub async fn test_without_prompt(product_name: &str) -> ImTestResult {
        let mut result = check_permissions(&ImPlatformOptions::default(), product_name, || {
            super::automation::messages_access(false)
        })
        .await;
        result
            .message
            .insert_str(0, "当前仅检查后台服务已有的权限，不会弹出授权请求。\n");
        result
    }

    async fn check_permissions(
        options: &ImPlatformOptions,
        product_name: &str,
        automation: impl FnOnce() -> i32 + Send + 'static,
    ) -> ImTestResult {
        // TCC may wait for a user decision. Do not block the UI or make sending
        // depend on Full Disk Access, which is only needed to receive messages.
        let send = match tokio::task::spawn_blocking(automation).await {
            Ok(0) => Ok(()),
            Ok(-1743) => Err(automation_denied(product_name)),
            Ok(-1744) => Err(
                "尚未授权。请在运行渠道的 Mac 上使用 Kivio Desktop 申请「信息」自动化权限。".into(),
            ),
            Ok(-600) => Err("请先打开「信息」并登录，再点「申请并检查权限」。".into()),
            Ok(code) => Err(format!("无法检查「信息」自动化权限（macOS 错误 {code}）。")),
            Err(_) => Err("自动化权限检查中断，请重试。".into()),
        };
        let receive = async {
            let path = database_path(options)?;
            // Verify the schema without scanning the user's message history.
            read_database(path, |db| {
                db.prepare("SELECT ROWID FROM message LIMIT 0").map(drop)
            })
            .await
        }
        .await;
        let ok = send.is_ok() && receive.is_ok();
        ImTestResult {
            ok,
            message: format!(
                "发送：{}\n接收：{}",
                send.err().as_deref().unwrap_or("已授权"),
                receive.err().as_deref().unwrap_or("已就绪")
            ),
            bot_username: ok.then(|| DISPLAY_NAME.to_owned()),
        }
    }

    fn expand_home(path: &str) -> Option<PathBuf> {
        if let Some(relative) = path.strip_prefix("~/") {
            let home = std::env::var_os("HOME").filter(|home| !home.is_empty())?;
            Some(PathBuf::from(home).join(relative.trim_start_matches('/')))
        } else {
            Some(PathBuf::from(path))
        }
    }

    fn database_path(_options: &ImPlatformOptions) -> Result<PathBuf, String> {
        #[cfg(test)]
        let path = _options
            .imessage_db_path
            .as_deref()
            .map(str::trim)
            .filter(|path| !path.is_empty())
            .unwrap_or("~/Library/Messages/chat.db");
        #[cfg(not(test))]
        let path = "~/Library/Messages/chat.db";
        expand_home(path).ok_or_else(|| "无法解析 Messages 数据库路径：缺少 HOME".into())
    }

    fn attachment_root(options: &ImPlatformOptions) -> Option<PathBuf> {
        Some(database_path(options).ok()?.parent()?.join("Attachments"))
    }

    fn canonical_attachment(root: &Path, path: &Path) -> Option<PathBuf> {
        let root = root.canonicalize().ok()?;
        let path = path.canonicalize().ok()?;
        (path != root && path.starts_with(root)).then_some(path)
    }

    fn database_error(error: rusqlite::Error) -> String {
        if error
            .sqlite_error_code()
            .is_some_and(|code| matches!(code, ErrorCode::CannotOpen | ErrorCode::PermissionDenied))
            || error.to_string().contains("Operation not permitted")
        {
            DISK_ACCESS.into()
        } else {
            format!("读取 Messages 数据库失败: {error}")
        }
    }

    async fn read_database<T: Send + 'static>(
        path: PathBuf,
        read: impl FnOnce(&Connection) -> rusqlite::Result<T> + Send + 'static,
    ) -> Result<T, String> {
        tokio::task::spawn_blocking(move || {
            let db =
                open_external_readonly(&path, Duration::from_secs(2)).map_err(database_error)?;
            read(&db).map_err(database_error)
        })
        .await
        .map_err(|err| format!("Messages 数据库读取任务失败: {err}"))?
    }

    fn emit_error(events: &mpsc::UnboundedSender<AdapterEvent>, error: String) {
        let _ = events.send(AdapterEvent::Status {
            status: ImChannelStatus::Error,
            error: Some(error),
            bot_username: None,
            reconnect_attempt: 0,
        });
    }

    fn update_cursor(events: &mpsc::UnboundedSender<AdapterEvent>, rowid: i64) {
        let _ = events.send(AdapterEvent::CursorUpdate {
            key: CURSOR_KEY.into(),
            value: rowid.to_string(),
        });
    }

    #[derive(Clone, Copy)]
    struct SchemaCapabilities {
        has_associated_type: bool,
        has_item_type: bool,
        has_account_login: bool,
    }

    fn table_has_column(db: &Connection, table: &str, column: &str) -> bool {
        let Ok(mut stmt) = db.prepare(&format!("PRAGMA table_info({table})")) else {
            return false;
        };
        let Ok(rows) = stmt.query_map([], |row| row.get::<_, String>(1)) else {
            return false;
        };
        let found = rows.flatten().any(|name| name.eq_ignore_ascii_case(column));
        found
    }

    fn inspect_schema(db: &Connection) -> SchemaCapabilities {
        SchemaCapabilities {
            has_associated_type: table_has_column(db, "message", "associated_message_type"),
            has_item_type: table_has_column(db, "message", "item_type"),
            has_account_login: table_has_column(db, "chat", "account_login"),
        }
    }

    fn is_fatal_db_error(error: &str) -> bool {
        error == DISK_ACCESS || error.contains("no such table")
    }

    async fn poll_messages(
        ctx: ChannelRuntimeContext,
        events: &mpsc::UnboundedSender<AdapterEvent>,
        sent_echoes: &SyncMutex<EchoTracker>,
    ) -> Result<(), String> {
        let path = database_path(&ctx.config.platform_options)?;
        let attachment_root = attachment_root(&ctx.config.platform_options);
        let saved = ctx
            .initial_cursor
            .as_deref()
            .and_then(|value| value.parse::<i64>().ok())
            .filter(|rowid| *rowid >= 0);

        let mut startup_attempt = 0u32;
        let (newest, schema) = loop {
            let init = read_database(path.clone(), |db| {
                let newest: i64 =
                    db.query_row("SELECT COALESCE(MAX(ROWID), 0) FROM message", [], |row| {
                        row.get(0)
                    })?;
                Ok((newest, inspect_schema(db)))
            })
            .await;
            match init {
                Ok(result) => break result,
                Err(err) if is_fatal_db_error(&err) => return Err(err),
                Err(err) => {
                    startup_attempt = startup_attempt.saturating_add(1);
                    let _ = events.send(AdapterEvent::Status {
                        status: ImChannelStatus::Reconnecting,
                        error: Some(err),
                        bot_username: None,
                        reconnect_attempt: startup_attempt,
                    });
                    tokio::time::sleep(ws::backoff_delay(startup_attempt)).await;
                }
            }
        };
        // 若 chat.db 重建导致历史游标大于当前最新 ROWID，回退到 newest 避免永久漏消息。
        let mut last_rowid = match saved {
            Some(saved_id) if saved_id <= newest => saved_id,
            _ => newest,
        };
        if saved.is_none() || saved.is_some_and(|saved_id| saved_id > newest) {
            update_cursor(events, last_rowid);
        }
        emit_connected(events, DISPLAY_NAME);
        let mut last_error = None;
        let mut pending_attachments_since: HashMap<i64, Instant> = HashMap::new();
        let channel_id = Arc::<str>::from(ctx.config.id);
        loop {
            tokio::time::sleep(POLL_INTERVAL).await;
            let channel_id = Arc::clone(&channel_id);
            let attachment_root = attachment_root.clone();
            let pending_snapshot = pending_attachments_since.clone();
            let batch = read_database(path.clone(), move |db| {
                read_batch_with_schema(
                    db,
                    last_rowid,
                    &channel_id,
                    attachment_root.as_deref(),
                    schema,
                    pending_snapshot,
                )
            })
            .await;
            match batch {
                Ok((newest, messages, next_pending)) => {
                    pending_attachments_since = next_pending;
                    if last_error.take().is_some() {
                        emit_connected(events, DISPLAY_NAME);
                    }
                    for message in messages {
                        if sent_echoes.lock().consume_if_echo(&message) {
                            continue;
                        }
                        if events.send(AdapterEvent::Inbound(message)).is_err() {
                            return Ok(());
                        }
                    }
                    if newest > last_rowid {
                        last_rowid = newest;
                        update_cursor(events, last_rowid);
                    }
                }
                Err(error) if last_error.as_ref() != Some(&error) => {
                    emit_error(events, error.clone());
                    last_error = Some(error);
                }
                Err(_) => {}
            }
        }
    }

    #[cfg(test)]
    fn read_batch(
        db: &Connection,
        last_rowid: i64,
        channel_id: &str,
        attachment_root: Option<&Path>,
    ) -> rusqlite::Result<(i64, Vec<ImInboundMessage>)> {
        let schema = inspect_schema(db);
        let (rowid, messages, _) = read_batch_with_schema(
            db,
            last_rowid,
            channel_id,
            attachment_root,
            schema,
            HashMap::new(),
        )?;
        Ok((rowid, messages))
    }

    fn read_batch_with_schema(
        db: &Connection,
        mut last_rowid: i64,
        channel_id: &str,
        attachment_root: Option<&Path>,
        schema: SchemaCapabilities,
        mut pending_since: HashMap<i64, Instant>,
    ) -> rusqlite::Result<(i64, Vec<ImInboundMessage>, HashMap<i64, Instant>)> {
        let account_col = if schema.has_account_login {
            "c.account_login"
        } else {
            "NULL"
        };
        let mut where_clause = String::from("WHERE m.ROWID > ?1 AND m.is_from_me = 0");
        if schema.has_associated_type {
            where_clause.push_str(" AND COALESCE(m.associated_message_type, 0) = 0");
        }
        if schema.has_item_type {
            where_clause.push_str(" AND COALESCE(m.item_type, 0) = 0");
        }
        let sql = format!(
            "SELECT m.ROWID, m.guid, m.text, m.attributedBody, c.guid, c.style, h.id, {account_col}
             FROM message m
             JOIN chat_message_join cmj ON cmj.message_id = m.ROWID
             JOIN chat c ON c.ROWID = cmj.chat_id
             LEFT JOIN handle h ON m.handle_id = h.ROWID
             {where_clause}
             ORDER BY m.ROWID ASC LIMIT 50"
        );
        let mut statement = db.prepare(&sql)?;
        let mut rows = statement.query([last_rowid])?;
        let mut messages = Vec::new();
        while let Some(row) = rows.next()? {
            let rowid: i64 = row.get(0)?;
            let Some(sender_id) = row
                .get::<_, Option<String>>(6)?
                .filter(|value| !value.is_empty())
            else {
                last_rowid = rowid;
                continue;
            };
            let chat_id: String = row.get(4)?;
            let is_group = row.get::<_, Option<i64>>(5)? == Some(43) || chat_id.contains(";+;");
            let attributed_blob = row
                .get_ref(3)
                .ok()
                .and_then(|val| val.as_blob().ok())
                .map(|bytes| bytes.to_vec());
            let text = row
                .get::<_, Option<String>>(2)?
                .filter(|text| {
                    text.chars()
                        .any(|ch| ch != '\u{fffc}' && !ch.is_whitespace())
                })
                .or_else(|| {
                    attributed_blob
                        .as_deref()
                        .and_then(extract_attributed_body_text)
                })
                .unwrap_or_default()
                .replace('\u{fffc}', "")
                .trim()
                .to_owned();
            let attachment_batch = message_attachments(db, rowid, attachment_root)?;
            if attachment_batch.has_pending_download {
                let first_seen = *pending_since.entry(rowid).or_insert_with(Instant::now);
                if first_seen.elapsed() < ATTACHMENT_GRACE_WINDOW {
                    // 附件尚未从 iCloud 落盘，暂不推进游标，待下一轮 1.5s 轮询重试。
                    break;
                }
            }
            pending_since.remove(&rowid);
            last_rowid = rowid;
            let pending_attachments = attachment_batch.ready;
            if text.is_empty() && pending_attachments.is_empty() {
                continue;
            }
            let account_login = row.get::<_, Option<String>>(7)?;
            let mentioned_in_group = is_group
                && attributed_blob.as_deref().is_some_and(|blob| {
                    attributed_body_mentions_self(blob, account_login.as_deref())
                });
            messages.push(ImInboundMessage {
                channel_id: channel_id.to_owned(),
                platform: ImPlatform::Imessage,
                platform_message_id: row.get(1)?,
                thread_key: chat_id.clone(),
                chat_id,
                thread_id: None,
                is_group,
                mentioned_bot: !is_group || mentioned_in_group,
                is_at_all: false,
                quoted_text: None,
                quoted_sender: None,
                sender_id,
                sender_name: None,
                text,
                attachments: Vec::new(),
                pending_attachments,
                reply_token: None,
                action_payload: None,
            });
        }
        pending_since.retain(|&id, _| id > last_rowid);
        Ok((last_rowid, messages, pending_since))
    }

    fn attributed_body_mentions_self(blob: &[u8], account_login: Option<&str>) -> bool {
        const MENTION_KEY: &[u8] = b"__kIMMentionConfirmedMention";
        if !blob.windows(MENTION_KEY.len()).any(|w| w == MENTION_KEY) {
            return false;
        }
        let Some(raw_login) = account_login.map(str::trim).filter(|s| !s.is_empty()) else {
            return false;
        };
        let handle = raw_login
            .strip_prefix("E:")
            .or_else(|| raw_login.strip_prefix("P:"))
            .unwrap_or(raw_login)
            .trim();
        if handle.is_empty() {
            return false;
        }
        let needle = handle.as_bytes();
        blob.windows(needle.len())
            .any(|window| window.eq_ignore_ascii_case(needle))
    }

    struct AttachmentBatch {
        ready: Vec<ImPendingAttachment>,
        has_pending_download: bool,
    }

    fn message_attachments(
        db: &Connection,
        rowid: i64,
        attachment_root: Option<&Path>,
    ) -> rusqlite::Result<AttachmentBatch> {
        let mut statement = db.prepare_cached(
            "SELECT a.ROWID, a.filename, a.mime_type, a.transfer_name
             FROM message_attachment_join maj
             JOIN attachment a ON a.ROWID = maj.attachment_id
             WHERE maj.message_id = ?1 ORDER BY a.ROWID",
        )?;
        let mut rows = statement.query([rowid])?;
        let mut attachments = Vec::new();
        let mut has_pending_download = false;
        while let Some(row) = rows.next()? {
            let _id: i64 = row.get(0)?;
            let raw_filename = row.get::<_, Option<String>>(1)?;
            let expanded = raw_filename
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .and_then(expand_home);
            let Some(expanded_path) = expanded else {
                // imagent 已建库记录但尚未填充本地路径。
                has_pending_download = true;
                continue;
            };
            let Some(root) = attachment_root else {
                continue;
            };
            if !expanded_path.exists() {
                if root.canonicalize().ok().is_some_and(|canon_root| {
                    expanded_path.starts_with(&canon_root) || expanded_path.starts_with(root)
                }) {
                    has_pending_download = true;
                }
                continue;
            }
            let Some(path) = canonical_attachment(root, &expanded_path) else {
                continue;
            };
            let Ok(meta) = path.metadata() else {
                has_pending_download = true;
                continue;
            };
            if !meta.is_file() {
                continue;
            }
            if meta.len() == 0 {
                has_pending_download = true;
                continue;
            }
            if meta.len() > IM_MAX_ATTACHMENT_BYTES as u64 {
                continue;
            }
            let mime_type = row.get(2)?;
            let file_name = row
                .get::<_, Option<String>>(3)?
                .filter(|name| !name.is_empty())
                .or_else(|| {
                    path.file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                })
                .unwrap_or_else(|| "attachment".into());
            attachments.push(ImPendingAttachment {
                file_name,
                mime_type,
                url_or_key: path.to_string_lossy().into_owned(),
                aes_key: None,
                kind: "file".into(),
                extra: Value::Null,
            });
        }
        Ok(AttachmentBatch {
            ready: attachments,
            has_pending_download,
        })
    }

    /// The first NSString in an attributed-string archive carries the visible UTF-8 text.
    fn extract_attributed_body_text(blob: &[u8]) -> Option<String> {
        let blob = blob.strip_prefix(b"\x04\x0bstreamtyped")?;
        let marker = b"\x84\x84\x08NSString";
        let start = blob
            .windows(marker.len())
            .position(|window| window == marker)?
            + marker.len();
        let (_, mut classes) = typedstream_integer(blob.get(start..)?)?;
        // A superclass may be a literal class chain, an existing class reference, or nil.
        while let Some(class) = classes.strip_prefix(&[0x84, 0x84]) {
            let (length, class) = typedstream_integer(class)?;
            let (_, rest) = typedstream_integer(class.get(length..)?)?;
            classes = rest;
        }
        let field = match classes {
            [0x85 | 0x92..=0xff, rest @ ..] => rest,
            [0x81 | 0x82, ..] => typedstream_integer(classes)?.1,
            _ => return None,
        };
        let (length, data) = typedstream_integer(field.strip_prefix(b"\x84\x01+")?)?;
        let text = std::str::from_utf8(data.get(..length)?).ok()?;
        (data.get(length) == Some(&0x86)).then(|| text.to_owned())
    }

    fn typedstream_integer(bytes: &[u8]) -> Option<(usize, &[u8])> {
        match bytes {
            [0x81, lo, hi, rest @ ..] => Some((u16::from_le_bytes([*lo, *hi]) as usize, rest)),
            [0x82, a, b, c, d, rest @ ..] => {
                Some((u32::from_le_bytes([*a, *b, *c, *d]) as usize, rest))
            }
            [length @ 0..=0x7f | length @ 0x92..=0xff, rest @ ..] => Some((*length as usize, rest)),
            _ => None,
        }
    }

    async fn outgoing_attachment(path: &Path) -> Result<PathBuf, String> {
        let path = tokio::fs::canonicalize(path)
            .await
            .map_err(|err| format!("无法读取 Messages 附件: {err}"))?;
        let metadata = tokio::fs::metadata(&path)
            .await
            .map_err(|err| format!("无法读取 Messages 附件: {err}"))?;
        if !metadata.is_file() {
            return Err("Messages 附件必须是普通文件".into());
        }
        if metadata.len() == 0 || metadata.len() > IM_MAX_ATTACHMENT_BYTES as u64 {
            return Err(format!(
                "Messages 附件为空或超过 {IM_MAX_ATTACHMENT_BYTES} 字节上限"
            ));
        }
        Ok(path)
    }

    impl Imessage {
        async fn send(
            &self,
            target: &ImOutboundTarget,
            payload: &OsStr,
            is_file: bool,
        ) -> Result<(), String> {
            let fallback = if target.is_group {
                "property allowBuddyFallback : false"
            } else {
                "property allowBuddyFallback : true"
            };
            let file_mode = if is_file {
                "property sendFile : true"
            } else {
                "property sendFile : false"
            };
            let output = tokio::time::timeout(
                OSASCRIPT_TIMEOUT,
                Command::new(&self.osascript)
                    .args(["-e", fallback, "-e", file_mode, "-e", SEND_SCRIPT, "--"])
                    .arg(&target.chat_id)
                    .arg(payload)
                    .arg(self.service)
                    .kill_on_drop(true)
                    .output(),
            )
            .await
            .map_err(|_| "Messages 发送超时（osascript 超过 30 秒未响应）".to_string())?
            .map_err(|err| format!("无法启动 osascript: {err}"))?;
            if output.status.success() {
                Ok(())
            } else {
                let error = String::from_utf8_lossy(&output.stderr);
                if error.contains("(-1743)") {
                    return Err(automation_denied(&self.product_name));
                }
                Err(format!("Messages 发送失败: {}", error.trim()))
            }
        }
    }

    impl ImOutboundClient for Imessage {
        fn platform(&self) -> ImPlatform {
            ImPlatform::Imessage
        }

        fn supports_markdown(&self) -> bool {
            false
        }

        fn send_text<'a>(
            &'a self,
            target: &'a ImOutboundTarget,
            text: &'a str,
        ) -> BoxFuture<'a, Result<(), String>> {
            Box::pin(async move {
                let text = markdown_to_plain_text(text);
                for chunk in outbound_markdown_chunks(self.platform(), &text) {
                    let trimmed = chunk.trim();
                    if !trimmed.is_empty() {
                        self.sent_echoes
                            .lock()
                            .record(&target.chat_id, EchoKind::Text(trimmed.to_owned()));
                    }
                    self.send(target, OsStr::new(&chunk), false).await?;
                }
                Ok(())
            })
        }

        fn send_media_file<'a>(
            &'a self,
            target: &'a ImOutboundTarget,
            file_path: &'a Path,
            caption: Option<&'a str>,
        ) -> BoxFuture<'a, Result<(), String>> {
            Box::pin(async move {
                let file_path = outgoing_attachment(file_path).await?;
                if let Some(name) = file_path.file_name().and_then(|n| n.to_str()) {
                    self.sent_echoes
                        .lock()
                        .record(&target.chat_id, EchoKind::File(name.to_owned()));
                }
                self.send(target, file_path.as_os_str(), true).await?;
                if let Some(caption) = caption.filter(|text| !text.trim().is_empty()) {
                    self.send_text(target, caption).await?;
                }
                Ok(())
            })
        }

        fn download_pending_attachment<'a>(
            &'a self,
            pending: &'a ImPendingAttachment,
            inbox_dir: &'a Path,
        ) -> BoxFuture<'a, Result<Option<ImInboundAttachment>, String>> {
            Box::pin(async move {
                let path = self
                    .attachment_root
                    .as_deref()
                    .and_then(|root| canonical_attachment(root, Path::new(&pending.url_or_key)))
                    .ok_or("Messages 附件不在附件目录内")?;
                let metadata = tokio::fs::metadata(&path)
                    .await
                    .map_err(|err| format!("无法读取 Messages 附件: {err}"))?;
                if !metadata.is_file() {
                    return Err("Messages 附件必须是普通文件".into());
                }
                let bytes = read_local_media(&path, IM_MAX_ATTACHMENT_BYTES).await?;
                save_pending_attachment(pending, inbox_dir, &bytes).await
            })
        }
    }

    #[cfg(test)]
    mod tests {
        const PNG: &[u8] = include_bytes!("../../../../src-tauri/icons/32x32.png");

        use std::fs::File;

        use super::super::super::{spawn_adapter, test_runtime_context};
        use super::*;
        use rusqlite::params;

        fn attributed_body(text: &str) -> Vec<u8> {
            // Header and class layout from a Foundation NSArchiver attributed-string archive.
            let mut blob = b"\x04\x0bstreamtyped\x81\xe8\x03\x84\x01@\x84\x84\x84\x12NSAttributedString\x00\x84\x84\x08NSObject\x00\x85\x92\x84\x84\x84\x08NSString\x01\x94\x84\x01+".to_vec();
            match text.len() {
                n @ 0..=127 => blob.push(n as u8),
                n @ 128..=65535 => {
                    blob.push(0x81);
                    blob.extend((n as u16).to_le_bytes());
                }
                n => {
                    blob.push(0x82);
                    blob.extend((n as u32).to_le_bytes());
                }
            }
            blob.extend(text.as_bytes());
            blob.extend(b"\x86\x84\x02iI\x01\x05\x92");
            blob
        }

        fn fixture(path: &Path) -> Connection {
            let db = Connection::open(path).unwrap();
            db.execute_batch(
                "CREATE TABLE message (guid TEXT, text TEXT, attributedBody BLOB, handle_id INTEGER, is_from_me INTEGER);
                 CREATE TABLE chat (guid TEXT, style INTEGER);
                 CREATE TABLE handle (id TEXT);
                 CREATE TABLE chat_message_join (chat_id INTEGER, message_id INTEGER);
                 CREATE TABLE attachment (filename TEXT, mime_type TEXT, transfer_name TEXT);
                 CREATE TABLE message_attachment_join (message_id INTEGER, attachment_id INTEGER);
                 INSERT INTO handle VALUES ('+15550001234'), ('person@example.org');
                 INSERT INTO chat VALUES ('iMessage;-;+15550001234', 45), ('iMessage;+;group', 45), ('SMS;+group-style', 43);
                 INSERT INTO message VALUES ('history', 'historical', NULL, 1, 0);
                 INSERT INTO chat_message_join VALUES (1, 1);",
            ).unwrap();
            db
        }

        fn options(path: &Path) -> ImPlatformOptions {
            ImPlatformOptions {
                imessage_db_path: Some(path.to_string_lossy().into_owned()),
                ..Default::default()
            }
        }

        async fn next(events: &mut mpsc::UnboundedReceiver<AdapterEvent>) -> AdapterEvent {
            tokio::time::timeout(Duration::from_secs(5), events.recv())
                .await
                .unwrap()
                .unwrap()
        }

        #[test]
        fn attributed_text_uses_the_byte_length_for_utf8_and_rejects_truncated_payloads() {
            for text in [
                "你好 Ć 👋".to_owned(),
                "你好 👋".repeat(51),
                "界".repeat(22_000),
            ] {
                let blob = attributed_body(&text);
                assert_eq!(
                    extract_attributed_body_text(&blob).as_deref(),
                    Some(text.as_str())
                );
                assert_eq!(extract_attributed_body_text(&blob[..blob.len() - 12]), None);
            }
            let mut invalid_utf8 = attributed_body("abc");
            let ascii = invalid_utf8
                .windows(3)
                .position(|window| window == b"abc")
                .unwrap();
            invalid_utf8[ascii] = 0xff;
            assert_eq!(extract_attributed_body_text(&invalid_utf8), None);
            assert_eq!(
                extract_attributed_body_text(b"NSString with no archive header"),
                None
            );
        }

        #[test]
        fn imessage_attachment_placeholder_keeps_caption_in_attributed_body() {
            let dir = tempfile::tempdir().unwrap();
            let db = fixture(&dir.path().join("chat.db"));
            db.execute(
                "INSERT INTO message VALUES ('img', ?1, ?2, 1, 0)",
                params![" \u{fffc} ", attributed_body("\u{fffc}请看这张图")],
            )
            .unwrap();
            db.execute("INSERT INTO chat_message_join VALUES (1, 2)", [])
                .unwrap();
            let (row, messages) = read_batch(&db, 1, "channel", None).unwrap();
            assert_eq!(row, 2);
            assert_eq!(messages.len(), 1);
            assert_eq!(messages[0].text, "请看这张图");
        }

        #[tokio::test]
        async fn imessage_file_and_caption_are_distinct_commands_and_failure_stops_the_caption() {
            use std::os::unix::fs::PermissionsExt;
            let dir = tempfile::tempdir().unwrap();
            let script = dir.path().join("mock-osascript");
            std::fs::write(
                &script,
                r#"#!/bin/sh
printf '%s\n' "$2" "$4" "$7" "$8" "$9" "${10}" >> "$0.calls"
if [ "$8" = deny ]; then
    echo 'Not authorized to send Apple events to Messages. (-1743)' >&2
    exit 1
fi
"#,
            )
            .unwrap();
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
            let client = Imessage {
                service: "iMessage",
                product_name: "Kivio Desktop".into(),
                attachment_root: None,
                osascript: script,
                sent_echoes: Arc::new(SyncMutex::new(EchoTracker::default())),
            };
            let file = dir.path().join("图 01 'test'.png");
            std::fs::write(&file, PNG).unwrap();
            let mut target = ImOutboundTarget {
                chat_id: "chat".into(),
                thread_id: None,
                is_group: true,
                reply_to_message_id: None,
                reply_token: None,
            };
            client
                .send_media_file(&target, &file, Some("说明"))
                .await
                .unwrap();
            target.chat_id = "deny".into();
            let denied = client
                .send_media_file(&target, &file, Some("不应发送"))
                .await
                .unwrap_err();
            assert!(denied.contains("自动化"));
            assert!(denied.contains("Kivio Desktop"));
            let calls = std::fs::read_to_string(dir.path().join("mock-osascript.calls")).unwrap();
            let path = file.canonicalize().unwrap();
            let path = path.to_str().unwrap();
            assert_eq!(
                calls.lines().collect::<Vec<_>>(),
                [
                    "property allowBuddyFallback : false",
                    "property sendFile : true",
                    "--",
                    "chat",
                    path,
                    "iMessage",
                    "property allowBuddyFallback : false",
                    "property sendFile : false",
                    "--",
                    "chat",
                    "说明",
                    "iMessage",
                    "property allowBuddyFallback : false",
                    "property sendFile : true",
                    "--",
                    "deny",
                    path,
                    "iMessage",
                ]
            );
        }

        #[tokio::test]
        async fn imessage_limits_attachments_before_calling_messages() {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("archive.zip");
            let file = File::create(&path).unwrap();
            assert!(outgoing_attachment(&path).await.is_err());
            file.set_len(IM_MAX_ATTACHMENT_BYTES as u64 + 1).unwrap();
            assert!(outgoing_attachment(&path).await.is_err());
        }

        #[tokio::test]
        async fn imessage_outgoing_alias_requires_an_existing_regular_file() {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("草图 01.png");
            assert!(outgoing_attachment(&path).await.is_err());
            assert!(outgoing_attachment(dir.path())
                .await
                .unwrap_err()
                .contains("普通文件"));
            std::fs::write(&path, PNG).unwrap();
            assert_eq!(
                outgoing_attachment(&path).await.unwrap(),
                path.canonicalize().unwrap()
            );
        }

        #[tokio::test]
        async fn native_poll_starts_at_watermark_and_copies_new_dm_and_group_attachments() {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("chat.db");
            let inbox = dir.path().join("inbox");
            let db = fixture(&path);
            let attachments = dir.path().join("Attachments");
            std::fs::create_dir(&attachments).unwrap();
            let attachment = attachments.join("native.png");
            std::fs::write(&attachment, PNG).unwrap();
            let oversized = attachments.join("large.png");
            File::create(&oversized)
                .unwrap()
                .set_len(IM_MAX_ATTACHMENT_BYTES as u64 + 1)
                .unwrap();
            let (tx, mut events) = mpsc::unbounded_channel();
            let cancel = CancellationToken::new();
            let ctx = test_runtime_context(
                ImPlatform::Imessage,
                options(&path),
                Default::default(),
                inbox.clone(),
            );
            let outbound = spawn_adapter(ctx, tx, cancel.clone()).unwrap();
            assert!(
                matches!(next(&mut events).await, AdapterEvent::CursorUpdate { key, value } if key == "imessage_rowid" && value == "1")
            );
            assert!(
                matches!(next(&mut events).await, AdapterEvent::Status { status: ImChannelStatus::Connected, bot_username: Some(name), .. } if name == "macOS Messages")
            );

            db.execute_batch(
                "INSERT INTO message VALUES ('dm-id', 'private text', NULL, 1, 0);
                 INSERT INTO message VALUES ('group-id', NULL, NULL, 2, 0);
                 INSERT INTO message VALUES ('style-id', 'style identifies group', NULL, 2, 0);
                 INSERT INTO message VALUES ('outbound', 'ignore my echo', NULL, NULL, 1);
                 INSERT INTO chat_message_join VALUES (1, 2), (2, 3), (3, 4), (1, 5);
                 INSERT INTO message_attachment_join VALUES (3, 1), (3, 2);",
            )
            .unwrap();
            db.execute(
                "UPDATE message SET attributedBody = ?1 WHERE ROWID = 3",
                [attributed_body("群聊 👋\u{fffc}")],
            )
            .unwrap();
            for path in [&attachment, &oversized] {
                db.execute(
                    "INSERT INTO attachment VALUES (?1, 'image/png', 'transfer.png')",
                    params![path.to_str().unwrap()],
                )
                .unwrap();
            }

            let AdapterEvent::Inbound(dm) = next(&mut events).await else {
                panic!("missing DM")
            };
            assert_eq!(
                (
                    dm.chat_id.as_str(),
                    dm.platform_message_id.as_str(),
                    dm.sender_id.as_str(),
                    dm.text.as_str()
                ),
                (
                    "iMessage;-;+15550001234",
                    "dm-id",
                    "+15550001234",
                    "private text"
                )
            );
            assert!(!dm.is_group && dm.mentioned_bot);
            let AdapterEvent::Inbound(group) = next(&mut events).await else {
                panic!("missing group message")
            };
            assert_eq!(
                (
                    group.chat_id.as_str(),
                    group.platform_message_id.as_str(),
                    group.sender_id.as_str(),
                    group.text.as_str()
                ),
                (
                    "iMessage;+;group",
                    "group-id",
                    "person@example.org",
                    "群聊 👋"
                )
            );
            assert!(group.is_group && !group.mentioned_bot);
            assert!(group.attachments.is_empty());
            assert_eq!(group.pending_attachments.len(), 1);
            assert!(std::fs::read_dir(&inbox).is_err());
            let attachment = outbound
                .download_pending_attachment(&group.pending_attachments[0], &inbox)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(attachment.file_name, "transfer.png");
            assert_eq!(attachment.mime_type.as_deref(), Some("image/png"));
            assert!(Path::new(&attachment.local_path).starts_with(&inbox));
            assert_eq!(std::fs::read(&attachment.local_path).unwrap(), PNG);
            assert!(
                matches!(next(&mut events).await, AdapterEvent::Inbound(message)
                if message.is_group && message.platform_message_id == "style-id")
            );
            assert!(
                matches!(next(&mut events).await, AdapterEvent::CursorUpdate { key, value } if key == "imessage_rowid" && value == "4")
            );
            cancel.cancel();
            assert!(tokio::time::timeout(Duration::from_secs(2), events.recv())
                .await
                .unwrap()
                .is_none());
        }

        #[tokio::test]
        async fn connection_check_requires_automation_even_with_a_readable_database() {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("chat.db");
            let _db = fixture(&path);
            let pending = check_permissions(&options(&path), "Kivio Desktop", || -1744).await;
            assert!(!pending.ok);
            assert!(pending.message.contains("尚未授权"));
            let denied = check_permissions(&options(&path), "Kivio Desktop", || -1743).await;
            assert!(!denied.ok, "database access alone cannot authorize replies");
            assert!(denied.message.contains("自动化"));
            assert!(denied.message.contains("接收：已就绪"));
            assert!(denied.bot_username.is_none());
            let retry = check_permissions(&options(&path), "Kivio Desktop", || 0).await;
            assert!(retry.ok);
            assert!(retry.message.contains("发送：已授权"));
        }

        #[tokio::test]
        async fn connection_check_still_requests_automation_when_disk_access_is_missing() {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("missing.db");
            let (tx, rx) = tokio::sync::oneshot::channel();
            let result = check_permissions(&options(&path), "Kivio Desktop", move || {
                tx.send(()).unwrap();
                -600
            })
            .await;
            assert!(
                rx.await.is_ok(),
                "disk access must not block the first prompt"
            );
            assert!(!result.ok);
            assert!(result.message.contains("完全磁盘访问权限"));
            assert!(result.message.contains("打开「信息」"));
            assert!(!path.exists());
        }

        #[tokio::test]
        async fn connection_check_requires_the_messages_table_and_database_reader_is_read_only() {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("chat.db");
            let db = fixture(&path);
            let result = check_permissions(&options(&path), "Kivio Desktop", || 0).await;
            assert!(result.ok);
            assert_eq!(result.bot_username.as_deref(), Some("macOS Messages"));
            let write = read_database(path.clone(), |reader| {
                reader.execute("DELETE FROM message", [])
            })
            .await;
            assert!(write.unwrap_err().contains("readonly"));
            assert_eq!(
                db.query_row("SELECT COUNT(*) FROM message", [], |row| row
                    .get::<_, i64>(0))
                    .unwrap(),
                1
            );
            let missing = check_permissions(
                &options(&dir.path().join("missing.db")),
                "Kivio Desktop",
                || 0,
            )
            .await;
            assert!(!missing.ok);
            assert!(missing.message.contains(DISK_ACCESS));
            assert!(missing.message.contains("发送：已授权"));
            let empty = dir.path().join("empty.db");
            Connection::open(&empty).unwrap();
            let empty = check_permissions(&options(&empty), "Kivio Desktop", || 0).await;
            assert!(!empty.ok);
            assert!(empty.message.contains("no such table: message"));
        }

        #[test]
        fn filters_tapbacks_system_rows_detects_group_mentions_and_suppresses_self_echo() {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("chat.db");
            let attachments = dir.path().join("Attachments");
            std::fs::create_dir(&attachments).unwrap();
            let db = Connection::open(&path).unwrap();
            db.execute_batch(
                "CREATE TABLE message (guid TEXT, text TEXT, attributedBody BLOB, handle_id INTEGER, is_from_me INTEGER, associated_message_type INTEGER DEFAULT 0, item_type INTEGER DEFAULT 0);
                 CREATE TABLE chat (guid TEXT, style INTEGER, account_login TEXT);
                 CREATE TABLE handle (id TEXT);
                 CREATE TABLE chat_message_join (chat_id INTEGER, message_id INTEGER);
                 CREATE TABLE attachment (filename TEXT, mime_type TEXT, transfer_name TEXT);
                 CREATE TABLE message_attachment_join (message_id INTEGER, attachment_id INTEGER);
                 INSERT INTO handle VALUES ('+15550001234');
                 INSERT INTO chat VALUES ('iMessage;+;grp', 43, 'E:bot@icloud.com'), ('iMessage;-;+15550001234', 45, 'E:bot@icloud.com');
                 INSERT INTO message VALUES ('tapback', 'Liked \"hello\"', NULL, 1, 0, 2000, 0);
                 INSERT INTO message VALUES ('system', 'Alice named the conversation', NULL, 1, 0, 0, 2);
                 INSERT INTO message VALUES ('normal', 'hi', NULL, 1, 0, 0, 0);
                 INSERT INTO chat_message_join VALUES (1, 1), (1, 2), (2, 3);",
            )
            .unwrap();
            let mut mention_blob = attributed_body("@bot 帮我看看");
            mention_blob.extend_from_slice(b"__kIMMentionConfirmedMention:bot@icloud.com");
            db.execute(
                "INSERT INTO message VALUES ('grp-mention', NULL, ?1, 1, 0, 0, 0)",
                [mention_blob],
            )
            .unwrap();
            db.execute("INSERT INTO chat_message_join VALUES (1, 4)", [])
                .unwrap();

            // Row 5 has an attachment not yet written to disk -> cursor must pause before row 5.
            let missing_file = attachments.join("delayed.png");
            db.execute(
                "INSERT INTO message VALUES ('pending-img', NULL, NULL, 1, 0, 0, 0)",
                [],
            )
            .unwrap();
            db.execute("INSERT INTO chat_message_join VALUES (2, 5)", [])
                .unwrap();
            db.execute(
                "INSERT INTO attachment VALUES (?1, 'image/png', 'delayed.png')",
                [missing_file.to_str().unwrap()],
            )
            .unwrap();
            db.execute("INSERT INTO message_attachment_join VALUES (5, 1)", [])
                .unwrap();

            let schema = inspect_schema(&db);
            let (rowid, messages, pending) =
                read_batch_with_schema(&db, 0, "ch", Some(&attachments), schema, HashMap::new())
                    .unwrap();
            assert_eq!(rowid, 4);
            assert_eq!(messages.len(), 2);
            assert_eq!(messages[0].platform_message_id, "normal");
            assert_eq!(messages[1].platform_message_id, "grp-mention");
            assert!(messages[1].is_group && messages[1].mentioned_bot);
            assert!(pending.contains_key(&5));

            // Self-chat echo suppression consumes matching outbound reply once.
            let mut tracker = EchoTracker::default();
            tracker.record("iMessage;-;+15550001234", EchoKind::Text("hi".into()));
            assert!(tracker.consume_if_echo(&messages[0]));
            assert!(!tracker.consume_if_echo(&messages[0]));

            // Once iCloud writes the attachment file, next poll delivers row 5 and advances cursor.
            std::fs::write(&missing_file, PNG).unwrap();
            let (rowid2, messages2, pending2) =
                read_batch_with_schema(&db, rowid, "ch", Some(&attachments), schema, pending)
                    .unwrap();
            assert_eq!(rowid2, 5);
            assert_eq!(messages2.len(), 1);
            assert_eq!(messages2[0].platform_message_id, "pending-img");
            assert_eq!(messages2[0].pending_attachments.len(), 1);
            assert!(pending2.is_empty());
        }
    }
}

#[cfg(not(target_os = "macos"))]
pub use unsupported::{spawn, test_connection};

#[cfg(not(target_os = "macos"))]
mod unsupported {
    use std::sync::Arc;

    use tokio::sync::mpsc;
    use tokio_util::sync::CancellationToken;

    use super::super::super::types::{
        ImChannelStatus, ImOutboundTarget, ImPlatform, ImPlatformOptions, ImTestResult,
    };
    use super::super::{
        connection_test_result, AdapterEvent, BoxFuture, ChannelRuntimeContext, ImOutboundClient,
    };

    const UNSUPPORTED: &str = "iMessage 渠道仅支持在 macOS 上运行";

    struct Imessage;

    impl ImOutboundClient for Imessage {
        fn platform(&self) -> ImPlatform {
            ImPlatform::Imessage
        }

        fn send_text<'a>(
            &'a self,
            _: &'a ImOutboundTarget,
            _: &'a str,
        ) -> BoxFuture<'a, Result<(), String>> {
            Box::pin(async { Err(UNSUPPORTED.into()) })
        }
    }

    pub fn spawn(
        ctx: ChannelRuntimeContext,
        events: mpsc::UnboundedSender<AdapterEvent>,
        cancel: CancellationToken,
    ) -> Arc<dyn ImOutboundClient> {
        let _ = events.send(AdapterEvent::Status {
            status: ImChannelStatus::Error,
            error: Some(UNSUPPORTED.into()),
            bot_username: None,
            reconnect_attempt: 0,
        });
        ctx.host.runtime_handle().spawn(async move {
            tokio::select! {
                _ = cancel.cancelled() => {}
                _ = events.closed() => {}
            }
        });
        Arc::new(Imessage)
    }

    pub async fn test_connection(
        _options: &ImPlatformOptions,
        _product_name: &str,
    ) -> ImTestResult {
        connection_test_result(Err(UNSUPPORTED.into()))
    }
}
