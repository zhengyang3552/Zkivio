//! PTYs belong to the host. A panel attaches by client, directory and thread,
//! reads a bounded byte stream by cursor, and detaches simply by stopping reads.
//! No terminal output is broadcast through application-wide events.
use base64::{engine::general_purpose::STANDARD, Engine};
use portable_pty::{native_pty_system, Child, CommandBuilder, MasterPty, PtySize};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use tokio::sync::watch;

const MAX_BYTES: usize = 8 * 1024 * 1024;
const MAX_LINES: usize = 5_000;
const PAGE_BYTES: usize = 64 * 1024;
const MAX_SESSIONS: usize = 32;
const DETACHED_TTL: Duration = Duration::from_secs(24 * 3600);
const EXITED_TTL: Duration = Duration::from_secs(30 * 60);

#[derive(Default)]
struct Scrollback {
    bytes: VecDeque<u8>,
    offset: u64,
    lines: usize,
    code: Option<u32>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TerminalPage {
    data: String,
    cursor: u64,
    truncated: bool,
    code: Option<u32>,
}

impl Scrollback {
    fn append(&mut self, bytes: &[u8]) {
        self.lines += bytes.iter().filter(|b| **b == b'\n').count();
        self.bytes.extend(bytes);
        while self.lines > MAX_LINES || self.bytes.len() > MAX_BYTES {
            if self.bytes.pop_front() == Some(b'\n') {
                self.lines -= 1;
            }
            self.offset += 1;
        }
    }

    fn page(&self, cursor: u64) -> TerminalPage {
        let start = cursor
            .saturating_sub(self.offset)
            .min(self.bytes.len() as u64) as usize;
        let end = (start + PAGE_BYTES).min(self.bytes.len());
        let chunk: Vec<_> = self.bytes.range(start..end).copied().collect();
        TerminalPage {
            // xterm decodes bytes incrementally, including split UTF-8 sequences.
            data: STANDARD.encode(chunk),
            cursor: self.offset + end as u64,
            truncated: cursor < self.offset,
            code: self.code.filter(|_| end == self.bytes.len()),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct TerminalAction {
    id: String,
    name: String,
    command: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct TerminalInfo {
    session_id: String,
    name: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TerminalCreateResult {
    session_id: String,
    sessions: Vec<TerminalInfo>,
}

struct Process {
    master: Box<dyn MasterPty + Send>,
    child: Box<dyn Child + Send + Sync>,
}

impl Drop for Process {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(Some(_))) {
            return;
        }
        // A foreground build can be in a different process group from the shell.
        #[cfg(unix)]
        if let Some(group) = self.master.process_group_leader().filter(|id| *id > 1) {
            unsafe {
                libc::kill(-group, libc::SIGHUP);
            }
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[derive(PartialEq, Eq)]
struct Scope {
    // None is the embedded desktop. Remote clients cannot set their own identity.
    owner: Option<String>,
    cwd: PathBuf,
    conversation_id: Option<String>,
}

struct TerminalSession {
    scope: Scope,
    action_id: Option<String>,
    name: Option<String>,
    process: Mutex<Option<Process>>,
    writer: Mutex<Option<Box<dyn Write + Send>>>,
    output: watch::Sender<Scrollback>,
    last_used: Mutex<Instant>,
}

#[derive(Default)]
pub struct TerminalService {
    sessions: Mutex<HashMap<String, Arc<TerminalSession>>>,
    // Serialize the check-and-spawn pair without blocking IO for other sessions.
    creating: Mutex<()>,
}

impl TerminalService {
    fn open(
        self: &Arc<Self>,
        owner: Option<String>,
        workdir: &str,
        conversation_id: Option<String>,
        cols: u16,
        rows: u16,
        action: Option<TerminalAction>,
    ) -> Result<TerminalCreateResult, String> {
        let scope = Scope {
            owner,
            cwd: validate_workdir(workdir)?,
            conversation_id,
        };
        if scope
            .conversation_id
            .as_ref()
            .is_some_and(|id| id.len() > 512)
            || action.as_ref().is_some_and(|a| {
                a.id.is_empty()
                    || a.id.len() > 128
                    || a.name.len() > 256
                    || a.command.trim().is_empty()
                    || a.command.len() > 32 * 1024
            })
        {
            return Err("invalid terminal scope or project action".into());
        }
        let _gate = self
            .creating
            .lock()
            .map_err(|_| "terminal creation lock poisoned")?;
        let mut sessions = Vec::new();
        {
            let map = self
                .sessions
                .lock()
                .map_err(|_| "terminal sessions lock poisoned")?;
            let mut existing = None;
            for (id, session) in map.iter().filter(|(_, session)| session.scope == scope) {
                sessions.push(TerminalInfo {
                    session_id: id.clone(),
                    name: session.name.clone(),
                });
                if session.action_id.as_ref() == action.as_ref().map(|a| &a.id) {
                    *session.last_used.lock().unwrap() = Instant::now();
                    existing = Some(id.clone());
                }
            }
            if let Some(session_id) = existing {
                return Ok(TerminalCreateResult {
                    session_id,
                    sessions,
                });
            }
            if map.len() >= MAX_SESSIONS {
                return Err("Terminal limit reached. Close an unused terminal first.".into());
            }
        }
        let session_id = make_session_id();
        let name = action.as_ref().map(|a| a.name.clone());
        self.start(session_id.clone(), scope, cols, rows, action)?;
        sessions.push(TerminalInfo {
            session_id: session_id.clone(),
            name,
        });
        Ok(TerminalCreateResult {
            session_id,
            sessions,
        })
    }

    fn lookup(
        &self,
        owner: Option<&str>,
        workdir: &str,
        id: &str,
        remove: bool,
    ) -> Result<Option<Arc<TerminalSession>>, String> {
        let cwd = validate_workdir(workdir)?;
        let mut map = self
            .sessions
            .lock()
            .map_err(|_| "terminal sessions lock poisoned")?;
        let Some(session) = map
            .get(id)
            .filter(|s| s.scope.owner.as_deref() == owner && s.scope.cwd == cwd)
        else {
            return if remove {
                Ok(None)
            } else {
                Err("terminal session not found".into())
            };
        };
        *session.last_used.lock().unwrap() = Instant::now();
        Ok(if remove {
            map.remove(id)
        } else {
            Some(session.clone())
        })
    }

    async fn read(
        &self,
        owner: Option<&str>,
        workdir: &str,
        id: &str,
        cursor: u64,
    ) -> Result<TerminalPage, String> {
        let mut receiver = self
            .lookup(owner, workdir, id, false)?
            .unwrap()
            .output
            .subscribe();
        let page = receiver.borrow_and_update().page(cursor);
        if page.cursor != cursor || page.code.is_some() {
            return Ok(page);
        }
        match tokio::time::timeout(Duration::from_secs(1), receiver.changed()).await {
            Ok(Ok(())) => Ok(receiver.borrow().page(cursor)),
            Ok(Err(_)) => Err("terminal session closed".into()),
            Err(_) => Ok(page),
        }
    }

    fn control(
        &self,
        owner: Option<&str>,
        workdir: &str,
        id: &str,
        op: Control,
    ) -> Result<(), String> {
        let Some(session) = self.lookup(owner, workdir, id, matches!(op, Control::Close))? else {
            return Ok(());
        };
        match op {
            Control::Write(data) => {
                if data.len() > 1024 * 1024 {
                    return Err("terminal input too large".into());
                }
                let mut guard = session
                    .writer
                    .lock()
                    .map_err(|_| "terminal writer lock poisoned")?;
                let writer = guard.as_mut().ok_or("terminal exited")?;
                writer
                    .write_all(data.as_bytes())
                    .and_then(|_| writer.flush())
                    .map_err(|e| format!("write pty: {e}"))
            }
            Control::Resize(cols, rows) => session
                .process
                .lock()
                .unwrap()
                .as_ref()
                .ok_or("terminal exited")?
                .master
                .resize(pty_size(cols, rows))
                .map_err(|e| format!("resize pty: {e}")),
            Control::Close => {
                let closed_writer = session.writer.lock().ok().and_then(|mut w| w.take());
                let closed_process = session.process.lock().unwrap().take();
                drop(closed_writer);
                drop(closed_process);
                Ok(())
            }
        }
    }
}

enum Control {
    Write(String),
    Resize(u16, u16),
    Close,
}

fn pty_size(cols: u16, rows: u16) -> PtySize {
    PtySize {
        cols: cols.clamp(2, 4096),
        rows: rows.clamp(1, 4096),
        pixel_width: 0,
        pixel_height: 0,
    }
}
/// Unix：以用户的**登录 shell** 为准（与 VS Code 默认终端同策略）。
/// 只看 $SHELL 会在「从别的 shell 里起 App」时带错——比如从 bash 环境起 dev，
/// 终端就变 bash，而用户登录 shell 可能是 fish/zsh。macOS 走 dscl 读 OpenDirectory。
#[cfg(not(target_os = "windows"))]
fn resolve_shell(shell_env: Option<&str>) -> String {
    resolve_shell_priority(login_shell().as_deref(), shell_env)
}

/// 纯优先级逻辑（可测）：登录 shell > $SHELL > /bin/zsh，每级都校验可执行文件存在。
#[cfg(not(target_os = "windows"))]
fn resolve_shell_priority(login: Option<&str>, shell_env: Option<&str>) -> String {
    for candidate in [login, shell_env].into_iter().flatten() {
        let shell = candidate.trim();
        if !shell.is_empty() && is_executable_file(shell) {
            return shell.to_string();
        }
    }
    // kivio 只发 macOS/Windows，zsh 是 macOS 默认 shell。
    "/bin/zsh".to_string()
}

#[cfg(not(target_os = "windows"))]
fn is_executable_file(path: &str) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .map(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

#[cfg(target_os = "macos")]
fn login_shell() -> Option<String> {
    crate::path_env::macos_account_shell(std::time::Duration::from_secs(3))
}

/// Linux：getent passwd 末段即登录 shell（kivio 目前不发 Linux，保留兜底路径）。
#[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
fn login_shell() -> Option<String> {
    let user = std::env::var("USER").ok()?;
    let output = std::process::Command::new("getent")
        .args(["passwd", &user])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    text.trim()
        .rsplit(':')
        .next()
        .filter(|shell| shell.starts_with('/'))
        .map(str::to_string)
}

/// Windows：优先 pwsh（PowerShell 7+），否则系统自带的 powershell。
/// 与 native_tools/shell.rs 的 windows_powershell_exe 同策略，扫 PATH 不引 which。
#[cfg(target_os = "windows")]
fn resolve_shell(_shell_env: Option<&str>) -> String {
    let pwsh_on_path = std::env::var_os("PATH").is_some_and(|paths| {
        std::env::split_paths(&paths).any(|dir| dir.join("pwsh.exe").is_file())
    });
    if pwsh_on_path {
        "pwsh".to_string()
    } else {
        "powershell".to_string()
    }
}

fn make_session_id() -> String {
    format!("term-{}", uuid::Uuid::new_v4())
}

/// 校验 workdir：必须存在且是目录；canonicalize 顺带解掉符号链接与相对分量，
/// 保证 PTY 子进程的 cwd 与文件树 / Git 面板看到的目录一致。
/// Windows 上 canonicalize 会带 `\\?\` 扩展长度前缀，CreateProcess 的
/// lpCurrentDirectory 不认它（PowerShell 起来后 $PWD 变成 FileSystem:: 怪路径），必须摘掉。
fn validate_workdir(workdir: &str) -> Result<std::path::PathBuf, String> {
    let trimmed = workdir.trim();
    if trimmed.is_empty() {
        return Err("workdir is empty".to_string());
    }
    let path = std::fs::canonicalize(trimmed).map_err(|e| format!("resolve workdir: {e}"))?;
    if !path.is_dir() {
        return Err(format!("workdir is not a directory: {}", path.display()));
    }
    #[cfg(target_os = "windows")]
    let path = {
        let text = path.to_string_lossy();
        match text.strip_prefix(r"\\?\") {
            // UNC 形式 `\\?\UNC\server\share` 摘前缀会变成非法路径，保持原样。
            Some(rest) if !rest.starts_with("UNC\\") => std::path::PathBuf::from(rest),
            _ => path.clone(),
        }
    };
    Ok(path)
}

impl TerminalService {
    fn start(
        self: &Arc<Self>,
        session_id: String,
        scope: Scope,
        cols: u16,
        rows: u16,
        action: Option<TerminalAction>,
    ) -> Result<(), String> {
        let pair = native_pty_system()
            .openpty(pty_size(cols, rows))
            .map_err(|e| format!("open pty: {e}"))?;
        let cwd = &scope.cwd;
        let shell = resolve_shell(std::env::var("SHELL").ok().as_deref());
        let mut cmd = CommandBuilder::new(&shell);
        // Windows 的 shell 一定是 pwsh/powershell：吞掉版权横幅，第一屏直接是提示符。
        #[cfg(target_os = "windows")]
        cmd.arg("-NoLogo");
        cmd.cwd(&cwd);
        // portable-pty 默认 TERM=dumb，starship 等提示符框架会直接罢工；
        // xterm.js 的能力对齐 xterm-256color。
        cmd.env("TERM", "xterm-256color");
        cmd.env("COLORTERM", "truecolor");
        // 父进程（比如从 CI/工具环境启动 dev）可能带 NO_COLOR=1，chalk 系的 CLI
        // （claude 等）见到它就输出全灰——终端是给人看的，强制摘除。
        cmd.env_remove("NO_COLOR");
        // Finder/Dock 起的 GUI 进程经常没有 UTF-8 locale。BSD `ls` 把 C locale 下
        // 的「不可打印」字符（包括中文）替换成 `?`。与 PATH 补齐同一类缺口：这里
        // 显式写到 PTY，避免继承来的 LC_ALL=C 盖掉进程里刚补上的 LANG。
        let locale = crate::path_env::utf8_locale_overrides();
        cmd.env("LANG", locale.lang);
        if locale.remove_lc_all {
            cmd.env_remove("LC_ALL");
        }
        if locale.remove_lc_ctype {
            cmd.env_remove("LC_CTYPE");
        }
        if let Some(action) = &action {
            #[cfg(target_os = "windows")]
            {
                cmd.arg("-NoProfile");
                cmd.arg("-Command");
            }
            #[cfg(not(target_os = "windows"))]
            cmd.arg("-c");
            cmd.arg(&action.command);
        }
        let writer = pair
            .master
            .take_writer()
            .map_err(|e| format!("take pty writer: {e}"))?;
        let mut reader = pair
            .master
            .try_clone_reader()
            .map_err(|e| format!("clone pty reader: {e}"))?;
        let child = pair
            .slave
            .spawn_command(cmd)
            .map_err(|e| format!("spawn shell {shell}: {e}"))?;
        drop(pair.slave);

        let session = Arc::new(TerminalSession {
            scope,
            action_id: action.as_ref().map(|a| a.id.clone()),
            name: action.map(|a| a.name),
            process: Mutex::new(Some(Process {
                master: pair.master,
                child,
            })),
            writer: Mutex::new(Some(writer)),
            output: watch::channel(Scrollback::default()).0,
            last_used: Mutex::new(Instant::now()),
        });
        let weak = Arc::downgrade(&session);
        let reader_thread = thread::Builder::new()
            .name("dock-terminal-reader".into())
            .spawn(move || {
                let mut buf = [0; 8192];
                loop {
                    match reader.read(&mut buf) {
                        Ok(0) => return,
                        Ok(n) => {
                            let Some(session) = weak.upgrade() else {
                                return;
                            };
                            session.output.send_modify(|out| out.append(&buf[..n]));
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(_) => return,
                    }
                }
            })
            .map_err(|e| format!("spawn terminal reader: {e}"))?;

        let weak = Arc::downgrade(&session);
        let host = Arc::downgrade(self);
        let id = session_id.clone();
        thread::Builder::new()
            .name("dock-terminal-watch".into())
            .spawn(move || {
                let mut exited = false;
                let mut draining = None;
                loop {
                    thread::sleep(if exited {
                        Duration::from_secs(30)
                    } else {
                        Duration::from_millis(250)
                    });
                    let Some(session) = weak.upgrade() else {
                        return;
                    };
                    if !exited && draining.is_none() {
                        let mut process = session.process.lock().unwrap();
                        let Some(pty) = process.as_mut() else { return };
                        draining = match pty.child.try_wait() {
                            Ok(Some(status)) => Some(status.exit_code()),
                            Ok(None) => None,
                            Err(_) => Some(1),
                        };
                        if draining.is_some() {
                            // ConPTY keeps its output pipe open until the master and input pipe are closed.
                            // Drop both outside the locks while the reader drains the final bytes.
                            let finished = process.take();
                            drop(process);
                            let closed_writer =
                                session.writer.lock().ok().and_then(|mut w| w.take());
                            drop(closed_writer);
                            drop(finished);
                        }
                    }
                    if let Some(code) = draining.filter(|_| reader_thread.is_finished()) {
                        session.output.send_modify(|out| out.code = Some(code));
                        *session.last_used.lock().unwrap() = Instant::now();
                        draining = None;
                        exited = true;
                    }
                    let ttl = if exited { EXITED_TTL } else { DETACHED_TTL };
                    if session.last_used.lock().unwrap().elapsed() >= ttl {
                        if let Some(host) = host.upgrade() {
                            let mut map = host.sessions.lock().unwrap();
                            if session.last_used.lock().unwrap().elapsed() >= ttl {
                                map.remove(&id);
                                return;
                            }
                        }
                    }
                }
            })
            .map_err(|e| format!("spawn terminal watcher: {e}"))?;
        self.sessions
            .lock()
            .map_err(|_| "terminal sessions lock poisoned")?
            .insert(session_id, session);
        Ok(())
    }
}
async fn blocking<T: Send + 'static>(
    task: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    crate::host::async_runtime::spawn_blocking(task)
        .await
        .map_err(|e| format!("terminal worker: {e}"))?
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn dock_terminal_create(
    state: crate::host::State<'_, Arc<TerminalService>>,
    workdir: String,
    conversation_id: Option<String>,
    cols: u16,
    rows: u16,
    action: Option<TerminalAction>,
) -> Result<TerminalCreateResult, String> {
    let service = state.inner().clone();
    blocking(move || service.open(None, &workdir, conversation_id, cols, rows, action)).await
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn dock_terminal_read(
    state: crate::host::State<'_, Arc<TerminalService>>,
    workdir: String,
    session_id: String,
    cursor: u64,
) -> Result<TerminalPage, String> {
    state
        .inner()
        .read(None, &workdir, &session_id, cursor)
        .await
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn dock_terminal_write(
    state: crate::host::State<'_, Arc<TerminalService>>,
    workdir: String,
    session_id: String,
    data: String,
) -> Result<(), String> {
    let service = state.inner().clone();
    blocking(move || service.control(None, &workdir, &session_id, Control::Write(data))).await
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn dock_terminal_resize(
    state: crate::host::State<'_, Arc<TerminalService>>,
    workdir: String,
    session_id: String,
    cols: u16,
    rows: u16,
) -> Result<(), String> {
    let service = state.inner().clone();
    blocking(move || service.control(None, &workdir, &session_id, Control::Resize(cols, rows)))
        .await
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn dock_terminal_close(
    state: crate::host::State<'_, Arc<TerminalService>>,
    workdir: String,
    session_id: String,
) -> Result<(), String> {
    let service = state.inner().clone();
    blocking(move || service.control(None, &workdir, &session_id, Control::Close)).await
}

/// Only called after the gateway authorizes development access and the project.
pub(crate) async fn remote_rpc(
    service: Arc<TerminalService>,
    owner: String,
    cmd: &str,
    args: &serde_json::Value,
) -> Result<serde_json::Value, String> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Input {
        workdir: String,
        conversation_id: Option<String>,
        session_id: Option<String>,
        cursor: Option<u64>,
        cols: Option<u16>,
        rows: Option<u16>,
        action: Option<TerminalAction>,
        data: Option<String>,
    }
    let input: Input =
        serde_json::from_value(args.clone()).map_err(|_| "invalid terminal input")?;
    if cmd == "dock_terminal_create" {
        let opened = blocking(move || {
            service.open(
                Some(owner),
                &input.workdir,
                input.conversation_id,
                input.cols.ok_or("missing cols")?,
                input.rows.ok_or("missing rows")?,
                input.action,
            )
        })
        .await?;
        return serde_json::to_value(opened).map_err(|e| e.to_string());
    }
    let id = input.session_id.ok_or("missing session id")?;
    let op = match cmd {
        "dock_terminal_read" => {
            let page = service
                .read(
                    Some(&owner),
                    &input.workdir,
                    &id,
                    input.cursor.ok_or("missing cursor")?,
                )
                .await?;
            return serde_json::to_value(page).map_err(|e| e.to_string());
        }
        "dock_terminal_write" => Control::Write(input.data.ok_or("missing terminal input")?),
        "dock_terminal_resize" => Control::Resize(
            input.cols.ok_or("missing cols")?,
            input.rows.ok_or("missing rows")?,
        ),
        "dock_terminal_close" => Control::Close,
        _ => return Err("unknown terminal command".into()),
    };
    blocking(move || service.control(Some(&owner), &input.workdir, &id, op)).await?;
    Ok(serde_json::Value::Null)
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_id_has_term_prefix_and_is_unique() {
        let a = make_session_id();
        let b = make_session_id();
        assert!(a.starts_with("term-"));
        assert!(b.starts_with("term-"));
        assert_ne!(a, b);
    }

    #[cfg(not(target_os = "windows"))]
    #[test]
    fn shell_resolution_unix() {
        // 登录 shell 优先于 $SHELL（桌面 App 以登录 shell 为准）。
        assert_eq!(
            resolve_shell_priority(Some("/bin/zsh"), Some("/bin/bash")),
            "/bin/zsh"
        );
        // 登录 shell 缺失/不可执行 → 回退 $SHELL。
        assert_eq!(
            resolve_shell_priority(Some("/nonexistent/shell"), Some("/bin/bash")),
            "/bin/bash"
        );
        assert_eq!(resolve_shell_priority(None, Some("/bin/bash")), "/bin/bash");
        // 空串 / 纯空白视为未设置，最终回退 /bin/zsh。
        assert_eq!(resolve_shell_priority(Some("  "), Some("  ")), "/bin/zsh");
        assert_eq!(resolve_shell_priority(None, None), "/bin/zsh");
        // dscl 在本机应能解析出当前用户的登录 shell（macOS only 隐含在 cfg 里）。
        let login = login_shell();
        assert!(login.is_some(), "login_shell() should resolve on macOS");
    }

    #[test]
    fn validate_workdir_rejects_empty_and_missing() {
        assert!(validate_workdir("").is_err());
        assert!(validate_workdir("   ").is_err());
        assert!(validate_workdir("/definitely/not/a/real/path/kivio").is_err());
    }

    #[test]
    fn validate_workdir_rejects_file_accepts_dir() {
        let dir = std::env::temp_dir().join(format!("kivio-dock-term-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let file = dir.join("a.txt");
        let mut f = std::fs::File::create(&file).expect("create temp file");
        f.write_all(b"x").expect("write temp file");
        drop(f);

        assert!(validate_workdir(file.to_string_lossy().as_ref()).is_err());
        let resolved = validate_workdir(dir.to_string_lossy().as_ref()).expect("dir valid");
        assert!(resolved.is_dir());
        // Windows: CreateProcess 不认 `\\?\` 前缀，canonicalize 的结果必须已摘除。
        #[cfg(target_os = "windows")]
        assert!(
            !resolved.to_string_lossy().starts_with(r"\\?\"),
            "workdir leaked extended-length prefix: {}",
            resolved.display()
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn bounded_replay_preserves_utf8_and_only_reports_exit_on_the_last_page() {
        let mut out = Scrollback::default();
        out.append(&vec![b'\n'; MAX_LINES + 1]);
        assert_eq!(out.offset, 1);
        out.append(&vec![b'x'; MAX_BYTES + 1]);
        assert_eq!(out.bytes.len(), MAX_BYTES);
        out.append("你好".as_bytes());
        out.code = Some(7);
        let first = out.page(0);
        assert!(first.truncated);
        assert_eq!(first.code, None);
        let last = out.page(out.offset + MAX_BYTES as u64 - 6);
        assert_eq!(STANDARD.decode(last.data).unwrap(), "你好".as_bytes());
        assert_eq!(last.code, Some(7));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn real_pty_reattaches_per_thread_and_client_and_replays_while_detached() {
        let service = Arc::new(TerminalService::default());
        let dir = std::env::temp_dir().join(make_session_id());
        std::fs::create_dir(&dir).unwrap();
        let path = dir.to_str().unwrap();
        let open = |thread: &str| {
            service
                .open(Some("a".into()), path, Some(thread.into()), 80, 24, None)
                .unwrap()
                .session_id
        };
        let id = open("first");
        let other = open("second");
        assert_ne!(id, other);
        service
            .control(Some("a"), path, &id, Control::Resize(90, 28))
            .unwrap();
        service
            .control(
                Some("a"),
                path,
                &id,
                Control::Write("printf 'detached-%s' 'output'\r".into()),
            )
            .unwrap();
        assert_eq!(open("first"), id);
        assert!(service.read(Some("b"), path, &id, 0).await.is_err());
        assert!(service.read(None, path, &id, 0).await.is_err());
        assert!(service.read(Some("a"), "/", &id, 0).await.is_err());
        service
            .control(Some("b"), path, &id, Control::Close)
            .unwrap();
        let mut cursor = 0;
        let mut output = Vec::new();
        tokio::time::timeout(Duration::from_secs(45), async {
            loop {
                let page = service.read(Some("a"), path, &id, cursor).await.unwrap();
                output.extend(STANDARD.decode(page.data).unwrap());
                cursor = page.cursor;
                if String::from_utf8_lossy(&output).contains("detached-output") {
                    break;
                }
            }
        })
        .await
        .expect("real shell output");
        assert!(service.read(Some("a"), path, &id, 0).await.unwrap().cursor >= cursor);
        for key in [&id, &other] {
            service
                .control(Some("a"), path, key, Control::Close)
                .unwrap();
            assert!(service.read(Some("a"), path, key, 0).await.is_err());
            service
                .control(Some("a"), path, key, Control::Close)
                .unwrap();
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn project_action_runs_once_and_keeps_final_output_and_status_via_rpc() {
        use serde_json::json;
        let service = Arc::new(TerminalService::default());
        let dir = std::env::temp_dir().join(make_session_id());
        std::fs::create_dir(&dir).unwrap();
        let command = if cfg!(windows) {
            "Add-Content -LiteralPath runs -Value x -NoNewline -Encoding ASCII; Write-Output 'done 测试'; exit 7"
        } else {
            "printf x >> runs; printf 'done 测试'; exit 7"
        };
        let args = json!({"workdir":dir,"conversationId":"thread","cols":80,"rows":24,
            "action":{"id":"run-1","name":"test","command":command}});
        let rpc = |cmd: &'static str, args| {
            let service = service.clone();
            async move {
                remote_rpc(service, "a".to_owned(), cmd, &args)
                    .await
                    .unwrap()
            }
        };
        let (first, second) = tokio::join!(
            rpc("dock_terminal_create", args.clone()),
            rpc("dock_terminal_create", args)
        );
        assert_eq!(first["sessionId"], second["sessionId"]);
        let mut input = json!({"workdir":dir, "sessionId":first["sessionId"], "cursor":0});
        let mut output = Vec::new();
        tokio::time::timeout(Duration::from_secs(45), async {
            loop {
                let page = rpc("dock_terminal_read", input.clone()).await;
                output.extend(STANDARD.decode(page["data"].as_str().unwrap()).unwrap());
                input["cursor"] = page["cursor"].clone();
                if !page["code"].is_null() {
                    assert_eq!(page["code"], 7);
                    break;
                }
            }
        })
        .await
        .expect("process exit");
        assert!(String::from_utf8_lossy(&output).contains("done 测试"));
        assert_eq!(std::fs::read(dir.join("runs")).unwrap(), b"x");
        rpc("dock_terminal_close", input).await;
        std::fs::remove_dir_all(dir).unwrap();
    }
}
