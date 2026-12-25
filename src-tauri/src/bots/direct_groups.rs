//! Owner-initiated group posts. The Host commits each member's existing
//! bilateral mailbox and the group receipt together. No controller relay.
use super::*;
use crate::{
    bots::{direct, routing::validate_receiving_topic, service},
    chat::history_projection::get_metadata,
    host::AppHandle,
};
use serde_json::{json, Value};

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Member {
    bot_id: String,
    conversation_id: String,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Post {
    id: Option<Uuid>,
    post_id: Uuid,
    bot_id: String,
    conversation_id: String,
    title: String,
    members: Vec<Member>,
    body: String,
    purpose: DirectKind,
}

fn participant(app: &AppHandle, id: &str, topic: &str, member: bool) -> Result<String, String> {
    let bots = service(app);
    bots.ensure_available(id)?;
    let bot = bots.store.get_bot(id)?;
    if bot.id != id || bot.paused || (member && bot.home_conversation_id.as_deref() != Some(topic))
    {
        return Err("Bot 已暂停或接收话题已变更".into());
    }
    let chat = get_metadata(app, topic)?;
    if chat.id != topic {
        return Err("话题身份已变更".into());
    }
    validate_receiving_topic(app, &chat, id)?;
    Ok(bot.name)
}

// Called under the same admission lock used for pause, deletion and binding.
pub(crate) fn post(app: &AppHandle, mut input: Post) -> Result<Value, String> {
    if !input.purpose.is_first()
        || input.body.trim().is_empty()
        || input.body.chars().count() > 4000
        || input.title.trim().is_empty()
        || input.title.chars().count() > 80
        || input.title.chars().any(char::is_control)
        || !(1..=8).contains(&input.members.len())
    {
        return Err("群组需 1 至 8 位收件 Bot、有效标题和正文".into());
    }
    input.members.sort_by(|a, b| a.bot_id.cmp(&b.bot_id));
    if input.members.windows(2).any(|w| w[0].bot_id == w[1].bot_id)
        || input.members.iter().any(|m| m.bot_id == input.bot_id)
    {
        return Err("不能重复选择 Bot 或选择自己".into());
    }
    let name = participant(app, &input.bot_id, &input.conversation_id, false)?;
    for member in &input.members {
        participant(app, &member.bot_id, &member.conversation_id, true)?;
    }
    let bots = service(app);
    let post = input.post_id.to_string();
    let group = input.id.unwrap_or(input.post_id).to_string();
    let scope = format!("bot-group:{post}");
    let members = serde_json::to_string(&input.members).map_err(|e| e.to_string())?;
    let signature = sha256_json(&input);
    let committed = bots.store.with_conn(|db|{
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate).map_err(sql_error)?;
        if let Some(stored) = tx.query_row(
            "SELECT signature FROM bot_group_posts WHERE post_id = ?1", [&post],
            |r|r.get::<_,String>(0)
        ).optional().map_err(sql_error)? {
            if stored != signature { return Err("原消息与本次请求不一致".into()); }
            return Ok(Vec::new());
        }
        if input.id.is_some() {
            let matches: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM bot_group_posts WHERE post_id = ?1 AND group_id = ?1
                 AND source_bot = ?2 AND source_conversation = ?3 AND title = ?4 AND members = ?5)",
                params![group,input.bot_id,input.conversation_id,input.title,members],
                |r|r.get(0)
            ).map_err(sql_error)?;
            if !matches { return Err("原群组或话题已变更".into()); }
        }
        tx.execute(
            "INSERT INTO bot_group_posts (post_id,group_id,source_bot,source_conversation,title,members,purpose,signature,created_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
            params![post,group,input.bot_id,input.conversation_id,input.title,members,input.purpose.as_str(),signature,now_secs()]
        ).map_err(sql_error)?;
        let mut ids = Vec::with_capacity(input.members.len());
        for member in &input.members {
            let source = DirectSource {
                bot_id: &input.bot_id, conversation_id:&input.conversation_id,
                scope_id:&scope, operation_key:Some(&member.bot_id)
            };
            validate_operation_key(source.operation_key)?;
            let send = DirectSend {
                target:&member.bot_id, subject:&input.title, body:&input.body, kind:input.purpose,
                destination: SendDestination::Topic(member.conversation_id.clone()), causal_message_id:None,
            };
            let route = DirectSendRoute {
                to_bot_id:&member.bot_id, target_conversation_id:&member.conversation_id, item_uid:None,
            };
            let message = BotStore::write_in_transaction(&tx,&source,Intent::Send(&send,&route), |m|{
                direct::prompt(&format!("用户通过 {name} 发起群组协作"), &m.subject, &m.body, &m.message_id)
            })?;
            ids.push(message.message_id);
        }
        tx.commit().map_err(sql_error)?;
        Ok(ids)
    })?;
    for id in committed {
        direct::changed(app, &id);
    }
    bots.peer_mail_changed.notify_one();
    Ok(
        json!({"id":group, "postId":post, "conversationId":input.conversation_id,"botId":input.bot_id}),
    )
}

pub(crate) fn list(app: &AppHandle, owner: String, before: Option<i64>) -> Result<Value, String> {
    let bots = service(app);
    bots.store.get_bot(&owner)?;
    bots.store.with_conn(|db|{
        let mut posts = db.prepare(
            "SELECT rowid,post_id,group_id,source_conversation,title,members,purpose,created_at
             FROM bot_group_posts WHERE source_bot = ?1 AND rowid < ?2 ORDER BY rowid DESC LIMIT 13"
        ).map_err(sql_error)?;
        let mut query = posts.query(params![owner,before.unwrap_or(i64::MAX)]).map_err(sql_error)?;
        // Preserve the initial handoff and its most recent replies in each lane.
        // Complete per-thread history remains available from bot_dm_page.
        let mut lane = db.prepare(&format!(
            "SELECT {MESSAGE_FIELDS} {MESSAGE_FROM}
             WHERE m.thread_id = ?1 AND (m.message_id = ?1 OR m.sequence IN (
               SELECT sequence FROM bot_dm_messages WHERE thread_id = ?1 ORDER BY sequence DESC LIMIT 8
             )) ORDER BY m.sequence"
        )).map_err(sql_error)?;
        let mut origins = db.prepare(
            "SELECT thread_id FROM bot_dm_messages WHERE operation_scope_id = ?1 AND operation_key IS NOT NULL AND from_bot_id = ?2"
        ).map_err(sql_error)?;
        let mut items=Vec::new();
        let mut cursor=None;
        while let Some(r) = query.next().map_err(sql_error)? {
            if items.len()==12 { return Ok(json!({"items":items,"before":cursor})); }
            cursor=Some(r.get::<_,i64>(0).map_err(sql_error)?);
            let post:String=r.get(1).map_err(sql_error)?;
            let members:String=r.get(5).map_err(sql_error)?;
            let members:Vec<Member>=serde_json::from_str(&members).map_err(|e|e.to_string())?;
            let mut deliveries=Vec::<DirectMessage>::new();
            let threads=origins.query_map(params![format!("bot-group:{post}"),owner],|row|row.get::<_,String>(0)).map_err(sql_error)?;
            for thread in threads {
                let all=lane.query_map([thread.map_err(sql_error)?],read_message).map_err(sql_error)?;
                for message in all { deliveries.push(message.map_err(sql_error)?); }
            }
            deliveries.sort_by_key(|m|m.sequence);
            items.push(json!({
                "postId":post, "id":r.get::<_,String>(2).map_err(sql_error)?,
                "conversationId":r.get::<_,String>(3).map_err(sql_error)?,
                "title":r.get::<_,String>(4).map_err(sql_error)?, "members":members,
                "purpose":r.get::<_,String>(6).map_err(sql_error)?, "createdAt":r.get::<_,i64>(7).map_err(sql_error)?*1000,
                "body":deliveries.first().map(|m|m.body.as_str()).unwrap_or(""), "deliveries":deliveries
            }));
        }
        Ok(json!({"items":items}))
    })
}
