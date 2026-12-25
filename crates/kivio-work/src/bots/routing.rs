use kivio_chat_core::types::Conversation;
use serde::Serialize;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SendDestination {
    Home,
    Topic(String),
    Item(i64),
    NewTopic,
}

impl SendDestination {
    pub fn from_args(
        conversation_id: Option<&str>,
        item_number: Option<i64>,
        new_topic: bool,
    ) -> Result<Self, String> {
        match (conversation_id, item_number, new_topic) {
            (None, None, false) => Ok(Self::Home),
            (None, None, true) => Ok(Self::NewTopic),
            (None, Some(number), false) if number > 0 => Ok(Self::Item(number)),
            (Some(id), None, false) if !id.trim().is_empty() => Ok(Self::Topic(id.trim().into())),
            (None, Some(_), false) => Err("事项编号必须为正整数".into()),
            (Some(_), None, false) => Err("接收话题 ID 不能为空".into()),
            _ => Err("conversation_id、item_number 和 new_topic 只能选一种".into()),
        }
    }

    pub fn item_number(&self) -> Option<i64> {
        match self {
            Self::Item(number) => Some(*number),
            _ => None,
        }
    }

    pub fn topic_id(&self) -> Option<&str> {
        match self {
            Self::Topic(id) => Some(id),
            _ => None,
        }
    }
}

pub struct ResolvedDestination {
    pub conversation_id: String,
    pub item_uid: Option<String>,
}

pub fn validate_binding_pure(
    target: &Conversation,
    bot_id: &str,
    is_read_only: bool,
) -> Result<(), String> {
    if target.archived || target.bot_id.as_deref() != Some(bot_id) {
        return Err("接收话题已归档或不再属于该 Bot，请选择接收话题".into());
    }
    if is_read_only {
        return Err("该话题为只读，无法投递 Bot 消息".into());
    }
    Ok(())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReceivableTopic {
    pub id: String,
    pub title: String,
    pub is_home: bool,
}
