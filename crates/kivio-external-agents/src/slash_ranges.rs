//! Slash-command token boundary scanner shared by external CLI dispatch and Codex goal detection.

use std::ops::Range;

fn cjk_script(c: char) -> bool {
    matches!(
        c,
        '\u{3400}'..='\u{9fff}'
            | '\u{f900}'..='\u{faff}'
            | '\u{3040}'..='\u{30ff}'
            | '\u{ac00}'..='\u{d7af}'
    )
}

fn boundary(c: char) -> bool {
    c.is_whitespace()
        || cjk_script(c)
        || matches!(
            c,
            '，' | '。' | '！' | '？' | '；' | '：' | '（' | '）' | '【' | '】'
        )
}

fn peer_envelope_closing_tag(rest: &str) -> Option<&'static str> {
    for (open, close) in [
        ("<peer_bot_message", "</peer_bot_message>"),
        ("<peer_bot_reply", "</peer_bot_reply>"),
        ("<delegated_task_result", "</delegated_task_result>"),
    ] {
        if rest.starts_with(open)
            && rest[open.len()..]
                .chars()
                .next()
                .is_some_and(|c| c.is_whitespace() || c == '>')
        {
            return Some(close);
        }
    }
    None
}

pub fn command_ranges(content: &str) -> Vec<Range<usize>> {
    let mut ranges = Vec::new();
    let bytes = content.as_bytes();
    let mut fence = 0;
    let mut i = 0;
    while i < bytes.len() {
        let rest = &content[i..];
        if (i == 0 || bytes[i - 1] == b'\n') && rest.starts_with("Delegated task ") {
            i += rest.find('\n').unwrap_or(rest.len());
            continue;
        }
        if fence == 0 || rest.starts_with("<delegated_task_result") {
            if let Some(close) = peer_envelope_closing_tag(rest) {
                match rest.find(close) {
                    Some(offset) => i += offset + close.len(),
                    None => break,
                }
                continue;
            }
        }
        if bytes[i] == b'`' {
            let start = i;
            while i < bytes.len() && bytes[i] == b'`' {
                i += 1;
            }
            let count = i - start;
            if fence == 0 {
                fence = count;
            } else if fence == count {
                fence = 0;
            }
            continue;
        }
        let c = content[i..].chars().next().unwrap();
        let previous = content[..i].chars().next_back();
        if fence != 0 || c != '/' || previous.is_some_and(|c| !boundary(c)) {
            i += c.len_utf8();
            continue;
        }
        let start = i;
        i += 1;
        while i < bytes.len()
            && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'_' | b':' | b'-'))
        {
            i += 1;
        }
        if i == start + 1
            || bytes
                .get(i)
                .is_some_and(|b| matches!(b, b'/' | b'.' | b'\\'))
        {
            continue;
        }
        if previous.is_some_and(cjk_script) && bytes[start + 1].is_ascii_uppercase() {
            continue;
        }
        let line_prefix = content[..start]
            .rsplit('\n')
            .next()
            .unwrap_or_default()
            .trim_start();
        if line_prefix.starts_with('>')
            || line_prefix.starts_with("[工作会话协同请求 · ")
            || line_prefix.starts_with("[工作会话咨询回执 · ")
            || line_prefix.starts_with("[跨设备 Bot 协作回执 · ")
            || line_prefix.starts_with("[Kivio: the agent in thread ")
        {
            continue;
        }
        ranges.push(start..i);
    }
    ranges
}
