//! Parse DeepSeek-style DSML tool markup that some providers emit in `content`
//! instead of OpenAI `tool_calls`.

use serde_json::{Map, Value};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedDsmlCall {
    pub name: String,
    pub arguments: Map<String, Value>,
}

const OPEN_PREFIXES: &[&str] = &["<|dsml|", "<||dsml||", "<｜dsml｜", "<｜｜dsml｜｜"];
const CLOSE_PREFIXES: &[&str] = &["</|dsml|", "</||dsml||", "</｜dsml｜", "</｜｜dsml｜｜"];

fn find_dsml_tag(
    content: &str,
    from: usize,
    prefixes: &[&str],
    tag: &str,
) -> Option<(usize, usize)> {
    let tail = content.get(from..)?;
    let mut best: Option<(usize, usize)> = None;
    for prefix in prefixes {
        let mut offset = 0usize;
        while offset < tail.len() {
            let Some(lt_rel) = tail[offset..].find('<') else {
                break;
            };
            let candidate_rel = offset + lt_rel;
            let candidate = &tail[candidate_rel..];
            if candidate.len() >= prefix.len() + tag.len()
                && candidate
                    .get(..prefix.len())
                    .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
                && candidate
                    .get(prefix.len()..prefix.len() + tag.len())
                    .is_some_and(|head| head.eq_ignore_ascii_case(tag))
            {
                let after = candidate.as_bytes().get(prefix.len() + tag.len()).copied();
                if matches!(after, None | Some(b'>' | b' ' | b'\t' | b'\r' | b'\n')) {
                    let hit = (from + candidate_rel, prefix.len() + tag.len());
                    if best.is_none_or(|current| hit.0 < current.0) {
                        best = Some(hit);
                    }
                    break;
                }
            }
            offset = candidate_rel + 1;
        }
    }
    best
}

fn first_dsml_wrapper_or_invoke(
    content: &str,
    from: usize,
) -> Option<(usize, &'static str, usize)> {
    ["tool_calls", "function_calls", "calls", "invoke"]
        .into_iter()
        .filter_map(|tag| {
            find_dsml_tag(content, from, OPEN_PREFIXES, tag)
                .map(|(start, head_len)| (start, tag, head_len))
        })
        .min_by_key(|(start, _, _)| *start)
}

pub fn contains_dsml_tool_markup(content: &str) -> bool {
    find_dsml_tag(content, 0, OPEN_PREFIXES, "invoke").is_some()
        || find_dsml_tag(content, 0, OPEN_PREFIXES, "tool_calls").is_some()
        || find_dsml_tag(content, 0, OPEN_PREFIXES, "function_calls").is_some()
}

pub fn strip_dsml_tool_markup(content: &str) -> String {
    if !contains_dsml_tool_markup(content) {
        return content.to_string();
    }
    let mut out = String::new();
    let mut cursor = 0usize;
    while let Some((start, tag, head_len)) = first_dsml_wrapper_or_invoke(content, cursor) {
        let piece = content[cursor..start].trim();
        if !piece.is_empty() {
            if !out.is_empty() {
                out.push_str("\n\n");
            }
            out.push_str(piece);
        }
        let close = find_dsml_tag(content, start + head_len, CLOSE_PREFIXES, tag)
            .and_then(|(close_start, close_head)| {
                content[close_start + close_head..]
                    .find('>')
                    .map(|gt| close_start + close_head + gt + 1)
            })
            .unwrap_or(content.len());
        cursor = close;
    }
    let tail = content[cursor.min(content.len())..].trim();
    if !tail.is_empty() {
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        out.push_str(tail);
    }
    out.trim().to_string()
}

pub fn extract_dsml_tool_calls(content: &str) -> Vec<ParsedDsmlCall> {
    if !contains_dsml_tool_markup(content) {
        return Vec::new();
    }
    let mut calls = Vec::new();
    let mut search_from = 0usize;
    while let Some((invoke_start, head_len)) =
        find_dsml_tag(content, search_from, OPEN_PREFIXES, "invoke")
    {
        let after_head = &content[invoke_start + head_len..];
        let Some(open_gt) = after_head.find('>') else {
            break;
        };
        let open_attrs = &after_head[..open_gt];
        let body_start = invoke_start + head_len + open_gt + 1;
        let Some(tool_name) = parse_quoted_attr(open_attrs, "name").filter(|name| !name.is_empty())
        else {
            search_from = body_start;
            continue;
        };
        let (body_end, next_from) = if let Some((close_start, close_head)) =
            find_dsml_tag(content, body_start, CLOSE_PREFIXES, "invoke")
        {
            let next = content[close_start + close_head..]
                .find('>')
                .map(|gt| close_start + close_head + gt + 1)
                .unwrap_or(content.len());
            (close_start, next)
        } else {
            (content.len(), content.len())
        };
        let arguments = parse_parameters(&content[body_start..body_end]);
        calls.push(ParsedDsmlCall {
            name: tool_name,
            arguments,
        });
        search_from = next_from;
    }
    calls
}

fn parse_quoted_attr(slice: &str, attr: &str) -> Option<String> {
    let lower = slice.to_ascii_lowercase();
    let needle = format!("{attr}=\"");
    let start = lower.find(&needle)? + needle.len();
    let rest = &slice[start..];
    let end = rest.find('"')?;
    Some(rest[..end].trim().to_string())
}

fn parse_parameters(block: &str) -> Map<String, Value> {
    let mut args = Map::new();
    let mut from = 0usize;
    while let Some((param_start, head_len)) = find_dsml_tag(block, from, OPEN_PREFIXES, "parameter")
    {
        let after_head = &block[param_start + head_len..];
        let Some(open_gt) = after_head.find('>') else {
            break;
        };
        let open_attrs = &after_head[..open_gt];
        let val_start = param_start + head_len + open_gt + 1;
        let Some(param_name) =
            parse_quoted_attr(open_attrs, "name").filter(|name| !name.is_empty())
        else {
            from = val_start;
            continue;
        };
        let is_non_string = parse_quoted_attr(open_attrs, "string")
            .is_some_and(|flag| flag.eq_ignore_ascii_case("false"));
        let (val_end, next_from) = if let Some((close_start, close_head)) =
            find_dsml_tag(block, val_start, CLOSE_PREFIXES, "parameter")
        {
            let next = block[close_start + close_head..]
                .find('>')
                .map(|gt| close_start + close_head + gt + 1)
                .unwrap_or(block.len());
            (close_start, next)
        } else {
            (block.len(), block.len())
        };
        let raw_val = &block[val_start..val_end];
        let trimmed = raw_val.trim();
        let parsed_value = if is_non_string {
            serde_json::from_str::<Value>(trimmed)
                .unwrap_or_else(|_| Value::String(trimmed.to_string()))
        } else if param_name == "args" {
            serde_json::from_str::<Value>(trimmed)
                .unwrap_or_else(|_| Value::String(trimmed.to_string()))
        } else if param_name.ends_with("_json")
            || trimmed.starts_with('{')
            || trimmed.starts_with('[')
        {
            if let Ok(parsed) = serde_json::from_str::<Value>(trimmed) {
                let key = param_name.trim_end_matches("_json").to_string();
                args.insert(key, parsed);
                from = next_from;
                continue;
            } else {
                Value::String(trimmed.to_string())
            }
        } else {
            Value::String(trimmed.to_string())
        };
        args.insert(param_name, parsed_value);
        from = next_from;
    }
    args
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = concat!(
        "<|DSML|tool_calls><|DSML|invoke name=\"bash\">",
        "<|DSML|parameter name=\"cwd\" string=\"false\">",
        r#""/tmp""#,
        "</|DSML|parameter>",
        "<|DSML|parameter name=\"command\" string=\"true\">echo 1</|DSML|parameter>",
        "</|DSML|invoke></|DSML|tool_calls>",
    );

    #[test]
    fn extracts_multi_param_tool_from_dsml() {
        let calls = extract_dsml_tool_calls(SAMPLE);
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].name, "bash");
        assert_eq!(
            calls[0].arguments.get("command").and_then(|v| v.as_str()),
            Some("echo 1")
        );
        assert_eq!(
            calls[0].arguments.get("cwd").and_then(|v| v.as_str()),
            Some("/tmp")
        );
    }

    #[test]
    fn strip_removes_dsml_markup() {
        let stripped = strip_dsml_tool_markup(&format!("hello {SAMPLE}"));
        assert_eq!(stripped, "hello");
    }

    #[test]
    fn extracts_fullwidth_dsml_delimiters() {
        const FULLWIDTH: &str = concat!(
            "<｜｜DSML｜｜tool_calls><｜｜DSML｜｜invoke name=\"skill\">",
            "<｜｜DSML｜｜parameter name=\"name\" string=\"true\">pdf</｜｜DSML｜｜parameter>",
            "</｜｜DSML｜｜invoke></｜｜DSML｜｜tool_calls>",
        );
        let calls = extract_dsml_tool_calls(FULLWIDTH);
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].name, "skill");
    }

    #[test]
    fn plain_prose_mentioning_dsml_and_invoke_never_forges_tools_or_strips_html() {
        let prose =
            "DeepSeek uses DSML to invoke tools; for example <input name=\"bash\" value=\"1\">.";
        assert!(!contains_dsml_tool_markup(prose));
        assert!(extract_dsml_tool_calls(prose).is_empty());
        assert_eq!(strip_dsml_tool_markup(prose), prose);
    }

    #[test]
    fn html_inside_parameter_value_and_typed_non_string_values_stay_intact() {
        let raw = concat!(
            "<｜DSML｜function_calls><｜DSML｜invoke name=\"html_render\">",
            "<｜DSML｜parameter name=\"html\" string=\"true\"><div>hello</div><span>world</span></｜DSML｜parameter>",
            "<｜DSML｜parameter name=\"height\" string=\"false\">420</｜DSML｜parameter>",
            "</｜DSML｜invoke></｜DSML｜function_calls>",
        );
        let calls = extract_dsml_tool_calls(raw);
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].name, "html_render");
        assert_eq!(
            calls[0].arguments.get("html").and_then(|v| v.as_str()),
            Some("<div>hello</div><span>world</span>")
        );
        assert_eq!(
            calls[0].arguments.get("height").and_then(|v| v.as_u64()),
            Some(420)
        );
    }
}
