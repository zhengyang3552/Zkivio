//! Group room lexical `@mention` parsing, unaddressed span blanking, `/compact` detection,
//! and UTF-8 byte-bounded incremental room history formatting.

use serde::{Deserialize, Serialize};

pub use kivio_host_core::shell::{is_bot_group_seat_conversation_id, BOT_GROUP_SEAT_CONV_PREFIX};
pub const BOT_GROUP_ROOM_PREFIX: &str = "bgr_";
pub const BOT_GROUP_THREAD_PREFIX: &str = "bgt_";
pub const BOT_GROUP_OP_PREFIX: &str = "bgt_op_";

/// Maximum consecutive automatic inter-bot hops (`@Name` handoffs or in-group `bot_send` asks)
/// permitted under a single human post before pausing with a clickable "Continue" fuse card.
pub const MAX_AUTO_HOPS: u32 = 6;

/// `OrchestrationQueue` limits queued prompts to 16,384 UTF-8 bytes.
/// Keep assembled group turn prompts safely below that ceiling.
pub const MAX_GROUP_PROMPT_UTF8_BYTES: usize = 15_600;
pub const MAX_SINGLE_REPLY_CONTEXT_BYTES: usize = 5_600;

pub fn is_bot_group_operation_id(id: &str) -> bool {
    id.trim().starts_with(BOT_GROUP_OP_PREFIX)
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum BotGroupReplyMode {
    #[serde(rename_all = "camelCase")]
    Bot {
        bot_id: String,
    },
    All,
    Mentions,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamedMember {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MentionMatch {
    Member(String),
    Everyone,
    Ambiguous(Vec<String>),
    Unknown(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedGroupMention {
    pub byte_start: usize,
    pub byte_end: usize,
    pub leading: bool,
    pub kind: MentionMatch,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnerPostReach {
    pub target_bot_ids: Vec<String>,
    pub addressed_explicitly: bool,
    /// `Some(None)` for bare `/compact`; `Some(Some(instructions))` for `/compact <instructions>`.
    pub compact_command: Option<Option<String>>,
}

const BROADCAST_TOKENS: &[&str] = &["everyone", "所有人", "全体成员", "all"];

fn blank_range(bytes: &mut [u8], start: usize, end: usize) {
    let limit = end.min(bytes.len());
    for b in &mut bytes[start..limit] {
        if *b != b'\n' && *b != b'\r' {
            *b = b' ';
        }
    }
}

/// Replaces unaddressed spans (quoted room history, Markdown code blocks/inline code, blockquotes,
/// double-quoted literals, `@/path` file references, and URL/email-embedded `@`) with ASCII spaces
/// while preserving exact byte offsets and line breaks.
pub fn blank_unaddressed_spans(text: &str, include_code_and_blockquotes: bool) -> String {
    let mut out = text.as_bytes().to_vec();
    let raw = text;

    // 1. Blank `<quoted_room_history>...</quoted_room_history>`
    let open_tag = "<quoted_room_history>";
    let close_tag = "</quoted_room_history>";
    let mut search_from = 0;
    while let Some(rel) = raw[search_from..].find(open_tag) {
        let start = search_from + rel;
        let after_open = start + open_tag.len();
        let end = raw[after_open..]
            .find(close_tag)
            .map(|c| after_open + c + close_tag.len())
            .unwrap_or(raw.len());
        blank_range(&mut out, start, end);
        search_from = end;
    }

    if include_code_and_blockquotes {
        // 2. Fenced code blocks ``` or ~~~ and line blockquotes `> ...`
        let mut idx = 0;
        let mut active_fence: Option<&str> = None;
        for line in raw.split_inclusive('\n') {
            let line_start = idx;
            let line_end = idx + line.len();
            idx = line_end;
            let trimmed = line.trim_start_matches([' ', '\t']);
            if let Some(fence) = active_fence {
                blank_range(&mut out, line_start, line_end);
                if trimmed.starts_with(fence) {
                    active_fence = None;
                }
                continue;
            }
            if trimmed.starts_with("```") {
                active_fence = Some("```");
                blank_range(&mut out, line_start, line_end);
                continue;
            }
            if trimmed.starts_with("~~~") {
                active_fence = Some("~~~");
                blank_range(&mut out, line_start, line_end);
                continue;
            }
            if trimmed.starts_with('>') {
                blank_range(&mut out, line_start, line_end);
            }
        }
    }

    // 3. Left-to-right pass over remaining unblanked text for inline code `` `...` ``,
    //    quoted strings `"..."` / `“...”`, and `@/path` / `@~/path` / `@./path` file references.
    let snapshot = String::from_utf8(out.clone()).unwrap_or_else(|_| text.to_string());
    let chars: Vec<(usize, char)> = snapshot.char_indices().collect();
    let mut i = 0;
    while i < chars.len() {
        let (pos, ch) = chars[i];
        if include_code_and_blockquotes && ch == '`' {
            let mut j = i + 1;
            let mut close = None;
            while j < chars.len() {
                if chars[j].1 == '\n' {
                    break;
                }
                if chars[j].1 == '`' {
                    close = Some(chars[j].0 + 1);
                    break;
                }
                j += 1;
            }
            if let Some(end_byte) = close {
                blank_range(&mut out, pos, end_byte);
                i = j + 1;
                continue;
            }
        } else if ch == '"' {
            let mut j = i + 1;
            let mut close = None;
            while j < chars.len() {
                if chars[j].1 == '\n' {
                    break;
                }
                if chars[j].1 == '"' {
                    close = Some(chars[j].0 + 1);
                    break;
                }
                j += 1;
            }
            if let Some(end_byte) = close {
                blank_range(&mut out, pos, end_byte);
                i = j + 1;
                continue;
            }
        } else if ch == '\u{201c}' {
            let mut j = i + 1;
            let mut close = None;
            while j < chars.len() {
                if chars[j].1 == '\u{201d}' {
                    close = Some(chars[j].0 + '\u{201d}'.len_utf8());
                    break;
                }
                j += 1;
            }
            if let Some(end_byte) = close {
                blank_range(&mut out, pos, end_byte);
                i = j + 1;
                continue;
            }
        } else if ch == '@' {
            let rest = &snapshot[pos + 1..];
            let is_file_ref = rest.starts_with('/')
                || rest.starts_with("~/")
                || rest.starts_with("./")
                || rest.starts_with("../")
                || rest.starts_with('\\')
                || (rest.len() >= 3
                    && rest.as_bytes()[0].is_ascii_alphabetic()
                    && rest.as_bytes()[1] == b':'
                    && matches!(rest.as_bytes()[2], b'/' | b'\\'));
            if is_file_ref {
                let span_len = rest.find(char::is_whitespace).unwrap_or(rest.len());
                blank_range(&mut out, pos, pos + 1 + span_len);
                while i < chars.len() && chars[i].0 < pos + 1 + span_len {
                    i += 1;
                }
                continue;
            }
        }
        i += 1;
    }

    String::from_utf8(out).unwrap_or_else(|_| text.to_string())
}

fn is_mention_prefix_boundary(prev: Option<char>) -> bool {
    match prev {
        None => true,
        Some(c) => !c.is_alphanumeric() && !matches!(c, '_' | '.' | '@' | '/' | '=' | '#'),
    }
}

fn is_strong_end(after: &str, reply_mode: bool) -> bool {
    let Some(first) = after.chars().next() else {
        return true;
    };
    if reply_mode {
        return !first.is_alphanumeric() && first != '_';
    }
    if first.is_whitespace() || matches!(first, ',' | ':' | ';' | '!' | '?' | ')') {
        return true;
    }
    if first == '.' {
        let next = after[first.len_utf8()..].chars().next();
        return next.is_none_or(char::is_whitespace);
    }
    false
}

fn is_cjk_or_fullwidth_glued_end(after: &str) -> bool {
    let Some(c) = after.chars().next() else {
        return false;
    };
    matches!(
        c,
        '\u{FF0C}'
            | '\u{3001}'
            | '\u{3002}'
            | '\u{FF1A}'
            | '\u{FF1B}'
            | '\u{FF01}'
            | '\u{FF1F}'
            | '\u{FF09}'
            | '\u{3040}'..='\u{30FF}'
            | '\u{3400}'..='\u{4DBF}'
            | '\u{4E00}'..='\u{9FFF}'
            | '\u{AC00}'..='\u{D7AF}'
    )
}

fn is_leading_gap(gap: &str) -> bool {
    gap.chars().all(|c| {
        c.is_whitespace()
            || matches!(
                c,
                ',' | ':'
                    | '!'
                    | '?'
                    | '\u{FF0C}'
                    | '\u{3001}'
                    | '\u{FF1A}'
                    | '\u{FF01}'
                    | '\u{FF1F}'
            )
    })
}

fn starts_with_folded(haystack: &str, needle: &str) -> Option<usize> {
    let needle_chars: Vec<char> = needle.chars().flat_map(char::to_lowercase).collect();
    if needle_chars.is_empty() {
        return None;
    }
    let mut matched = 0usize;
    for (byte_idx, ch) in haystack.char_indices() {
        for lower in ch.to_lowercase() {
            if matched >= needle_chars.len() || needle_chars[matched] != lower {
                return None;
            }
            matched += 1;
        }
        if matched == needle_chars.len() {
            return Some(byte_idx + ch.len_utf8());
        }
    }
    None
}

pub fn parse_group_mentions(
    raw_text: &str,
    members: &[NamedMember],
    allow_everyone: bool,
    is_bot_reply: bool,
) -> Vec<ParsedGroupMention> {
    let masked = blank_unaddressed_spans(raw_text, true);
    let mut mentions: Vec<ParsedGroupMention> = Vec::new();
    let mut leading_end: Option<usize> = Some(0);

    let char_indices: Vec<(usize, char)> = masked.char_indices().collect();
    for (idx, &(byte_start, ch)) in char_indices.iter().enumerate() {
        if ch != '@' {
            continue;
        }
        let prev_end = mentions.last().map(|m| m.byte_end);
        if prev_end.is_some_and(|end| byte_start < end) {
            continue;
        }
        let prev_char = if idx > 0 {
            let (p_pos, p_ch) = char_indices[idx - 1];
            if prev_end == Some(byte_start) {
                None
            } else {
                let _ = p_pos;
                Some(p_ch)
            }
        } else {
            None
        };
        if !is_mention_prefix_boundary(prev_char) {
            continue;
        }

        let leading = leading_end.is_some_and(|end| is_leading_gap(&masked[end..byte_start]));
        let rest = &masked[byte_start + 1..];

        let mut longest_spelled = 0usize;
        let mut strong_len: Option<usize> = None;
        let mut strong_ids: Vec<String> = Vec::new();
        let mut glued_len: Option<usize> = None;
        let mut glued_ids: Vec<String> = Vec::new();

        for member in members {
            let name = member.name.trim();
            let Some(consumed) = starts_with_folded(rest, name) else {
                continue;
            };
            longest_spelled = longest_spelled.max(consumed);
            let after = &rest[consumed..];
            if is_strong_end(after, is_bot_reply) {
                match strong_len {
                    None => {
                        strong_len = Some(consumed);
                        strong_ids.push(member.id.clone());
                    }
                    Some(cur) if consumed > cur => {
                        strong_len = Some(consumed);
                        strong_ids.clear();
                        strong_ids.push(member.id.clone());
                    }
                    Some(cur) if consumed == cur && !strong_ids.contains(&member.id) => {
                        strong_ids.push(member.id.clone());
                    }
                    _ => {}
                }
            } else if consumed >= longest_spelled && is_cjk_or_fullwidth_glued_end(after) {
                match glued_len {
                    None => {
                        glued_len = Some(consumed);
                        glued_ids.push(member.id.clone());
                    }
                    Some(cur) if consumed > cur => {
                        glued_len = Some(consumed);
                        glued_ids.clear();
                        glued_ids.push(member.id.clone());
                    }
                    Some(cur) if consumed == cur && !glued_ids.contains(&member.id) => {
                        glued_ids.push(member.id.clone());
                    }
                    _ => {}
                }
            }
        }

        let (best_len, best_ids) = if glued_len == Some(longest_spelled) && longest_spelled > 0 {
            (glued_len, glued_ids)
        } else {
            (strong_len, strong_ids)
        };

        let mut broadcast_len: Option<usize> = None;
        if allow_everyone {
            for token in BROADCAST_TOKENS {
                if let Some(consumed) = starts_with_folded(rest, token) {
                    let after = &rest[consumed..];
                    if is_strong_end(after, is_bot_reply)
                        || (consumed >= longest_spelled && is_cjk_or_fullwidth_glued_end(after))
                    {
                        broadcast_len = Some(broadcast_len.map_or(consumed, |c| c.max(consumed)));
                    }
                }
            }
        }

        let mention = if let (Some(b_len), None) = (broadcast_len, best_len) {
            ParsedGroupMention {
                byte_start,
                byte_end: byte_start + 1 + b_len,
                leading,
                kind: MentionMatch::Everyone,
            }
        } else if let Some(m_len) = best_len {
            let clash_with_broadcast = broadcast_len == Some(m_len);
            let kind = if best_ids.len() > 1 || clash_with_broadcast {
                MentionMatch::Ambiguous(best_ids)
            } else {
                MentionMatch::Member(best_ids.into_iter().next().unwrap())
            };
            ParsedGroupMention {
                byte_start,
                byte_end: byte_start + 1 + m_len,
                leading,
                kind,
            }
        } else {
            let token_len = rest
                .find(|c: char| c.is_whitespace() || c == '@')
                .unwrap_or(rest.len());
            let unknown_word = raw_text[byte_start + 1..byte_start + 1 + token_len]
                .trim_end_matches([',', ':', ';', '!', '?', ')', '，', '、', '：', '！', '？'])
                .to_string();
            ParsedGroupMention {
                byte_start,
                byte_end: byte_start + 1 + token_len,
                leading,
                kind: MentionMatch::Unknown(unknown_word),
            }
        };

        leading_end = if mention.leading {
            Some(mention.byte_end)
        } else {
            None
        };
        mentions.push(mention);
    }

    mentions
}

fn detect_compact_command(
    raw_text: &str,
    mentions: &[ParsedGroupMention],
) -> Option<(usize, Option<String>)> {
    let mut cursor = 0usize;
    let skip_separators = |from: usize| -> usize {
        let mut idx = from;
        for (rel, ch) in raw_text[from..].char_indices() {
            if ch.is_whitespace()
                || matches!(
                    ch,
                    ',' | ':'
                        | '!'
                        | '?'
                        | '\u{FF0C}'
                        | '\u{3001}'
                        | '\u{FF1A}'
                        | '\u{FF01}'
                        | '\u{FF1F}'
                )
            {
                idx = from + rel + ch.len_utf8();
            } else {
                break;
            }
        }
        idx
    };

    cursor = skip_separators(cursor);
    for m in mentions {
        if m.byte_start == cursor && !matches!(m.kind, MentionMatch::Unknown(_)) {
            cursor = skip_separators(m.byte_end);
        }
    }

    let tail = &raw_text[cursor..];
    let after_cmd = tail.strip_prefix("/compact")?;
    if let Some(first) = after_cmd.chars().next() {
        if !first.is_whitespace() {
            return None;
        }
    }
    let instructions = after_cmd.trim();
    Some((
        cursor,
        (!instructions.is_empty()).then(|| instructions.to_string()),
    ))
}

pub fn resolve_owner_post_reach(
    text: &str,
    members: &[NamedMember],
    reply_mode: &BotGroupReplyMode,
) -> Result<OwnerPostReach, String> {
    if members.is_empty() {
        return Err("当前群聊还没有任何在席成员".into());
    }
    let all_mentions = parse_group_mentions(text, members, true, false);
    let compact = detect_compact_command(text, &all_mentions);
    let cutoff = compact.as_ref().map_or(usize::MAX, |(at, _)| *at);

    let effective: Vec<&ParsedGroupMention> = all_mentions
        .iter()
        .filter(|m| m.byte_start < cutoff)
        .collect();

    for m in &effective {
        match &m.kind {
            MentionMatch::Ambiguous(_) => {
                return Err("群内存在重名或歧义的 @提及，请先调整成员名称".into());
            }
            MentionMatch::Unknown(word) if m.leading => {
                let display = if word.is_empty() { "@" } else { word.as_str() };
                return Err(format!("群内没有名为「{display}」的数字员工"));
            }
            _ => {}
        }
    }

    let mut targets: Vec<String> = Vec::new();
    for m in &effective {
        match &m.kind {
            MentionMatch::Member(id) => {
                if !targets.contains(id) {
                    targets.push(id.clone());
                }
            }
            MentionMatch::Everyone => {
                for member in members {
                    if !targets.contains(&member.id) {
                        targets.push(member.id.clone());
                    }
                }
            }
            _ => {}
        }
    }

    if !targets.is_empty() {
        return Ok(OwnerPostReach {
            target_bot_ids: targets,
            addressed_explicitly: true,
            compact_command: compact.map(|(_, inst)| inst),
        });
    }

    let fallback = match reply_mode {
        BotGroupReplyMode::All => members.iter().map(|m| m.id.clone()).collect(),
        BotGroupReplyMode::Bot { bot_id } => {
            if members.iter().any(|m| &m.id == bot_id) {
                vec![bot_id.clone()]
            } else {
                return Err(
                    "当前群默认回复的数字员工已不在群内，请切换默认回复策略或使用 @点名".into(),
                );
            }
        }
        BotGroupReplyMode::Mentions => Vec::new(),
    };

    Ok(OwnerPostReach {
        target_bot_ids: fallback,
        addressed_explicitly: false,
        compact_command: compact.map(|(_, inst)| inst),
    })
}

/// Extracts ordered, deduplicated `(bot_id, first_byte_offset)` handoff targets from a Bot's
/// completed reply prose, ignoring `@everyone`, self-mentions, and members already mailed via `bot_send`.
pub fn extract_bot_reply_handoffs(
    reply_text: &str,
    members: &[NamedMember],
    speaker_bot_id: &str,
    already_mailed: &[String],
) -> Vec<(String, usize)> {
    let mentions = parse_group_mentions(reply_text, members, false, true);
    let mut result: Vec<(String, usize)> = Vec::new();
    for m in mentions {
        if let MentionMatch::Member(id) = m.kind {
            if id != speaker_bot_id
                && !already_mailed.iter().any(|mailed| mailed == &id)
                && !result.iter().any(|(existing, _)| existing == &id)
            {
                result.push((id, m.byte_start));
            }
        }
    }
    result
}

/// UTF-8 safe tail truncation by byte budget, never splitting multi-byte codepoints.
pub fn truncate_utf8_tail(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_string();
    }
    if max_bytes <= 4 {
        return String::new();
    }
    let target = text.len().saturating_sub(max_bytes - 3);
    let mut start = target;
    while start < text.len() && !text.is_char_boundary(start) {
        start += 1;
    }
    format!("…{}", &text[start..])
}

/// UTF-8 safe head truncation by byte budget, never splitting multi-byte codepoints.
pub fn truncate_utf8_head(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_string();
    }
    if max_bytes <= 4 {
        return String::new();
    }
    let mut end = max_bytes - 3;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &text[..end])
}

/// Excerpts around `focus_byte` so a woken member always sees the paragraph that `@`-named it.
pub fn excerpt_around_byte(text: &str, focus_byte: usize, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_string();
    }
    let half_before = (max_bytes / 4).max(120);
    let mut from = focus_byte.saturating_sub(half_before);
    while from < text.len() && !text.is_char_boundary(from) {
        from += 1;
    }
    let budget = max_bytes.saturating_sub(6);
    let mut to = (from + budget).min(text.len());
    while to > from && !text.is_char_boundary(to) {
        to -= 1;
    }
    let prefix = if from > 0 { "…" } else { "" };
    let suffix = if to < text.len() { "…" } else { "" };
    format!("{prefix}{}{suffix}", &text[from..to])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roster() -> Vec<NamedMember> {
        vec![
            NamedMember {
                id: "bot_a".into(),
                name: "小萌".into(),
            },
            NamedMember {
                id: "bot_b".into(),
                name: "邮件管家".into(),
            },
            NamedMember {
                id: "bot_c".into(),
                name: "Sage".into(),
            },
            NamedMember {
                id: "bot_d".into(),
                name: "Sage Reviewer".into(),
            },
        ]
    }

    #[test]
    fn parses_cjk_glued_and_longest_member_names() {
        let members = roster();
        let reach = resolve_owner_post_reach(
            "@小萌，先写提纲；然后让 @邮件管家帮我核对收件箱，再请 @Sage Reviewer 看代码",
            &members,
            &BotGroupReplyMode::Mentions,
        )
        .unwrap();
        assert!(reach.addressed_explicitly);
        assert_eq!(reach.target_bot_ids, vec!["bot_a", "bot_b", "bot_d"]);
    }

    #[test]
    fn ignores_mentions_inside_code_quotes_paths_and_history() {
        let members = roster();
        let reply =
            "我看了 `@邮件管家` 的配置和 \"@小萌\" 的说明，以及文件 @/Users/test/@Sage/a.rs。\n\
                     ```ts\n// @Sage Reviewer\n```\n\
                     > @邮件管家 这是引用\n\
                     <quoted_room_history>{\"text\":\"@小萌\"}</quoted_room_history>\n\
                     接下来请 @Sage 跟进验证。";
        let handoffs = extract_bot_reply_handoffs(reply, &members, "bot_a", &[]);
        assert_eq!(handoffs.len(), 1);
        assert_eq!(handoffs[0].0, "bot_c");
    }

    #[test]
    fn rejects_unknown_leading_mention_but_allows_mid_sentence_handle() {
        let members = roster();
        let err =
            resolve_owner_post_reach("@不存在的员工 帮我看下", &members, &BotGroupReplyMode::All)
                .unwrap_err();
        assert!(err.contains("不存在的员工"));

        let ok = resolve_owner_post_reach(
            "请查看官方账号 @openai 的公告",
            &members,
            &BotGroupReplyMode::Bot {
                bot_id: "bot_a".into(),
            },
        )
        .unwrap();
        assert_eq!(ok.target_bot_ids, vec!["bot_a"]);
    }

    #[test]
    fn supports_broadcast_for_human_but_ignores_in_bot_reply() {
        let members = roster();
        let reach = resolve_owner_post_reach(
            "@全体成员 报一下进度",
            &members,
            &BotGroupReplyMode::Mentions,
        )
        .unwrap();
        assert_eq!(reach.target_bot_ids.len(), 4);

        let handoffs =
            extract_bot_reply_handoffs("@everyone @全体成员 大家都看下", &members, "bot_a", &[]);
        assert!(handoffs.is_empty());
    }

    #[test]
    fn parses_targeted_and_room_compact_commands() {
        let members = roster();
        let targeted = resolve_owner_post_reach(
            "@小萌 @Sage /compact 保留接口契约结论",
            &members,
            &BotGroupReplyMode::All,
        )
        .unwrap();
        assert_eq!(targeted.target_bot_ids, vec!["bot_a", "bot_c"]);
        assert_eq!(
            targeted.compact_command,
            Some(Some("保留接口契约结论".to_string()))
        );
    }
}
