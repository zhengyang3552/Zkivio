use std::{
    collections::HashSet,
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::{Condvar, Mutex, OnceLock},
    time::UNIX_EPOCH,
};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use unicode_normalization::UnicodeNormalization;
use uuid::Uuid;

use super::{MAX_READ_FILE_BYTES, TOOL_OUTPUT_MAX_BYTES, TOOL_OUTPUT_MAX_LINES};

/// The host resolves and authorizes explicit paths. The walker also checks
/// each discovered entry and symlink target against the same host policy.
/// Return canonical paths so aliases serialize on the same mutation lock.
pub trait FileWorkspace: Clone + Send + Sync + 'static {
    fn resolve_read(&self, path: &str) -> Result<PathBuf, String>;
    fn resolve_write(&self, path: &str) -> Result<PathBuf, String>;
    fn display_path(&self, path: &Path) -> String;
    fn excluded(&self, path: &Path) -> bool;
}

fn excluded_entry(workspace: &impl FileWorkspace, path: &Path, symlink: bool) -> bool {
    workspace.excluded(path)
        || (symlink
            && path
                .canonicalize()
                .map_or(true, |resolved| workspace.excluded(&resolved)))
}

const FILE_MUTATION_DIFF_MAX_LINES: usize = 80;
const MAX_LIST_ENTRIES: usize = 500;
const MAX_GLOB_RESULTS: usize = 500;
const MAX_SEARCH_FILES: usize = 5_000;
const MAX_SEARCH_MATCHES: usize = 1_000;
const MAX_SEARCH_FILE_BYTES: u64 = 1024 * 1024;
/// Cap each emitted grep line at this many chars; longer lines get a marker.
pub const MAX_GREP_LINE_CHARS: usize = 500;
const UTF8_BOM: &str = "\u{feff}";
const DEFAULT_IGNORED_DIRS: &[&str] = &[
    ".git",
    "node_modules",
    "target",
    "dist",
    "build",
    ".next",
    ".turbo",
    ".vite",
];

static FILE_MUTATION_LOCKS: OnceLock<FileMutationLocks> = OnceLock::new();

#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct WriteArgs {
    /// Target file path. Relative paths use the current working directory (project root or conversation workbench). Explicit absolute and ~/ paths can point outside it; normal OS permissions and tool approvals apply.
    pub path: String,
    /// Full text content to save
    pub content: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct FileMutationResult {
    pub ok: bool,
    pub operation: String,
    pub target_touched: bool,
    pub resolved_path: Option<String>,
    pub files: Vec<FileMutationFile>,
    pub bytes_written: u64,
    pub additions: usize,
    pub removals: usize,
    pub diff: String,
    pub warnings: Vec<String>,
    pub diagnostics: Vec<Value>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ReadFileResult {
    pub path: String,
    pub resolved_path: String,
    pub content: String,
    pub total_lines: usize,
    pub start_line: usize,
    pub end_line: usize,
    pub truncated: bool,
    pub file_size: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_offset: Option<usize>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct FileMutationFile {
    pub path: String,
    pub operation: String,
    pub bytes_written: u64,
    pub additions: usize,
    pub removals: usize,
    pub diff: String,
}

impl FileMutationResult {
    pub fn model_content(&self) -> String {
        let mut content = self.summary();
        if !self.warnings.is_empty() {
            content = format!("{}\n{}", content, self.warnings.join("\n"));
        }
        if !self.ok && !self.diff.trim().is_empty() {
            let lines: Vec<&str> = self.diff.lines().collect();
            if lines.len() > FILE_MUTATION_DIFF_MAX_LINES {
                let clipped = lines[..FILE_MUTATION_DIFF_MAX_LINES].join("\n");
                content = format!(
                    "{}\n\n{}\n[... diff clipped: showing first {FILE_MUTATION_DIFF_MAX_LINES} of {} lines ...]",
                    content,
                    clipped,
                    lines.len()
                );
            } else {
                content = format!("{}\n\n{}", content, self.diff);
            }
        }
        content
    }

    pub fn summary(&self) -> String {
        let stats = format!("+{} -{}", self.additions, self.removals);
        if let Some(file) = self.files.first().filter(|_| self.files.len() == 1) {
            return format!(
                "{} {} ({stats})",
                mutation_operation_label(&file.operation),
                file.path
            );
        }
        format!(
            "{} {} file(s) ({stats})",
            mutation_operation_label(&self.operation),
            self.files.len()
        )
    }
}

pub fn read_file(
    workspace: &impl FileWorkspace,
    arguments: &Value,
) -> Result<ReadFileResult, String> {
    let path = arguments
        .get("path")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "read requires path".to_string())?;
    let full = workspace.resolve_read(path)?;
    if !full.is_file() {
        return Err(format!("不是可读取的文件: {path}"));
    }
    let metadata = fs::metadata(&full).map_err(|err| format!("Read metadata failed: {err}"))?;

    let offset = arguments
        .get("offset")
        .and_then(|v| v.as_u64())
        .unwrap_or(1)
        .max(1) as usize;
    let limit = arguments
        .get("limit")
        .and_then(|v| v.as_u64())
        .map(|v| v as usize);

    // 超过内存阈值 → 流式行窗口读，不再报错要求调用方自己传 offset/limit。
    // 输出上限两条路径一致（TOOL_OUTPUT_MAX_*），所以「整个文件多大」不再是失败条件，
    // 只决定用哪个读法（对齐 pi：read 永远给得出东西，给多少由 truncate 决定）。
    if metadata.len() > MAX_READ_FILE_BYTES {
        return read_file_window_streaming(workspace, &full, &metadata, offset, limit);
    }

    let content = fs::read_to_string(&full).map_err(|err| format!("Read file failed: {err}"))?;
    let display_path = workspace.display_path(&full);
    read_text_window(
        display_path,
        full.display().to_string(),
        content,
        metadata.len(),
        offset,
        limit,
    )
}

/// Apply the normal read window and output limits to generated internal URLs.
pub fn read_text_content(
    path: &str,
    content: String,
    arguments: &Value,
) -> Result<ReadFileResult, String> {
    let offset = arguments
        .get("offset")
        .and_then(Value::as_u64)
        .unwrap_or(1)
        .max(1) as usize;
    let limit = arguments
        .get("limit")
        .and_then(Value::as_u64)
        .map(|value| value as usize);
    let size = content.len() as u64;
    let mut result = read_text_window(
        path.to_string(),
        path.to_string(),
        content,
        size,
        offset,
        limit,
    )?;
    if result.start_line > result.end_line
        && result.next_offset == Some(result.start_line + 1)
        && result
            .warnings
            .first()
            .is_some_and(|warning| warning.contains("Use bash:"))
    {
        result.warnings = vec![format!(
            "[Line {} exceeds the {}KB limit. Use offset={} to skip it.]",
            result.start_line,
            TOOL_OUTPUT_MAX_BYTES / 1024,
            result.start_line + 1,
        )];
    }
    Ok(result)
}

fn read_text_window(
    display_path: String,
    resolved_path: String,
    content: String,
    file_size: u64,
    offset: usize,
    limit: Option<usize>,
) -> Result<ReadFileResult, String> {
    let lines: Vec<&str> = content.lines().collect();
    let total_lines = lines.len();
    let start = offset.saturating_sub(1);
    offset_in_bounds(offset, start, total_lines)?;
    let start = start.min(total_lines);
    let requested_end = limit
        .map(|lim| start.saturating_add(lim).min(lines.len()))
        .unwrap_or(lines.len());
    let (kept, capped) = truncate_head(&lines[start..requested_end]);
    let end = start + kept;
    let truncated = end < total_lines;
    let returned_content = if offset == 1 && limit.is_none() && capped.is_none() {
        content
    } else {
        lines[start..end].join("\n")
    };
    let next_offset = truncated.then(|| next_offset_after(start, end, kept, capped));
    Ok(ReadFileResult {
        resolved_path,
        content: returned_content,
        total_lines,
        start_line: if total_lines == 0 { 0 } else { start + 1 },
        end_line: end,
        truncated,
        file_size,
        next_offset,
        warnings: continuation_notice(capped, &display_path, start, end, total_lines, next_offset),
        path: display_path,
    })
}

/// 对齐 pi：`offset` 落在文件末尾之后是调用错误，不是「读到 0 行」的空成功。
/// 空文件读 `offset=1` 仍允许（没有行也能给出 0-0 of 0）。
fn offset_in_bounds(offset: usize, start: usize, total_lines: usize) -> Result<(), String> {
    if total_lines > 0 && start >= total_lines {
        return Err(format!(
            "Offset {offset} is beyond end of file ({total_lines} lines total)"
        ));
    }
    Ok(())
}

/// 下一次续读的起始行。
///
/// 常规是 `end + 1`。唯一的例外是**怪物长行**（首行自身就超字节预算 → `kept == 0`
/// 且触顶原因是 `Bytes`）：那一行永远读不出来，`end + 1` 会把 next_offset 停在它
/// 自己身上，模型照做就是原地打转，所以跳到下一行，整行内容交给 warning 指的
/// `run_command`。
///
/// 判据必须同时看 `capped`，**不能只看 `kept == 0`**：`limit=0` 同样得到 `kept == 0`
/// 但 `capped` 是 `None`，那时必须老老实实指回 `end + 1`（= 原地），否则会静默跳过
/// 一行、且因为没触顶连 warning 都不给。
fn next_offset_after(start: usize, end: usize, kept: usize, capped: Option<TruncatedBy>) -> usize {
    if kept == 0 && capped == Some(TruncatedBy::Bytes) {
        start + 2
    } else {
        end + 1
    }
}

/// 触顶原因（照抄 pi `TruncationResult.truncatedBy`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TruncatedBy {
    Lines,
    Bytes,
}

/// 从头保留完整行，直到行数到 [`TOOL_OUTPUT_MAX_LINES`] 或字节到
/// [`TOOL_OUTPUT_MAX_BYTES`]（照抄 pi `truncateHead`：谁先到算谁，绝不返回半行）。
///
/// 返回 `(保留行数, 触顶原因)`；原因为 `None` = 整段都放得下。首行自身就超字节预算
/// → `(0, Some(Bytes))`，由调用方给出 `run_command` 兜底提示（pi 那边指向 bash）。
fn truncate_head(lines: &[&str]) -> (usize, Option<TruncatedBy>) {
    let total_bytes: usize =
        lines.iter().map(|line| line.len()).sum::<usize>() + lines.len().saturating_sub(1);
    if lines.len() <= TOOL_OUTPUT_MAX_LINES && total_bytes <= TOOL_OUTPUT_MAX_BYTES {
        return (lines.len(), None);
    }
    let mut used = 0usize;
    for (idx, line) in lines.iter().enumerate() {
        if idx >= TOOL_OUTPUT_MAX_LINES {
            return (idx, Some(TruncatedBy::Lines));
        }
        let cost = line.len() + usize::from(idx > 0);
        if used + cost > TOOL_OUTPUT_MAX_BYTES {
            return (idx, Some(TruncatedBy::Bytes));
        }
        used += cost;
    }
    (lines.len(), None)
}

/// 给模型的续读通知，照抄 pi `read.ts` 的四种句式；由 `read_file_tool_result` 贴在正文
/// **末尾**（不是头上），这样模型读完一页最后看到的就是下一步。读完了就没有通知。
///
/// - 行数顶到：`[Showing lines X-Y of Z. Use offset=N to continue.]`
/// - 字节顶到：`[Showing lines X-Y of Z (50KB limit). Use offset=N to continue.]`
/// - 自己给的 limit 停下、文件还有：`[R more lines in file. Use offset=N to continue.]`
/// - 首行单行就超预算：指去 bash 单独取那一行；`next_offset` 已跳过它，避免原地打转。
fn continuation_notice(
    capped: Option<TruncatedBy>,
    path: &str,
    start: usize,
    end: usize,
    total_lines: usize,
    next_offset: Option<usize>,
) -> Vec<String> {
    let Some(next) = next_offset else {
        return Vec::new();
    };
    let kb = TOOL_OUTPUT_MAX_BYTES / 1024;
    let first = start + 1;
    match capped {
        // 怪物长行的逃生口。`head -c` 取的是 bash 的**内联**上限而不是 50KB：超过那个数
        // bash 会把输出转存成日志文件，模型还得回头 read 它，那一行依旧超 50KB —— 兜了一圈
        // 回到原点。命令是示例（Windows 上未必有 sed），路径是真路径，模型可以直接照抄。
        Some(TruncatedBy::Bytes) if end == start => vec![format!(
            "[Line {first} exceeds the {kb}KB limit. Use bash: sed -n '{first}p' {path} | head -c {inline}. \
             Or use offset={next} to skip it.]",
            inline = super::shell::MAX_INLINE_COMMAND_OUTPUT_BYTES,
        )],
        Some(TruncatedBy::Bytes) => vec![format!(
            "[Showing lines {first}-{end} of {total_lines} ({kb}KB limit). Use offset={next} to continue.]"
        )],
        Some(TruncatedBy::Lines) => vec![format!(
            "[Showing lines {first}-{end} of {total_lines}. Use offset={next} to continue.]"
        )],
        None => vec![format!(
            "[{remaining} more lines in file. Use offset={next} to continue.]",
            remaining = total_lines.saturating_sub(end),
        )],
    }
}

/// Streams an oversized file line by line, keeping only the requested window in
/// memory. The window obeys the same [`TOOL_OUTPUT_MAX_LINES`] /
/// [`TOOL_OUTPUT_MAX_BYTES`] budget as the in-memory path.
fn read_file_window_streaming(
    workspace: &impl FileWorkspace,
    full: &Path,
    metadata: &fs::Metadata,
    offset: usize,
    limit: Option<usize>,
) -> Result<ReadFileResult, String> {
    use std::io::BufRead;

    let limit = limit
        .unwrap_or(TOOL_OUTPUT_MAX_LINES)
        .clamp(1, TOOL_OUTPUT_MAX_LINES);
    let start = offset.saturating_sub(1);
    let end = start.saturating_add(limit);

    let file = fs::File::open(full).map_err(|err| format!("Read file failed: {err}"))?;
    let reader = std::io::BufReader::new(file);
    let mut window: Vec<String> = Vec::new();
    let mut window_bytes = 0usize;
    let mut window_byte_capped = false;
    let mut total_lines = 0usize;
    for line in reader.lines() {
        let line = line.map_err(|err| format!("Read file failed: {err}"))?;
        if total_lines >= start && total_lines < end && !window_byte_capped {
            // `+1` 是 join("\n") 会补回来的换行符——不算就会比预算多发 (行数-1) 字节，
            // 和非流式路径的 truncate_head 口径对不上。
            let cost = line.len() + usize::from(!window.is_empty());
            if window_bytes + cost > TOOL_OUTPUT_MAX_BYTES {
                window_byte_capped = true;
            } else {
                window_bytes += cost;
                window.push(line);
            }
        }
        total_lines += 1;
    }

    offset_in_bounds(offset, start, total_lines)?;
    let start = start.min(total_lines);
    let kept = window.len();
    let end = (start + kept).min(total_lines);
    let truncated = end < total_lines;
    let capped = if window_byte_capped {
        Some(TruncatedBy::Bytes)
    } else if truncated && kept >= limit && limit == TOOL_OUTPUT_MAX_LINES {
        Some(TruncatedBy::Lines)
    } else {
        None
    };
    let display_path = workspace.display_path(full);
    let next_offset = truncated.then(|| next_offset_after(start, end, kept, capped));
    Ok(ReadFileResult {
        resolved_path: full.display().to_string(),
        content: window.join("\n"),
        total_lines,
        start_line: if total_lines == 0 { 0 } else { start + 1 },
        end_line: end,
        truncated,
        file_size: metadata.len(),
        next_offset,
        warnings: continuation_notice(capped, &display_path, start, end, total_lines, next_offset),
        path: display_path,
    })
}

pub fn write_file(
    workspace: &impl FileWorkspace,
    arguments: &WriteArgs,
) -> Result<FileMutationResult, String> {
    let path = &arguments.path;
    let content = &arguments.content;
    let full = workspace.resolve_write(path)?;
    let _guard = acquire_file_mutation_locks([full.clone()])?;
    let existed = full.is_file();
    // The existing content is only needed for the diff; degrade gracefully on non-UTF-8.
    let before = if existed {
        fs::read_to_string(&full).ok()
    } else {
        None
    };
    let changed = atomic_write_text(&full, content, before.as_deref())
        .map_err(|err| format!("Write file failed: {err}"))?;
    let operation = if !changed {
        "noop"
    } else if existed {
        "overwrite"
    } else {
        "create"
    };
    let diff_omitted = existed && before.is_none();
    let file = if !changed {
        FileMutationFile {
            path: workspace.display_path(&full),
            operation: operation.to_string(),
            bytes_written: 0,
            additions: 0,
            removals: 0,
            diff: String::new(),
        }
    } else if diff_omitted {
        FileMutationFile {
            path: workspace.display_path(&full),
            operation: operation.to_string(),
            bytes_written: content.len() as u64,
            additions: 0,
            removals: 0,
            diff: String::new(),
        }
    } else {
        planned_file_result(workspace, full, operation, before.as_deref(), Some(content))?
    };
    let mut result = file_mutation_result(operation, vec![file]);
    result.target_touched = changed;
    if diff_omitted {
        result
            .warnings
            .push("Existing file content is not valid UTF-8; diff omitted.".to_string());
    }
    Ok(result)
}

pub fn edit_file(
    workspace: &impl FileWorkspace,
    arguments: &Value,
) -> Result<FileMutationResult, String> {
    let path = arguments
        .get("path")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "edit requires path".to_string())?;
    let edits_value = arguments
        .get("edits")
        .and_then(|v| v.as_array())
        .filter(|edits| !edits.is_empty())
        .ok_or_else(|| {
            "edit requires `edits`: a non-empty array of {old_string, new_string}".to_string()
        })?;
    // Parse the edits up front so a malformed entry fails before we touch disk.
    let parsed: Vec<(String, String)> = edits_value
        .iter()
        .enumerate()
        .map(|(i, e)| {
            let old = e
                .get("old_string")
                .and_then(|v| v.as_str())
                .ok_or_else(|| format!("edits[{i}] requires old_string"))?;
            let new = e
                .get("new_string")
                .and_then(|v| v.as_str())
                .ok_or_else(|| format!("edits[{i}] requires new_string"))?;
            Ok((old.to_string(), new.to_string()))
        })
        .collect::<Result<_, String>>()?;

    let full = workspace.resolve_write(path)?;
    let _guard = acquire_file_mutation_locks([full.clone()])?;
    if !full.is_file() {
        return Err(format!("不是可编辑的文件: {path}"));
    }

    let content = fs::read_to_string(&full).map_err(|err| format!("Read file failed: {err}"))?;
    // 行尾归一后再匹配：模型给的 old_string 通常是 LF，而文件可能是 CRLF（Windows 高频），
    // 直接字面 `contains` 会 0 命中。统一归一到 LF 做匹配/替换；写回时 atomic_write_text
    // 依据原文件把 LF 还原成 CRLF（并保留 BOM），磁盘行尾风格不变。
    let normalized_content = normalize_line_endings(&content, "\n");
    // Apply edits in order. Each old_string must occur exactly once in the
    // current working text (no replace_all): a model that wants to change every
    // occurrence lists them as separate, context-extended edits — same safety as
    // the old single-edit uniqueness check, now per edit.
    let mut working = normalized_content.clone();
    let mut warnings = Vec::new();
    let mut applied = 0usize;
    for (i, (old, new)) in parsed.iter().enumerate() {
        let normalized_old = normalize_line_endings(old, "\n");
        let normalized_new = normalize_line_endings(new, "\n");
        if normalized_old == normalized_new {
            warnings.push(format!(
                "edits[{i}]: old_string and new_string are identical; skipped."
            ));
            continue;
        }
        if normalized_old.is_empty() {
            return Err(format!("edits[{i}]: old_string is empty."));
        }
        let count = working.matches(&normalized_old).count();
        if count > 1 {
            return Err(format!(
                "edits[{i}]: old_string appears {count} times; extend it with surrounding context \
                 so it matches exactly one location (replace_all is no longer supported — list each \
                 occurrence as its own edit)."
            ));
        }
        if count == 1 {
            working = working.replacen(&normalized_old, &normalized_new, 1);
            applied += 1;
            continue;
        }

        // Exact match found nothing. Fall back to fuzzy matching: cosmetic unicode
        // differences (NFKC, smart quotes/dashes, whitespace runs) are normalized on
        // BOTH sides, the match is located in normalized space, then mapped back to an
        // ORIGINAL byte range via an alignment table so the replacement preserves the
        // file's real bytes everywhere except the matched span.
        match fuzzy_find_unique(&working, &normalized_old) {
            Ok(range) => {
                working.replace_range(range, &normalized_new);
                applied += 1;
            }
            Err(FuzzyMatchError::NotFound) => {
                return Err(format!(
                    "edits[{i}]: old_string not found in file. Re-read the file and copy an exact, \
                     contiguous snippet including its leading whitespace/indentation. Line endings are \
                     normalized automatically, so a CRLF vs LF mismatch is not the cause."
                ));
            }
            Err(FuzzyMatchError::Ambiguous(n)) => {
                return Err(format!(
                    "edits[{i}]: old_string appears {n} times; extend it with surrounding context \
                     so it matches exactly one location (replace_all is no longer supported — list each \
                     occurrence as its own edit)."
                ));
            }
        }
    }

    if applied == 0 {
        let display_path = workspace.display_path(&full);
        if warnings.is_empty() {
            warnings.push("No edits changed the file.".to_string());
        }
        return Ok(FileMutationResult {
            ok: true,
            operation: "edit".to_string(),
            target_touched: false,
            resolved_path: Some(display_path.clone()),
            files: vec![FileMutationFile {
                path: display_path,
                operation: "noop".to_string(),
                bytes_written: content.len() as u64,
                additions: 0,
                removals: 0,
                diff: String::new(),
            }],
            bytes_written: content.len() as u64,
            additions: 0,
            removals: 0,
            diff: String::new(),
            warnings,
            diagnostics: Vec::new(),
        });
    }

    atomic_write_text(&full, &working, Some(&content))
        .map_err(|err| format!("Write file failed: {err}"))?;
    let mut result = file_mutation_result(
        "edit",
        vec![planned_file_result(
            workspace,
            full,
            "edit",
            Some(&normalized_content),
            Some(&working),
        )?],
    );
    result.warnings.extend(warnings);
    Ok(result)
}

struct FileMutationLocks {
    active: Mutex<HashSet<PathBuf>>,
    ready: Condvar,
}

#[derive(Debug, PartialEq, Eq)]
enum FuzzyMatchError {
    NotFound,
    Ambiguous(usize),
}

/// One normalized character produced from the original text, plus the original
/// byte range it came from. Whitespace runs collapse to a single space whose
/// range spans the whole run, so a normalized-space match maps cleanly back to
/// the original byte offsets.
struct NormChar {
    ch: char,
    start: usize,
    end: usize,
}

/// Normalize a single original char for fuzzy matching: smart quotes/dashes →
/// ASCII, then NFKC. Returns the resulting (usually one) chars. Whitespace is
/// handled by the caller (run collapsing), so this never emits a space here for
/// non-space input.
fn fuzzy_normalize_char(ch: char) -> Vec<char> {
    let mapped = match ch {
        // Smart single quotes / prime → '
        '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}' | '\u{2032}' => '\'',
        // Smart double quotes / double prime → "
        '\u{201C}' | '\u{201D}' | '\u{201E}' | '\u{201F}' | '\u{2033}' => '"',
        // Dashes (hyphen/non-breaking-hyphen/figure/en/em/horizontal-bar/minus) → -
        '\u{2010}' | '\u{2011}' | '\u{2012}' | '\u{2013}' | '\u{2014}' | '\u{2015}'
        | '\u{2212}' => '-',
        other => other,
    };
    mapped.to_string().nfkc().collect()
}

/// Treat any unicode whitespace (incl. NBSP, narrow NBSP, ideographic space) as
/// collapsible whitespace.
fn is_fuzzy_whitespace(ch: char) -> bool {
    ch.is_whitespace()
}

/// Build the normalized form of `text` alongside an alignment table back to the
/// ORIGINAL byte offsets. Whitespace runs collapse to one space spanning the run.
fn build_normalized(text: &str) -> (String, Vec<NormChar>) {
    let mut norm = String::new();
    let mut table: Vec<NormChar> = Vec::new();
    let mut chars = text.char_indices().peekable();
    while let Some((byte_idx, ch)) = chars.next() {
        if is_fuzzy_whitespace(ch) {
            let start = byte_idx;
            let mut end = byte_idx + ch.len_utf8();
            // Consume the rest of the whitespace run.
            while let Some(&(next_idx, next_ch)) = chars.peek() {
                if is_fuzzy_whitespace(next_ch) {
                    end = next_idx + next_ch.len_utf8();
                    chars.next();
                } else {
                    break;
                }
            }
            norm.push(' ');
            table.push(NormChar {
                ch: ' ',
                start,
                end,
            });
            continue;
        }
        let end = byte_idx + ch.len_utf8();
        for mapped in fuzzy_normalize_char(ch) {
            norm.push(mapped);
            table.push(NormChar {
                ch: mapped,
                start: byte_idx,
                end,
            });
        }
    }
    (norm, table)
}

/// Find a unique fuzzy match of `needle` inside `haystack` and return the
/// ORIGINAL byte range in `haystack` it corresponds to. Leading/trailing
/// whitespace of the needle (in normalized space) is trimmed so cosmetic edge
/// whitespace doesn't block the match; the mapped original range still covers
/// exactly the matched original bytes.
fn fuzzy_find_unique(
    haystack: &str,
    needle: &str,
) -> Result<std::ops::Range<usize>, FuzzyMatchError> {
    let (norm_hay, hay_table) = build_normalized(haystack);
    let (norm_needle, _needle_table) = build_normalized(needle);
    let needle_trimmed = norm_needle.trim();
    if needle_trimmed.is_empty() {
        return Err(FuzzyMatchError::NotFound);
    }

    // Collect all non-overlapping occurrences in normalized space.
    let mut occurrences: Vec<(usize, usize)> = Vec::new();
    let mut search_from = 0usize;
    while let Some(rel) = norm_hay[search_from..].find(needle_trimmed) {
        let start = search_from + rel;
        let end = start + needle_trimmed.len();
        occurrences.push((start, end));
        // Advance past this match so overlapping matches aren't double-counted.
        search_from = end;
    }

    match occurrences.len() {
        0 => Err(FuzzyMatchError::NotFound),
        1 => {
            let (norm_start, norm_end) = occurrences[0];
            Ok(map_norm_range_to_original(&hay_table, norm_start, norm_end))
        }
        n => Err(FuzzyMatchError::Ambiguous(n)),
    }
}

/// Map a byte range in the normalized string to the spanning original byte range
/// using the per-normalized-char alignment table.
fn map_norm_range_to_original(
    table: &[NormChar],
    norm_start: usize,
    norm_end: usize,
) -> std::ops::Range<usize> {
    let mut byte = 0usize;
    let mut first: Option<usize> = None;
    let mut last: Option<usize> = None;
    for (idx, nc) in table.iter().enumerate() {
        let ch_len = nc.ch.len_utf8();
        let ch_start = byte;
        let ch_end = byte + ch_len;
        // Overlap test against [norm_start, norm_end).
        if ch_start < norm_end && ch_end > norm_start {
            if first.is_none() {
                first = Some(idx);
            }
            last = Some(idx);
        }
        byte = ch_end;
        if byte >= norm_end {
            break;
        }
    }
    match (first, last) {
        (Some(f), Some(l)) => table[f].start..table[l].end,
        // Should not happen for a non-empty match; fall back to a no-op range.
        _ => 0..0,
    }
}

struct FileMutationLockGuard {
    paths: Vec<PathBuf>,
}

impl Drop for FileMutationLockGuard {
    fn drop(&mut self) {
        let Some(locks) = FILE_MUTATION_LOCKS.get() else {
            return;
        };
        let Ok(mut active) = locks.active.lock() else {
            return;
        };
        for path in &self.paths {
            active.remove(path);
        }
        locks.ready.notify_all();
    }
}

fn acquire_file_mutation_locks<I>(paths: I) -> Result<FileMutationLockGuard, String>
where
    I: IntoIterator<Item = PathBuf>,
{
    let locks = FILE_MUTATION_LOCKS.get_or_init(|| FileMutationLocks {
        active: Mutex::new(HashSet::new()),
        ready: Condvar::new(),
    });
    let mut paths = paths.into_iter().collect::<Vec<_>>();
    paths.sort();
    paths.dedup();
    let mut active = locks
        .active
        .lock()
        .map_err(|_| "File mutation lock is unavailable".to_string())?;
    while paths.iter().any(|path| active.contains(path)) {
        active = locks
            .ready
            .wait(active)
            .map_err(|_| "File mutation lock is unavailable".to_string())?;
    }
    for path in &paths {
        active.insert(path.clone());
    }
    Ok(FileMutationLockGuard { paths })
}

fn file_mutation_result(operation: &str, files: Vec<FileMutationFile>) -> FileMutationResult {
    let resolved_path = files
        .first()
        .filter(|_| files.len() == 1)
        .map(|file| file.path.clone());
    let bytes_written = files.iter().map(|file| file.bytes_written).sum();
    let additions = files.iter().map(|file| file.additions).sum();
    let removals = files.iter().map(|file| file.removals).sum();
    let diff = files
        .iter()
        .map(|file| file.diff.as_str())
        .filter(|diff| !diff.is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    FileMutationResult {
        ok: true,
        operation: operation.to_string(),
        target_touched: true,
        resolved_path,
        files,
        bytes_written,
        additions,
        removals,
        diff,
        warnings: Vec::new(),
        diagnostics: Vec::new(),
    }
}

fn atomic_write_text(
    target: &Path,
    content: &str,
    existing_text: Option<&str>,
) -> Result<bool, String> {
    let mut text = content.to_string();
    if let Some(existing) = existing_text {
        if existing.contains("\r\n") {
            text = normalize_line_endings(&text, "\r\n");
        }
        if existing.starts_with(UTF8_BOM) && !text.starts_with(UTF8_BOM) {
            text = format!("{UTF8_BOM}{text}");
        }
    }
    if existing_text == Some(text.as_str()) {
        return Ok(false);
    }
    atomic_write_bytes(target, text.as_bytes(), existing_text)?;
    Ok(true)
}

fn normalize_line_endings(content: &str, target: &str) -> String {
    let lf = content.replace("\r\n", "\n").replace('\r', "\n");
    if target == "\r\n" {
        lf.replace('\n', "\r\n")
    } else {
        lf
    }
}

fn atomic_write_bytes(
    target: &Path,
    bytes: &[u8],
    existing_text: Option<&str>,
) -> Result<(), String> {
    let parent = target
        .parent()
        .ok_or_else(|| "Target path has no parent directory".to_string())?;
    fs::create_dir_all(parent).map_err(|err| format!("Create parent dirs failed: {err}"))?;
    let file_name = target
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("file");
    let tmp = parent.join(format!(
        ".kivio-tmp-{}-{file_name}",
        Uuid::new_v4().simple()
    ));
    {
        let mut file =
            fs::File::create_new(&tmp).map_err(|err| format!("Create temp file failed: {err}"))?;
        file.write_all(bytes)
            .map_err(|err| format!("Write temp file failed: {err}"))?;
        file.sync_all()
            .map_err(|err| format!("Sync temp file failed: {err}"))?;
    }
    #[cfg(unix)]
    if target.exists() {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(metadata) = fs::metadata(target) {
            let _ = fs::set_permissions(
                &tmp,
                fs::Permissions::from_mode(metadata.permissions().mode()),
            );
        }
    }
    // rename replaces existing files on Windows and Unix. Never unlink the
    // target first: failed commits must leave the previous content intact.
    for attempt in 0..3 {
        if let Some(expected) = existing_text {
            if !matches!(fs::read_to_string(target), Ok(actual) if actual == expected) {
                let _ = fs::remove_file(&tmp);
                return Err("Target changed during editing. Re-read it before retrying.".into());
            }
        }
        match fs::rename(&tmp, target) {
            Ok(()) => return Ok(()),
            Err(err) => {
                // Windows antivirus/open handles can briefly deny replacement.
                // Retry only those errors, using the same fully synced file.
                let retryable = matches!(
                    err.kind(),
                    std::io::ErrorKind::Interrupted | std::io::ErrorKind::WouldBlock
                ) || (cfg!(windows)
                    && matches!(err.raw_os_error(), Some(5 | 32 | 33)));
                if retryable && attempt < 2 {
                    std::thread::sleep(std::time::Duration::from_millis(20 * (attempt + 1)));
                    continue;
                }
                return Err(format!(
                    "Replace file failed: {err}. Replacement content retained at {}",
                    tmp.display()
                ));
            }
        }
    }
    unreachable!()
}

fn planned_file_result(
    workspace: &impl FileWorkspace,
    path: PathBuf,
    operation: &str,
    before: Option<&str>,
    after: Option<&str>,
) -> Result<FileMutationFile, String> {
    let display_path = workspace.display_path(&path);
    let (diff, additions, removals) = unified_diff(&display_path, before, after);
    Ok(FileMutationFile {
        path: display_path,
        operation: operation.to_string(),
        bytes_written: after.map(|content| content.len() as u64).unwrap_or(0),
        additions,
        removals,
        diff,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DiffOpKind {
    Equal,
    Remove,
    Add,
}

#[derive(Debug)]
struct DiffOp<'a> {
    kind: DiffOpKind,
    text: &'a str,
}

fn unified_diff(path: &str, before: Option<&str>, after: Option<&str>) -> (String, usize, usize) {
    let old_lines = diff_lines(before.unwrap_or(""));
    let new_lines = diff_lines(after.unwrap_or(""));
    if old_lines == new_lines {
        return (String::new(), 0, 0);
    }

    let mut prefix = 0usize;
    while prefix < old_lines.len()
        && prefix < new_lines.len()
        && old_lines[prefix] == new_lines[prefix]
    {
        prefix += 1;
    }

    let mut old_end = old_lines.len();
    let mut new_end = new_lines.len();
    while old_end > prefix && new_end > prefix && old_lines[old_end - 1] == new_lines[new_end - 1] {
        old_end -= 1;
        new_end -= 1;
    }

    let ops = build_diff_ops(&old_lines, &new_lines, prefix, old_end, new_end);

    let changed: Vec<usize> = ops
        .iter()
        .enumerate()
        .filter(|(_, op)| op.kind != DiffOpKind::Equal)
        .map(|(idx, _)| idx)
        .collect();
    if changed.is_empty() {
        return (String::new(), 0, 0);
    }

    // Prefix sums of old/new lines consumed before each op index.
    let mut old_consumed = vec![0usize; ops.len() + 1];
    let mut new_consumed = vec![0usize; ops.len() + 1];
    for (idx, op) in ops.iter().enumerate() {
        old_consumed[idx + 1] = old_consumed[idx]
            + usize::from(matches!(op.kind, DiffOpKind::Equal | DiffOpKind::Remove));
        new_consumed[idx + 1] =
            new_consumed[idx] + usize::from(matches!(op.kind, DiffOpKind::Equal | DiffOpKind::Add));
    }

    // Group changed ops into hunks: runs separated by 7+ unchanged lines split.
    let mut groups: Vec<(usize, usize)> = Vec::new();
    let mut group_start = changed[0];
    let mut group_last = changed[0];
    for &idx in &changed[1..] {
        if idx - group_last - 1 >= 7 {
            groups.push((group_start, group_last));
            group_start = idx;
        }
        group_last = idx;
    }
    groups.push((group_start, group_last));

    let old_header = if before.is_none() {
        "/dev/null".to_string()
    } else {
        format!("a/{path}")
    };
    let new_header = if after.is_none() {
        "/dev/null".to_string()
    } else {
        format!("b/{path}")
    };
    let mut out = String::new();
    out.push_str(&format!("--- {old_header}\n+++ {new_header}\n"));
    let mut additions = 0usize;
    let mut removals = 0usize;
    for (first, last) in groups {
        let hunk_start = first.saturating_sub(3);
        let hunk_end = (last + 4).min(ops.len());
        let old_count = old_consumed[hunk_end] - old_consumed[hunk_start];
        let new_count = new_consumed[hunk_end] - new_consumed[hunk_start];
        let old_start = if old_count == 0 {
            old_consumed[hunk_start]
        } else {
            old_consumed[hunk_start] + 1
        };
        let new_start = if new_count == 0 {
            new_consumed[hunk_start]
        } else {
            new_consumed[hunk_start] + 1
        };
        out.push_str(&format!(
            "@@ -{old_start},{old_count} +{new_start},{new_count} @@\n"
        ));
        for op in &ops[hunk_start..hunk_end] {
            match op.kind {
                DiffOpKind::Equal => out.push_str(&format!(" {}\n", op.text)),
                DiffOpKind::Remove => {
                    removals += 1;
                    out.push_str(&format!("-{}\n", op.text));
                }
                DiffOpKind::Add => {
                    additions += 1;
                    out.push_str(&format!("+{}\n", op.text));
                }
            }
        }
    }
    (out, additions, removals)
}

fn build_diff_ops<'a>(
    old_lines: &'a [String],
    new_lines: &'a [String],
    prefix: usize,
    old_end: usize,
    new_end: usize,
) -> Vec<DiffOp<'a>> {
    let mut ops = Vec::with_capacity(old_lines.len() + new_lines.len());
    for line in &old_lines[..prefix] {
        ops.push(DiffOp {
            kind: DiffOpKind::Equal,
            text: line,
        });
    }
    let middle_old = &old_lines[prefix..old_end];
    let middle_new = &new_lines[prefix..new_end];
    // A disjoint rewrite has no common lines: emit its exact result directly.
    // Otherwise Myers preserves unchanged islands without allocating an N*M table.
    let old_set: HashSet<&str> = middle_old.iter().map(String::as_str).collect();
    if !middle_new
        .iter()
        .any(|line| old_set.contains(line.as_str()))
    {
        ops.extend(middle_old.iter().map(|text| DiffOp {
            kind: DiffOpKind::Remove,
            text,
        }));
        ops.extend(middle_new.iter().map(|text| DiffOp {
            kind: DiffOpKind::Add,
            text,
        }));
    } else {
        for change in
            similar::capture_diff_slices(similar::Algorithm::Myers, middle_old, middle_new)
        {
            if change.tag() == similar::DiffTag::Equal {
                ops.extend(middle_old[change.old_range()].iter().map(|text| DiffOp {
                    kind: DiffOpKind::Equal,
                    text,
                }));
            } else {
                ops.extend(middle_old[change.old_range()].iter().map(|text| DiffOp {
                    kind: DiffOpKind::Remove,
                    text,
                }));
                ops.extend(middle_new[change.new_range()].iter().map(|text| DiffOp {
                    kind: DiffOpKind::Add,
                    text,
                }));
            }
        }
    }
    for line in &old_lines[old_end..] {
        ops.push(DiffOp {
            kind: DiffOpKind::Equal,
            text: line,
        });
    }
    ops
}

fn diff_lines(content: &str) -> Vec<String> {
    if content.is_empty() {
        return Vec::new();
    }
    let normalized = content.replace("\r\n", "\n");
    let mut lines = normalized
        .split('\n')
        .map(str::to_string)
        .collect::<Vec<_>>();
    if normalized.ends_with('\n') {
        lines.pop();
    }
    lines
}

fn mutation_operation_label(operation: &str) -> &'static str {
    match operation {
        "create" => "Created",
        "overwrite" => "Overwrote",
        "edit" => "Updated",
        "delete" => "Deleted",
        "noop" => "No changes",
        _ => "Changed",
    }
}

pub fn list_dir(workspace: &impl FileWorkspace, arguments: &Value) -> Result<String, String> {
    let path = arguments
        .get("path")
        .and_then(|v| v.as_str())
        .unwrap_or(".");
    let include_hidden = arguments
        .get("include_hidden")
        .or_else(|| arguments.get("includeHidden"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let max_entries = arguments
        .get("max_entries")
        .or_else(|| arguments.get("maxEntries"))
        .and_then(|v| v.as_u64())
        .map(|v| v as usize)
        .unwrap_or(200)
        .clamp(1, MAX_LIST_ENTRIES);

    let dir = workspace.resolve_read(path)?;
    if !dir.is_dir() {
        return Err(format!("不是可列出的文件夹: {path}"));
    }

    let mut entries = Vec::new();
    for entry in fs::read_dir(&dir).map_err(|err| format!("Read directory failed: {err}"))? {
        let entry = entry.map_err(|err| format!("Read directory entry failed: {err}"))?;
        let path = entry.path();
        if (!include_hidden && is_hidden_path(&path))
            || excluded_entry(
                workspace,
                &path,
                entry.file_type().map_or(true, |kind| kind.is_symlink()),
            )
        {
            continue;
        }
        let metadata = entry
            .metadata()
            .map_err(|err| format!("Read entry metadata failed: {err}"))?;
        entries.push(path_info(workspace, &path, &metadata)?);
    }

    entries.sort_by(|a, b| {
        a.get("type")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .cmp(b.get("type").and_then(|v| v.as_str()).unwrap_or(""))
            .then_with(|| {
                a.get("path")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .cmp(b.get("path").and_then(|v| v.as_str()).unwrap_or(""))
            })
    });
    let truncated = entries.len() > max_entries;
    entries.truncate(max_entries);

    format_json(json!({
        "path": workspace.display_path(&dir),
        "entries": entries,
        "truncated": truncated
    }))
}

pub fn glob_files(workspace: &impl FileWorkspace, arguments: &Value) -> Result<String, String> {
    let pattern = required_string(arguments, "pattern")?;
    validate_glob_pattern(pattern)?;
    let include_hidden = arguments
        .get("include_hidden")
        .or_else(|| arguments.get("includeHidden"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let max_results = arguments
        .get("max_results")
        .or_else(|| arguments.get("maxResults"))
        .and_then(|v| v.as_u64())
        .map(|v| v as usize)
        .unwrap_or(200)
        .clamp(1, MAX_GLOB_RESULTS);
    let root = workspace.resolve_read(
        arguments
            .get("path")
            .and_then(|v| v.as_str())
            .unwrap_or("."),
    )?;
    if !root.is_dir() {
        return Err("glob_files path must be a directory".to_string());
    }

    let mut matches = Vec::new();
    for path in walk_paths(workspace, &root, true, include_hidden, MAX_SEARCH_FILES)? {
        let rel = relative_slash_path(&root, &path);
        let file_name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("");
        if glob_match(pattern, &rel) || (!pattern.contains('/') && glob_match(pattern, file_name)) {
            let metadata =
                fs::metadata(&path).map_err(|err| format!("Read metadata failed: {err}"))?;
            matches.push(path_info(workspace, &path, &metadata)?);
            if matches.len() >= max_results {
                break;
            }
        }
    }

    format_json(json!({
        "pattern": pattern,
        "matches": matches,
        "truncated": matches.len() >= max_results
    }))
}

pub fn search_files(workspace: &impl FileWorkspace, arguments: &Value) -> Result<String, String> {
    // `query` 为主名；接受 `pattern` 作为别名——模型常受 grep/Claude Code 的 Grep 习惯影响
    // 传 `pattern`，否则要白白浪费一轮重试（和已有的 caseSensitive/maxResults 别名一致）。
    let query = arguments
        .get("query")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            arguments
                .get("pattern")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
        })
        .ok_or_else(|| "search_files requires query (or its alias pattern)".to_string())?;
    let search_root = workspace.resolve_read(
        arguments
            .get("path")
            .and_then(|v| v.as_str())
            .unwrap_or("."),
    )?;
    if !search_root.exists() {
        let display = arguments
            .get("path")
            .and_then(|v| v.as_str())
            .unwrap_or(".");
        return Err(format!("search_files path not found: {display}"));
    }
    let case_sensitive = arguments
        .get("case_sensitive")
        .or_else(|| arguments.get("caseSensitive"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let include_hidden = arguments
        .get("include_hidden")
        .or_else(|| arguments.get("includeHidden"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let use_regex = arguments
        .get("regex")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let max_results = arguments
        .get("max_results")
        .or_else(|| arguments.get("maxResults"))
        .and_then(|v| v.as_u64())
        .map(|v| v as usize)
        .unwrap_or(100)
        .clamp(1, MAX_SEARCH_MATCHES);
    let output_mode = arguments
        .get("output_mode")
        .or_else(|| arguments.get("outputMode"))
        .and_then(|v| v.as_str())
        .unwrap_or("content");
    if !matches!(output_mode, "content" | "files_with_matches" | "count") {
        return Err("output_mode must be one of: content, files_with_matches, count".to_string());
    }
    // Optional context lines emitted before/after each content match (default 0).
    let context = arguments
        .get("context")
        .and_then(|v| v.as_u64())
        .map(|v| v as usize)
        .unwrap_or(0);
    let glob = arguments
        .get("glob")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|g| !g.is_empty());
    // `*.{py,ts}` 花括号展开：把单个 glob 展开成多个候选 patterns，每个文件满足任一即通过。
    let glob_patterns: Vec<String> = glob.map(expand_glob_braces).unwrap_or_default();

    // 匹配器：regex 为可选（默认 false 走字面量子串，保持向后兼容的旧行为）。
    enum Matcher {
        Regex(regex::Regex),
        Literal(String),
    }
    let matcher = if use_regex {
        let re = regex::RegexBuilder::new(query)
            .case_insensitive(!case_sensitive)
            .build()
            .map_err(|err| format!("Invalid regex: {err}"))?;
        Matcher::Regex(re)
    } else if case_sensitive {
        Matcher::Literal(query.to_string())
    } else {
        Matcher::Literal(query.to_lowercase())
    };
    let is_match = |line: &str| -> bool {
        match &matcher {
            Matcher::Regex(re) => re.is_match(line),
            Matcher::Literal(needle) if case_sensitive => line.contains(needle.as_str()),
            Matcher::Literal(needle) => line.to_lowercase().contains(needle.as_str()),
        }
    };

    let (scan_root, paths, walk_truncated) = if search_root.is_dir() {
        let paths = walk_paths(
            workspace,
            &search_root,
            true,
            include_hidden,
            MAX_SEARCH_FILES,
        )?;
        let walk_truncated = paths.len() >= MAX_SEARCH_FILES;
        (search_root.clone(), paths, walk_truncated)
    } else if search_root.is_file() {
        let scan_root = search_root
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        (scan_root, vec![search_root.clone()], false)
    } else {
        let display = workspace.display_path(&search_root);
        return Err(format!(
            "search_files path is neither a file nor a directory: {display}"
        ));
    };
    let mut files_scanned = 0usize;
    let mut content_matches = Vec::new();
    let mut files_with_matches = Vec::new();
    let mut counts = Vec::new();
    let mut limit_hit = false;

    'outer: for path in paths {
        if !path.is_file() {
            continue;
        }
        if !glob_patterns.is_empty() {
            let rel = relative_slash_path(&scan_root, &path);
            let file_name = path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("");
            let matches_any = glob_patterns
                .iter()
                .any(|p| glob_match(p, &rel) || (!p.contains('/') && glob_match(p, file_name)));
            if !matches_any {
                continue;
            }
        }
        let metadata = fs::metadata(&path).map_err(|err| format!("Read metadata failed: {err}"))?;
        if metadata.len() > MAX_SEARCH_FILE_BYTES {
            continue;
        }
        let Ok(content) = fs::read_to_string(&path) else {
            continue;
        };
        files_scanned += 1;
        let display = workspace.display_path(&path);
        let mut file_count = 0usize;
        let lines: Vec<&str> = content.lines().collect();
        for (idx, line) in lines.iter().enumerate() {
            if !is_match(line) {
                continue;
            }
            file_count += 1;
            if output_mode == "content" {
                let mut entry = json!({
                    "path": display,
                    "line": idx + 1,
                    "text": cap_grep_line(line),
                });
                if context > 0 {
                    let before_start = idx.saturating_sub(context);
                    let after_end = (idx + 1).saturating_add(context).min(lines.len());
                    let before: Vec<Value> = (before_start..idx)
                        .map(|i| json!({ "line": i + 1, "text": cap_grep_line(lines[i]) }))
                        .collect();
                    let after: Vec<Value> = ((idx + 1)..after_end)
                        .map(|i| json!({ "line": i + 1, "text": cap_grep_line(lines[i]) }))
                        .collect();
                    entry["before"] = json!(before);
                    entry["after"] = json!(after);
                }
                content_matches.push(entry);
                if content_matches.len() >= max_results {
                    limit_hit = true;
                    break 'outer;
                }
            }
        }
        if file_count > 0 {
            match output_mode {
                "files_with_matches" => {
                    files_with_matches.push(json!(display));
                    if files_with_matches.len() >= max_results {
                        limit_hit = true;
                        break 'outer;
                    }
                }
                "count" => {
                    counts.push(json!({ "path": display, "count": file_count }));
                    if counts.len() >= max_results {
                        limit_hit = true;
                        break 'outer;
                    }
                }
                _ => {}
            }
        }
    }

    let mut out = json!({
        "query": query,
        "regex": use_regex,
        "mode": output_mode,
        "files_scanned": files_scanned,
        "truncated": limit_hit,
        "walk_truncated": walk_truncated,
    });
    match output_mode {
        "files_with_matches" => {
            out["files"] = json!(files_with_matches);
        }
        "count" => {
            let total: u64 = counts.iter().filter_map(|c| c["count"].as_u64()).sum();
            out["counts"] = json!(counts);
            out["total"] = json!(total);
        }
        _ => {
            out["matches"] = json!(content_matches);
        }
    }
    format_json(out)
}

/// Cap a single grep output line at MAX_GREP_LINE_CHARS chars, appending a marker
/// when truncated. Counts by chars (not bytes) and respects char boundaries.
fn cap_grep_line(line: &str) -> String {
    if line.chars().count() <= MAX_GREP_LINE_CHARS {
        return line.to_string();
    }
    let truncated: String = line.chars().take(MAX_GREP_LINE_CHARS).collect();
    format!("{truncated}... [line truncated to {MAX_GREP_LINE_CHARS} chars]")
}

fn required_string<'a>(arguments: &'a Value, key: &str) -> Result<&'a str, String> {
    arguments
        .get(key)
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| format!("{key} is required"))
}

fn format_json(value: Value) -> Result<String, String> {
    serde_json::to_string_pretty(&value)
        .map_err(|err| format!("Serialize tool result failed: {err}"))
}

fn validate_glob_pattern(pattern: &str) -> Result<(), String> {
    let pattern_path = Path::new(pattern);
    if pattern_path.is_absolute() {
        return Err(
            "glob_files pattern must be relative to the search path; put the directory in path instead."
                .to_string(),
        );
    }
    if pattern_path
        .components()
        .any(|component| matches!(component, std::path::Component::ParentDir))
    {
        return Err("glob_files pattern cannot contain '..'.".to_string());
    }
    Ok(())
}

fn path_info(
    workspace: &impl FileWorkspace,
    path: &Path,
    metadata: &fs::Metadata,
) -> Result<Value, String> {
    let kind = if metadata.is_dir() {
        "directory"
    } else if metadata.is_file() {
        "file"
    } else {
        "other"
    };
    let modified = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_secs());
    Ok(json!({
        "path": workspace.display_path(path),
        "type": kind,
        "sizeBytes": metadata.len(),
        "modifiedAt": modified
    }))
}

fn is_hidden_path(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .map(|name| name.starts_with('.'))
        .unwrap_or(false)
}

/// Walk a directory tree, honoring `.gitignore` (and `.ignore`, global gitignore,
/// parent ignores) via the `ignore` crate — the same engine ripgrep uses — so
/// grep/find skip `node_modules`, `target`, `dist`, etc. automatically. A small
/// hardcoded floor (`DEFAULT_IGNORED_DIRS`) is always skipped too, so repos with
/// no `.gitignore` still avoid the obvious noise. `include_hidden` toggles
/// dotfile visibility (gitignore is still respected either way, like `rg --hidden`).
fn walk_paths(
    workspace: &impl FileWorkspace,
    root: &Path,
    recursive: bool,
    include_hidden: bool,
    max_paths: usize,
) -> Result<Vec<PathBuf>, String> {
    let workspace = workspace.clone();
    let mut builder = ignore::WalkBuilder::new(root);
    builder
        .hidden(!include_hidden)
        .git_ignore(true)
        .git_global(true)
        .git_exclude(true)
        .parents(true)
        // Honor .gitignore even when the directory isn't inside a git repo.
        .require_git(false)
        .max_depth(if recursive { None } else { Some(1) })
        .filter_entry(move |entry| {
            // Never prune the search root itself (depth 0) — the `ignore` crate
            // applies this predicate to the root too, so without this guard a
            // search rooted at a dir literally named `build`/`dist`/`target`/…
            // would return nothing. Only prune DIRECTORIES whose name is in the
            // floor list; a regular file that happens to share the name stays.
            if entry.depth() == 0 {
                return true;
            }
            if excluded_entry(&workspace, entry.path(), entry.path_is_symlink()) {
                return false;
            }
            let is_dir = entry.file_type().map(|ft| ft.is_dir()).unwrap_or(false);
            if !is_dir {
                return true;
            }
            entry
                .file_name()
                .to_str()
                .map(|name| !DEFAULT_IGNORED_DIRS.contains(&name))
                .unwrap_or(true)
        });

    let mut out = Vec::new();
    for result in builder.build() {
        let entry = match result {
            Ok(entry) => entry,
            // Skip unreadable entries (permissions, races) rather than failing
            // the whole walk.
            Err(_) => continue,
        };
        // The walk yields the root itself at depth 0; callers want its contents.
        if entry.depth() == 0 {
            continue;
        }
        out.push(entry.into_path());
        if out.len() >= max_paths {
            break;
        }
    }
    Ok(out)
}

fn relative_slash_path(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .components()
        .map(|component| component.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

/// 展开 glob 花括号语法：`*.{py,ts}` → `["*.py", "*.ts"]`，`{a,b}/*.rs` → `["a/*.rs", "b/*.rs"]`。
/// 无花括号时直接返回单元素 Vec。嵌套花括号不支持（返回原始 pattern）。
fn expand_glob_braces(pattern: &str) -> Vec<String> {
    if let Some(open) = pattern.find('{') {
        if let Some(close) = pattern[open..].find('}') {
            let close = open + close;
            let prefix = &pattern[..open];
            let suffix = &pattern[close + 1..];
            let alternatives = &pattern[open + 1..close];
            return alternatives
                .split(',')
                .map(|alt| format!("{}{}{}", prefix, alt.trim(), suffix))
                .collect();
        }
    }
    vec![pattern.to_string()]
}

fn glob_match(pattern: &str, value: &str) -> bool {
    let pattern_parts: Vec<&str> = pattern.split('/').filter(|part| !part.is_empty()).collect();
    let value_parts: Vec<&str> = value.split('/').filter(|part| !part.is_empty()).collect();
    glob_match_parts(&pattern_parts, &value_parts)
}

fn glob_match_parts(pattern: &[&str], value: &[&str]) -> bool {
    if pattern.is_empty() {
        return value.is_empty();
    }
    if pattern[0] == "**" {
        return glob_match_parts(&pattern[1..], value)
            || (!value.is_empty() && glob_match_parts(pattern, &value[1..]));
    }
    if value.is_empty() {
        return false;
    }
    segment_match(pattern[0], value[0]) && glob_match_parts(&pattern[1..], &value[1..])
}

fn segment_match(pattern: &str, value: &str) -> bool {
    let p = pattern.as_bytes();
    let v = value.as_bytes();
    let (mut pi, mut vi) = (0usize, 0usize);
    let mut star: Option<usize> = None;
    let mut star_match = 0usize;
    while vi < v.len() {
        if pi < p.len() && (p[pi] == b'?' || p[pi] == v[vi]) {
            pi += 1;
            vi += 1;
        } else if pi < p.len() && p[pi] == b'*' {
            star = Some(pi);
            star_match = vi;
            pi += 1;
        } else if let Some(star_idx) = star {
            pi = star_idx + 1;
            star_match += 1;
            vi = star_match;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == b'*' {
        pi += 1;
    }
    pi == p.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_edit_preserves_external_write() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("source");
        fs::write(&target, "changed by user").unwrap();
        assert!(atomic_write_bytes(&target, b"new", Some("stale"))
            .unwrap_err()
            .contains("changed"));
        assert_eq!(fs::read_to_string(target).unwrap(), "changed by user");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn truncate_head_matches_pi_semantics() {
        // Fits → untouched.
        assert_eq!(truncate_head(&["a", "b"]), (2, None));
        // Line budget wins when lines are short.
        let short: Vec<&str> = vec!["a"; TOOL_OUTPUT_MAX_LINES + 10];
        assert_eq!(
            truncate_head(&short),
            (TOOL_OUTPUT_MAX_LINES, Some(TruncatedBy::Lines))
        );
        // Byte budget wins when lines are long, and only whole lines come back.
        let long = "q".repeat(30 * 1024);
        let fat: Vec<&str> = vec![long.as_str(); 5];
        assert_eq!(truncate_head(&fat), (1, Some(TruncatedBy::Bytes)));
        // First line alone over budget → nothing kept.
        let huge = "q".repeat(TOOL_OUTPUT_MAX_BYTES + 1);
        assert_eq!(
            truncate_head(&[huge.as_str(), "tail"]),
            (0, Some(TruncatedBy::Bytes))
        );
        assert_eq!(truncate_head(&[]), (0, None));
    }

    #[test]
    fn cap_grep_line_truncates_long_lines() {
        let short = "abc";
        assert_eq!(cap_grep_line(short), short);
        let long: String = "x".repeat(MAX_GREP_LINE_CHARS + 50);
        let capped = cap_grep_line(&long);
        assert!(capped.starts_with(&"x".repeat(MAX_GREP_LINE_CHARS)));
        assert!(capped.contains("line truncated"));
        assert_eq!(
            capped.chars().filter(|c| *c == 'x').count(),
            MAX_GREP_LINE_CHARS
        );
    }

    #[test]
    fn expand_glob_braces_splits_alternatives() {
        assert_eq!(
            expand_glob_braces("*.{py,ts}"),
            vec!["*.py".to_string(), "*.ts".to_string()]
        );
        assert_eq!(
            expand_glob_braces("src/{a,b,c}.rs"),
            vec![
                "src/a.rs".to_string(),
                "src/b.rs".to_string(),
                "src/c.rs".to_string()
            ]
        );
        assert_eq!(expand_glob_braces("*.rs"), vec!["*.rs".to_string()]);
        assert_eq!(expand_glob_braces("*.{rs}"), vec!["*.rs".to_string()]);
    }

    #[test]
    fn diff_counts_match_lcs_for_repeated_lines_and_empty_files() {
        // Independent small-input oracle, including ambiguous repeated lines.
        let sequences: Vec<String> = (0..=5)
            .flat_map(|len| {
                (0..(1usize << len)).map(move |bits| {
                    (0..len)
                        .map(|i| if bits & (1 << i) == 0 { "a\n" } else { "b\n" })
                        .collect()
                })
            })
            .collect();
        for old in &sequences {
            for new in &sequences {
                let a: Vec<_> = old.lines().collect();
                let b: Vec<_> = new.lines().collect();
                let mut lcs = vec![vec![0usize; b.len() + 1]; a.len() + 1];
                for i in 0..a.len() {
                    for j in 0..b.len() {
                        lcs[i + 1][j + 1] = if a[i] == b[j] {
                            lcs[i][j] + 1
                        } else {
                            lcs[i][j + 1].max(lcs[i + 1][j])
                        };
                    }
                }
                let (_, additions, removals) = unified_diff("repeat.txt", Some(old), Some(new));
                let common = lcs[a.len()][b.len()];
                assert_eq!(
                    (additions, removals),
                    (b.len() - common, a.len() - common),
                    "{old:?} -> {new:?}"
                );
            }
        }
    }

    #[test]
    fn diff_large_disjoint_rewrite_has_exact_counts() {
        let old = (0..10_000)
            .map(|i| format!("old {i}\n"))
            .collect::<String>();
        let new = (0..10_000)
            .map(|i| format!("new {i}\n"))
            .collect::<String>();
        let (diff, additions, removals) = unified_diff("rewrite.txt", Some(&old), Some(&new));
        assert_eq!((additions, removals), (10_000, 10_000));
        assert_eq!(diff.matches("@@ -").count(), 1);
        assert!(diff.contains("-old 9999\n") && diff.contains("+new 9999\n"));
    }

    #[test]
    fn failed_file_commit_preserves_target_and_reports_recovery_file() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target");
        fs::create_dir(&target).unwrap();
        fs::write(target.join("keep"), "original").unwrap();
        let error = atomic_write_bytes(&target, b"replacement", None).unwrap_err();
        assert_eq!(fs::read_to_string(target.join("keep")).unwrap(), "original");
        let recovery = fs::read_dir(dir.path())
            .unwrap()
            .filter_map(Result::ok)
            .find(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".kivio-tmp-")
            })
            .expect("failed commit must retain the complete replacement");
        assert_eq!(fs::read(recovery.path()).unwrap(), b"replacement");
        assert!(error.contains(recovery.path().to_string_lossy().as_ref()));
    }
}
