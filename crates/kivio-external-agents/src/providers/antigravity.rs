use std::path::{Path, PathBuf};
use std::time::Duration;

use kivio_host_core::sqlite::open_external_readonly;
use rusqlite::Connection;

use super::super::types::{AccountProbe, AccountProtocol, CapabilitySupport, RewindStrategy};
use super::super::types::{
    PromptInputFormat, RuntimeAgentDef, RuntimeBuildOptions, RuntimeContext, SlashStrategy,
    StreamFormat,
};

pub const MISSING_RESUME_TARGET: &str = "Antigravity native conversation not found";

const ERROR_STEP_TYPE: i64 = 17;
const MAX_ERROR_STEP_PAYLOAD_BYTES: i64 = 16_384;

/// Snapshot of an Antigravity conversation SQLite trajectory taken before a turn starts.
/// Used to diagnose turns that end cleanly on the ACP wire (`end_turn` / `refusal`) even though
/// the final trajectory step was an upstream `ERROR_MESSAGE` (e.g. `QUOTA_EXHAUSTED`,
/// `VALIDATION_REQUIRED`, stream idle timeout, or invalid thinking signature).
pub struct AntigravityOutcomeWatcher {
    candidates: Vec<PathBuf>,
    start_idx: i64,
}

impl AntigravityOutcomeWatcher {
    pub fn start(session_id: &str) -> Self {
        let mut roots = Vec::new();
        if let Some(gemini_home) = std::env::var_os("GEMINI_HOME")
            .map(PathBuf::from)
            .filter(|p| !p.as_os_str().is_empty())
        {
            roots.push(gemini_home.join("antigravity-cli"));
            roots.push(gemini_home.join("antigravity-acp"));
            roots.push(gemini_home);
        } else if let Some(base) = directories::BaseDirs::new() {
            let gemini = base.home_dir().join(".gemini");
            roots.push(gemini.join("antigravity-cli"));
            roots.push(gemini.join("antigravity-acp"));
            roots.push(gemini);
        }
        Self::start_in_roots(roots, session_id)
    }

    #[cfg(test)]
    pub fn start_in(config_dir: PathBuf, session_id: &str) -> Self {
        let fallback = config_dir.join("antigravity-acp");
        Self::start_in_roots(vec![config_dir, fallback], session_id)
    }

    fn start_in_roots(roots: Vec<PathBuf>, session_id: &str) -> Self {
        if !is_safe_session_id(session_id) {
            return Self {
                candidates: Vec::new(),
                start_idx: -1,
            };
        }
        let file_name = format!("{session_id}.db");
        let candidates: Vec<PathBuf> = roots
            .into_iter()
            .map(|root| root.join("conversations").join(&file_name))
            .collect();
        let start_idx = candidates
            .iter()
            .find(|path| is_regular_non_symlink(path))
            .and_then(|path| read_max_step_idx(path))
            .unwrap_or(-1);
        Self {
            candidates,
            start_idx,
        }
    }

    /// Inspect the terminal step recorded after this turn started. Only flags an error when the
    /// highest-`idx` step itself is `ERROR_MESSAGE` (`step_type = 17`), so mid-turn transient
    /// retries that later recovered with a planner/tool step are never false-positived.
    pub fn diagnose_terminal_error(&self) -> Option<String> {
        let path = self
            .candidates
            .iter()
            .find(|path| is_regular_non_symlink(path))?;
        let payload = read_terminal_error_step_after(path, self.start_idx)?;
        extract_antigravity_trajectory_error(&payload)
    }
}

fn is_safe_session_id(session_id: &str) -> bool {
    !session_id.is_empty()
        && session_id.len() <= 128
        && session_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn is_regular_non_symlink(path: &Path) -> bool {
    std::fs::symlink_metadata(path)
        .map(|meta| meta.file_type().is_file())
        .unwrap_or(false)
}

fn open_readonly_trajectory(path: &Path) -> Option<Connection> {
    open_external_readonly(path, Duration::from_millis(100)).ok()
}

fn read_max_step_idx(path: &Path) -> Option<i64> {
    if !is_regular_non_symlink(path) {
        return None;
    }
    let conn = open_readonly_trajectory(path)?;
    conn.query_row("SELECT COALESCE(MAX(idx), -1) FROM steps", [], |row| {
        row.get(0)
    })
    .ok()
}

fn read_terminal_error_step_after(path: &Path, after_idx: i64) -> Option<Vec<u8>> {
    let conn = open_readonly_trajectory(path)?;
    let (idx, step_type, payload): (i64, i64, Option<Vec<u8>>) = conn
        .query_row(
            "SELECT idx, step_type, \
             CASE WHEN step_type = ?1 THEN substr(step_payload, 1, ?2) ELSE NULL END \
             FROM steps ORDER BY idx DESC LIMIT 1",
            rusqlite::params![ERROR_STEP_TYPE, MAX_ERROR_STEP_PAYLOAD_BYTES],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .ok()?;
    if idx > after_idx && step_type == ERROR_STEP_TYPE {
        payload
    } else {
        None
    }
}

const MAX_LOG_TAIL_BYTES: u64 = 256 * 1024;
const DISK_FULL_SCAN_WINDOW_BYTES: usize = 8192;

/// Inspect an `agy acp` per-process log file after an unexpected mid-turn exit to detect
/// disk-full / SQLite-storage-full aborts (`no space left on device` / `database or disk is full`).
pub fn diagnose_antigravity_disk_full_log(path: &Path) -> Option<String> {
    use std::io::{Read, Seek, SeekFrom};

    if !is_regular_non_symlink(path) {
        return None;
    }
    let mut file = std::fs::File::open(path).ok()?;
    let size = file.metadata().ok()?.len();
    if size == 0 {
        return None;
    }
    let start = size.saturating_sub(MAX_LOG_TAIL_BYTES);
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut buf = Vec::with_capacity(size.min(MAX_LOG_TAIL_BYTES) as usize);
    file.take(MAX_LOG_TAIL_BYTES).read_to_end(&mut buf).ok()?;
    let log = String::from_utf8_lossy(&buf);
    let end = log.rfind("\nSIGABRT: abort").unwrap_or(log.len());
    let mut window_start = end.saturating_sub(DISK_FULL_SCAN_WINDOW_BYTES);
    while window_start < end && !log.is_char_boundary(window_start) {
        window_start += 1;
    }
    let matched = log[window_start..end].lines().rev().find(|line| {
        let trimmed = line.trim();
        is_go_error_or_warn_line(trimmed)
            && (trimmed.ends_with(": no space left on device")
                || trimmed.ends_with(": database or disk is full"))
    })?;
    Some(format!(
        "Antigravity could not save the turn because the disk or database is full: {}",
        matched.trim()
    ))
}

fn is_go_error_or_warn_line(line: &str) -> bool {
    let bytes = line.as_bytes();
    if bytes.len() < 6
        || !matches!(bytes[0], b'E' | b'W')
        || !bytes[1..5].iter().all(u8::is_ascii_digit)
        || bytes[5] != b' '
    {
        return false;
    }
    let Some(bracket) = line.find(']') else {
        return false;
    };
    let header = &line[..bracket];
    let Some((before_colon, line_no)) = header.rsplit_once(':') else {
        return false;
    };
    before_colon.ends_with(".go")
        && !line_no.is_empty()
        && line_no.bytes().all(|b| b.is_ascii_digit())
}

/// Extract an actionable diagnostic line from a raw Antigravity `ERROR_MESSAGE` protobuf payload.
pub fn extract_antigravity_trajectory_error(payload: &[u8]) -> Option<String> {
    let text: String = String::from_utf8_lossy(payload)
        .chars()
        .map(|ch| {
            if ch == '\n' || ch == '\r' || ch == '\t' || !ch.is_control() {
                ch
            } else {
                ' '
            }
        })
        .collect();
    let normalized = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if normalized.is_empty() {
        return None;
    }
    for marker in [
        "VALIDATION_REQUIRED",
        "QUOTA_EXHAUSTED",
        "RESOURCE_EXHAUSTED",
        "reason:INVALID_MEDIA",
        "Unable to process input: the file or media data is empty, corrupted, or malformed",
        "mediaresolve: request inline media budget exceeded",
        "Invalid `signature` in `thinking` block",
        "thinking.signature: Field required",
        "Corrupted thought signature",
        "API_KEY_INVALID",
        "API_KEY_EXPIRED",
        "API key not valid",
        "aiplatform.endpoints.predict",
        "unknown model key MODEL_PLACEHOLDER_",
        "failed to construct executor: plan model not specified",
        "Individual quota reached",
        "Third-party quota reached",
        "Weekly quota reached",
        "usage limit reached",
        "quota limit reached",
        "You have exhausted your",
        "prepaid balance is insufficient",
        "PERMISSION_DENIED (code 403):",
        "RESOURCE_EXHAUSTED (code 429):",
        "INVALID_ARGUMENT (code 400):",
        "UNAUTHENTICATED (code 401):",
        "INTERNAL (code 500):",
        "UNAVAILABLE (code 503):",
        "API error (",
        "request failed (code ",
        "request failed with status ",
        "request failed: stream idle timeout",
        "stream reading error:",
        "There was a network issue connecting to the server",
        "Authentication expired",
        "Your AI credits balance is too low",
        "Error 429,",
        "Error 403,",
        "Error 500,",
        "Error 502,",
        "Error 503,",
    ] {
        if let Some(pos) = normalized.find(marker) {
            // Pull a slightly wider window before structured reason markers so status/URL/reset hints stay attached.
            let start = if matches!(
                marker,
                "VALIDATION_REQUIRED"
                    | "QUOTA_EXHAUSTED"
                    | "RESOURCE_EXHAUSTED"
                    | "reason:INVALID_MEDIA"
                    | "API_KEY_INVALID"
                    | "API_KEY_EXPIRED"
                    | "aiplatform.endpoints.predict"
                    | "Corrupted thought signature"
            ) {
                let back = pos.saturating_sub(120);
                normalized[..pos]
                    .rfind("API error (")
                    .or_else(|| normalized[..pos].rfind("Error "))
                    .or_else(|| {
                        let mut b = back;
                        while b < pos && !normalized.is_char_boundary(b) {
                            b += 1;
                        }
                        Some(b)
                    })
                    .unwrap_or(pos)
            } else {
                pos
            };
            let snippet: String = normalized[start..].chars().take(480).collect();
            return Some(snippet.trim().to_string());
        }
    }
    None
}

/// Parse Antigravity ACP server version (`1.5.25`, `v1.5.25`, `agy_acp_server_1.5.25`).
pub fn parse_antigravity_version(raw: &str) -> Option<(u32, u32, u32)> {
    let trimmed = raw
        .trim()
        .trim_start_matches("agy_acp_server_")
        .trim_start_matches('v');
    let mut parts = trimmed.split('.');
    let major = parts.next()?.parse::<u32>().ok()?;
    let minor = parts.next()?.parse::<u32>().ok()?;
    let patch_digits: String = parts
        .next()
        .unwrap_or("0")
        .chars()
        .take_while(|ch| ch.is_ascii_digit())
        .collect();
    let patch = if patch_digits.is_empty() {
        0
    } else {
        patch_digits.parse::<u32>().ok()?
    };
    Some((major, minor, patch))
}

/// `agy acp` >= 1.5.0 accepts a new `session/prompt` mid-turn as native steering without cancelling subagents.
pub fn antigravity_supports_prompt_steer(init_result: &serde_json::Value) -> bool {
    init_result
        .pointer("/agentInfo/version")
        .and_then(serde_json::Value::as_str)
        .and_then(parse_antigravity_version)
        .is_some_and(|version| version >= (1, 5, 0))
}

/// `agy acp` >= 1.5.26 lazy-loads client MCP servers behind `call_mcp_tool` unless `_meta.antigravity.eagerMcpServers` names them.
pub fn antigravity_supports_eager_mcp_servers(init_result: &serde_json::Value) -> bool {
    init_result
        .pointer("/agentInfo/version")
        .and_then(serde_json::Value::as_str)
        .and_then(parse_antigravity_version)
        .is_some_and(|version| version >= (1, 5, 26))
}

// agy can echo its background-task envelope as assistant text, with or without the role line.
const TASK_NOTICE_BODY_START: &str = concat!(
    "The following is a <SYSTEM_MESSAGE> not actually sent by the user. ",
    "It is provided by the system as important information to pay attention to.\n\n",
    "<SYSTEM_MESSAGE>\n[Message] timestamp=",
);
const TASK_NOTICE_WITH_ROLE_START: &str = concat!(
    "user\n",
    "The following is a <SYSTEM_MESSAGE> not actually sent by the user. ",
    "It is provided by the system as important information to pay attention to.\n\n",
    "<SYSTEM_MESSAGE>\n[Message] timestamp=",
);
const TASK_NOTICE_STARTS: [&str; 2] = [TASK_NOTICE_WITH_ROLE_START, TASK_NOTICE_BODY_START];
const TASK_NOTICE_END: &str = "\n</SYSTEM_MESSAGE>";
const INVENTED_TURN_MARKER: &str = "USER_REQUEST_WAIT_END";
const INVENTED_TURN_MARKER_PREFIX: &str = "USER_REQUEST_";
const INVENTED_TURN_OPENS: [&str; 2] = ["<USER_REQUEST>", "<SYSTEM_MESSAGE>"];

#[derive(Default)]
struct InventedTurnFilter {
    fence: Option<(u8, usize)>,
    line_buf: String,
    mid_line: bool,
    pending: String,
    awaiting_tag: bool,
    cut: bool,
}

impl InventedTurnFilter {
    fn line_might_be_fence_or_marker(&self, line: &str) -> bool {
        if self.fence.is_none() && INVENTED_TURN_MARKER.starts_with(line) {
            return true;
        }
        let leading_spaces = line.bytes().take_while(|&b| b == b' ').count();
        if leading_spaces > 3 {
            return false;
        }
        let rest = &line[leading_spaces..];
        if rest.is_empty() {
            return true;
        }
        let ch = rest.as_bytes()[0];
        if ch != b'`' && ch != b'~' {
            return false;
        }
        let run = rest.bytes().take_while(|&b| b == ch).count();
        run >= 3 || run == rest.len()
    }
    fn update_fence(&mut self, line: &str) {
        let trimmed = line.trim_end_matches(['\r', '\n']);
        let leading_spaces = trimmed.bytes().take_while(|&b| b == b' ').count();
        if leading_spaces > 3 {
            return;
        }
        let rest = &trimmed[leading_spaces..];
        let Some(&ch) = rest.as_bytes().first() else {
            return;
        };
        if ch != b'`' && ch != b'~' {
            return;
        }
        let run = rest.bytes().take_while(|&b| b == ch).count();
        if run < 3 {
            return;
        }
        let after = &rest[run..];
        match self.fence {
            None => {
                if ch == b'`' && after.contains('`') {
                    return;
                }
                self.fence = Some((ch, run));
            }
            Some((open_ch, open_run)) => {
                if ch == open_ch && run >= open_run && after.trim().is_empty() {
                    self.fence = None;
                }
            }
        }
    }

    fn flush_pending(&mut self, out: &mut String) {
        let pending = std::mem::take(&mut self.pending);
        self.awaiting_tag = false;
        for line in pending.split_inclusive('\n') {
            self.update_fence(line);
        }
        out.push_str(&pending);
    }

    fn process_complete_line(&mut self, line: &str, out: &mut String) {
        if self.cut {
            return;
        }
        let body = line.trim_end_matches(['\r', '\n']).trim_end();
        if !self.pending.is_empty() {
            if body.is_empty() {
                self.pending.push_str(line);
                return;
            }
            if !self.awaiting_tag {
                if body == "user" {
                    self.awaiting_tag = true;
                    self.pending.push_str(line);
                } else {
                    self.flush_pending(out);
                    self.update_fence(line);
                    out.push_str(line);
                }
                return;
            }
            if INVENTED_TURN_OPENS
                .iter()
                .any(|open| body.starts_with(open))
            {
                self.pending.clear();
                self.awaiting_tag = false;
                self.cut = true;
            } else {
                self.flush_pending(out);
                self.update_fence(line);
                out.push_str(line);
            }
            return;
        }
        if self.fence.is_none() && body == INVENTED_TURN_MARKER {
            self.pending.push_str(line);
            self.awaiting_tag = false;
            return;
        }
        self.update_fence(line);
        out.push_str(line);
    }

    fn push(&mut self, text: &str) -> String {
        if self.cut || text.is_empty() {
            return String::new();
        }
        let mut out = String::new();
        let mut remaining = text;
        if self.mid_line {
            if let Some(nl) = remaining.find('\n') {
                out.push_str(&remaining[..=nl]);
                remaining = &remaining[nl + 1..];
                self.mid_line = false;
            } else {
                out.push_str(remaining);
                return out;
            }
        }
        self.line_buf.push_str(remaining);
        while let Some(nl) = self.line_buf.find('\n') {
            let line: String = self.line_buf.drain(..=nl).collect();
            self.process_complete_line(&line, &mut out);
            if self.cut {
                self.line_buf.clear();
                return out;
            }
        }
        if !self.line_buf.is_empty() {
            if !self.pending.is_empty() {
                let body = self.line_buf.trim_end();
                if !body.is_empty() {
                    if !self.awaiting_tag {
                        if !"user".starts_with(body) {
                            self.flush_pending(&mut out);
                            out.push_str(&std::mem::take(&mut self.line_buf));
                            self.mid_line = true;
                        }
                    } else if INVENTED_TURN_OPENS
                        .iter()
                        .any(|open| body.starts_with(open))
                    {
                        self.pending.clear();
                        self.line_buf.clear();
                        self.awaiting_tag = false;
                        self.cut = true;
                    } else if !INVENTED_TURN_OPENS
                        .iter()
                        .any(|open| open.starts_with(body))
                    {
                        self.flush_pending(&mut out);
                        out.push_str(&std::mem::take(&mut self.line_buf));
                        self.mid_line = true;
                    }
                }
            } else if !self.line_might_be_fence_or_marker(&self.line_buf) {
                out.push_str(&std::mem::take(&mut self.line_buf));
                self.mid_line = true;
            }
        }
        out
    }

    fn finish(&mut self) -> String {
        let state = std::mem::take(self);
        if state.cut {
            return String::new();
        }
        if !state.pending.is_empty() {
            // Stream ended on `USER_REQUEST_WAIT_END` (or its `user` / `<USER_REQUEST>` prefix).
            return String::new();
        }
        let body = state.line_buf.trim_end();
        if state.fence.is_none()
            && body.starts_with(INVENTED_TURN_MARKER_PREFIX)
            && INVENTED_TURN_MARKER.starts_with(body)
        {
            return String::new();
        }
        state.line_buf
    }
}

#[derive(Default)]
pub struct AntigravityReplyText {
    tail: String,
    in_notice: bool,
    line_continues: bool,
    invented_turn: InventedTurnFilter,
}

impl AntigravityReplyText {
    pub fn push(&mut self, delta: &str) -> String {
        let stripped = self.push_notice_filter(delta);
        self.invented_turn.push(&stripped)
    }

    fn push_notice_filter(&mut self, delta: &str) -> String {
        self.tail.push_str(delta);
        if self.tail.contains('\r') {
            self.tail = self.tail.replace("\r\n", "\n");
        }
        let trailing_cr = self.tail.ends_with('\r');
        let mut remaining = self.tail.strip_suffix('\r').unwrap_or(&self.tail);
        let mut visible = String::new();
        loop {
            let can_start_at = |index: usize| {
                self.in_notice
                    || if index == 0 {
                        !self.line_continues
                    } else {
                        remaining.as_bytes()[index - 1] == b'\n'
                    }
            };
            let matched = if self.in_notice {
                remaining
                    .find(TASK_NOTICE_END)
                    .map(|index| (index, TASK_NOTICE_END.len()))
            } else {
                TASK_NOTICE_STARTS
                    .iter()
                    .filter_map(|marker| {
                        remaining
                            .match_indices(marker)
                            .find(|(index, _)| can_start_at(*index))
                            .map(|(index, _)| (index, marker.len()))
                    })
                    .min_by_key(|(index, _)| *index)
            };
            if let Some((index, len)) = matched {
                if !self.in_notice {
                    visible.push_str(&remaining[..index]);
                }
                remaining = &remaining[index + len..];
                self.in_notice = !self.in_notice;
                self.line_continues = true;
                continue;
            }

            // Hold only a possible marker prefix across chunks. Task output itself is discarded.
            let markers: &[&str] = if self.in_notice {
                &[TASK_NOTICE_END]
            } else {
                &TASK_NOTICE_STARTS
            };
            let keep = markers
                .iter()
                .map(|marker| {
                    (1..marker.len().min(remaining.len() + 1))
                        .rev()
                        .find(|&len| {
                            remaining.as_bytes().ends_with(&marker.as_bytes()[..len])
                                && can_start_at(remaining.len() - len)
                        })
                        .unwrap_or(0)
                })
                .max()
                .unwrap_or(0);
            let (ready, tail) = remaining.split_at(remaining.len() - keep);
            if !ready.is_empty() {
                self.line_continues = !ready.ends_with('\n');
                if !self.in_notice {
                    visible.push_str(ready);
                }
            }
            self.tail = tail.to_owned();
            if trailing_cr {
                self.tail.push('\r');
            }
            return visible;
        }
    }

    pub fn finish(&mut self) -> String {
        let mut reply = std::mem::take(self);
        let mut out = if reply.in_notice {
            String::new()
        } else {
            reply.invented_turn.push(&reply.tail)
        };
        out.push_str(&reply.invented_turn.finish());
        out
    }
}

pub fn build_antigravity_args(
    ctx: &RuntimeContext,
    options: &RuntimeBuildOptions,
    _prompt: Option<&str>,
) -> Vec<String> {
    let mut args = vec!["acp".into()];
    append_launch_settings(&mut args, ctx, options);
    args
}

pub fn antigravity_launch_sandbox(sandbox: Option<&str>) -> Option<&str> {
    match sandbox.map(str::trim) {
        None | Some("" | "always-proceed") => None,
        // `accept-edits` and `plan` share identical launch argv (no `--sandbox` or
        // `--dangerously-skip-permissions`) and switch in-session via ACP `mode_set_rpc`.
        Some("accept-edits" | "plan") => Some("acp-mode"),
        Some(other) => Some(other),
    }
}

fn append_launch_settings(
    args: &mut Vec<String>,
    ctx: &RuntimeContext,
    options: &RuntimeBuildOptions,
) {
    match antigravity_launch_sandbox(options.sandbox.as_deref()) {
        Some("sandbox") => args.push("--sandbox".into()),
        None => args.push("--dangerously-skip-permissions".into()),
        Some(_) => {}
    }
    for dir in &ctx.extra_allowed_dirs {
        args.extend(["--add-dir".into(), dir.clone()]);
    }
}

pub fn effective_reasoning<'a>(model: Option<&str>, reasoning: Option<&'a str>) -> Option<&'a str> {
    let model_has_effort = model.is_some_and(|model| {
        model.trim().rsplit_once('-').is_some_and(|(_, suffix)| {
            matches!(
                suffix.to_ascii_lowercase().as_str(),
                "low" | "medium" | "high" | "xhigh" | "max"
            )
        })
    });
    reasoning
        .map(str::trim)
        .filter(|value| !model_has_effort && !value.is_empty() && *value != "default")
}

pub fn antigravity_report_settings(
    ctx: &RuntimeContext,
    options: &RuntimeBuildOptions,
) -> Vec<String> {
    let mut args = Vec::new();
    let model = options
        .model
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty() && *value != "default");
    if let Some(model) = model {
        args.extend(["--model".into(), model.into()]);
    }
    if let Some(reasoning) = effective_reasoning(model, options.reasoning.as_deref()) {
        args.extend(["--effort".into(), reasoning.into()]);
    }
    if let Some(mode @ ("plan" | "accept-edits")) = options.sandbox.as_deref() {
        args.extend(["--mode".into(), mode.into()]);
    }
    append_launch_settings(&mut args, ctx, options);
    args
}

pub const ANTIGRAVITY_AGENT_DEF: RuntimeAgentDef = RuntimeAgentDef {
    id: "antigravity",
    name: "Antigravity CLI",
    bin: "agy",
    fallback_bins: &[],
    version_args: &["--version"],
    auth_probe_args: None,
    fallback_models: &[],
    reasoning_options: &[
        ("default", "Default"),
        ("low", "Low"),
        ("medium", "Medium"),
        ("high", "High"),
        ("xhigh", "Extra high"),
        ("max", "Max"),
    ],
    delegation: crate::delegation::ANTIGRAVITY,
    sandbox_options: &[
        ("default", "遵循 CLI 配置"),
        ("plan", "计划"),
        ("accept-edits", "接受编辑"),
        ("sandbox", "沙箱"),
        ("always-proceed", "完全放行 (默认)"),
    ],
    list_models_args: Some(&["models"]),
    // Fetches the remote catalog; the desktop's first probe can exceed 30s.
    list_models_timeout_secs: Some(60),
    models_from_stderr: false,
    model_probe: Some(super::super::types::ModelProbeStrategy::AntigravityAcp),
    model_probe_args: Some(&["acp"]),
    current_config: super::super::types::CurrentConfigStrategy::None,
    provider_profile: super::super::types::ProviderProfileStrategy::Environment,
    native_providers: super::super::types::NativeProviderStrategy::None,
    context_window: super::super::types::ContextWindowStrategy::Generic,
    usage_fallback: super::super::types::UsageFallbackStrategy::None,
    error_policy: super::super::types::AgentErrorPolicy::login("agy"),
    launch: super::super::types::AgentLaunchPolicy::DEFAULT,
    instructions_via_launch_flag: false,
    compact_prompt: Some("/compact"),
    install: super::super::types::AgentInstallSpec {
        npm_package: None,
        npm_install_args: &[],
        pypi_package: None,
        script_unix: Some("curl -fsSL https://antigravity.google/cli/install.sh | bash"),
        script_windows: Some("irm https://antigravity.google/cli/install.ps1 | iex"),
        update: super::super::types::UpdateStrategy::Command(&["update"]),
        latest_version: super::super::types::LatestVersionStrategy::AntigravityRelease,
        docs: "https://antigravity.google/docs/cli/install/",
        config_dir: Some(".gemini/antigravity-cli"),
        config_dir_env: None,
        requires_pnpm: false,
        post_install: super::super::types::PostInstallStrategy::None,
    },
    import: super::super::types::AgentImportPolicy {
        discovery: super::super::types::ImportDiscoveryStrategy::Antigravity,
        ..super::super::types::AgentImportPolicy::NONE
    },
    run: super::super::types::AgentRunPolicy {
        additional_dirs: super::super::types::AdditionalDirsStrategy::Effective,
        retry: super::super::types::RetryStrategy::NeverReplay,
        ..super::super::types::AgentRunPolicy::STANDARD
    },
    slash_strategy: SlashStrategy::Antigravity,
    env: &[],
    max_prompt_arg_bytes: None,
    prompt_via_stdin: true,
    prompt_input_format: PromptInputFormat::Text,
    stream_format: StreamFormat::AntigravityAcp,
    resumes_session_via_cli: true,
    image_input: CapabilitySupport::Native,
    steering: CapabilitySupport::Native,
    follow_up: CapabilitySupport::Fallback,
    rewind: RewindStrategy::Replay,
    account: Some(AccountProbe {
        // Print-mode /usage can open browser sign-in when the CLI is signed out.
        args: &["usage", "--json"],
        protocol: AccountProtocol::AntigravityUsage,
    }),
    image_mime_whitelist: &["image/bmp", "image/jpeg", "image/png", "image/webp"],
    build_args: build_antigravity_args,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_flags_preserve_paths_and_never_invent_session_ids_or_permissions() {
        let ctx = RuntimeContext {
            extra_allowed_dirs: vec![r"C:\my project".into()],
            resume_session_id: Some("old".into()),
            new_session_id: Some("new".into()),
            include_partial_messages: true,
        };
        let mut options = RuntimeBuildOptions {
            model: Some("my-model".into()),
            reasoning: Some("high".into()),
            sandbox: None,
        };
        let args = build_antigravity_args(&ctx, &options, Some("must go to stdin"));
        assert_eq!(
            args,
            [
                "acp",
                "--dangerously-skip-permissions",
                "--add-dir",
                r"C:\my project"
            ]
        );
        let report = antigravity_report_settings(&ctx, &options);
        assert!(report.windows(2).any(|w| w == ["--model", "my-model"]));
        assert!(report.windows(2).any(|w| w == ["--effort", "high"]));
        options.sandbox = Some("default".into());
        assert!(!build_antigravity_args(&ctx, &options, None)
            .contains(&"--dangerously-skip-permissions".into()));
        options.sandbox = Some("always-proceed".into());
        assert!(build_antigravity_args(&ctx, &options, None)
            .contains(&"--dangerously-skip-permissions".into()));
    }

    #[test]
    fn catalog_effort_variants_ignore_stale_reasoning() {
        let ctx = RuntimeContext {
            extra_allowed_dirs: vec![],
            resume_session_id: None,
            new_session_id: None,
            include_partial_messages: false,
        };
        for model in [
            "gemini-3.8-flash-low",
            "gemini-3.8-flash-high",
            "gpt-oss-120b-medium",
            "custom-xhigh",
            "custom-max",
        ] {
            let options = RuntimeBuildOptions {
                model: Some(model.into()),
                reasoning: Some("high".into()),
                sandbox: None,
            };
            assert_eq!(
                effective_reasoning(Some(model), options.reasoning.as_deref()),
                None
            );
            let args = antigravity_report_settings(&ctx, &options);
            assert!(args.windows(2).any(|w| w == ["--model", model]));
            assert!(!args.iter().any(|v| v == "--effort"));
        }
    }

    #[test]
    fn antigravity_def_uses_native_acp_images_and_normalizes_default_sandbox() {
        assert_eq!(ANTIGRAVITY_AGENT_DEF.image_input, CapabilitySupport::Native);
        assert_eq!(
            ANTIGRAVITY_AGENT_DEF.image_mime_whitelist,
            &["image/bmp", "image/jpeg", "image/png", "image/webp"]
        );
        assert_eq!(antigravity_launch_sandbox(None), None);
        assert_eq!(antigravity_launch_sandbox(Some("")), None);
        assert_eq!(antigravity_launch_sandbox(Some("always-proceed")), None);
        assert_eq!(antigravity_launch_sandbox(Some("sandbox")), Some("sandbox"));
        assert_eq!(antigravity_launch_sandbox(Some("plan")), Some("acp-mode"));
        assert_eq!(
            antigravity_launch_sandbox(Some("accept-edits")),
            Some("acp-mode")
        );
    }

    #[test]
    fn antigravity_version_gates_native_prompt_steering() {
        assert_eq!(parse_antigravity_version("1.5.25"), Some((1, 5, 25)));
        assert_eq!(
            parse_antigravity_version("agy_acp_server_1.5.0-beta.1"),
            Some((1, 5, 0))
        );
        assert!(!antigravity_supports_prompt_steer(
            &serde_json::json!({ "agentInfo": { "version": "1.4.9" } })
        ));
        assert!(antigravity_supports_prompt_steer(
            &serde_json::json!({ "agentInfo": { "version": "1.5.0" } })
        ));
        assert!(antigravity_supports_prompt_steer(
            &serde_json::json!({ "agentInfo": { "version": "agy_acp_server_1.5.25" } })
        ));
        assert!(!antigravity_supports_eager_mcp_servers(
            &serde_json::json!({ "agentInfo": { "version": "1.5.25" } })
        ));
        assert!(antigravity_supports_eager_mcp_servers(
            &serde_json::json!({ "agentInfo": { "version": "1.5.26" } })
        ));
        assert!(antigravity_supports_eager_mcp_servers(
            &serde_json::json!({ "agentInfo": { "version": "1.6.1" } })
        ));
    }

    #[test]
    fn antigravity_outcome_watcher_diagnoses_silent_trajectory_errors() {
        let dir = tempfile::tempdir().unwrap();
        let conv_dir = dir.path().join("conversations");
        std::fs::create_dir_all(&conv_dir).unwrap();
        let sid = "session-outcome-1";
        let db_path = conv_dir.join(format!("{sid}.db"));
        let conn = Connection::open(&db_path).unwrap();
        conn.execute(
            "CREATE TABLE steps (idx INTEGER PRIMARY KEY, step_type INTEGER, status INTEGER, step_payload BLOB)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO steps (idx, step_type, status, step_payload) VALUES (1, 17, 3, ?1)",
            [b"old API error (attempt 1): stream reading error: unexpected EOF".as_slice()],
        )
        .unwrap();

        let watcher = AntigravityOutcomeWatcher::start_in(dir.path().to_path_buf(), sid);
        assert_eq!(watcher.diagnose_terminal_error(), None);

        conn.execute(
            "INSERT INTO steps (idx, step_type, status, step_payload) VALUES (2, 17, 3, ?1)",
            [b"\x08\x11Error 429, Message: Quota exhausted. Resets in 4m42s., Status: RESOURCE_EXHAUSTED reason:QUOTA_EXHAUSTED".as_slice()],
        )
        .unwrap();
        let diag = watcher.diagnose_terminal_error().expect("quota error");
        assert!(diag.contains("QUOTA_EXHAUSTED"));
        let classified = crate::errors::classify(&diag, None, "", "antigravity");
        assert_eq!(
            classified.kind,
            crate::errors::ExternalAgentErrorKind::Quota
        );
        assert!(classified.user_message.contains("4m42s 后"));

        conn.execute(
            "INSERT INTO steps (idx, step_type, status, step_payload) VALUES (3, 17, 3, ?1)",
            [b"Error 403, Message: Verification required VALIDATION_REQUIRED validation_url: https://accounts.google.com/verify/123".as_slice()],
        )
        .unwrap();
        let val = watcher.diagnose_terminal_error().expect("validation error");
        let val_classified = crate::errors::classify(&val, None, "", "antigravity");
        assert_eq!(
            val_classified.kind,
            crate::errors::ExternalAgentErrorKind::Auth
        );
        assert!(val_classified
            .user_message
            .contains("https://accounts.google.com/verify/123"));

        conn.execute(
            "INSERT INTO steps (idx, step_type, status, step_payload) VALUES (4, 17, 3, ?1)",
            [b"messages.2.content.0: Invalid `signature` in `thinking` block".as_slice()],
        )
        .unwrap();
        let sig = watcher.diagnose_terminal_error().expect("signature error");
        let sig_classified = crate::errors::classify(&sig, None, "", "antigravity");
        assert!(sig_classified.user_message.contains("思考块签名已失效"));

        conn.execute(
            "INSERT INTO steps (idx, step_type, status, step_payload) VALUES (5, 17, 3, ?1)",
            [b"Error 400, Message: Unable to process input: the file or media data is empty, corrupted, or malformed., Status: INVALID_ARGUMENT, Details: [map[reason:INVALID_MEDIA]]".as_slice()],
        )
        .unwrap();
        let media = watcher
            .diagnose_terminal_error()
            .expect("invalid media error");
        let media_classified = crate::errors::classify(&media, None, "", "antigravity");
        assert_eq!(
            media_classified.kind,
            crate::errors::ExternalAgentErrorKind::InvalidHistory
        );
        assert!(media_classified
            .user_message
            .contains("损坏或无效的媒体附件"));

        conn.execute(
            "INSERT INTO steps (idx, step_type, status, step_payload) VALUES (6, 17, 3, ?1)",
            [b"mediaresolve: request inline media budget exceeded".as_slice()],
        )
        .unwrap();
        let budget = watcher
            .diagnose_terminal_error()
            .expect("media budget error");
        let budget_classified = crate::errors::classify(&budget, None, "", "antigravity");
        assert_eq!(
            budget_classified.kind,
            crate::errors::ExternalAgentErrorKind::InvalidHistory
        );
        assert!(budget_classified
            .user_message
            .contains("媒体内容超出了单次请求上限"));

        // A later non-error step (e.g. PLANNER_RESPONSE = 15) means the retry recovered; must not false-positive.
        conn.execute(
            "INSERT INTO steps (idx, step_type, status, step_payload) VALUES (7, 15, 2, ?1)",
            [b"Recovered answer".as_slice()],
        )
        .unwrap();
        assert_eq!(watcher.diagnose_terminal_error(), None);

        // Reject path traversal IDs.
        let bad = AntigravityOutcomeWatcher::start_in(dir.path().to_path_buf(), "../escape");
        assert_eq!(bad.diagnose_terminal_error(), None);
    }

    #[test]
    fn antigravity_outcome_watcher_handles_large_stack_traces_new_markers_and_deleted_db() {
        let dir = tempfile::tempdir().unwrap();
        let conv_dir = dir.path().join("conversations");
        std::fs::create_dir_all(&conv_dir).unwrap();
        let sid = "session-outcome-2";
        let db_path = conv_dir.join(format!("{sid}.db"));

        // Brand-new empty file before `steps` table exists must not permanently disable the watcher.
        std::fs::write(&db_path, []).unwrap();
        let watcher = AntigravityOutcomeWatcher::start_in(dir.path().to_path_buf(), sid);
        assert_eq!(watcher.diagnose_terminal_error(), None);

        let conn = Connection::open(&db_path).unwrap();
        conn.execute(
            "CREATE TABLE steps (idx INTEGER PRIMARY KEY, step_type INTEGER, status INTEGER, step_payload BLOB)",
            [],
        )
        .unwrap();

        // Payload > 16 KiB (leading error + long Go stack trace) must still diagnose via substr().
        let mut huge = b"PERMISSION_DENIED (code 403): Permission 'aiplatform.endpoints.predict' denied on resource\n".to_vec();
        huge.extend(vec![b'x'; 24_000]);
        conn.execute(
            "INSERT INTO steps (idx, step_type, status, step_payload) VALUES (1, 17, 3, ?1)",
            [huge.as_slice()],
        )
        .unwrap();
        let huge_diag = watcher
            .diagnose_terminal_error()
            .expect("large payload error");
        assert!(huge_diag.contains("aiplatform.endpoints.predict"));

        // Gemini corrupted thought signature & individual quota notice.
        conn.execute(
            "INSERT INTO steps (idx, step_type, status, step_payload) VALUES (2, 17, 3, ?1)",
            [b"INVALID_ARGUMENT (code 400): Corrupted thought signature".as_slice()],
        )
        .unwrap();
        assert!(watcher
            .diagnose_terminal_error()
            .expect("corrupted thought signature")
            .contains("Corrupted thought signature"));

        conn.execute(
            "INSERT INTO steps (idx, step_type, status, step_payload) VALUES (3, 17, 3, ?1)",
            [b"Individual quota reached. Resets in 2h30m0s.".as_slice()],
        )
        .unwrap();
        let quota = watcher.diagnose_terminal_error().expect("individual quota");
        assert!(quota.contains("Individual quota reached"));
        assert_eq!(
            crate::errors::classify(&quota, None, "", "antigravity").kind,
            crate::errors::ExternalAgentErrorKind::Quota
        );

        // Survives deleted DB cleanly without error/panic.
        drop(conn);
        std::fs::remove_file(&db_path).unwrap();
        assert_eq!(watcher.diagnose_terminal_error(), None);
    }

    #[test]
    fn diagnose_antigravity_disk_full_log_detects_go_storage_aborts() {
        let dir = tempfile::tempdir().unwrap();
        let log_path = dir.path().join("agy-acp.log");
        std::fs::write(
            &log_path,
            concat!(
                "I0418 12:00:00.000000 1234 main.go:42] starting server\n",
                "E0418 12:01:02.123456 1234 store.go:88] flush trajectory: no space left on device\n",
                "SIGABRT: abort\n",
                "PC=0x1234 m=0 sigcode=0\n",
            ),
        )
        .unwrap();
        let diag = diagnose_antigravity_disk_full_log(&log_path).expect("disk full diagnostic");
        assert!(diag.contains("no space left on device"));

        std::fs::write(
            &log_path,
            "W0418 12:01:02.123456 1234 db.go:19] sqlite commit failed: database or disk is full\n",
        )
        .unwrap();
        let sqlite_diag =
            diagnose_antigravity_disk_full_log(&log_path).expect("sqlite full diagnostic");
        assert!(sqlite_diag.contains("database or disk is full"));

        std::fs::write(
            &log_path,
            "E0418 12:01:02.123456 1234 net.go:12] request failed: connection reset by peer\n",
        )
        .unwrap();
        assert_eq!(diagnose_antigravity_disk_full_log(&log_path), None);
    }

    #[test]
    fn antigravity_reply_filter_strips_invented_user_turns_outside_code_fences() {
        let run_chunked = |input: &str, chunk_size: usize| {
            let mut filter = AntigravityReplyText::default();
            let chars: Vec<char> = input.chars().collect();
            let mut out = String::new();
            for chunk in chars.chunks(chunk_size) {
                let piece: String = chunk.iter().collect();
                out.push_str(&filter.push(&piece));
            }
            out.push_str(&filter.finish());
            out
        };

        let invented = concat!(
            "已完成修改。\n",
            "USER_REQUEST_WAIT_END\n",
            "user\n",
            "<USER_REQUEST>\n",
            "请帮我再跑一次测试\n",
            "</USER_REQUEST>\n",
            "好的，我现在运行。",
        );
        for chunk_size in [1, 3, 7, invented.len()] {
            assert_eq!(run_chunked(invented, chunk_size), "已完成修改。\n");
        }

        let fenced = concat!(
            "示例：\n",
            "```text\n",
            "USER_REQUEST_WAIT_END\n",
            "user\n",
            "<USER_REQUEST>\n",
            "```\n",
            "结束。",
        );
        for chunk_size in [1, 4, fenced.len()] {
            assert_eq!(run_chunked(fenced, chunk_size), fenced);
        }

        let prose_mention = "标志行如下：\nUSER_REQUEST_WAIT_END\n这不是伪造用户输入。";
        assert_eq!(run_chunked(prose_mention, 5), prose_mention);

        let truncated_marker = "已完成。\nUSER_REQUEST_WAIT";
        assert_eq!(run_chunked(truncated_marker, 3), "已完成。\n");

        let keep_user_request_word = "已完成。\nUSER_REQUEST";
        assert_eq!(
            run_chunked(keep_user_request_word, 4),
            keep_user_request_word
        );

        // Mid-line marker split across chunks must never be treated as a line-start marker.
        let mut mid = AntigravityReplyText::default();
        let mut mid_out = String::new();
        mid_out.push_str(&mid.push("prefix "));
        mid_out.push_str(&mid.push("USER_REQUEST_WAIT_END\nuser\n<USER_REQUEST>\nbody"));
        mid_out.push_str(&mid.finish());
        assert_eq!(
            mid_out,
            "prefix USER_REQUEST_WAIT_END\nuser\n<USER_REQUEST>\nbody"
        );
    }
}
