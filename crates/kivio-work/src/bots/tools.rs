//! Host-independent tool schemas, argument parsing, and pure helpers for Bot tools.

use serde::Deserialize;
use serde_json::{json, Value};
use std::path::Path;

use super::peer::PeerReplyKind;
use super::routing::SendDestination;
use super::store::direct::DirectKind;
use super::templates::builtin_templates;
use super::types::BotSummary;

pub const BOT_ITEMS_TOOL: &str = "bot_items";
pub const BOT_MEMORY_FORGET_TOOL: &str = "bot_memory_forget";
pub const BOT_SEND_TOOL: &str = "bot_send";

pub const BOT_ITEMS_DESCRIPTION: &str = "管理当前数字员工的事项看板（Items）：list 查看开放或全部事项；get 读取单条 #number 详情与事件历史；save 新建或更新事项（planned / working / waiting / needs_you / done / canceled，设为 needs_you 时附带结构化问题与选项请主人拍板）；comment 添加进展备注；link 绑定或解绑子代理任务(delegation)、定时任务(schedule)、自动化工作流(automation)、链接(url)或本地文件(file)。";
pub const BOT_MEMORY_FORGET_DESCRIPTION: &str = "显式移除家目录 MEMORY.md 中已过时或被新事实替代的旧记录（同时授权本轮移除，避免回合末防误删守卫将其自动放回）。传入要移除的原句片段数组 facts。";
pub const BOT_SEND_LOCAL_DESCRIPTION: &str = "管理与协作本机数字员工（Bots）。templates 查看内置模板；create 新建持久数字员工（可传入 task 或 body 跳过破冰直接派活开干，默认跟随全局聊天默认大脑，也可指定 agent/model）；list 查看本机名录；chats 查询可用话题；items 查看对方事项；send 向已有本机 Bot 发信（默认主对话，可指定已有话题、事项或新建话题；status 只写事项备注）；reply 统一使用 reply_to（消息/请求 ID）、body 与可选 kind（默认 answer/completed）回复本机私聊或工作会话咨询。每次发信使用独立 operation_key，重试复用原键。";
pub const BOT_SEND_DESCRIPTION: &str = "管理与协作数字员工（Bots）。templates 查看内置模板；create 新建持久数字员工（可传入 task 或 body 跳过破冰直接派活开干，默认跟随全局聊天默认大脑，也可指定 agent/model）；list 查看本机名录和已授权的跨设备连接（linkedEnvironments）。给本机 Bot 发信时切勿传入 environment_id；仅跨设备时先带 linkedEnvironments 中的 environment_id 执行 list，再用同一 environment_id 和目标 Bot ID 执行 send，答复自动唤醒发起话题，无需用户中转；chats 查询可用话题；items 查看对方事项；send 向已有 Bot 发信（默认主对话，可指定已有话题、事项或新建话题；status 只写事项备注）；reply 统一使用 reply_to（消息/请求 ID）、body 与可选 kind（默认 answer/completed）回复私聊或工作会话咨询。每次发信使用独立 operation_key，重试复用原键。";

pub fn is_bot_tool_name(name: &str) -> bool {
    matches!(
        name,
        BOT_ITEMS_TOOL | BOT_MEMORY_FORGET_TOOL | BOT_SEND_TOOL
    )
}

pub fn bot_items_input_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "action": {
                "type": "string",
                "enum": ["list", "get", "save", "comment", "link"]
            },
            "number": {
                "type": "integer",
                "minimum": 1,
                "description": "事项编号（如 1 表示 #1）。get / comment / link / 更新已有事项时必填；新建事项时省略。"
            },
            "include_closed": {
                "type": "boolean",
                "description": "list 时是否包含已完成/已取消的历史事项，默认 false。"
            },
            "title": { "type": "string", "maxLength": 200 },
            "description": { "type": "string", "maxLength": 20000 },
            "done_means": { "type": "string", "maxLength": 2000, "description": "验收完成标准。" },
            "status": {
                "type": "string",
                "enum": ["planned", "working", "waiting", "needs_you", "done", "canceled"]
            },
            "expected_version": {
                "type": "integer",
                "minimum": 1,
                "description": "可选乐观锁版本号；与当前版本不一致时拒绝覆盖并返回最新状态。"
            },
            "wait_summary": {
                "type": "string",
                "maxLength": 200,
                "description": "status=waiting 时说明正在等待什么唤醒条件。"
            },
            "close_note": {
                "type": "string",
                "maxLength": 1000,
                "description": "status=done 或 canceled 时的结项说明。"
            },
            "question": {
                "type": "object",
                "description": "status=needs_you 时必填：向主人展示的结构化拍板卡片。",
                "properties": {
                    "comment": { "type": "string" },
                    "asks": {
                        "type": "array",
                        "minItems": 1,
                        "maxItems": 4,
                        "items": {
                            "type": "object",
                            "properties": {
                                "id": { "type": "string" },
                                "question": { "type": "string" },
                                "options": { "type": "array", "items": { "type": "string" } },
                                "multi": { "type": "boolean" },
                                "recommended": { "type": "string" }
                            },
                            "required": ["id", "question"]
                        }
                    }
                },
                "required": ["asks"]
            },
            "body": { "type": "string", "description": "action=comment 时的进展备注正文。" },
            "link_kind": {
                "type": "string",
                "enum": ["delegation", "schedule", "automation", "url", "file"],
                "description": "action=link 时的关联类型。"
            },
            "ref": { "type": "string", "description": "action=link 时的目标 ID、URL 或文件路径。" },
            "label": { "type": "string" },
            "remove": { "type": "boolean", "description": "action=link 时设为 true 表示移除该关联。" }
        },
        "required": ["action"]
    })
}

pub fn bot_memory_forget_input_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "facts": {
                "type": "array",
                "minItems": 1,
                "maxItems": 20,
                "items": { "type": "string", "minLength": 2 },
                "description": "需要从 MEMORY.md 移除的事实原句（无需包含前导 `- `）。"
            }
        },
        "required": ["facts"]
    })
}

pub fn bot_send_input_schema() -> Value {
    bot_send_input_schema_with_remote(true)
}

pub fn bot_send_input_schema_with_remote(include_remote: bool) -> Value {
    let mut schema = json!({
        "type": "object",
        "properties": {
            "action": {
                "type": "string",
                "enum": ["list", "templates", "create", "items", "chats", "send", "reply"]
            },
            "name": {
                "type": "string",
                "maxLength": 64,
                "description": "action=create 时必填：新建 Bot 的显示名称（不可与已有 Bot 重名）。"
            },
            "role": {
                "type": "string",
                "maxLength": 4000,
                "description": "action=create 时可选：Bot 的职责定位与工作方式说明，用于生成初始 SOUL.md（严禁引用通用临时工作空间路径；属于该 Bot 的长期资料目录请写家目录相对路径如 references/）。"
            },
            "template_id": {
                "type": "string",
                "description": "action=create 时可选：内置模板 ID（可先用 action=templates 查询）。"
            },
            "include_schedules": {
                "type": "boolean",
                "description": "action=create 且指定 template_id 时是否创建默认关闭的预置定时任务，默认 true。"
            },
            "agent": {
                "type": "string",
                "description": "action=create 时可选：底层大脑运行时（\"kivio\" 或已启用的本地 CLI 如 \"claude\"、\"codex\" 等）。省略则默认跟随全局聊天默认大脑。"
            },
            "provider_id": {
                "type": "string",
                "description": "action=create 时可选：指定模型服务商 ID。"
            },
            "model": {
                "type": "string",
                "description": "action=create 时可选：指定模型 ID。"
            },
            "reasoning": {
                "type": "string",
                "description": "action=create 时可选：指定思考/推理档位。"
            },
            "knowledge_base_ids": {
                "type": "array",
                "items": { "type": "string" },
                "description": "action=create 时可选：挂载给新 Bot 的知识库 ID 或精确名称列表。"
            },
            "task": {
                "type": "string",
                "maxLength": 8000,
                "description": "action=create 时可选：创建后立即交给新 Bot 执行的首项任务说明（与 body 等效；传入后跳过首轮只打招呼破冰，直接写好 SOUL.md 并派活开干。新 Bot 默认工作目录即为其永久家目录，长期资料目录请写家目录相对路径如 references/；若需留给新 Bot 长期参考的文件当前在通用工作空间，请在任务中指示新 Bot 接手时先拷入自家 references/）。"
            },
            "to": {
                "type": "string",
                "description": "action=items、chats 或 send 时的目标 Bot 名称、@slug 或 ID。"
            },
            "include_closed": {
                "type": "boolean",
                "description": "可选：action=items 时是否包含已完成/已取消的历史事项，默认 false。"
            },
            "purpose": {
                "type": "string",
                "enum": ["question", "handoff", "status"],
                "description": "question=提问并在对方回复后自动唤醒本对话；handoff=将已完成的前置结论与后续任务正式移交对方接手（create 附带初始任务时默认 handoff）；status=仅记录状态备注不唤醒对方。"
            },
            "subject": { "type": "string", "maxLength": 160 },
            "body": { "type": "string", "maxLength": 8000 },
            "item_number": {
                "type": "integer",
                "minimum": 1,
                "description": "status 必填，写入该事项备注。question 或 handoff 可指定事项，投递到负责该事项的对话。"
            },
            "conversation_id": {
                "type": "string",
                "description": "question 或 handoff 的已有接收话题 ID，从 action=chats 查询。与 item_number、new_topic 互斥。"
            },
            "new_topic": {
                "type": "boolean",
                "description": "question、handoff 或带初始任务的 create 可以新建对方的独立子话题。省略目的地时发往主对话。"
            },
            "operation_key": { "type": "string", "description": "本次显式操作的唯一键。重试必用原键，新消息须用新键；无键且结果不明时请先查回执。" },
            "reply_to": { "type": "string", "description": "action=reply 时要回复的消息或请求 ID（同时支持本机 Bot 私聊 msg_dm_* 与工作会话咨询 msg_peer_*）。" },
            "kind": {
                "type": "string",
                "enum": ["answer", "completed", "follow_up", "needs_input", "correction", "blocked", "failed", "progress", "acknowledged", "accepted"],
                "description": "action=reply 时可选（省略时默认 answer/completed）。progress、acknowledged/accepted 只静默记录，其余自动唤醒发起方。"
            },
            "request_id": { "type": "string", "description": "reply_to 的兼容别名（无需与 reply_to 同时传入）。" },
            "reply_kind": {
                "type": "string",
                "enum": ["accepted", "progress", "needs_input", "completed", "failed", "answer", "follow_up", "correction", "blocked", "acknowledged"],
                "description": "kind 的兼容别名（省略时默认 completed/answer）。"
            }
        },
        "required": ["action"]
    });
    if include_remote {
        if let Some(props) = schema["properties"].as_object_mut() {
            props.insert(
                "environment_id".to_string(),
                json!({
                    "type": "string",
                    "format": "uuid",
                    "description": "仅用于跨设备 list/send，必须取自 action=list 返回的 linkedEnvironments；给本机 Bot 发信时必须省略此参数（切勿传入本机 ID、Bot ID 或虚构 UUID）。send 需目标 Bot ID、question 或 handoff、subject、body 和 operation_key，发送到其主话题。"
                }),
            );
        }
    }
    schema
}

/// Normalizes optional `environment_id` / `environmentId` on `bot_send`.
///
/// Returns `Ok(None)` when the call targets the local host (omitted, `null`, blank,
/// `"local"` / `"self"`, or explicitly equal to `self_environment_id`), `Ok(Some(uuid))`
/// for a remote environment, and `Err(...)` for malformed or conflicting values.
pub fn parse_bot_send_environment_id(
    input: &Value,
    self_environment_id: Option<uuid::Uuid>,
) -> Result<Option<uuid::Uuid>, String> {
    let parse_one = |value: &Value| -> Result<Option<uuid::Uuid>, String> {
        match value {
            Value::Null => Ok(None),
            Value::String(raw) => {
                let trimmed = raw.trim();
                if trimmed.is_empty()
                    || trimmed.eq_ignore_ascii_case("local")
                    || trimmed.eq_ignore_ascii_case("self")
                {
                    return Ok(None);
                }
                let parsed = trimmed.parse::<uuid::Uuid>().map_err(|_| {
                    "需要有效的 environment_id（UUID）；给本机 Bot 发信请省略 environment_id"
                        .to_string()
                })?;
                if self_environment_id == Some(parsed) {
                    return Ok(None);
                }
                Ok(Some(parsed))
            }
            _ => Err(
                "需要有效的 environment_id（UUID）；给本机 Bot 发信请省略 environment_id"
                    .to_string(),
            ),
        }
    };

    let snake = input
        .get("environment_id")
        .map(parse_one)
        .transpose()?
        .flatten();
    let camel = input
        .get("environmentId")
        .map(parse_one)
        .transpose()?
        .flatten();
    match (snake, camel) {
        (Some(a), Some(b)) if a != b => Err(
            "environment_id 与 environmentId 不一致；给本机 Bot 发信请省略 environment_id".into(),
        ),
        (Some(env), _) | (_, Some(env)) => Ok(Some(env)),
        (None, None) => Ok(None),
    }
}

pub const CLI_BOT_TOOLS_HINT: &str = "You have Bot & workflow tools on Kivio-server (use `tool_search` then `tool_call`): `bot_items` (manage your Items board: list, get, save, comment, link with delegation/schedule/automation/url/file), `bot_memory_forget` (authorize removing outdated lines from MEMORY.md), `bot_send` (list Bots, inspect templates, create a new Bot and optionally dispatch initial work immediately, inspect chats/items, send a question/handoff/silent item note, or reply to any DM or consultation request with reply_to, body, and optional kind; reuse operation_key on retries), and `automation` (list, get, upsert, set_enabled, run, runs, delete canvas automations). When referring to a Bot in user-facing replies, write `@BotName` directly without internal `@slug` or `id` in parentheses.";

pub fn is_read_only_bot_tool_call(name: &str, arguments: &Value) -> bool {
    let action = arguments
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or_default();
    match name {
        BOT_ITEMS_TOOL => matches!(action, "list" | "get"),
        BOT_SEND_TOOL => matches!(action, "list" | "templates" | "items" | "chats"),
        _ => false,
    }
}

pub fn has_create_initial_task(arguments: &Value) -> bool {
    arguments["action"].as_str() == Some("create")
        && (arguments["task"]
            .as_str()
            .is_some_and(|s| !s.trim().is_empty())
            || arguments["body"]
                .as_str()
                .is_some_and(|s| !s.trim().is_empty()))
}

pub fn mcp_bot_send_definition() -> Value {
    json!({
        "name": BOT_SEND_TOOL,
        "description": BOT_SEND_DESCRIPTION,
        "inputSchema": bot_send_input_schema(),
    })
}

#[derive(Deserialize)]
pub struct BotSendCallArgs {
    pub action: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default, alias = "soul", alias = "bot_purpose")]
    pub role: Option<String>,
    #[serde(default, alias = "templateId")]
    pub template_id: Option<String>,
    #[serde(default, alias = "includeSchedules")]
    pub include_schedules: Option<bool>,
    #[serde(default)]
    pub agent: Option<String>,
    #[serde(default, alias = "providerId")]
    pub provider_id: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub reasoning: Option<String>,
    #[serde(default)]
    pub task: Option<String>,
    #[serde(default)]
    pub knowledge_base_ids: Option<Vec<String>>,
    #[serde(default)]
    pub to: Option<String>,
    #[serde(default)]
    pub include_closed: Option<bool>,
    #[serde(default)]
    pub purpose: Option<String>,
    #[serde(default)]
    pub subject: Option<String>,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub item_number: Option<i64>,
    pub conversation_id: Option<String>,
    #[serde(default)]
    pub new_topic: Option<bool>,
    #[serde(default, alias = "requestId")]
    pub request_id: Option<String>,
    #[serde(default, alias = "replyKind")]
    pub reply_kind: Option<String>,
    #[serde(default, alias = "replyTo")]
    pub reply_to: Option<String>,
    #[serde(default)]
    pub kind: Option<String>,
    pub operation_key: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplyTarget<'a> {
    Direct(&'a str),
    Peer(&'a str),
}

fn normalize_direct_reply_kind(raw: &str) -> Result<DirectKind, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "answer" => Ok(DirectKind::Answer),
        "completed" | "done" => Ok(DirectKind::Completed),
        "follow_up" | "followup" | "question" | "needs_input" => Ok(DirectKind::FollowUp),
        "correction" => Ok(DirectKind::Correction),
        "blocked" | "failed" | "declined" | "cancelled" | "canceled" => Ok(DirectKind::Blocked),
        "progress" => Ok(DirectKind::Progress),
        "acknowledged" | "ack" | "accepted" => Ok(DirectKind::Acknowledged),
        _ => Err("不支持的私聊回复类型".into()),
    }
}

fn normalize_peer_reply_kind(raw: &str) -> Result<PeerReplyKind, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "completed" | "answer" | "correction" | "done" => Ok(PeerReplyKind::Completed),
        "needs_input" | "question" | "follow_up" | "followup" => Ok(PeerReplyKind::NeedsInput),
        "failed" | "blocked" | "declined" | "cancelled" | "canceled" => Ok(PeerReplyKind::Failed),
        "progress" => Ok(PeerReplyKind::Progress),
        "accepted" | "acknowledged" | "ack" => Ok(PeerReplyKind::Accepted),
        _ => Err("未知的工作会话咨询回复类型".into()),
    }
}

impl BotSendCallArgs {
    pub fn resolve_reply_target(&self) -> Result<ReplyTarget<'_>, String> {
        let reply_to = self
            .reply_to
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let request_id = self
            .request_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let id = match (reply_to, request_id) {
            (Some(a), Some(b)) if a != b => {
                return Err("reply_to 与 request_id 不一致，请只传入其中一个".into());
            }
            (Some(a), _) => a,
            (None, Some(b)) => b,
            (None, None) => return Err("reply 需要 reply_to（或 request_id）".into()),
        };
        if id.starts_with(super::direct::PREFIX) {
            Ok(ReplyTarget::Direct(id))
        } else if id.starts_with(super::peer::PEER_MESSAGE_PREFIX) {
            Ok(ReplyTarget::Peer(id))
        } else if reply_to.is_some() && request_id.is_none() {
            Ok(ReplyTarget::Direct(id))
        } else {
            Ok(ReplyTarget::Peer(id))
        }
    }

    pub fn resolve_direct_reply_kind(&self) -> Result<DirectKind, String> {
        let kind = self
            .kind
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(normalize_direct_reply_kind)
            .transpose()?;
        let reply_kind = self
            .reply_kind
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(normalize_direct_reply_kind)
            .transpose()?;
        match (kind, reply_kind) {
            (Some(a), Some(b)) if a != b => {
                Err("kind 与 reply_kind 不一致，请只传入其中一个".into())
            }
            (Some(k), _) | (_, Some(k)) => Ok(k),
            (None, None) => Ok(DirectKind::Answer),
        }
    }

    pub fn resolve_peer_reply_kind(&self) -> Result<PeerReplyKind, String> {
        let kind = self
            .kind
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(normalize_peer_reply_kind)
            .transpose()?;
        let reply_kind = self
            .reply_kind
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(normalize_peer_reply_kind)
            .transpose()?;
        match (kind, reply_kind) {
            (Some(a), Some(b)) if a != b => {
                Err("kind 与 reply_kind 不一致，请只传入其中一个".into())
            }
            (Some(k), _) | (_, Some(k)) => Ok(k),
            (None, None) => Ok(PeerReplyKind::Completed),
        }
    }
    pub fn destination(&self) -> Result<SendDestination, String> {
        SendDestination::from_args(
            self.conversation_id.as_deref(),
            self.item_number,
            self.new_topic.unwrap_or(false),
        )
    }

    pub fn initial_task_body(&self) -> Option<&str> {
        self.task
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                self.body
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })
    }

    pub fn parse(input: &Value) -> Result<Self, String> {
        if matches!(input["action"].as_str(), Some("send" | "reply" | "create"))
            && [
                "from",
                "sender",
                "from_bot_id",
                "fromBotId",
                "sender_bot_id",
                "senderBotId",
                "source_conversation_id",
                "sourceConversationId",
                "from_conversation_id",
                "fromConversationId",
            ]
            .iter()
            .any(|name| input.get(*name).is_some())
        {
            return Err("发件身份和来源话题由宿主确定，不能在 bot_send 参数中指定".into());
        }
        let args: Self = serde_json::from_value(input.clone())
            .map_err(|e| format!("bot_send 参数格式错误: {e}"))?;
        if args.action == "reply"
            && (args.conversation_id.is_some()
                || args.item_number.is_some()
                || args.new_topic == Some(true))
        {
            return Err("回复沿原往来投递，接收话题请在私聊中重新选择".into());
        }
        if args.action == "create" && (args.conversation_id.is_some() || args.item_number.is_some())
        {
            return Err(
                "新建 Bot 尚无历史话题或事项，初始任务默认发往主对话（或设 new_topic=true）".into(),
            );
        }
        Ok(args)
    }
}

pub fn templates_list_json() -> Value {
    let entries: Vec<Value> = builtin_templates()
        .into_iter()
        .map(|tpl| {
            json!({
                "id": tpl.id,
                "category": tpl.category,
                "name": tpl.name,
                "line": tpl.line,
                "purpose": tpl.purpose,
                "skills": tpl.skills.into_iter().map(|s| json!({
                    "id": s.id,
                    "name": s.name,
                    "line": s.line,
                })).collect::<Vec<_>>(),
                "schedules": tpl.schedules.into_iter().map(|s| json!({
                    "id": s.id,
                    "name": s.name,
                    "whenLabel": s.when_label,
                    "whatLabel": s.what_label,
                })).collect::<Vec<_>>(),
            })
        })
        .collect();
    json!({ "templates": entries })
}

pub fn derive_task_subject(task_body: &str, bot_name: &str) -> String {
    let first_line = task_body
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default();
    if first_line.is_empty() {
        return format!("{bot_name} 首项任务");
    }
    let mut chars = first_line.chars();
    let head: String = chars.by_ref().take(60).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

pub fn prepare_create_initial_task(
    args: &BotSendCallArgs,
    bot_name: &str,
) -> Result<Option<(String, String, String, SendDestination)>, String> {
    let Some(raw_body) = args.initial_task_body() else {
        return Ok(None);
    };
    let delivery_purpose = match args
        .purpose
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        None | Some("handoff") => "handoff".to_string(),
        Some("question") => "question".to_string(),
        Some(other) => {
            return Err(format!(
                "create 附带初始任务时 purpose 仅支持 handoff 或 question，收到: {other}"
            ));
        }
    };
    let subject = args
        .subject
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| derive_task_subject(raw_body, bot_name));
    let destination = if args.new_topic.unwrap_or(false) {
        SendDestination::NewTopic
    } else {
        SendDestination::Home
    };
    crate::host::host().validate_queue_submission(raw_body)?;
    crate::host::host().validate_automation_prompt(raw_body)?;
    Ok(Some((
        delivery_purpose,
        subject,
        raw_body.to_string(),
        destination,
    )))
}

pub fn contains_path_prefix_with_boundary(text: &str, prefix: &str) -> bool {
    let trimmed = prefix.trim().trim_end_matches(['/', '\\']);
    if trimmed.is_empty() {
        return false;
    }
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    let (haystack, needle) = (text.to_lowercase(), trimmed.to_lowercase());
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let (haystack, needle) = (text, trimmed);
    for (idx, _) in haystack.match_indices(&needle) {
        let after = &haystack[idx + needle.len()..];
        let boundary = after.chars().next().is_none_or(|ch| {
            matches!(
                ch,
                '/' | '\\'
                    | '`'
                    | '"'
                    | '\''
                    | ')'
                    | ']'
                    | '>'
                    | ','
                    | ';'
                    | '，'
                    | '。'
                    | '；'
                    | '）'
            ) || ch.is_whitespace()
        });
        if boundary {
            return true;
        }
    }
    false
}

pub fn validate_bot_role_not_in_generic_workspace(
    generic_workspace: Option<&Path>,
    user_home: Option<&Path>,
    bot_homes_root: &Path,
    role: Option<&str>,
) -> Result<(), String> {
    let Some(role_text) = role.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(());
    };
    let Some(ws) = generic_workspace else {
        return Ok(());
    };
    // Skip degenerate root / user-home configurations or workspaces enclosing `bots/` itself.
    if ws.components().count() <= 3
        || user_home.is_some_and(|home| ws == home)
        || bot_homes_root.starts_with(ws)
    {
        return Ok(());
    }
    let ws_display = ws.to_string_lossy();
    let mut hit = contains_path_prefix_with_boundary(role_text, &ws_display);
    if !hit {
        if let Some(home) = user_home {
            if let Ok(rel) = ws.strip_prefix(home) {
                let rel_slash = rel.to_string_lossy().replace('\\', "/");
                if !rel_slash.is_empty() {
                    let tilde_form = format!("~/{rel_slash}");
                    hit = contains_path_prefix_with_boundary(role_text, &tilde_form);
                }
            }
        }
    }
    if hit {
        return Err(format!(
            "role（初始 SOUL.md）不能引用通用临时工作空间路径「{}」（工作空间清理会导致 Bot 失效）。新 Bot 默认在其独立永久家目录运行：属于该 Bot 的长期目录请直接写相对路径（如 `references/` 或自建子目录）；若已有需长期复用的参考文件，可在 `task` 中指示新 Bot 接手时先拷入家目录 `references/`",
            ws_display
        ));
    }
    Ok(())
}

pub fn resolve_requested_knowledge_base_ids_from_pairs(
    libraries: &[(&str, &str)],
    requested: Option<&[String]>,
    allowed_for_bot: Option<&[String]>,
) -> Result<Option<Vec<String>>, String> {
    let Some(raw_list) = requested else {
        return Ok(None);
    };
    let cleaned: Vec<&str> = raw_list
        .iter()
        .map(String::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if cleaned.is_empty() {
        return Ok(Some(Vec::new()));
    }
    let visible: Vec<&(&str, &str)> = if let Some(allowed) = allowed_for_bot {
        libraries
            .iter()
            .filter(|(id, _)| allowed.iter().any(|allowed_id| allowed_id == id))
            .collect()
    } else {
        libraries.iter().collect()
    };
    let mut resolved = Vec::with_capacity(cleaned.len());
    for needle in cleaned {
        let Some((matched_id, _)) = visible
            .iter()
            .find(|(id, name)| *id == needle || name.eq_ignore_ascii_case(needle))
        else {
            if allowed_for_bot.is_some() {
                return Err(format!(
                    "找不到当前 Bot 已授权的知识库「{needle}」（Bot 只能为新 Bot 挂载自身已挂载的知识库）"
                ));
            }
            let available: Vec<String> = visible
                .iter()
                .map(|(id, name)| format!("{name} ({id})"))
                .collect();
            let hint = if available.is_empty() {
                "当前应用尚未创建任何知识库".to_string()
            } else {
                format!("可用知识库：{}", available.join("、"))
            };
            return Err(format!("找不到知识库「{needle}」；{hint}"));
        };
        if !resolved.iter().any(|id| id == matched_id) {
            resolved.push((*matched_id).to_string());
        }
    }
    Ok(Some(resolved))
}

pub fn build_bot_created_receipt(summary: &BotSummary, delivery: Option<Value>) -> Value {
    let runtime_agent = if summary.bot.runtime.follow_default {
        "default"
    } else if summary.bot.runtime.agent_runtime.is_external() {
        summary
            .bot
            .runtime
            .agent_runtime
            .external_agent_id
            .as_deref()
            .unwrap_or("kivio")
    } else {
        "kivio"
    };
    let mut out = json!({
        "receiptKind": "bot_created",
        "status": if delivery.is_some() { "created_and_dispatched" } else { "created" },
        "bot": {
            "id": summary.bot.id,
            "slug": summary.bot.slug,
            "name": summary.bot.name,
            "avatar": summary.bot.avatar,
            "color": summary.bot.color,
            "homePath": summary.home_path,
            "homeConversationId": summary.bot.home_conversation_id,
            "templateId": summary.bot.template_id,
            "soulSummary": summary.soul_summary,
            "followDefaultRuntime": summary.bot.runtime.follow_default,
            "agent": runtime_agent,
            "knowledgeBaseIds": summary.bot.knowledge_base_ids,
        },
    });
    if let Some(delivery_val) = delivery {
        if let Some(obj) = out.as_object_mut() {
            for key in [
                "botDirectMessage",
                "messageId",
                "threadId",
                "message_id",
                "thread_id",
                "toBotId",
                "toBotName",
                "fromBotName",
                "targetConversationId",
                "deliveryState",
                "subject",
            ] {
                if let Some(v) = delivery_val.get(key) {
                    obj.insert(key.to_string(), v.clone());
                }
            }
            obj.insert("delivery".to_string(), delivery_val);
        }
    }
    out
}

#[cfg(test)]
mod send_argument_tests {
    use super::*;
    use crate::bots::types::BotCreateInput;
    #[test]
    fn send_destination_is_exclusive_and_a_reply_cannot_retarget_the_thread() {
        let send = |routing: Value| {
            let mut args = json!({"action": "send", "to": "Reader", "purpose": "question"});
            args.as_object_mut()
                .unwrap()
                .extend(routing.as_object().unwrap().clone());
            BotSendCallArgs::parse(&args)?.destination()
        };
        assert_eq!(send(json!({})).unwrap(), SendDestination::Home);
        assert_eq!(
            send(json!({"conversation_id":"conv_topic"})).unwrap(),
            SendDestination::Topic("conv_topic".into())
        );
        assert_eq!(
            send(json!({"item_number":2})).unwrap(),
            SendDestination::Item(2)
        );
        assert_eq!(
            send(json!({"new_topic":true})).unwrap(),
            SendDestination::NewTopic
        );
        for conflict in [
            json!({"conversation_id":"conv_topic", "item_number":2}),
            json!({"item_number":2, "new_topic":true}),
            json!({"conversation_id":"conv_topic", "new_topic":true}),
            json!({"conversation_id":""}),
            json!({"item_number":0}),
        ] {
            assert!(send(conflict).is_err());
        }
        assert!(BotSendCallArgs::parse(
            &json!({"action":"reply","reply_to":"msg_dm_a","conversation_id":"conv_topic"})
        )
        .is_err());
    }

    #[test]
    fn host_owns_sender_identity_for_bot_calls() {
        for (action, field) in [
            ("send", "from_bot_id"),
            ("reply", "senderBotId"),
            ("send", "sourceConversationId"),
        ] {
            let mut input = json!({"action":action,"body":"Message"});
            input[field] = json!("other-bot");
            assert!(BotSendCallArgs::parse(&input).is_err());
        }
        assert!(BotSendCallArgs::parse(
            &json!({"action":"send","to":"Reader","legacy_note":"old client"})
        )
        .is_ok());
    }

    #[test]
    fn create_and_templates_arguments_distinct_looks_and_receipts() {
        let templates = templates_list_json();
        assert!(!templates["templates"].as_array().unwrap().is_empty());
        assert!(is_read_only_bot_tool_call(
            BOT_SEND_TOOL,
            &json!({"action": "templates"})
        ));
        assert!(!is_read_only_bot_tool_call(
            BOT_SEND_TOOL,
            &json!({"action": "create", "name": "Dev"})
        ));
        assert!(has_create_initial_task(
            &json!({"action": "create", "name": "Dev", "task": "Review PR #12"})
        ));
        assert!(!has_create_initial_task(
            &json!({"action": "create", "name": "Dev"})
        ));

        for forbidden in [
            json!({"action": "create", "name": "Dev", "conversation_id": "conv_old"}),
            json!({"action": "create", "name": "Dev", "item_number": 1}),
            json!({"action": "create", "name": "Dev", "from_bot_id": "spoof"}),
        ] {
            assert!(BotSendCallArgs::parse(&forbidden).is_err());
        }

        let parsed = BotSendCallArgs::parse(&json!({
            "action": "create",
            "name": "审查员",
            "task": "\n  审查 src-tauri/src/bots 模块的并发边界\n补充回归测试  "
        }))
        .unwrap();
        let (purpose, subject, body, dest) = prepare_create_initial_task(&parsed, "审查员")
            .unwrap()
            .expect("should parse initial task");
        assert_eq!(purpose, "handoff");
        assert_eq!(subject, "审查 src-tauri/src/bots 模块的并发边界");
        assert!(body.contains("补充回归测试"));
        assert_eq!(dest, SendDestination::Home);

        let status_parsed = BotSendCallArgs::parse(&json!({
            "action": "create",
            "name": "审查员",
            "purpose": "status",
            "task": "静默备注"
        }))
        .unwrap();
        assert!(prepare_create_initial_task(&status_parsed, "审查员").is_err());

        let dir = tempfile::tempdir().unwrap();
        let store = crate::bots::store::BotStore::open(dir.path().to_path_buf()).unwrap();
        let (b1, _) = store
            .create_bot(BotCreateInput {
                name: "Bot A".into(),
                ..Default::default()
            })
            .unwrap();
        let (b2, _) = store
            .create_bot(BotCreateInput {
                name: "Bot B".into(),
                ..Default::default()
            })
            .unwrap();
        assert_ne!((&b1.avatar, &b1.color), (&b2.avatar, &b2.color));
        assert!(store.validate_new_bot_name("bot a").is_err());

        store.set_home_conversation_id(&b1.id, "conv_b1").unwrap();
        store.end_first_run(&b1.id).unwrap();
        let snap = store.snapshot().unwrap();
        let s1 = snap.bots.iter().find(|s| s.bot.id == b1.id).unwrap();
        let receipt = build_bot_created_receipt(
            s1,
            Some(json!({
                "receiptKind": "work_request",
                "status": "queued",
                "messageId": "msg_peer_1",
                "targetConversationId": "conv_b1",
            })),
        );
        assert_eq!(receipt["receiptKind"], "bot_created");
        assert_eq!(receipt["status"], "created_and_dispatched");
        assert_eq!(receipt["bot"]["homeConversationId"], "conv_b1");
        assert!(receipt["bot"]["avatar"].is_object());
        assert_eq!(receipt["messageId"], "msg_peer_1");

        let home_dir = Path::new("/Users/demo");
        let generic_ws = Path::new("/Users/demo/Kivio/workspace");
        let bots_root = Path::new("/Users/demo/Library/Application Support/com.zmair.kivio/bots");
        assert!(validate_bot_role_not_in_generic_workspace(
            Some(generic_ws),
            Some(home_dir),
            bots_root,
            Some("在 `/Users/demo/Kivio/workspace/prompt-master-vault/` 维护资产库"),
        )
        .is_err());
        assert!(validate_bot_role_not_in_generic_workspace(
            Some(generic_ws),
            Some(home_dir),
            bots_root,
            Some("长期参考资料放 ~/Kivio/workspace/refs 目录"),
        )
        .is_err());
        assert!(validate_bot_role_not_in_generic_workspace(
            Some(generic_ws),
            Some(home_dir),
            bots_root,
            Some("长期参考资料统一存放在家目录 `references/` 或 `./prompt-master-vault/`"),
        )
        .is_ok());
        assert!(validate_bot_role_not_in_generic_workspace(
            Some(generic_ws),
            Some(home_dir),
            bots_root,
            Some("负责审查项目 /Users/demo/Kivio/workspace-other 与 /Users/demo/Projects/app"),
        )
        .is_ok());
        // Degenerate workspace == user home must never false-positive.
        assert!(validate_bot_role_not_in_generic_workspace(
            Some(home_dir),
            Some(home_dir),
            bots_root,
            Some("审查 /Users/demo/Projects/app"),
        )
        .is_ok());

        #[cfg(any(target_os = "macos", target_os = "windows"))]
        assert!(validate_bot_role_not_in_generic_workspace(
            Some(generic_ws),
            Some(home_dir),
            bots_root,
            Some("把资料放到 /users/demo/kivio/workspace/refs/ 目录"),
        )
        .is_err());

        // Bot callers can only mount KBs already authorized on themselves and errors must not leak unmounted KBs.
        let libs = [
            ("kb_public", "Public Docs"),
            ("kb_secret", "Secret Finance"),
        ];
        let allowed = vec!["kb_public".to_string()];
        assert_eq!(
            resolve_requested_knowledge_base_ids_from_pairs(
                &libs,
                Some(&["Public Docs".into()]),
                Some(&allowed),
            )
            .unwrap(),
            Some(vec!["kb_public".into()])
        );
        let err = resolve_requested_knowledge_base_ids_from_pairs(
            &libs,
            Some(&["kb_secret".into()]),
            Some(&allowed),
        )
        .unwrap_err();
        assert!(!err.contains("Secret Finance"));
        assert!(!err.contains("Public Docs"));
    }

    #[test]
    fn parse_bot_send_environment_id_handles_local_aliases_camel_case_and_schema_toggle() {
        let self_id = uuid::Uuid::new_v4();
        let remote_id = uuid::Uuid::new_v4();
        let other_id = uuid::Uuid::new_v4();

        for local_case in [
            json!({"action": "send", "to": "监控喵"}),
            json!({"action": "send", "to": "监控喵", "environment_id": null}),
            json!({"action": "send", "to": "监控喵", "environment_id": ""}),
            json!({"action": "send", "to": "监控喵", "environment_id": "   "}),
            json!({"action": "send", "to": "监控喵", "environmentId": null}),
            json!({"action": "send", "to": "监控喵", "environmentId": ""}),
            json!({"action": "send", "to": "监控喵", "environment_id": "local"}),
            json!({"action": "send", "to": "监控喵", "environment_id": "SELF"}),
            json!({"action": "send", "to": "监控喵", "environment_id": self_id}),
            json!({"action": "send", "to": "监控喵", "environmentId": self_id}),
        ] {
            assert_eq!(
                parse_bot_send_environment_id(&local_case, Some(self_id)).unwrap(),
                None,
                "expected local routing for {local_case}"
            );
        }

        assert_eq!(
            parse_bot_send_environment_id(
                &json!({"action": "send", "environment_id": remote_id}),
                Some(self_id),
            )
            .unwrap(),
            Some(remote_id)
        );
        assert_eq!(
            parse_bot_send_environment_id(
                &json!({"action": "send", "environmentId": remote_id}),
                Some(self_id),
            )
            .unwrap(),
            Some(remote_id)
        );
        assert_eq!(
            parse_bot_send_environment_id(
                &json!({"action": "send", "environment_id": remote_id, "environmentId": remote_id}),
                Some(self_id),
            )
            .unwrap(),
            Some(remote_id)
        );
        assert!(parse_bot_send_environment_id(
            &json!({"action": "send", "environment_id": remote_id, "environmentId": other_id}),
            Some(self_id),
        )
        .is_err());
        assert!(parse_bot_send_environment_id(
            &json!({"action": "send", "environment_id": "not-a-uuid"}),
            Some(self_id),
        )
        .is_err());
        assert!(parse_bot_send_environment_id(
            &json!({"action": "send", "environment_id": 12345}),
            Some(self_id),
        )
        .is_err());

        let local_schema = bot_send_input_schema_with_remote(false);
        assert!(local_schema["properties"].get("environment_id").is_none());
        let remote_schema = bot_send_input_schema_with_remote(true);
        assert!(remote_schema["properties"].get("environment_id").is_some());
    }

    #[test]
    fn unified_reply_parameters_route_by_prefix_and_normalize_aliases() {
        // 1. DM message routed via request_id + reply_kind aliases
        let dm_via_peer_fields = BotSendCallArgs::parse(&json!({
            "action": "reply",
            "request_id": "msg_dm_123",
            "reply_kind": "completed",
            "body": "已完成"
        }))
        .unwrap();
        assert_eq!(
            dm_via_peer_fields.resolve_reply_target().unwrap(),
            ReplyTarget::Direct("msg_dm_123")
        );
        assert_eq!(
            dm_via_peer_fields.resolve_direct_reply_kind().unwrap(),
            DirectKind::Completed
        );

        let dm_needs_input = BotSendCallArgs::parse(&json!({
            "action": "reply",
            "requestId": "msg_dm_456",
            "replyKind": "needs_input",
            "body": "请确认版本"
        }))
        .unwrap();
        assert_eq!(
            dm_needs_input.resolve_reply_target().unwrap(),
            ReplyTarget::Direct("msg_dm_456")
        );
        assert_eq!(
            dm_needs_input.resolve_direct_reply_kind().unwrap(),
            DirectKind::FollowUp
        );

        let dm_failed = BotSendCallArgs::parse(&json!({
            "action": "reply",
            "reply_to": "msg_dm_789",
            "kind": "failed",
            "body": "权限不足"
        }))
        .unwrap();
        assert_eq!(
            dm_failed.resolve_direct_reply_kind().unwrap(),
            DirectKind::Blocked
        );

        // Omitted kind/reply_kind defaults to DirectKind::Answer on DM
        let dm_default = BotSendCallArgs::parse(&json!({
            "action": "reply",
            "reply_to": "msg_dm_000",
            "body": "默认答复"
        }))
        .unwrap();
        assert_eq!(
            dm_default.resolve_direct_reply_kind().unwrap(),
            DirectKind::Answer
        );

        // 2. Peer consultation routed via reply_to + kind aliases
        let peer_via_dm_fields = BotSendCallArgs::parse(&json!({
            "action": "reply",
            "reply_to": "msg_peer_abc",
            "kind": "answer",
            "body": "检查通过"
        }))
        .unwrap();
        assert_eq!(
            peer_via_dm_fields.resolve_reply_target().unwrap(),
            ReplyTarget::Peer("msg_peer_abc")
        );
        assert_eq!(
            peer_via_dm_fields.resolve_peer_reply_kind().unwrap(),
            PeerReplyKind::Completed
        );

        let peer_blocked = BotSendCallArgs::parse(&json!({
            "action": "reply",
            "replyTo": "msg_peer_def",
            "kind": "blocked",
            "body": "依赖缺失"
        }))
        .unwrap();
        assert_eq!(
            peer_blocked.resolve_reply_target().unwrap(),
            ReplyTarget::Peer("msg_peer_def")
        );
        assert_eq!(
            peer_blocked.resolve_peer_reply_kind().unwrap(),
            PeerReplyKind::Failed
        );

        let peer_ack = BotSendCallArgs::parse(&json!({
            "action": "reply",
            "reply_to": "msg_peer_ghi",
            "kind": "acknowledged",
            "body": "已收到"
        }))
        .unwrap();
        assert_eq!(
            peer_ack.resolve_peer_reply_kind().unwrap(),
            PeerReplyKind::Accepted
        );

        // Omitted kind/reply_kind defaults to PeerReplyKind::Completed on peer
        let peer_default = BotSendCallArgs::parse(&json!({
            "action": "reply",
            "request_id": "msg_peer_jkl",
            "body": "完成"
        }))
        .unwrap();
        assert_eq!(
            peer_default.resolve_peer_reply_kind().unwrap(),
            PeerReplyKind::Completed
        );

        // 3. Conflicting reply_to vs request_id or kind vs reply_kind is rejected
        let id_conflict = BotSendCallArgs::parse(&json!({
            "action": "reply",
            "reply_to": "msg_dm_1",
            "request_id": "msg_peer_2",
            "body": "冲突"
        }))
        .unwrap();
        assert!(id_conflict.resolve_reply_target().is_err());

        let kind_conflict = BotSendCallArgs::parse(&json!({
            "action": "reply",
            "reply_to": "msg_dm_1",
            "kind": "answer",
            "reply_kind": "failed",
            "body": "冲突"
        }))
        .unwrap();
        assert!(kind_conflict.resolve_direct_reply_kind().is_err());
    }
}
