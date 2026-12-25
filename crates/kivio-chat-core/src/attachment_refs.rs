//! Pure conversation attachment reference scanning and orphan classification helpers.

use std::collections::HashSet;
use std::path::Path;

use kivio_agent_sdk::model::types::MessagePart;
use kivio_host_core::chat_types::ToolCallRecord;

use crate::types::Conversation;

const HTML_RENDER_TOOL: &str = "html_render";
const GC_MANAGED_ATTACHMENT_PREFIXES: &[&str] = &["msgimg-", "artifact-"];

fn is_gc_managed_html_render(name: &str) -> bool {
    name.strip_suffix(".html")
        .is_some_and(crate::util::is_valid_render_attachment_id)
}

fn is_gc_managed_turn_diff(name: &str) -> bool {
    name.strip_suffix(".patch")
        .is_some_and(crate::turn_diff::is_valid_turn_diff_id)
}

fn is_gc_managed_attachment(name: &str) -> bool {
    GC_MANAGED_ATTACHMENT_PREFIXES
        .iter()
        .any(|prefix| name.starts_with(prefix))
        || is_gc_managed_html_render(name)
        || is_gc_managed_turn_diff(name)
}

/// Collect GC-managed attachment filenames in `attachment_dir` that are not referenced by any message.
///
/// Invariant: if the validated reference set is empty (and `allow_empty_render` is false),
/// returns empty so an incomplete conversation snapshot can never wipe the directory.
pub fn unreferenced_attachment_names(
    attachment_dir: &Path,
    files_on_disk: &[String],
    referenced: &HashSet<String>,
) -> Vec<String> {
    unreferenced_attachment_names_inner(attachment_dir, files_on_disk, referenced, false)
}

pub fn unreferenced_attachment_names_inner(
    attachment_dir: &Path,
    files_on_disk: &[String],
    referenced: &HashSet<String>,
    allow_empty_render: bool,
) -> Vec<String> {
    let referenced: HashSet<&str> = referenced
        .iter()
        .filter_map(|path| attachment_reference_name(attachment_dir, path))
        .collect();
    let has_references = !referenced.is_empty();
    if !has_references && !allow_empty_render {
        return Vec::new();
    }
    files_on_disk
        .iter()
        .filter(|name| {
            if has_references {
                is_gc_managed_attachment(name) && !referenced.contains(name.as_str())
            } else {
                is_gc_managed_html_render(name) || is_gc_managed_turn_diff(name)
            }
        })
        .cloned()
        .collect()
}

fn attachment_reference_name<'a>(attachment_dir: &Path, reference: &'a str) -> Option<&'a str> {
    let path = Path::new(reference);
    let relative = if path.is_absolute() {
        path.strip_prefix(attachment_dir).ok()?
    } else {
        path
    };
    let mut components = relative
        .components()
        .filter(|component| *component != std::path::Component::CurDir);
    let std::path::Component::Normal(name) = components.next()? else {
        return None;
    };
    if components.next().is_some() {
        return None;
    }
    let name = name.to_str()?;
    if name.contains('\\') || name.contains(':') {
        return None;
    }
    Some(name)
}

pub fn html_render_attachment_name(tool_call: &ToolCallRecord) -> Option<String> {
    let content = tool_call.structured_content.as_ref()?;
    if content.get("type")?.as_str()? != HTML_RENDER_TOOL {
        return None;
    }
    let id = content.get("attachmentId")?.as_str()?;
    crate::util::is_valid_render_attachment_id(id).then(|| format!("{id}.html"))
}

pub fn referenced_attachment_names(conversation: &Conversation) -> HashSet<String> {
    let mut referenced = HashSet::new();
    let archived = conversation.builtin_history.iter().flat_map(|history| {
        history
            .archived_branches
            .iter()
            .flat_map(|branch| &branch.messages)
    });
    for message in conversation.messages.iter().chain(archived) {
        for attachment in &message.attachments {
            if !attachment.path.is_empty() {
                referenced.insert(attachment.path.clone());
            }
        }
        for artifact in message.artifacts.iter().chain(
            message
                .tool_calls
                .iter()
                .flat_map(|tool_call| tool_call.artifacts.iter()),
        ) {
            if let Some(path) = artifact.path.as_deref().filter(|p| !p.is_empty()) {
                referenced.insert(path.to_string());
            }
        }
        for tool_call in &message.tool_calls {
            if let Some(name) = html_render_attachment_name(tool_call) {
                referenced.insert(name);
            }
        }
        if let Some(diff_id) = message
            .turn_diff
            .as_ref()
            .and_then(|diff| diff.diff_id.as_deref())
            .filter(|id| crate::turn_diff::is_valid_turn_diff_id(id))
        {
            referenced.insert(format!("{diff_id}.patch"));
        }
        for model_message in &message.model_messages {
            for part in &model_message.content {
                match part {
                    MessagePart::Image { path, .. }
                    | MessagePart::GeminiNativePart { path, .. }
                    | MessagePart::Video { path, .. } => {
                        if let Some(path) = path.as_deref().filter(|p| !p.is_empty()) {
                            referenced.insert(path.to_string());
                        }
                    }
                    MessagePart::ImageUrl { url, .. } => {
                        if let Some(reference) = local_attachment_reference(url) {
                            referenced.insert(reference.to_string());
                        }
                    }
                    MessagePart::ToolResult { artifacts, .. } => {
                        for artifact in artifacts {
                            if let Some(path) = artifact.path.as_deref().filter(|p| !p.is_empty()) {
                                referenced.insert(path.to_string());
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        for api_message in &message.api_messages {
            collect_attachment_uri_names(api_message, &mut referenced);
        }
    }
    let archived_contexts = conversation.builtin_history.iter().flat_map(|state| {
        state
            .archived_branches
            .iter()
            .map(|branch| &branch.context_state)
    });
    for context in std::iter::once(&conversation.context_state).chain(archived_contexts) {
        if let Some(replay) = context
            .summary
            .as_ref()
            .and_then(|summary| summary.replay.as_ref())
        {
            for message in &replay.messages {
                collect_attachment_uri_names(message, &mut referenced);
            }
        }
    }
    if let Some(history) = &conversation.builtin_history {
        for reference in history.snapshot.history().attachment_references() {
            if let Some(path) = local_attachment_reference(reference.reference) {
                referenced.insert(path.to_string());
            }
        }
    }
    referenced
}

fn collect_attachment_uri_names(value: &serde_json::Value, out: &mut HashSet<String>) {
    match value {
        serde_json::Value::String(text) => {
            if let Some(name) = attachment_uri_file_name(text) {
                out.insert(name.to_string());
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                collect_attachment_uri_names(item, out);
            }
        }
        serde_json::Value::Object(map) => {
            if map.get("type").and_then(serde_json::Value::as_str) == Some("gemini_native_part") {
                if let Some(path) = map.get("path").and_then(serde_json::Value::as_str) {
                    out.insert(path.to_owned());
                }
            }
            for item in map.values() {
                collect_attachment_uri_names(item, out);
            }
        }
        _ => {}
    }
}

pub fn local_attachment_reference(reference: &str) -> Option<&str> {
    if reference.starts_with("kivio-attachment://") {
        return attachment_uri_file_name(reference);
    }
    (!reference.is_empty() && !reference.contains("://") && !reference.starts_with("data:"))
        .then_some(reference)
}

fn attachment_uri_file_name(url: &str) -> Option<&str> {
    let rest = url.strip_prefix("kivio-attachment://")?;
    let (_mime, file_name) = rest.rsplit_once('/')?;
    if file_name.is_empty() || Path::new(file_name).components().count() != 1 {
        return None;
    }
    Some(file_name)
}
