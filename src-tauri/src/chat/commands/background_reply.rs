//! Chat owns the durable message and terminal event even between CLI turns.
//! The adapter alone knows whether its native session still owns this event.
use super::{ChatMessage, ChatReplyGuard, ToolCallRecord, ToolCallStatus};
use crate::chat::{
    model::ModelUsage,
    protocol::{self, ChatRunEvent, RegisteredRunGuard},
    repository::{repository, ConversationRepositoryError, RepositoryResult},
    Conversation,
};
use crate::host::{AppHandle, Manager};
use crate::state::AppState;
use chrono::Local;
use serde_json::Value;
use uuid::Uuid;

pub(crate) trait SessionFence {
    fn with_current<T>(&self, state: &AppState, id: &str, action: impl FnOnce() -> T) -> Option<T>;
}

fn revision(result: RepositoryResult<Conversation>) -> Result<u64, String> {
    match result {
        Ok(saved) => Ok(saved.revision),
        // The body has already been verified. Retrying would append a duplicate.
        Err(ConversationRepositoryError::Committed { revision, .. }) => Ok(revision),
        Err(error) => Err(error.to_string()),
    }
}

fn message(
    text: &str,
    model: Option<String>,
    usage: Option<ModelUsage>,
) -> Result<ChatMessage, String> {
    serde_json::from_value(serde_json::json!({
        "id": format!("msg_{}", Uuid::new_v4()),
        "role": "assistant",
        "content": text,
        "model": model,
        "usage": usage,
        "timestamp": Local::now().timestamp(),
    }))
    .map_err(|error| error.to_string())
}

async fn append(
    app: &AppHandle,
    id: &str,
    session: &impl SessionFence,
    message: ChatMessage,
) -> Result<u64, String> {
    revision(
        repository(app)
            .mutate(app, id, |conversation| {
                session
                    .with_current(&app.state::<AppState>(), id, || {
                        conversation.messages.push(message)
                    })
                    .ok_or_else(|| "external CLI session retired".to_owned())
            })
            .await,
    )
}

pub(crate) async fn wake(
    app: &AppHandle,
    id: &str,
    session: &impl SessionFence,
    text: String,
    model: Option<String>,
    usage: Option<ModelUsage>,
) -> Result<(), String> {
    let message = message(&text, model, usage)?;
    let message_id = message.id.clone();
    let saved = append(app, id, session, message).await?;
    session.with_current(&app.state::<AppState>(), id, || {
        let run_id = format!("ext-wake-{}", Uuid::new_v4());
        protocol::register_run(app, id, &run_id, &message_id, saved.saturating_sub(1));
        protocol::emit_run_event(
            app,
            &run_id,
            ChatRunEvent::TextDelta {
                delta: text.clone(),
                segment: None,
            },
        );
        protocol::finish_run(app, &run_id, "done", &text, saved);
    });
    Ok(())
}

/// The native actor identifies its own tool. Chat serializes the write with
/// the parent turn and skips revision bumps for missing or already closed cards.
pub(crate) async fn update_tool(
    app: &AppHandle,
    id: &str,
    session: &impl SessionFence,
    mut update: impl FnMut(&mut [ToolCallRecord]) -> Option<bool>,
) -> Result<(bool, bool), String> {
    let mut found = false;
    let result = repository(app)
        .mutate_if(app, id, None, |chat| {
            session
                .with_current(&app.state::<AppState>(), id, || {
                    let change = chat
                        .messages
                        .iter_mut()
                        .rev()
                        .find_map(|message| update(&mut message.tool_calls));
                    found = change.is_some();
                    change.unwrap_or(false)
                })
                .ok_or_else(|| "external CLI session retired".to_owned())
        })
        .await;
    match result {
        Ok(saved) => Ok((found, saved.is_some())),
        Err(ConversationRepositoryError::Committed { .. }) => Ok((true, true)),
        Err(error) => Err(error.to_string()),
    }
}

fn settle_card(
    messages: &mut [ChatMessage],
    message_id: &str,
    tool_id: &str,
    accepted: bool,
    content: Option<Value>,
) -> Result<(), String> {
    let record = messages
        .iter_mut()
        .find(|message| message.id == message_id)
        .and_then(|message| {
            message
                .tool_calls
                .iter_mut()
                .find(|record| record.id == tool_id)
        })
        .filter(|record| {
            matches!(
                record.status,
                ToolCallStatus::Running | ToolCallStatus::Pending
            )
        })
        .ok_or_else(|| "Background question is no longer pending".to_owned())?;
    record.status = if accepted {
        ToolCallStatus::Success
    } else {
        ToolCallStatus::Cancelled
    };
    record.completed_at = Some(Local::now().timestamp());
    if let Some(content) = content {
        record.sensitive = false;
        record.structured_content = Some(content);
    }
    Ok(())
}

pub(crate) async fn question<T>(
    app: &AppHandle,
    id: &str,
    session: &impl SessionFence,
    record: ToolCallRecord,
    ask: impl AsyncFnOnce(&str, u64) -> (Option<T>, Option<Value>),
) -> Result<Option<T>, String> {
    let state = app.state::<AppState>();
    let reply = ChatReplyGuard::admit(&state, id, |_| format!("dsh-ask-{}", Uuid::new_v4()))?;
    let generation = reply.generation();
    let run_id = reply.run_id();
    let tool_id = record.id.clone();
    let mut message = message("", None, None)?;
    let message_id = message.id.clone();
    message.tool_calls.push(record);
    let saved = append(app, id, session, message).await?;
    let registered = session.with_current(&state, id, || {
        protocol::register_run(app, id, run_id, &message_id, saved.saturating_sub(1));
        RegisteredRunGuard::new(app, run_id, saved)
    });
    let (decision, content) = if registered.is_some() {
        tokio::select! {
            biased;
            _ = state.chat_runtime().wait_for_generation_inactive(id, generation) => (None, None),
            answer = ask(run_id, generation) => answer,
        }
    } else {
        (None, None)
    };
    // Retirement bars new effects, but this already persisted card must close.
    // Match both IDs so an older session can never rewrite a replacement card.
    let mut accepted = false;
    let result = revision(
        repository(app)
            .mutate(app, id, |conversation| {
                accepted = decision.is_some()
                    && session
                        .with_current(&state, id, || {
                            state.chat_runtime().is_generation_active(id, generation)
                        })
                        .unwrap_or(false);
                settle_card(
                    &mut conversation.messages,
                    &message_id,
                    &tool_id,
                    accepted,
                    content,
                )
            })
            .await,
    );
    if registered.is_some() {
        let reason = match &result {
            Err(_) => "Background question could not be saved",
            Ok(_) if accepted => "done",
            Ok(_) => "cancelled",
        };
        protocol::finish_run(
            app,
            run_id,
            reason,
            "",
            result.as_ref().copied().unwrap_or(saved),
        );
    }
    result?;
    Ok(decision.filter(|_| accepted))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn pending(id: &str) -> ChatMessage {
        let mut card = message("", None, None).unwrap();
        card.id = id.to_owned();
        card.tool_calls.push(
            serde_json::from_value(json!({
                "id":"same","name":"ask_user","source":"external_cli",
                "arguments":"{}","status":"running","round":1,"sensitive":true,
            }))
            .unwrap(),
        );
        card
    }

    #[test]
    fn disconnect_closes_only_the_original_question_and_rejects_late_answers() {
        let mut messages = [pending("first"), pending("replacement")];
        settle_card(&mut messages, "first", "same", false, None).unwrap();
        assert!(settle_card(
            &mut messages,
            "first",
            "same",
            true,
            Some(json!({"answer":"late"}))
        )
        .is_err());
        let old = &messages[0].tool_calls[0];
        assert_eq!(old.status, ToolCallStatus::Cancelled);
        assert!(old.completed_at.is_some() && old.sensitive && old.structured_content.is_none());
        assert_eq!(messages[1].tool_calls[0].status, ToolCallStatus::Running);
    }

    #[test]
    fn answer_persists_on_the_matching_card_and_verified_writes_are_not_retried() {
        let mut messages = [pending("question")];
        let answer = json!({"phase":"answered"});
        settle_card(
            &mut messages,
            "question",
            "same",
            true,
            Some(answer.clone()),
        )
        .unwrap();
        let card = &messages[0].tool_calls[0];
        assert_eq!(card.status, ToolCallStatus::Success);
        assert_eq!(card.structured_content, Some(answer));
        assert!(!card.sensitive);
        assert_eq!(
            revision(Err(ConversationRepositoryError::Committed {
                id: "c".into(),
                revision: 7,
                message: "index unavailable".into()
            }))
            .unwrap(),
            7
        );
        assert!(revision(Err(ConversationRepositoryError::Storage(
            "unwritten".into()
        )))
        .is_err());
    }
}
