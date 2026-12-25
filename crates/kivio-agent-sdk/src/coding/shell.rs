//! Foreground execution for approved tools. This module does not grant permissions
//! or select a shell. The host supplies both the command and output redaction.

use std::path::PathBuf;
use tokio::process::Command;

#[derive(Clone, Copy)]
pub enum OutputPolicy {
    /// Keep only the first max_bytes per stream in memory, without a disk log.
    Inline { max_bytes: usize },
    /// Retain a private log above the inline threshold and report a bounded tail.
    KeepLargeLog,
}

/// A fresh copy is used per stream so filters can buffer split secrets.
pub trait OutputFilter: Clone {
    fn push(&mut self, chunk: &[u8], eof: bool) -> Vec<u8>;
}

#[derive(Clone, Copy)]
pub struct NoRedaction;

impl OutputFilter for NoRedaction {
    fn push(&mut self, chunk: &[u8], _eof: bool) -> Vec<u8> {
        chunk.to_vec()
    }
}

struct IncompleteLog(Option<PathBuf>);

impl Drop for IncompleteLog {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = std::fs::remove_file(path);
        }
    }
}

#[cfg(target_os = "windows")]
const CREATE_NO_WINDOW: u32 = 0x08000000;
#[cfg(target_os = "windows")]
const CREATE_NEW_PROCESS_GROUP: u32 = 0x00000200;

/// Above this size, a command's full output is written to a temp file and the
/// returned text is tail-truncated. The full log path is noted in the head of
/// the returned text so the model can read the complete output if needed.
/// `files.rs` also cites it: a `head -c` bigger than this would be offloaded to
/// a log the model then has to `read` — which is what it was escaping in the
/// first place.
pub const MAX_INLINE_COMMAND_OUTPUT_BYTES: usize = 16 * 1024;

/// Tail-truncation caps for the inline body: keep the END of the output (where
/// errors and final results live), bounded by both a line count and a byte size,
/// whichever hits first. Same budget as `read` — one shared pair of numbers so
/// no tool can be the one that forgot its output ceiling (pi `truncate.ts`).
pub const TAIL_MAX_LINES: usize = super::TOOL_OUTPUT_MAX_LINES;
pub const TAIL_MAX_BYTES: usize = super::TOOL_OUTPUT_MAX_BYTES;

/// Keep the LAST `TAIL_MAX_LINES` lines / `TAIL_MAX_BYTES` bytes of `text`,
/// dropping earlier lines. Returns `(kept_text, dropped_line_count)` where a
/// non-zero count means truncation happened. Whole lines only (never a partial
/// line), and the byte budget is applied after the line budget.
pub fn tail_truncate(text: &str) -> (String, usize) {
    let lines: Vec<&str> = text.lines().collect();
    let total = lines.len();
    // First, cap by line count (keep the tail).
    let mut start = total.saturating_sub(TAIL_MAX_LINES);
    // Then walk backward dropping leading lines until the kept tail fits the byte
    // budget (counting the trailing newline each line contributes).
    let mut kept_bytes: usize = lines[start..].iter().map(|line| line.len() + 1).sum();
    while kept_bytes > TAIL_MAX_BYTES && start < total {
        kept_bytes -= lines[start].len() + 1;
        start += 1;
    }
    if start == 0 {
        return (text.to_string(), 0);
    }
    let kept = lines[start..].join("\n");
    (kept, start)
}

/// Kill an entire process group / tree given the leader pid. Unix: SIGTERM the
/// process group then SIGKILL as a fallback. Windows: `taskkill /T /F` walks the
/// child tree. macOS+Linux both spawn the group via `setsid`, so `-pid` targets
/// the whole group.
/// Dropped while still armed (user Stop / select cancel) → kill the process
/// tree. `kill_on_drop` on the `Child` only reaps the shell leader.
struct KillProcessGroupOnDrop {
    pid: Option<u32>,
    armed: bool,
}

impl KillProcessGroupOnDrop {
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for KillProcessGroupOnDrop {
    fn drop(&mut self) {
        if self.armed {
            if let Some(pid) = self.pid {
                kill_process_group(pid);
            }
        }
    }
}

/// Stop a foreground or background process group owned by this host.
pub fn kill_process_group(pid: u32) {
    #[cfg(unix)]
    {
        // Zero and -1 have special meanings to kill(2); never target those.
        let Ok(gid) = libc::pid_t::try_from(pid) else {
            return;
        };
        if gid <= 1 {
            return;
        }
        unsafe {
            // Graceful first; if the group ignores SIGTERM, follow with SIGKILL.
            libc::kill(-gid, libc::SIGTERM);
            libc::kill(-gid, libc::SIGKILL);
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        // /T kills the whole tree, /F forces it. Detached background commands
        // are their own process group (CREATE_NEW_PROCESS_GROUP), so this
        // reaches the children too. CREATE_NO_WINDOW suppresses the taskkill
        // console flash.
        let _ = std::process::Command::new("taskkill")
            .args(["/T", "/F", "/PID", &pid.to_string()])
            .creation_flags(CREATE_NO_WINDOW)
            .output();
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = pid;
    }
}

#[derive(Debug)]
pub struct CommandOutput {
    pub status_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub stdout_offloaded: bool,
    pub stderr_offloaded: bool,
}

pub struct PipeOutput {
    pub text: String,
    pub offloaded: bool,
}

pub async fn capture_pipe<R: tokio::io::AsyncRead + Unpin>(
    mut pipe: R,
    policy: OutputPolicy,
    mut redactor: impl OutputFilter,
) -> Result<PipeOutput, String> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    if let OutputPolicy::Inline { max_bytes } = policy {
        // This mode never writes command output to disk. Continue draining both
        // pipes beyond the cap, otherwise a large producer can block in write().
        let mut bytes = Vec::new();
        let mut chunk = [0u8; 8192];
        let mut omitted = false;
        loop {
            let count = pipe
                .read(&mut chunk)
                .await
                .map_err(|err| format!("Read output: {err}"))?;
            let part = redactor.push(&chunk[..count], count == 0);
            let keep = max_bytes.saturating_sub(bytes.len()).min(part.len());
            omitted |= keep < part.len();
            bytes.extend_from_slice(&part[..keep]);
            if count == 0 {
                break;
            }
        }
        let mut text = String::from_utf8_lossy(&bytes).into_owned();
        if omitted {
            text.push_str("\n[output truncated]");
        }
        return Ok(PipeOutput {
            text,
            offloaded: false,
        });
    }
    let path = std::env::temp_dir().join(format!("kivio-bash-{}.log", uuid::Uuid::new_v4()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options
        .open(&path)
        .map_err(|err| format!("Create output log {}: {err}", path.display()))?;
    let mut cleanup = IncompleteLog(Some(path.clone()));
    let mut file = tokio::io::BufWriter::new(tokio::fs::File::from_std(file));
    let mut tail = Vec::new();
    let mut total = 0usize;
    let mut newlines = 0usize;
    let mut last_byte = None;
    let mut starts_at_line_boundary = true;
    let mut chunk = [0u8; 8192];
    loop {
        let count = pipe
            .read(&mut chunk)
            .await
            .map_err(|err| format!("Read output: {err}"))?;
        let bytes = redactor.push(&chunk[..count], count == 0);
        file.write_all(&bytes)
            .await
            .map_err(|err| format!("Write output log {}: {err}", path.display()))?;
        total = total.saturating_add(bytes.len());
        newlines = newlines.saturating_add(bytes.iter().filter(|&&byte| byte == b'\n').count());
        if let Some(&byte) = bytes.last() {
            last_byte = Some(byte);
        }
        tail.extend_from_slice(&bytes);
        if tail.len() > TAIL_MAX_BYTES {
            let cut = tail.len() - TAIL_MAX_BYTES;
            starts_at_line_boundary = tail[cut - 1] == b'\n';
            tail.drain(..cut);
        }
        if count == 0 {
            break;
        }
    }
    file.flush()
        .await
        .map_err(|err| format!("Flush output log {}: {err}", path.display()))?;
    drop(file);
    if !starts_at_line_boundary {
        // Byte eviction may leave a fragment of an earlier line. Keep the
        // original whole-line contract without buffering a giant line.
        let cut = tail
            .iter()
            .position(|&byte| byte == b'\n')
            .map_or(tail.len(), |index| index + 1);
        tail.drain(..cut);
    }
    let tail = String::from_utf8_lossy(&tail);
    if total <= MAX_INLINE_COMMAND_OUTPUT_BYTES {
        Ok(PipeOutput {
            text: tail.into_owned(),
            offloaded: false,
        })
    } else {
        cleanup.0 = None;
        let lines = newlines + usize::from(last_byte.is_some_and(|byte| byte != b'\n'));
        let (tail, _) = tail_truncate(&tail);
        let dropped = lines.saturating_sub(tail.lines().count());
        let omission = if dropped > 0 {
            format!("[... {dropped} earlier lines truncated ...]\n")
        } else {
            String::new()
        };
        Ok(PipeOutput {
            text: format!("[full output: {lines} lines, {total} bytes — complete log saved to {}]\n{omission}{tail}", path.display()),
            offloaded: true,
        })
    }
}

/// Execute an already-authorized command. The host must set its environment
/// and approve both the command and directory before calling. Dropping this
/// future cancels the process group. An absent deadline still allows cancellation.
pub async fn run_foreground(
    mut cmd: Command,
    cwd: PathBuf,
    timeout_ms: Option<u64>,
    output_policy: OutputPolicy,
    redactor: impl OutputFilter,
) -> Result<CommandOutput, String> {
    cmd.current_dir(cwd)
        // stdin 必须为 null:coding-agent 的 shell 命令绝不能读交互终端的 stdin。
        // 否则子进程会继承父进程(TUI 的 pty)stdin,抢占/消费它 → TUI 输入线程 EOF → 会话中途退出。
        // null stdin 意味着任何尝试读 stdin 的命令立即得到 EOF,而非偷走 TUI 输入。
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    #[cfg(target_os = "windows")]
    {
        // 与后台路径同一组旗标：用户 Stop 会 drop 这个 future，KillProcessGroupOnDrop
        // 走 taskkill /T，必须能按树杀掉 npm/python 子孙，不能只杀 cmd/powershell 组长。
        cmd.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);
    }
    // 必须 false：async 取消时 `wait` 与 guard 的 drop 顺序不保证。若 Child 先
    // kill_on_drop 只杀掉组长，子孙会被系统过继，随后的 taskkill /T 就找不到树。
    // 统一交给 KillProcessGroupOnDrop（成功/超时路径会 disarm）。
    cmd.kill_on_drop(false);
    #[cfg(unix)]
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }

    let mut child = cmd
        .spawn()
        .map_err(|err| format!("Failed to start command: {err}"))?;
    let child_pid = child.id();
    let stdout = child.stdout.take().ok_or("Command stdout unavailable")?;
    let stderr = child.stderr.take().ok_or("Command stderr unavailable")?;
    let wait = async {
        let (status, stdout, stderr) = tokio::try_join!(
            async {
                child
                    .wait()
                    .await
                    .map_err(|err| format!("Command failed: {err}"))
            },
            capture_pipe(stdout, output_policy, redactor.clone()),
            capture_pipe(stderr, output_policy, redactor)
        )?;
        Ok::<_, String>(CommandOutput {
            status_code: status.code(),
            stdout_offloaded: stdout.offloaded,
            stderr_offloaded: stderr.offloaded,
            stdout: stdout.text,
            stderr: stderr.text,
        })
    };
    tokio::pin!(wait);
    // Declared after `wait` so cancel-drop kills the tree before Child drop.
    let mut kill_on_cancel = KillProcessGroupOnDrop {
        pid: child_pid,
        armed: true,
    };

    let output = if let Some(timeout_ms) = timeout_ms {
        tokio::select! {
            result = &mut wait => {
                let output = result.map_err(|err| format!("Command failed: {err}"))?;
                kill_on_cancel.disarm();
                output
            }
            _ = tokio::time::sleep(std::time::Duration::from_millis(timeout_ms)) => {
                if let Some(pid) = child_pid {
                    kill_process_group(pid);
                }
                kill_on_cancel.disarm();
                return match tokio::time::timeout(std::time::Duration::from_secs(2), wait).await {
                    Ok(Ok(output)) => Err(format_timeout_with_partial(timeout_ms, &output)),
                    Ok(Err(err)) => Err(format!(
                        "Command timed out after {timeout_ms}ms and was killed ({err})"
                    )),
                    Err(_) => Err(format!(
                        "Command timed out after {timeout_ms}ms and was killed."
                    )),
                };
            }
        }
    } else {
        let result = wait.await.map_err(|err| format!("Command failed: {err}"))?;
        kill_on_cancel.disarm();
        result
    };

    Ok(output)
}

fn format_timeout_with_partial(timeout_ms: u64, output: &CommandOutput) -> String {
    let body = format_command_output(output);
    if body.trim().is_empty() {
        format!("Command timed out after {timeout_ms}ms and was killed.")
    } else {
        format!("Command timed out after {timeout_ms}ms and was killed.\n{body}")
    }
}

pub fn format_command_output(output: &CommandOutput) -> String {
    let mut notes = Vec::new();
    let mut stream = |text: &str, offloaded: bool| -> String {
        if offloaded {
            if let Some((note, body)) = text.split_once('\n') {
                notes.push(note.to_string());
                return body.to_string();
            }
        }
        text.to_string()
    };
    let stdout = stream(&output.stdout, output.stdout_offloaded);
    let stderr = stream(&output.stderr, output.stderr_offloaded);
    let mut out = String::new();
    if let Some(code) = output.status_code {
        out.push_str(&format!("exit_code: {code}\n"));
    }
    if !stdout.is_empty() {
        out.push_str("stdout:\n");
        out.push_str(&stdout);
        if !stdout.ends_with('\n') {
            out.push('\n');
        }
    }
    if !stderr.is_empty() {
        out.push_str("stderr:\n");
        out.push_str(&stderr);
        if !stderr.ends_with('\n') {
            out.push('\n');
        }
    }
    if out.trim().is_empty() {
        out.push_str("(no output)\n");
    }
    if notes.is_empty() {
        return out;
    }
    let (tail, dropped) = tail_truncate(&out);
    let omission = if dropped > 0 {
        format!("[... {dropped} earlier lines truncated ...]\n")
    } else {
        String::new()
    };
    format!("{}\n{omission}{tail}", notes.join("\n"))
}
