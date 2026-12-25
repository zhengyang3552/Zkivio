use std::collections::HashSet;

use crate::chat::storage::{load_conversation, ChatDataRoot};
use crate::chat::types::{ChatMessage, Conversation};

pub(crate) const REFERENCED_CONVERSATIONS_OPEN_TAG: &str = "<kivio_referenced_conversations>";
const REFERENCED_CONVERSATIONS_CLOSE_TAG: &str = "</kivio_referenced_conversations>";

const MAX_MENTIONED_CONVERSATIONS: usize = 5;
const TOTAL_CHAR_BUDGET: usize = 24_000;
const MAX_PER_CONVERSATION_CHARS: usize = 12_000;
const MIN_PER_CONVERSATION_CHARS: usize = 4_000;
const MAX_SUMMARY_CHARS: usize = 2_400;
const MAX_FIRST_TURN_CHARS: usize = 1_500;
const MAX_SINGLE_MESSAGE_CHARS: usize = 4_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ConversationMentionRef {
    pub id: String,
    pub title: String,
}

fn is_mention_boundary_char(ch: char) -> bool {
    ch.is_whitespace()
        || matches!(
            ch,
            '，' | '。'
                | '！'
                | '？'
                | '；'
                | '：'
                | '（'
                | '）'
                | '【'
                | '】'
                | ','
                | '.'
                | '!'
                | '?'
                | ';'
                | ':'
                | '('
                | ')'
                | '['
                | ']'
                | '"'
                | '\''
                | '“'
                | '”'
                | '‘'
                | '’'
        )
        || ('\u{4E00}'..='\u{9FFF}').contains(&ch)
        || ('\u{3040}'..='\u{30FF}').contains(&ch)
        || ('\u{AC00}'..='\u{D7AF}').contains(&ch)
}

fn is_valid_conversation_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && !id.contains("..")
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b':'))
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RawMentionMatch {
    start: usize,
    end: usize,
    id: String,
    title: String,
}

fn scan_conversation_mentions(text: &str) -> Vec<RawMentionMatch> {
    if !text.contains("@[") {
        return Vec::new();
    }
    let bytes = text.as_bytes();
    let mut matches = Vec::new();
    let mut i = 0usize;
    let mut in_code_fence: Option<usize> = None;

    while i < bytes.len() {
        if bytes[i] == b'`' {
            let mut end = i + 1;
            while end < bytes.len() && bytes[end] == b'`' {
                end += 1;
            }
            let fence_len = end - i;
            match in_code_fence {
                None => in_code_fence = Some(fence_len),
                Some(open_len) if open_len == fence_len => in_code_fence = None,
                _ => {}
            }
            i = end;
            continue;
        }
        if in_code_fence.is_some() {
            let ch = text[i..].chars().next().unwrap_or(' ');
            i += ch.len_utf8();
            continue;
        }
        if bytes[i] == b'@' && bytes.get(i + 1) == Some(&b'[') {
            let valid_before = if i == 0 {
                true
            } else {
                text[..i]
                    .chars()
                    .next_back()
                    .is_some_and(is_mention_boundary_char)
            };
            if valid_before {
                let after_open = &text[i + 2..];
                if let Some(close_bracket) = after_open.find("](chat:") {
                    let title = &after_open[..close_bracket];
                    if !title.trim().is_empty()
                        && !title.contains('\n')
                        && !title.contains('\r')
                        && !title.contains(']')
                    {
                        let after_prefix = &after_open[close_bracket + "](chat:".len()..];
                        if let Some(close_paren) = after_prefix.find(')') {
                            let id = after_prefix[..close_paren].trim();
                            if is_valid_conversation_id(id) {
                                let end = i + 2 + close_bracket + "](chat:".len() + close_paren + 1;
                                matches.push(RawMentionMatch {
                                    start: i,
                                    end,
                                    id: id.to_string(),
                                    title: title.trim().to_string(),
                                });
                                i = end;
                                continue;
                            }
                        }
                    }
                }
            }
        }
        let ch = text[i..].chars().next().unwrap_or(' ');
        i += ch.len_utf8();
    }
    matches
}

pub(crate) fn find_conversation_mentions(text: &str) -> Vec<ConversationMentionRef> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for item in scan_conversation_mentions(text) {
        if seen.insert(item.id.clone()) {
            out.push(ConversationMentionRef {
                id: item.id,
                title: item.title,
            });
            if out.len() >= MAX_MENTIONED_CONVERSATIONS {
                break;
            }
        }
    }
    out
}

pub(crate) fn has_conversation_mentions(text: &str) -> bool {
    !scan_conversation_mentions(text).is_empty()
}

/// Replace `@[Title](chat:conv_id)` with `@Title` for provisional titles and compact previews.
pub(crate) fn prettify_conversation_mentions(text: &str) -> String {
    let matches = scan_conversation_mentions(text);
    if matches.is_empty() {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0usize;
    for item in matches {
        out.push_str(&text[cursor..item.start]);
        out.push('@');
        out.push_str(&item.title);
        cursor = item.end;
    }
    out.push_str(&text[cursor..]);
    out
}

/// Strip the appended `<kivio_referenced_conversations>` block so mention/intent scanners
/// only inspect the user's own turn text and never match tokens inside referenced transcripts.
pub(crate) fn strip_referenced_conversations_block(text: &str) -> &str {
    text.split(REFERENCED_CONVERSATIONS_OPEN_TAG)
        .next()
        .unwrap_or(text)
}

fn truncate_with_ellipsis(text: &str, max_chars: usize, suffix: &str) -> String {
    let count = text.chars().count();
    if count <= max_chars {
        return text.to_string();
    }
    let keep = max_chars.saturating_sub(suffix.chars().count());
    let head: String = text.chars().take(keep).collect();
    format!("{head}{suffix}")
}

fn escape_xml_attr(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace(['\r', '\n'], " ")
}

fn visible_conversation_messages(conversation: &Conversation) -> Vec<&ChatMessage> {
    conversation
        .messages
        .iter()
        .filter(|message| {
            if !matches!(message.role.as_str(), "user" | "assistant") {
                return false;
            }
            if message.irc_message.is_some() || message.id.starts_with("subagent-result-") {
                return false;
            }
            if message.role == "user"
                && crate::bots::types::is_bot_kickoff_message(&message.content)
            {
                return false;
            }
            if message.role == "assistant" {
                if let Some(group_id) = message.group_id.as_deref() {
                    if let Some(selected_id) = conversation.group_selections.get(group_id) {
                        if selected_id != &message.id {
                            return false;
                        }
                    }
                }
            }
            !message.content.trim().is_empty() || !message.attachments.is_empty()
        })
        .collect()
}

fn format_turn_entry(message: &ChatMessage, max_chars: usize) -> String {
    let role = if message.role == "user" {
        "User"
    } else {
        "Assistant"
    };
    let mut body = truncate_with_ellipsis(message.content.trim(), max_chars, "\n... [truncated]");
    if !message.attachments.is_empty() {
        let names: Vec<&str> = message
            .attachments
            .iter()
            .take(8)
            .map(|a| a.name.as_str())
            .filter(|name| !name.trim().is_empty())
            .collect();
        if !names.is_empty() {
            let note = format!("[Attachments: {}]", names.join(", "));
            if body.is_empty() {
                body = note;
            } else {
                body.push('\n');
                body.push_str(&note);
            }
        }
    }
    format!("[{role}]\n{body}")
}

fn format_referenced_conversation(
    conversation: &Conversation,
    fallback_title: &str,
    budget_chars: usize,
) -> String {
    let raw_title = conversation.title.trim();
    let title = if raw_title.is_empty() || raw_title == "新对话" {
        fallback_title
    } else {
        raw_title
    };
    let visible = visible_conversation_messages(conversation);
    let mut header = format!(
        "<referenced_conversation id=\"{}\" title=\"{}\" messages=\"{}\"",
        escape_xml_attr(&conversation.id),
        escape_xml_attr(title),
        visible.len(),
    );
    if let Some(folder) = conversation
        .folder
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        header.push_str(&format!(" folder=\"{}\"", escape_xml_attr(folder)));
    }
    header.push('>');

    let mut sections: Vec<String> = Vec::new();
    let mut remaining = budget_chars;

    if let Some(summary) = conversation
        .context_state
        .summary
        .as_ref()
        .map(|s| s.content.trim())
        .filter(|s| !s.is_empty())
    {
        let summary_budget = remaining.min(MAX_SUMMARY_CHARS);
        if summary_budget >= 200 {
            let text = truncate_with_ellipsis(summary, summary_budget, "\n... [truncated]");
            let block = format!("[Earlier conversation summary]\n{text}");
            remaining = remaining.saturating_sub(block.chars().count());
            sections.push(block);
        }
    }

    if visible.is_empty() {
        sections.push("[No visible messages in this conversation yet.]".to_string());
    } else {
        let formatted_all: Vec<String> = visible
            .iter()
            .map(|msg| format_turn_entry(msg, MAX_SINGLE_MESSAGE_CHARS))
            .collect();
        let total_chars: usize = formatted_all.iter().map(|s| s.chars().count() + 2).sum();

        if total_chars <= remaining {
            sections.extend(formatted_all);
        } else {
            // Keep the opening user message (if any) for goal/context, then fill from the tail
            // with the most recent messages so latest conclusions are preserved.
            let first_user_idx = visible.iter().position(|m| m.role == "user");
            let mut opening_block: Option<(usize, String)> = None;
            if let Some(idx) = first_user_idx {
                if idx + 1 < visible.len() && remaining > 600 {
                    let block =
                        format_turn_entry(visible[idx], MAX_FIRST_TURN_CHARS.min(remaining / 3));
                    remaining = remaining.saturating_sub(block.chars().count() + 2);
                    opening_block = Some((idx, block));
                }
            }

            let min_tail_idx = opening_block.as_ref().map(|(idx, _)| idx + 1).unwrap_or(0);
            let mut tail_blocks: Vec<String> = Vec::new();
            let mut included_from = visible.len();
            for idx in (min_tail_idx..visible.len()).rev() {
                let entry = &formatted_all[idx];
                let entry_len = entry.chars().count() + 2;
                if entry_len <= remaining {
                    remaining = remaining.saturating_sub(entry_len);
                    tail_blocks.push(entry.clone());
                    included_from = idx;
                } else if tail_blocks.is_empty() && remaining >= 200 {
                    tail_blocks.push(format_turn_entry(visible[idx], remaining));
                    included_from = idx;
                    break;
                } else {
                    break;
                }
            }
            tail_blocks.reverse();

            if let Some((idx, block)) = opening_block {
                sections.push(block);
                let omitted = included_from.saturating_sub(idx + 1);
                if omitted > 0 {
                    sections.push(format!(
                        "... [{omitted} earlier message(s) omitted; use kivio_thread_read(thread_id=\"{}\") if you need more details] ...",
                        conversation.id
                    ));
                }
            } else if included_from > 0 {
                sections.push(format!(
                    "... [{included_from} earlier message(s) omitted; use kivio_thread_read(thread_id=\"{}\") if you need more details] ...",
                    conversation.id
                ));
            }
            sections.extend(tail_blocks);
        }
    }

    format!(
        "{header}\n{}\n</referenced_conversation>",
        sections.join("\n\n")
    )
}

pub(crate) fn build_referenced_conversations_context(
    app: &dyn ChatDataRoot,
    current_conversation_id: &str,
    raw_user_text: &str,
) -> Option<String> {
    let refs: Vec<ConversationMentionRef> = find_conversation_mentions(raw_user_text)
        .into_iter()
        .filter(|item| item.id != current_conversation_id)
        .collect();
    if refs.is_empty() {
        return None;
    }
    let per_conv_budget = (TOTAL_CHAR_BUDGET / refs.len())
        .clamp(MIN_PER_CONVERSATION_CHARS, MAX_PER_CONVERSATION_CHARS);
    let mut blocks = Vec::with_capacity(refs.len());
    for item in refs {
        match load_conversation(app, &item.id) {
            Ok(conv) => {
                if crate::chat::orchestration::threads::is_legacy_voice_conversation(&conv) {
                    continue;
                }
                blocks.push(format_referenced_conversation(
                    &conv,
                    &item.title,
                    per_conv_budget,
                ));
            }
            Err(_) => {
                blocks.push(format!(
                    "<referenced_conversation id=\"{}\" title=\"{}\" status=\"unavailable\">\nThis referenced conversation could not be found or read. Do not fabricate its contents.\n</referenced_conversation>",
                    escape_xml_attr(&item.id),
                    escape_xml_attr(&item.title),
                ));
            }
        }
    }
    if blocks.is_empty() {
        return None;
    }
    Some(format!(
        "{REFERENCED_CONVERSATIONS_OPEN_TAG}\nThe user explicitly referenced the following Kivio conversation(s) via `@` mention. Use them as context for this turn.\n{}\n{REFERENCED_CONVERSATIONS_CLOSE_TAG}",
        blocks.join("\n")
    ))
}

pub(crate) fn compose_conversation_mentions_for_api(
    app: &dyn ChatDataRoot,
    current_conversation_id: &str,
    api_content: &str,
    raw_user_text: &str,
) -> String {
    let Some(context_block) =
        build_referenced_conversations_context(app, current_conversation_id, raw_user_text)
    else {
        return api_content.to_string();
    };
    if api_content.trim().is_empty() {
        context_block
    } else {
        format!("{api_content}\n\n{context_block}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::storage::write_conversation_file;
    use std::path::PathBuf;

    struct TestRoot(PathBuf);
    impl ChatDataRoot for TestRoot {
        fn chat_data_root(&self) -> Result<PathBuf, String> {
            Ok(self.0.clone())
        }
    }

    fn make_conversation(id: &str, title: &str, messages: Vec<(&str, &str)>) -> Conversation {
        crate::host_wiring::install_all_hosts();
        let msgs: Vec<serde_json::Value> = messages
            .into_iter()
            .enumerate()
            .map(|(i, (role, content))| {
                serde_json::json!({
                    "id": format!("msg_{i}"),
                    "role": role,
                    "content": content,
                    "timestamp": (i as i64) + 1
                })
            })
            .collect();
        serde_json::from_value(serde_json::json!({
            "id": id,
            "title": title,
            "provider_id": "p",
            "model": "m",
            "created_at": 1,
            "updated_at": 100,
            "messages": msgs
        }))
        .expect("conversation")
    }

    #[test]
    fn parses_dedupes_and_ignores_code_and_emails() {
        let text = "参考 @[架构评审](chat:conv_1) 和 @[Auth Fix](chat:conv_2)，忽略 `@[代码内](chat:conv_code)`、`foo@[email](chat:conv_email)` 以及重复 @[架构评审](chat:conv_1)";
        let found = find_conversation_mentions(text);
        assert_eq!(
            found,
            vec![
                ConversationMentionRef {
                    id: "conv_1".into(),
                    title: "架构评审".into(),
                },
                ConversationMentionRef {
                    id: "conv_2".into(),
                    title: "Auth Fix".into(),
                },
            ]
        );
        assert!(has_conversation_mentions(text));
        assert!(!has_conversation_mentions(
            "普通文本 `@[忽略](chat:conv_1)`"
        ));
    }

    #[test]
    fn prettifies_conversation_mentions_for_titles() {
        let text = "结合 @[架构评审](chat:conv_1) 和 @[Auth Fix](chat:conv_2) 总结";
        assert_eq!(
            prettify_conversation_mentions(text),
            "结合 @架构评审 和 @Auth Fix 总结"
        );
    }

    #[test]
    fn expands_referenced_conversation_and_skips_self_and_missing_gracefully() {
        let dir = tempfile::tempdir().unwrap();
        let root = TestRoot(dir.path().to_path_buf());
        let ref_conv = make_conversation(
            "conv_arch",
            "架构评审",
            vec![
                ("user", "我们采用 SQLite 还是 JSON？"),
                ("assistant", "建议主存储采用 SQLite，并保持原子写入。"),
            ],
        );
        write_conversation_file(&root, ref_conv).unwrap();

        let expanded = compose_conversation_mentions_for_api(
            &root,
            "conv_current",
            "请结合 @[架构评审](chat:conv_arch) @[自己](chat:conv_current) @[已删](chat:conv_missing) 输出结论",
            "请结合 @[架构评审](chat:conv_arch) @[自己](chat:conv_current) @[已删](chat:conv_missing) 输出结论",
        );

        assert!(expanded.contains("<kivio_referenced_conversations>"));
        assert!(expanded.contains("id=\"conv_arch\" title=\"架构评审\""));
        assert!(expanded.contains("建议主存储采用 SQLite"));
        assert!(!expanded.contains("id=\"conv_current\""));
        assert!(expanded.contains("id=\"conv_missing\" title=\"已删\" status=\"unavailable\""));

        let stripped = strip_referenced_conversations_block(&expanded);
        assert!(!stripped.contains("<kivio_referenced_conversations>"));
        assert!(stripped.contains("输出结论"));
    }

    #[test]
    fn truncates_long_conversation_keeping_opening_and_recent_turns() {
        let long_mid = "中".repeat(3_500);
        let conv = make_conversation(
            "conv_long",
            "长对话",
            vec![
                ("user", "最初的目标：重构支付网关"),
                ("assistant", &long_mid),
                ("user", &long_mid),
                ("assistant", &long_mid),
                ("user", &long_mid),
                ("assistant", "最终决定：先落地幂等键和补偿队列。"),
            ],
        );
        let formatted = format_referenced_conversation(&conv, "长对话", 4_500);
        assert!(formatted.contains("最初的目标：重构支付网关"));
        assert!(formatted.contains("omitted; use kivio_thread_read"));
        assert!(formatted.contains("最终决定：先落地幂等键和补偿队列。"));
    }
}
