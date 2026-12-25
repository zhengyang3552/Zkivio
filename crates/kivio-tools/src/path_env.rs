//! Process `PATH` enrichment for GUI launches.
//!
//! GUI programs don't always inherit the *current* user `PATH`, so packaged
//! builds can fail to find user-installed CLIs (claude / codex / pi, Homebrew,
//! npm globals, …) even though a terminal-launched `npm run dev` works fine.
//! Two platforms need a fixup, for related-but-distinct reasons:
//!
//! - **macOS**: a `.app` launched from Finder/Dock/Launchpad does **not**
//!   inherit the user's login-shell `PATH`. It gets only a minimal default
//!   (`/usr/bin:/bin:/usr/sbin:/sbin`). User CLIs live in `/opt/homebrew/bin`,
//!   `/usr/local/bin`, `~/.local/bin`, `~/.cargo/bin`, etc. — none of which are
//!   on that minimal `PATH`. [`enrich_path_macos`] runs the user's login shell
//!   to read its `PATH` and merges in common install dirs.
//!
//! - **Windows**: a GUI program inherits its environment from `explorer.exe`,
//!   whose environment is a **snapshot taken at login**. A user who installs a
//!   CLI (mutating the registry `Path`) but doesn't log out/reboot leaves
//!   `explorer` — and any Kivio it launches — with a *stale* `PATH` that lacks
//!   the new directory, so `where <cli>` finds nothing. (Developers who've
//!   rebooted don't see this — "works on my machine".) [`enrich_path_windows`]
//!   reads the **current** `Path` straight from the registry (user + system
//!   hives), expands `%VAR%` references, and merges in common install dirs.
//!   The registry, though, can't cover version managers like **fnm / nvm** that
//!   inject a *per-shell* directory into `PATH` from the user's PowerShell
//!   profile (fnm runs `fnm env | Invoke-Expression`, prepending a
//!   `%LOCALAPPDATA%\fnm_multishells\<pid>_<ts>` dir that never lands in the
//!   registry). So Windows adds a second source symmetric to macOS's
//!   login-shell probe: it runs the user's PowerShell **with** their profile and
//!   reads the live `$env:PATH`, merging those additions in (best-effort, hard
//!   timeout, silent fallback to registry-only on any failure).
//!
//! Both run once at the very start of app startup, before any window creation
//! or CLI probing. Because every downstream subprocess (detection,
//! `spawn_agent`, MCP stdio servers, skill scripts) inherits the process
//! `PATH`, a single fix here covers all of them. Both are read-only,
//! never panic, never block startup, and are harmless to re-run / no-ops in
//! `dev` (where the process already has the full `PATH`; merge dedups it).
//!
//! The same GUI-launch gap applies to **locale**. Finder/Dock (macOS) and
//! explorer (Windows) often hand the process no `LANG` / `LC_*`, so libc
//! defaults to C/POSIX. BSD `ls` then treats CJK as non-printable and prints
//! `?` for those filenames — the dock PTY and `run_command` both inherit this.
//! [`ensure_utf8_locale`] fills `LANG` with a UTF-8 locale (and lifts a
//! blocking C/POSIX `LC_ALL` / `LC_CTYPE`) so every child sees printable
//! Unicode. Already-UTF-8 values are left alone.
//!
//! On Linux this module compiles to just the shared pure helpers, which are
//! unused there (the platform entry points are `#[cfg]`-gated to their OS).

use std::collections::BTreeMap;
#[cfg(any(target_os = "macos", target_os = "windows", test))]
use std::collections::HashSet;
use std::path::{Path, PathBuf};

// ---------------------------------------------------------------------------
// Startup shell environment disk cache
// ---------------------------------------------------------------------------

/// Schema version for `shell-env-v1.json`. Bumping discards incompatible caches.
pub const SHELL_ENV_CACHE_SCHEMA_VERSION: u32 = 1;
/// Filename under `app_cache_dir()` for cached startup shell environment.
pub const SHELL_ENV_CACHE_FILENAME: &str = "shell-env-v1.json";

const ENV_CAPTURE_BEGIN: &str = "__KIVIO_ENV_BEGIN__";
const ENV_CAPTURE_END: &str = "__KIVIO_ENV_END__";

/// Strictly non-sensitive shell environment variables eligible for disk caching.
/// Credentials, API keys, and tokens must never be added to this allowlist.
pub const ALLOWED_CACHED_ENV_KEYS: &[&str] = &[
    "PATH",
    "LANG",
    "LC_CTYPE",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "NODE_EXTRA_CA_CERTS",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "NO_PROXY",
    "http_proxy",
    "https_proxy",
    "no_proxy",
];

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShellEnvCacheSnapshot {
    pub schema_version: u32,
    pub fingerprint: String,
    pub updated_at_ms: i64,
    pub env: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellEnvFingerprintInput {
    pub platform: String,
    pub home_dir: String,
    pub shell: String,
    pub zdotdir: String,
    pub ps_profile_metadata: Vec<String>,
}

pub fn is_allowlisted_env_key(key: &str) -> bool {
    ALLOWED_CACHED_ENV_KEYS.contains(&key)
}

fn proxy_value_has_credentials(value: &str) -> bool {
    let trimmed = value.trim();
    if let Ok(parsed) = url::Url::parse(trimmed) {
        return !parsed.username().is_empty() || parsed.password().is_some();
    }
    if let Ok(parsed) = url::Url::parse(&format!("http://{trimmed}")) {
        return !parsed.username().is_empty() || parsed.password().is_some();
    }
    // Conservative fallback if unparseable: reject any '@' before the path component.
    let authority = trimmed.split('/').next().unwrap_or(trimmed);
    authority.contains('@')
}

pub fn is_safe_cached_env_value(key: &str, value: &str) -> bool {
    let trimmed = value.trim();
    if trimmed.is_empty() || value.contains('\0') {
        return false;
    }
    if key.eq_ignore_ascii_case("HTTP_PROXY") || key.eq_ignore_ascii_case("HTTPS_PROXY") {
        if proxy_value_has_credentials(trimmed) {
            return false;
        }
    }
    true
}

/// Keep only strictly allowlisted, non-sensitive key/value pairs.
pub fn filter_allowlisted_env<'a>(
    entries: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for (raw_key, raw_value) in entries {
        let key = raw_key.trim();
        let value = raw_value.trim();
        if is_allowlisted_env_key(key) && is_safe_cached_env_value(key, value) {
            out.insert(key.to_string(), value.to_string());
        }
    }
    out
}

pub fn compute_shell_env_fingerprint(input: &ShellEnvFingerprintInput) -> String {
    use sha2::{Digest, Sha256};

    let mut hasher = Sha256::new();
    hasher.update(format!("v{SHELL_ENV_CACHE_SCHEMA_VERSION}"));
    hasher.update(b"\0");
    hasher.update(input.platform.as_bytes());
    hasher.update(b"\0");
    hasher.update(input.home_dir.as_bytes());
    hasher.update(b"\0");
    hasher.update(input.shell.as_bytes());
    hasher.update(b"\0");
    hasher.update(input.zdotdir.as_bytes());
    for entry in &input.ps_profile_metadata {
        hasher.update(b"\0");
        hasher.update(entry.as_bytes());
    }
    format!("{:x}", hasher.finalize())
}

#[cfg(any(target_os = "windows", test))]
pub fn collect_ps_profile_metadata_for_paths(paths: &[PathBuf]) -> Vec<String> {
    use std::time::UNIX_EPOCH;

    paths
        .iter()
        .map(|path| match std::fs::metadata(path) {
            Ok(meta) => {
                let mtime_ns = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_nanos())
                    .unwrap_or(0);
                format!("{}|1|{}|{mtime_ns}", path.to_string_lossy(), meta.len())
            }
            Err(_) => format!("{}|0|0|0", path.to_string_lossy()),
        })
        .collect()
}

#[cfg(target_os = "windows")]
fn windows_ps_profile_paths(home: Option<&Path>) -> Vec<PathBuf> {
    let Some(home) = home else {
        return Vec::new();
    };
    let docs = home.join("Documents");
    vec![
        docs.join("PowerShell")
            .join("Microsoft.PowerShell_profile.ps1"),
        docs.join("PowerShell").join("profile.ps1"),
        docs.join("WindowsPowerShell")
            .join("Microsoft.PowerShell_profile.ps1"),
        docs.join("WindowsPowerShell").join("profile.ps1"),
    ]
}

#[cfg(any(target_os = "macos", target_os = "windows", test))]
pub fn current_shell_env_fingerprint() -> String {
    let home_path = {
        #[cfg(target_os = "windows")]
        {
            std::env::var_os("USERPROFILE")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
                .or_else(|| directories::BaseDirs::new().map(|b| b.home_dir().to_path_buf()))
        }
        #[cfg(not(target_os = "windows"))]
        {
            std::env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
                .or_else(|| directories::BaseDirs::new().map(|b| b.home_dir().to_path_buf()))
        }
    };
    let home_dir = home_path
        .as_deref()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();

    #[cfg(target_os = "windows")]
    let (shell, zdotdir, ps_profile_metadata) = (
        String::new(),
        String::new(),
        collect_ps_profile_metadata_for_paths(&windows_ps_profile_paths(home_path.as_deref())),
    );
    #[cfg(not(target_os = "windows"))]
    let (shell, zdotdir, ps_profile_metadata) = (
        std::env::var("SHELL").unwrap_or_default(),
        std::env::var("ZDOTDIR").unwrap_or_default(),
        Vec::new(),
    );

    compute_shell_env_fingerprint(&ShellEnvFingerprintInput {
        platform: std::env::consts::OS.to_string(),
        home_dir,
        shell,
        zdotdir,
        ps_profile_metadata,
    })
}

fn resolve_shell_env_cache_path(
    kivio_data_dir_env: Option<&std::ffi::OsStr>,
    system_cache_dir: Option<PathBuf>,
) -> Option<PathBuf> {
    if let Some(raw) = kivio_data_dir_env.filter(|v| !v.is_empty()) {
        return Some(
            PathBuf::from(raw)
                .join("cache")
                .join(SHELL_ENV_CACHE_FILENAME),
        );
    }
    system_cache_dir.map(|dir| {
        dir.join(kivio_host_core::APP_IDENTIFIER)
            .join(SHELL_ENV_CACHE_FILENAME)
    })
}

/// Resolve `app_cache_dir()/shell-env-v1.json` without requiring a Tauri `AppHandle`.
pub fn default_shell_env_cache_path() -> Option<PathBuf> {
    resolve_shell_env_cache_path(
        std::env::var_os("KIVIO_DATA_DIR").as_deref(),
        directories::BaseDirs::new().map(|b| b.cache_dir().to_path_buf()),
    )
}

/// Load and validate a persisted shell environment cache snapshot.
/// Returns `None` on missing file, corrupt JSON, schema mismatch, or fingerprint mismatch.
pub fn load_shell_env_cache(
    path: &Path,
    expected_fingerprint: &str,
) -> Option<ShellEnvCacheSnapshot> {
    let raw = std::fs::read_to_string(path).ok()?;
    let mut snapshot: ShellEnvCacheSnapshot = serde_json::from_str(&raw).ok()?;
    if snapshot.schema_version != SHELL_ENV_CACHE_SCHEMA_VERSION {
        return None;
    }
    if snapshot.fingerprint != expected_fingerprint {
        return None;
    }
    // Defense-in-depth: re-enforce allowlist on read even if disk file was tampered with.
    snapshot.env =
        filter_allowlisted_env(snapshot.env.iter().map(|(k, v)| (k.as_str(), v.as_str())));
    if snapshot.env.is_empty() {
        return None;
    }
    Some(snapshot)
}

/// Atomically persist strictly allowlisted shell environment variables (`0600` on Unix).
pub fn save_shell_env_cache(
    path: &Path,
    fingerprint: String,
    env: BTreeMap<String, String>,
) -> Result<(), String> {
    let filtered = filter_allowlisted_env(env.iter().map(|(k, v)| (k.as_str(), v.as_str())));
    let snapshot = ShellEnvCacheSnapshot {
        schema_version: SHELL_ENV_CACHE_SCHEMA_VERSION,
        fingerprint,
        updated_at_ms: chrono::Utc::now().timestamp_millis(),
        env: filtered,
    };
    let json = serde_json::to_string_pretty(&snapshot)
        .map_err(|e| format!("serialize shell-env cache: {e}"))?;
    kivio_host_core::storage::atomic_write_file(path, json.as_bytes(), "shell-env cache")
}

#[cfg(any(target_os = "macos", target_os = "windows", test))]
fn parse_captured_allowlisted_env(output: &str) -> Option<BTreeMap<String, String>> {
    let begin_idx = output.rfind(ENV_CAPTURE_BEGIN)?;
    let after_begin = &output[begin_idx + ENV_CAPTURE_BEGIN.len()..];
    let end_idx = after_begin.find(ENV_CAPTURE_END)?;
    let block = &after_begin[..end_idx];

    let mut raw_pairs: Vec<(&str, &str)> = Vec::new();
    for line in block.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some((k, v)) = trimmed.split_once('=') {
            raw_pairs.push((k, v));
        }
    }
    let filtered = filter_allowlisted_env(raw_pairs);
    if filtered.is_empty() {
        None
    } else {
        Some(filtered)
    }
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn snapshot_inherited_allowlisted_keys() -> HashSet<String> {
    ALLOWED_CACHED_ENV_KEYS
        .iter()
        .filter(|&&key| {
            std::env::var(key)
                .ok()
                .is_some_and(|v| !v.trim().is_empty())
        })
        .map(|&k| k.to_string())
        .collect()
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn apply_cached_non_path_env(env: &BTreeMap<String, String>, inherited_keys: &HashSet<String>) {
    for (key, value) in env {
        if key == "PATH"
            || inherited_keys.contains(key)
            || !is_allowlisted_env_key(key)
            || !is_safe_cached_env_value(key, value)
        {
            continue;
        }
        if matches!(key.as_str(), "LANG" | "LC_CTYPE") {
            let current_is_utf8 = std::env::var(key).ok().is_some_and(|v| locale_is_utf8(&v));
            if current_is_utf8 && !locale_is_utf8(value) {
                continue;
            }
        }
        if std::env::var(key).ok().as_deref() != Some(value.as_str()) {
            std::env::set_var(key, value);
        }
    }
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn set_process_path_if_changed(merged: &str) {
    if merged.is_empty() {
        return;
    }
    if std::env::var("PATH").ok().as_deref() != Some(merged) {
        std::env::set_var("PATH", merged);
    }
}

/// Push `seg` onto `out` if non-empty and not already present (case-sensitive
/// on macOS, but Windows paths fold below). Used by all platforms' merge logic.
#[cfg(any(target_os = "macos", target_os = "windows", test))]
fn push_unique(
    seg: &str,
    seen: &mut HashSet<String>,
    out: &mut Vec<String>,
    key: impl Fn(&str) -> String,
) {
    let seg = seg.trim();
    if seg.is_empty() {
        return;
    }
    if seen.insert(key(seg)) {
        out.push(seg.to_string());
    }
}

/// Spawn `cmd` (already configured with stdio + `NoConsoleWindow` by the
/// caller), wait for it to finish on a helper thread, and return its stdout as
/// a lossy `String` if it exits successfully within `timeout`. Returns `None`
/// on spawn error, non-zero exit, I/O error, or timeout — so callers fall back
/// to their defaults. Never panics; timeout cleanup may add only the short
/// kill/reap margin. Output
/// post-processing (trim / empty / validity checks) is left to the caller.
///
/// Stdout is drained on a helper thread while the caller retains ownership of
/// the child. On timeout we kill + reap the process and join the reader before
/// returning, so startup never leaves a zombie process or detached thread.
/// Shared by the macOS login-shell probe and the Windows profile probe so their
/// timeout semantics can't drift apart.
#[cfg(any(target_os = "macos", target_os = "windows", test))]
fn capture_stdout_with_timeout(
    mut cmd: std::process::Command,
    timeout: std::time::Duration,
) -> Option<String> {
    use std::io::Read;

    let mut child = cmd.spawn().ok()?;
    let Some(mut stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return None;
    };
    let reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        stdout.read_to_end(&mut bytes).map(|_| bytes)
    });
    let deadline = std::time::Instant::now() + timeout;

    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let bytes = reader.join().ok()?.ok()?;
                return status
                    .success()
                    .then(|| String::from_utf8_lossy(&bytes).to_string());
            }
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            // Timeout or an inability to poll the process: terminate it, reap
            // it, and join the pipe reader before returning. This avoids both
            // zombie children and detached helper threads during app startup.
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = reader.join();
                return None;
            }
        }
    }
}

// ---------------------------------------------------------------------------
// macOS
// ---------------------------------------------------------------------------

/// Hard timeout for invoking the login shell to read its `PATH`. Some users'
/// shell rc files are slow (network calls, version managers); we must never
/// block app startup on them, so we cap the wait and fall back to the
/// common-directory defaults if it doesn't return in time.
#[cfg(target_os = "macos")]
const LOGIN_SHELL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);

/// Prefer the login shell's `PATH`, then append any additional inherited and
/// common install directories. Write the deduplicated result to the process
/// `PATH`.
///
/// The expensive part — spawning the user's login shell to read its `PATH` —
/// runs **at most once per process** (guarded by [`Once`]). Startup calls this
/// first (`lib.rs`), so every later caller (plugin/CLI detection via
/// `refresh_process_path_for_detection`) is a no-op: the process `PATH` is
/// already fixed and doesn't change, and re-running `fish -l -i` each time the
/// plugins page opens added seconds for no benefit.
// ponytail: once-per-process. A CLI installed into a *new* dir mid-session
// (not one of common_dirs_macos) won't be seen until restart — rare on macOS,
// where AI installs land in ~/.local/bin etc. (already in defaults).
#[cfg(target_os = "macos")]
pub fn enrich_path_macos() {
    use std::sync::Once;
    static DONE: Once = Once::new();
    DONE.call_once(|| {
        let current = std::env::var("PATH").unwrap_or_default();
        let inherited_keys = snapshot_inherited_allowlisted_keys();
        let defaults = common_dirs_macos(std::env::var_os("HOME").map(std::path::PathBuf::from));
        let cache_path = default_shell_env_cache_path();
        let fingerprint = current_shell_env_fingerprint();

        if let Some(cached) = cache_path
            .as_deref()
            .and_then(|path| load_shell_env_cache(path, &fingerprint))
            .filter(|snap| snap.env.get("PATH").is_some_and(|p| !p.trim().is_empty()))
        {
            let merged = merge_paths_unix(
                &current,
                cached.env.get("PATH").map(String::as_str),
                &defaults,
            );
            set_process_path_if_changed(&merged);
            apply_cached_non_path_env(&cached.env, &inherited_keys);

            let refresh_cache_path = cache_path;
            let _ = std::thread::Builder::new()
                .name("kivio-shell-env-refresh".to_string())
                .spawn(move || {
                    if let Some(fresh) = login_shell_env() {
                        let refreshed_merged = merge_paths_unix(
                            &current,
                            fresh.get("PATH").map(String::as_str),
                            &defaults,
                        );
                        set_process_path_if_changed(&refreshed_merged);
                        apply_cached_non_path_env(&fresh, &inherited_keys);
                        if let Some(path) = refresh_cache_path.as_deref() {
                            let _ = save_shell_env_cache(path, fingerprint, fresh);
                        }
                    }
                });
            return;
        }

        let probed = login_shell_env();
        let merged = merge_paths_unix(
            &current,
            probed
                .as_ref()
                .and_then(|env| env.get("PATH"))
                .map(String::as_str),
            &defaults,
        );
        set_process_path_if_changed(&merged);
        if let Some(fresh) = probed {
            apply_cached_non_path_env(&fresh, &inherited_keys);
            if let Some(path) = cache_path.as_deref() {
                let _ = save_shell_env_cache(path, fingerprint, fresh);
            }
        }
    });
}

/// Merge the current `PATH`, the (optional) login-shell `PATH`, and the
/// fallback `defaults` into a single `:`-joined string, deduplicated and
/// order-preserving. Pure — no env access — so it is unit-testable without
/// mutating shared process state.
///
/// Preserve the login shell's executable lookup order. Keep inherited paths
/// and common install directories available as fallbacks.
#[cfg(any(target_os = "macos", test))]
fn merge_paths_unix(current: &str, login: Option<&str>, defaults: &[String]) -> String {
    let mut seen: HashSet<String> = HashSet::new();
    let mut merged: Vec<String> = Vec::new();
    for source in [login.unwrap_or(""), current] {
        for seg in source.split(':') {
            push_unique(seg, &mut seen, &mut merged, |s| s.to_string());
        }
    }
    for dir in defaults {
        push_unique(dir, &mut seen, &mut merged, |s| s.to_string());
    }
    merged.join(":")
}

/// Common directories where CLIs get installed but which are absent from the
/// minimal Finder/Dock `PATH`. `$HOME`-relative entries are expanded against
/// `home`; if `home` is `None`/empty those entries are simply skipped. Takes
/// `home` as a parameter (rather than reading `$HOME`) so it is testable
/// without env mutation.
#[cfg(any(target_os = "macos", test))]
fn common_dirs_macos(home: Option<std::path::PathBuf>) -> Vec<String> {
    let mut dirs = vec![
        "/opt/homebrew/bin".to_string(),
        "/opt/homebrew/sbin".to_string(),
        "/usr/local/bin".to_string(),
        "/usr/local/sbin".to_string(),
        "/usr/bin".to_string(),
        "/bin".to_string(),
        "/usr/sbin".to_string(),
        "/sbin".to_string(),
    ];
    if let Some(home) = home {
        if !home.as_os_str().is_empty() {
            // This function models macOS paths even when its pure helpers are
            // exercised by tests on Windows, so do not inherit the host path
            // separator from `PathBuf::join`.
            let home = home.to_string_lossy().replace('\\', "/");
            let home = home.trim_end_matches('/');
            for rel in [".local/bin", ".cargo/bin", ".bun/bin"] {
                dirs.push(format!("{home}/{rel}"));
            }
        }
    }
    dirs
}

/// Read the macOS account's configured shell for launches without a usable
/// inherited `SHELL` and for the dock terminal's shell selection.
#[cfg(target_os = "macos")]
pub fn macos_account_shell(timeout: std::time::Duration) -> Option<String> {
    use crate::proc::NoConsoleWindow;
    use std::process::{Command, Stdio};

    let user = std::env::var("USER").ok()?;
    let mut cmd = Command::new("/usr/bin/dscl");
    cmd.args([".", "-read", &format!("/Users/{user}"), "UserShell"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .no_console_window();
    let output = capture_stdout_with_timeout(cmd, timeout)?;
    output
        .trim()
        .strip_prefix("UserShell:")
        .map(str::trim)
        .filter(|shell| shell.starts_with('/'))
        .map(str::to_owned)
}

/// Try the inherited shell, the account shell, then the macOS default within
/// one startup deadline. Finder and other desktop launchers can omit `SHELL`.
#[cfg(target_os = "macos")]
fn login_shell_env() -> Option<BTreeMap<String, String>> {
    use std::time::Instant;

    let deadline = Instant::now() + LOGIN_SHELL_TIMEOUT;
    let inherited = std::env::var("SHELL").ok();
    let remaining = || deadline.saturating_duration_since(Instant::now());
    let probe = |shell: &str| {
        let timeout = remaining();
        if shell.is_empty() || timeout.is_zero() {
            return None;
        }
        read_login_shell_env(shell, timeout)
    };

    if let Some(env) = inherited.as_deref().and_then(probe) {
        return Some(env);
    }
    let account = (!remaining().is_zero())
        .then(|| macos_account_shell(remaining()))
        .flatten();
    if let Some(env) = account
        .as_deref()
        .filter(|shell| Some(*shell) != inherited.as_deref())
        .and_then(probe)
    {
        return Some(env);
    }
    let default = "/bin/zsh";
    if [inherited.as_deref(), account.as_deref()].contains(&Some(default)) {
        return None;
    }
    probe(default)
}

#[cfg(target_os = "macos")]
fn read_login_shell_env(
    shell: &str,
    timeout: std::time::Duration,
) -> Option<BTreeMap<String, String>> {
    use crate::proc::NoConsoleWindow;
    use std::process::{Command, Stdio};

    // Spawn the login+interactive shell so it sources rc files, then emit env
    // inside explicit markers. Only strictly allowlisted keys are parsed; all
    // other keys are discarded immediately.
    let script =
        format!("printf '{ENV_CAPTURE_BEGIN}\\n'; /usr/bin/env; printf '{ENV_CAPTURE_END}\\n'");
    let mut cmd = Command::new(shell);
    cmd.args(["-l", "-i", "-c", &script])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .no_console_window();

    let output = capture_stdout_with_timeout(cmd, timeout)?;
    let env = parse_captured_allowlisted_env(&output)?;
    if env.get("PATH").is_some_and(|p| !p.trim().is_empty()) {
        Some(env)
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// Windows
// ---------------------------------------------------------------------------

/// Hard timeout for running the user's PowerShell profile to read `$env:PATH`.
/// Symmetric with macOS's [`LOGIN_SHELL_TIMEOUT`]: PowerShell 5.1 cold-start +
/// an fnm profile is typically well under this; if the user's profile is slow
/// we give up and fall back to registry + common-dir defaults.
#[cfg(target_os = "windows")]
const PROFILE_SHELL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);

/// Pick the PowerShell executable for the profile probe: prefer `pwsh`
/// (PowerShell 7+) when discoverable on the *current* process `PATH`, else fall
/// back to Windows PowerShell (`powershell`, 5.1). This must run after the
/// phase-1 registry merge so a freshly-installed pwsh is visible. Mirrors
/// `native_tools::shell::pwsh_on_path`, but implemented locally (no shared
/// `OnceLock`) so it re-evaluates the freshly-merged `PATH` rather than
/// fossilising an early-startup answer. The choice matters because the two
/// shells load different profile files — picking the wrong one reads the wrong
/// (or no) user config.
#[cfg(target_os = "windows")]
fn profile_shell_exe() -> &'static str {
    let has_pwsh = std::env::var_os("PATH").is_some_and(|paths| {
        std::env::split_paths(&paths).any(|dir| dir.join("pwsh.exe").is_file())
    });
    if has_pwsh {
        "pwsh"
    } else {
        "powershell"
    }
}

/// Run the user's PowerShell **with** their profile and read allowlisted
/// environment variables (primarily `$env:PATH` plus locale/proxy/cert vars).
/// This is the only way to pick up version-manager dirs (fnm/nvm) injected
/// per-shell from the profile — they never appear in the registry.
///
/// Only the explicit allowlisted variable names are queried inside PowerShell;
/// secrets and arbitrary variables are never read or printed.
#[cfg(target_os = "windows")]
fn profile_shell_env() -> Option<BTreeMap<String, String>> {
    use crate::proc::NoConsoleWindow;
    use std::process::{Command, Stdio};

    let keys_ps = ALLOWED_CACHED_ENV_KEYS
        .iter()
        .map(|k| format!("'{k}'"))
        .collect::<Vec<_>>()
        .join(",");
    let script = format!(
        "try {{ [Console]::OutputEncoding = [System.Text.Encoding]::UTF8 }} catch {{}}; \
         Write-Output '{ENV_CAPTURE_BEGIN}'; \
         foreach ($k in @({keys_ps})) {{ \
           $v = [Environment]::GetEnvironmentVariable($k); \
           if ($null -ne $v -and $v.Length -gt 0) {{ \
             Write-Output ($k + '=' + ($v -replace '[\\r\\n]', '')) \
           }} \
         }}; \
         Write-Output '{ENV_CAPTURE_END}'"
    );

    let mut cmd = Command::new(profile_shell_exe());
    cmd.args(["-NoLogo", "-NonInteractive", "-Command", &script])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .no_console_window();

    let out = capture_stdout_with_timeout(cmd, PROFILE_SHELL_TIMEOUT)?;
    parse_profile_env_output(&out)
}

#[cfg(any(target_os = "windows", test))]
fn parse_profile_env_output(output: &str) -> Option<BTreeMap<String, String>> {
    let mut env = parse_captured_allowlisted_env(output)?;
    let raw_path = env.get("PATH")?.clone();
    let valid_path = parse_profile_path_output(&raw_path)?;
    env.insert("PATH".to_string(), valid_path);
    Some(env)
}

/// Extract the `PATH` from the profile probe's stdout. Takes the last non-empty
/// line (a profile may print banners/output before `$env:PATH` — the PATH is the
/// last thing echoed) and validates it *looks* like a PATH: it must contain a
/// `;` separator or be a single drive-rooted path (`X:\...`). This rejects
/// stray profile chatter mistakenly captured as the last line. Returns `None`
/// if nothing valid is found. Pure — unit-testable on all platforms.
#[cfg(any(target_os = "windows", test))]
fn parse_profile_path_output(output: &str) -> Option<String> {
    let candidate = output
        .lines()
        .map(str::trim)
        .rev()
        .find(|line| !line.is_empty())?;

    // Legitimacy check: a real PATH has at least one ';' separator, or is a
    // single drive-rooted path (matches `^[A-Za-z]:\`).
    let looks_like_path = candidate.contains(';') || is_drive_rooted(candidate);
    if looks_like_path {
        Some(candidate.to_string())
    } else {
        None
    }
}

/// Whether `s` begins with a Windows drive-root prefix (`X:\`). Used to accept a
/// single-entry PATH that has no `;` separator.
#[cfg(any(target_os = "windows", test))]
fn is_drive_rooted(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'\\'
}

/// Read the *current* user + system `PATH` from the registry, expand `%VAR%`
/// references, merge with the (possibly stale) process `PATH` and common CLI
/// install dirs, and write the deduplicated result back to the process `PATH`.
///
/// This works around the stale-`PATH`-snapshot problem (see module docs): a
/// user who installs a CLI but hasn't logged out/rebooted has an `explorer`
/// environment — and thus a Kivio process — whose `PATH` predates the install.
/// Reading the registry gives us the *current* value. Read-only (never writes
/// the registry), never panics, never blocks; on any failure it still merges
/// in the common-directory defaults.
///
/// The registry, however, can't cover version managers like **fnm / nvm** that
/// inject a *per-shell* directory into `PATH` from the user's PowerShell
/// profile (fnm's `fnm env | Invoke-Expression` prepends
/// `%LOCALAPPDATA%\fnm_multishells\<pid>_<ts>`, which never touches the
/// registry). So this runs in two phases:
///
/// 1. Merge registry + defaults into the process `PATH` and set it. This also
///    makes a freshly-installed `pwsh` (typically under
///    `%ProgramFiles%\PowerShell\7`, absent from a stale `PATH`) discoverable
///    by the probe below.
/// 2. Run the user's PowerShell **with** their profile to read the live
///    `$env:PATH`, then merge those additions in. Best-effort with a hard
///    timeout: on no-profile / profile error / missing PowerShell / empty
///    output / timeout it silently keeps the phase-1 result, so behaviour is
///    identical to the registry-only path.
#[cfg(target_os = "windows")]
pub fn enrich_path_windows() {
    use std::sync::Once;
    static DONE: Once = Once::new();
    DONE.call_once(|| {
        let current = std::env::var("PATH").unwrap_or_default();
        let inherited_keys = snapshot_inherited_allowlisted_keys();
        let system = read_registry_path(true).map(|p| expand_env_vars(&p));
        let user = read_registry_path(false).map(|p| expand_env_vars(&p));
        let defaults = common_dirs_windows();

        // ① Registry + defaults → process PATH. Must land before the probe so the
        // probe can locate pwsh even when the process PATH was a stale snapshot.
        let merged = merge_paths_windows(
            &current,
            system.as_deref(),
            user.as_deref(),
            None,
            &defaults,
        );
        set_process_path_if_changed(&merged);

        let cache_path = default_shell_env_cache_path();
        let fingerprint = current_shell_env_fingerprint();

        // ② Warm-start from disk cache if matching fingerprint exists, then
        // refresh the PowerShell profile probe in the background without blocking startup.
        if let Some(cached) = cache_path
            .as_deref()
            .and_then(|path| load_shell_env_cache(path, &fingerprint))
            .filter(|snap| snap.env.get("PATH").is_some_and(|p| !p.trim().is_empty()))
        {
            let warm_merged = merge_paths_windows(
                &merged,
                None,
                None,
                cached.env.get("PATH").map(String::as_str),
                &[],
            );
            set_process_path_if_changed(&warm_merged);
            apply_cached_non_path_env(&cached.env, &inherited_keys);

            let refresh_cache_path = cache_path;
            let _ = std::thread::Builder::new()
                .name("kivio-shell-env-refresh".to_string())
                .spawn(move || {
                    if let Some(fresh) = profile_shell_env() {
                        let refreshed = merge_paths_windows(
                            &merged,
                            None,
                            None,
                            fresh.get("PATH").map(String::as_str),
                            &[],
                        );
                        set_process_path_if_changed(&refreshed);
                        apply_cached_non_path_env(&fresh, &inherited_keys);
                        if let Some(path) = refresh_cache_path.as_deref() {
                            let _ = save_shell_env_cache(path, fingerprint, fresh);
                        }
                    }
                });
            return;
        }

        // ③ Cold miss: keep bounded synchronous PowerShell profile probe and
        // persist the discovered allowlisted environment for subsequent launches.
        if let Some(probed) = profile_shell_env() {
            let remerged = merge_paths_windows(
                &merged,
                None,
                None,
                probed.get("PATH").map(String::as_str),
                &[],
            );
            set_process_path_if_changed(&remerged);
            apply_cached_non_path_env(&probed, &inherited_keys);
            if let Some(path) = cache_path.as_deref() {
                let _ = save_shell_env_cache(path, fingerprint, probed);
            }
        }
    });
}

/// Re-read the live registry `Path` into this process.
///
/// [`enrich_path_windows`] is once-per-process so startup stays cheap. A Node
/// installer that writes `D:\Program Files\nodejs` into the registry mid-session
/// is invisible until this runs — which is exactly the Kivio one-click install
/// path, and why `npm.cmd` could start while `node ./cnoke.cjs` printed
/// `'node' 不是内部或外部命令`.
pub fn refresh_path_now() {
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    {
        let merged = refreshed_path();
        if !merged.is_empty() {
            std::env::set_var("PATH", merged);
        }
    }
}

#[cfg(target_os = "windows")]
pub fn refreshed_path() -> String {
    let current = std::env::var("PATH").unwrap_or_default();
    let system = read_registry_path(true).map(|p| expand_env_vars(&p));
    let user = read_registry_path(false).map(|p| expand_env_vars(&p));
    let defaults = common_dirs_windows();
    merge_paths_windows(
        &current,
        system.as_deref(),
        user.as_deref(),
        None,
        &defaults,
    )
}

#[cfg(not(target_os = "windows"))]
pub fn refreshed_path() -> String {
    let current = std::env::var("PATH").unwrap_or_default();
    #[cfg(target_os = "macos")]
    {
        let defaults = common_dirs_macos(std::env::var_os("HOME").map(std::path::PathBuf::from));
        merge_paths_unix(&current, None, &defaults)
    }
    #[cfg(not(target_os = "macos"))]
    {
        current
    }
}

// ---------------------------------------------------------------------------
// Locale (UTF-8)
// ---------------------------------------------------------------------------

/// Locale vars to apply on the process or a child (dock PTY). `LANG` is always
/// a UTF-8 locale; the `remove_*` flags lift a C/POSIX (or other non-UTF-8)
/// override that would otherwise shadow it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Utf8LocaleOverrides {
    pub lang: String,
    pub remove_lc_all: bool,
    pub remove_lc_ctype: bool,
}

/// Fill process `LANG` with a UTF-8 locale when the GUI-inherited env would
/// leave libc in C/POSIX. Runs once; never panics. Children inherit the result,
/// so one fix covers the dock PTY, `run_command`, MCP, and CLI probes.
pub fn ensure_utf8_locale() {
    use std::sync::Once;
    static DONE: Once = Once::new();
    DONE.call_once(|| {
        let plan = utf8_locale_overrides();
        if plan.remove_lc_all {
            std::env::remove_var("LC_ALL");
        }
        if plan.remove_lc_ctype {
            std::env::remove_var("LC_CTYPE");
        }
        std::env::set_var("LANG", plan.lang);
    });
}

/// Current-env snapshot → UTF-8 locale plan for a child. The dock PTY applies
/// this explicitly so a C `LC_ALL` inherited from a terminal-launched `dev`
/// session cannot keep shadowing `LANG`.
pub fn utf8_locale_overrides() -> Utf8LocaleOverrides {
    plan_utf8_locale(
        std::env::var("LANG").ok().as_deref(),
        std::env::var("LC_ALL").ok().as_deref(),
        std::env::var("LC_CTYPE").ok().as_deref(),
        apple_locale().as_deref(),
    )
}

/// Pick a UTF-8 `LANG` (keep / upgrade the existing one, else AppleLocale,
/// else `en_US.UTF-8`). Non-UTF-8 `LC_ALL` / `LC_CTYPE` must be lifted:
/// they outrank `LANG` and would leave BSD `ls` in C.
fn plan_utf8_locale(
    lang: Option<&str>,
    lc_all: Option<&str>,
    lc_ctype: Option<&str>,
    apple_locale: Option<&str>,
) -> Utf8LocaleOverrides {
    Utf8LocaleOverrides {
        lang: pick_utf8_lang(lang, apple_locale),
        remove_lc_all: lc_all.is_some_and(|v| !locale_is_utf8(v)),
        remove_lc_ctype: lc_ctype.is_some_and(|v| !locale_is_utf8(v)),
    }
}

fn locale_is_utf8(value: &str) -> bool {
    let upper = value.trim().to_ascii_uppercase();
    upper.contains("UTF-8") || upper.contains("UTF8")
}

fn is_c_or_posix(value: &str) -> bool {
    let trimmed = value.trim();
    trimmed.eq_ignore_ascii_case("C") || trimmed.eq_ignore_ascii_case("POSIX")
}

/// Upgrade an existing `LANG` to UTF-8 (`zh_CN` → `zh_CN.UTF-8`), or fall
/// through to AppleLocale / `en_US.UTF-8`. C/POSIX is not a real language tag.
fn pick_utf8_lang(lang: Option<&str>, apple_locale: Option<&str>) -> String {
    if let Some(upgraded) = lang.and_then(upgrade_lang) {
        return upgraded;
    }
    if let Some(apple) = apple_locale.and_then(normalize_apple_locale) {
        return format!("{apple}.UTF-8");
    }
    "en_US.UTF-8".to_string()
}

fn upgrade_lang(lang: &str) -> Option<String> {
    let trimmed = lang.trim();
    if trimmed.is_empty() || is_c_or_posix(trimmed) {
        return None;
    }
    if locale_is_utf8(trimmed) {
        return Some(trimmed.to_string());
    }
    match trimmed.rsplit_once('.') {
        Some((base, _)) => {
            let base = base.trim();
            if base.is_empty() || is_c_or_posix(base) {
                None
            } else {
                Some(format!("{base}.UTF-8"))
            }
        }
        None => Some(format!("{trimmed}.UTF-8")),
    }
}

/// `defaults read -g AppleLocale` → `zh_CN` / `zh_Hans_CN` / `en_US`.
/// Newer Apple IDs carry a script tag (`zh_Hans_CN`); libc locales on macOS
/// are the two-part form (`zh_CN.UTF-8`), so drop the script.
fn normalize_apple_locale(apple: &str) -> Option<String> {
    let parts: Vec<&str> = apple
        .trim()
        .split(['_', '-'])
        .filter(|p| !p.is_empty())
        .collect();
    let (lang, region) = match parts.as_slice() {
        [lang, region] if lang.len() == 2 && region.len() == 2 => (*lang, *region),
        [lang, _script, region] if lang.len() == 2 && region.len() == 2 => (*lang, *region),
        _ => return None,
    };
    Some(format!(
        "{}_{}",
        lang.to_ascii_lowercase(),
        region.to_ascii_uppercase()
    ))
}

#[cfg(target_os = "macos")]
fn apple_locale() -> Option<String> {
    let output = std::process::Command::new("defaults")
        .args(["read", "-g", "AppleLocale"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if text.is_empty() {
        None
    } else {
        Some(text)
    }
}

#[cfg(not(target_os = "macos"))]
fn apple_locale() -> Option<String> {
    None
}

/// Merge the process `PATH` with the system + user registry `PATH` values, the
/// (optional) PowerShell-profile `PATH`, and the fallback `defaults` into a
/// single `;`-joined string, deduplicated and order-preserving. Windows path
/// comparison is case-insensitive, so dedup folds case (the first-seen spelling
/// is kept). Pure — no env/registry access — so it is unit-testable without
/// mutating shared state.
///
/// Order: process `PATH` first (preserves current resolution order), then
/// system, then user, then profile, then common-dir defaults. A dir already
/// present from an earlier source (e.g. a system node install) therefore wins
/// over a later profile source (e.g. fnm's node).
#[cfg(any(target_os = "windows", test))]
fn merge_paths_windows(
    current: &str,
    system: Option<&str>,
    user: Option<&str>,
    profile: Option<&str>,
    defaults: &[String],
) -> String {
    let mut seen: HashSet<String> = HashSet::new();
    let mut merged: Vec<String> = Vec::new();
    for source in [
        current,
        system.unwrap_or(""),
        user.unwrap_or(""),
        profile.unwrap_or(""),
    ] {
        for seg in source.split(';') {
            push_unique(seg, &mut seen, &mut merged, |s| s.to_ascii_lowercase());
        }
    }
    for dir in defaults {
        push_unique(dir, &mut seen, &mut merged, |s| s.to_ascii_lowercase());
    }
    merged.join(";")
}

/// Expand `%VAR%` references in a registry `PATH` string using the current
/// process environment (`std::env::var`). Unknown variables are left verbatim
/// (matching Windows behaviour). `REG_EXPAND_SZ` values in particular contain
/// unexpanded `%USERPROFILE%` / `%APPDATA%` etc., so this must run on whatever
/// the registry hands back. Pure aside from reading env vars.
#[cfg(target_os = "windows")]
fn expand_env_vars(input: &str) -> String {
    expand_env_vars_with(input, |name| std::env::var(name).ok())
}

/// Core of [`expand_env_vars`], parameterised over the variable lookup so it
/// can be unit-tested deterministically without touching the process env.
#[cfg(any(target_os = "windows", test))]
fn expand_env_vars_with(input: &str, lookup: impl Fn(&str) -> Option<String>) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            // Find the closing '%'.
            if let Some(end) = input[i + 1..].find('%') {
                let name = &input[i + 1..i + 1 + end];
                if name.is_empty() {
                    // "%%" → literal '%'.
                    out.push('%');
                    i += 2;
                    continue;
                }
                match lookup(name) {
                    Some(val) => out.push_str(&val),
                    // Unknown variable: keep the literal `%VAR%`.
                    None => out.push_str(&input[i..i + 1 + end + 1]),
                }
                i += 1 + end + 1;
                continue;
            }
        }
        // Push this UTF-8 char whole (input slicing above is on ASCII '%' only,
        // so char boundaries are safe).
        let ch_len = input[i..].chars().next().map(|c| c.len_utf8()).unwrap_or(1);
        out.push_str(&input[i..i + ch_len]);
        i += ch_len;
    }
    out
}

/// Common directories where Windows CLIs get installed but which may be missing
/// from a stale process `PATH`. Built from the current process env; entries
/// whose base var is absent are skipped. Read-only.
#[cfg(target_os = "windows")]
fn common_dirs_windows() -> Vec<String> {
    let mut dirs = Vec::new();
    let mut push = |base: Option<String>, rel: &str| {
        if let Some(base) = base {
            if !base.trim().is_empty() {
                dirs.push(format!("{}\\{}", base.trim_end_matches('\\'), rel));
            }
        }
    };
    let appdata = std::env::var("APPDATA").ok();
    let userprofile = std::env::var("USERPROFILE").ok();
    let localappdata = std::env::var("LOCALAPPDATA").ok();

    push(appdata.clone(), "npm");
    push(std::env::var("ProgramFiles").ok(), "nodejs");
    push(userprofile.clone(), ".cargo\\bin");
    push(userprofile.clone(), ".bun\\bin");
    push(userprofile.clone(), "scoop\\shims");
    push(localappdata.clone(), "Microsoft\\WinGet\\Links");
    // 国内小白常把软件装到 D:/E: 的 Program Files；%ProgramFiles% 仍指向 C:。
    dirs.push(r"D:\Program Files\nodejs".to_string());
    dirs.push(r"E:\Program Files\nodejs".to_string());

    // --- Version-manager stable dirs (second line of defense for the profile
    // probe: used when the probe times out or PowerShell is unavailable). fnm's
    // *active* dir is per-shell (fnm_multishells\<pid>_<ts>) and thus not
    // knowable here, but the `default` alias and nvm's symlink are stable.
    //
    // nvm-windows: NVM_SYMLINK is the fixed path of the active node install.
    if let Ok(symlink) = std::env::var("NVM_SYMLINK") {
        let symlink = symlink.trim();
        if !symlink.is_empty() {
            dirs.push(symlink.to_string());
        }
    }
    // fnm: the `default` alias is a stable dir. Prefer FNM_DIR; else probe the
    // default roots (%LOCALAPPDATA%\fnm and %USERPROFILE%\.fnm). The node binary
    // may sit directly in `aliases\default` or under an `installation\` subdir
    // depending on fnm version, so push both candidates — nonexistent dirs are
    // harmless in PATH.
    let fnm_roots: Vec<String> = if let Ok(fnm_dir) = std::env::var("FNM_DIR") {
        vec![fnm_dir]
    } else {
        let mut roots = Vec::new();
        if let Some(local) = localappdata.as_deref() {
            roots.push(format!("{}\\fnm", local.trim_end_matches('\\')));
        }
        if let Some(profile) = userprofile.as_deref() {
            roots.push(format!("{}\\.fnm", profile.trim_end_matches('\\')));
        }
        roots
    };
    for root in fnm_roots {
        let root = root.trim().trim_end_matches('\\');
        if root.is_empty() {
            continue;
        }
        dirs.push(format!("{}\\aliases\\default", root));
        dirs.push(format!("{}\\aliases\\default\\installation", root));
    }

    dirs
}

/// Read the `Path` value from either the system or user environment registry
/// hive. Returns `None` if the key/value is absent or any registry call fails
/// (callers fall back to defaults). Read-only — never opens for write, never
/// modifies the registry. Uses the `RegOpenKeyExW`/`RegQueryValueExW` pattern.
///
/// - `system == true`  → `HKLM\SYSTEM\CurrentControlSet\Control\Session Manager\Environment`
/// - `system == false` → `HKCU\Environment`
#[cfg(target_os = "windows")]
fn read_registry_path(system: bool) -> Option<String> {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::ERROR_SUCCESS;
    use windows::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE,
        KEY_READ,
    };

    fn wide(s: &str) -> Vec<u16> {
        std::ffi::OsStr::new(s)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    let (root, subkey) = if system {
        (
            HKEY_LOCAL_MACHINE,
            "SYSTEM\\CurrentControlSet\\Control\\Session Manager\\Environment",
        )
    } else {
        (HKEY_CURRENT_USER, "Environment")
    };

    unsafe {
        let mut hkey = HKEY::default();
        let subkey_w = wide(subkey);
        let status = RegOpenKeyExW(root, PCWSTR(subkey_w.as_ptr()), None, KEY_READ, &mut hkey);
        if status != ERROR_SUCCESS {
            return None;
        }

        let value_name = wide("Path");
        let mut value_type = windows::Win32::System::Registry::REG_VALUE_TYPE(0);
        let mut size: u32 = 0;
        let q = RegQueryValueExW(
            hkey,
            PCWSTR(value_name.as_ptr()),
            None,
            Some(&mut value_type),
            None,
            Some(&mut size),
        );
        if q != ERROR_SUCCESS || size == 0 {
            let _ = RegCloseKey(hkey);
            return None;
        }

        let mut buf = vec![0u8; size as usize];
        let mut sz = size;
        let q2 = RegQueryValueExW(
            hkey,
            PCWSTR(value_name.as_ptr()),
            None,
            Some(&mut value_type),
            Some(buf.as_mut_ptr()),
            Some(&mut sz),
        );
        let _ = RegCloseKey(hkey);
        if q2 != ERROR_SUCCESS {
            return None;
        }

        // Bytes → UTF-16 → String, trimming any trailing NUL(s).
        let u16s: Vec<u16> = buf
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        let mut s = String::from_utf16_lossy(&u16s);
        while s.ends_with('\0') {
            s.pop();
        }
        if s.trim().is_empty() {
            None
        } else {
            Some(s)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn capture_stdout_timeout_terminates_and_reaps_child() {
        use std::process::{Command, Stdio};

        let mut command = Command::new("sh");
        command
            .args(["-c", "exec sleep 30"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());

        let started = std::time::Instant::now();
        assert_eq!(
            capture_stdout_with_timeout(command, std::time::Duration::from_millis(40)),
            None
        );
        assert!(
            started.elapsed() < std::time::Duration::from_secs(2),
            "timeout cleanup should kill and reap promptly"
        );
    }

    #[cfg(unix)]
    #[test]
    fn capture_stdout_returns_successful_output() {
        use std::process::{Command, Stdio};

        let mut command = Command::new("sh");
        command
            .args(["-c", "printf 'probe-ok'"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());

        assert_eq!(
            capture_stdout_with_timeout(command, std::time::Duration::from_secs(1)),
            Some("probe-ok".to_string())
        );
    }
    use std::path::PathBuf;

    #[test]
    fn push_unique_skips_empty_and_dupes() {
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        let id = |s: &str| s.to_string();
        push_unique("/a", &mut seen, &mut out, id);
        push_unique("", &mut seen, &mut out, id);
        push_unique("  ", &mut seen, &mut out, id);
        push_unique("/a", &mut seen, &mut out, id);
        push_unique("/b", &mut seen, &mut out, id);
        assert_eq!(out, vec!["/a".to_string(), "/b".to_string()]);
    }

    #[test]
    fn common_dirs_macos_includes_homebrew() {
        let dirs = common_dirs_macos(None);
        assert!(dirs.iter().any(|d| d == "/opt/homebrew/bin"));
        assert!(dirs.iter().any(|d| d == "/usr/local/bin"));
    }

    #[test]
    fn common_dirs_macos_expands_home() {
        let dirs = common_dirs_macos(Some(PathBuf::from("/Users/tester")));
        assert!(dirs.iter().any(|d| d == "/Users/tester/.local/bin"));
        assert!(dirs.iter().any(|d| d == "/Users/tester/.cargo/bin"));
        assert!(dirs.iter().any(|d| d == "/Users/tester/.bun/bin"));
    }

    #[test]
    fn common_dirs_macos_skips_empty_home() {
        let dirs = common_dirs_macos(Some(PathBuf::from("")));
        assert!(!dirs.iter().any(|d| d.contains(".local/bin")));
    }

    /// Simulate the minimal Finder/Dock PATH and confirm merging folds in the
    /// common install dirs without dropping the originals, deduped + in order.
    /// Pure (no env mutation) so it can't pollute sibling tests.
    #[test]
    fn merge_unix_from_minimal_path_adds_common_dirs() {
        let current = "/usr/bin:/bin:/usr/sbin:/sbin";
        let defaults = common_dirs_macos(Some(PathBuf::from("/Users/tester")));

        // No login shell available -> defaults-only fallback path.
        let result = merge_paths_unix(current, None, &defaults);
        let segs: Vec<&str> = result.split(':').collect();

        // Originals preserved and first (order kept).
        assert_eq!(&segs[0..4], &["/usr/bin", "/bin", "/usr/sbin", "/sbin"]);
        // Common dirs folded in.
        assert!(segs.contains(&"/opt/homebrew/bin"));
        assert!(segs.contains(&"/usr/local/bin"));
        assert!(segs.contains(&"/Users/tester/.local/bin"));
        assert!(segs.contains(&"/Users/tester/.cargo/bin"));
        // No duplicates.
        let mut unique = segs.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(unique.len(), segs.len(), "PATH has duplicate segments");
    }

    /// The login shell's executable wins when an inherited path contains an
    /// older installation of the same command.
    #[test]
    fn merge_unix_preserves_login_shell_precedence() {
        let current = "/opt/homebrew/bin:/usr/bin:/inherited-only/bin";
        let login = "/node/bin:/opt/homebrew/bin:/usr/bin";
        let defaults = ["/usr/local/bin".to_string()];

        assert_eq!(
            merge_paths_unix(current, Some(login), &defaults),
            "/node/bin:/opt/homebrew/bin:/usr/bin:/inherited-only/bin:/usr/local/bin"
        );
    }

    // ----- Windows merge / expand (pure helpers; compiled & tested on all OSes) -----

    /// A stale process PATH plus the current registry hives folds in the newer
    /// dirs, process PATH stays first, defaults come last, deduped + in order.
    #[test]
    fn merge_windows_adds_registry_and_defaults() {
        let current = "C:\\Windows\\system32;C:\\Windows";
        let system = "C:\\Windows\\system32;C:\\Program Files\\Git\\cmd";
        let user = "C:\\Users\\tester\\AppData\\Roaming\\npm";
        let defaults = vec!["C:\\Users\\tester\\.cargo\\bin".to_string()];

        let result = merge_paths_windows(current, Some(system), Some(user), None, &defaults);
        let segs: Vec<&str> = result.split(';').collect();

        // Process PATH preserved and first.
        assert_eq!(segs[0], "C:\\Windows\\system32");
        assert_eq!(segs[1], "C:\\Windows");
        // System-only entry folded in (system32 deduped).
        assert!(segs.contains(&"C:\\Program Files\\Git\\cmd"));
        // User entry folded in.
        assert!(segs.contains(&"C:\\Users\\tester\\AppData\\Roaming\\npm"));
        // Default folded in last.
        assert_eq!(segs.last(), Some(&"C:\\Users\\tester\\.cargo\\bin"));
        // No case-insensitive duplicates.
        let lowered: Vec<String> = segs.iter().map(|s| s.to_ascii_lowercase()).collect();
        let mut unique = lowered.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(unique.len(), lowered.len(), "PATH has duplicate segments");
    }

    /// Windows path dedup is case-insensitive; first spelling wins.
    #[test]
    fn merge_windows_dedups_case_insensitively() {
        let current = "C:\\Windows\\System32";
        let user = "c:\\windows\\system32"; // same dir, different case
        let result = merge_paths_windows(current, None, Some(user), None, &[]);
        assert_eq!(result, "C:\\Windows\\System32");
    }

    /// Trailing separators / empty segments are dropped, not turned into "".
    #[test]
    fn merge_windows_drops_empty_segments() {
        let current = "C:\\a;;C:\\b;";
        let result = merge_paths_windows(current, None, None, None, &[]);
        assert_eq!(result, "C:\\a;C:\\b");
    }

    /// The profile PATH is merged after user (registry) but before defaults, and
    /// overlap with earlier sources is deduped case-insensitively.
    #[test]
    fn merge_windows_includes_profile_source() {
        let current = "C:\\Windows\\system32";
        let user = "C:\\Users\\tester\\AppData\\Roaming\\npm";
        // fnm's per-shell dir plus an overlap with current (different case).
        let profile =
            "C:\\Users\\tester\\AppData\\Local\\fnm_multishells\\123_456;c:\\windows\\system32";
        let defaults = vec!["C:\\Users\\tester\\.cargo\\bin".to_string()];

        let result = merge_paths_windows(current, None, Some(user), Some(profile), &defaults);
        let segs: Vec<&str> = result.split(';').collect();

        // Order: current, then user, then profile-only entry, then default last.
        assert_eq!(segs[0], "C:\\Windows\\system32");
        assert_eq!(segs[1], "C:\\Users\\tester\\AppData\\Roaming\\npm");
        assert_eq!(
            segs[2],
            "C:\\Users\\tester\\AppData\\Local\\fnm_multishells\\123_456"
        );
        assert_eq!(segs.last(), Some(&"C:\\Users\\tester\\.cargo\\bin"));
        // system32 not duplicated despite the case-different profile entry.
        assert_eq!(
            segs.iter()
                .filter(|s| s.eq_ignore_ascii_case("C:\\Windows\\system32"))
                .count(),
            1
        );
    }

    /// `profile = None` reproduces the pre-profile behaviour exactly (registry +
    /// defaults only).
    #[test]
    fn merge_windows_profile_none_matches_registry_only() {
        let current = "C:\\Windows\\system32";
        let system = "C:\\Program Files\\Git\\cmd";
        let user = "C:\\Users\\tester\\AppData\\Roaming\\npm";
        let defaults = vec!["C:\\Users\\tester\\.cargo\\bin".to_string()];

        let with_none = merge_paths_windows(current, Some(system), Some(user), None, &defaults);
        let with_empty =
            merge_paths_windows(current, Some(system), Some(user), Some(""), &defaults);
        assert_eq!(with_none, with_empty);
        assert_eq!(
            with_none,
            "C:\\Windows\\system32;C:\\Program Files\\Git\\cmd;C:\\Users\\tester\\AppData\\Roaming\\npm;C:\\Users\\tester\\.cargo\\bin"
        );
    }

    // ----- parse_profile_path_output (pure; compiled & tested on all OSes) -----

    #[test]
    fn parse_profile_path_accepts_normal_path() {
        let out = "C:\\Windows\\system32;C:\\Users\\tester\\AppData\\Roaming\\npm\n";
        assert_eq!(
            parse_profile_path_output(out),
            Some("C:\\Windows\\system32;C:\\Users\\tester\\AppData\\Roaming\\npm".to_string())
        );
    }

    #[test]
    fn parse_profile_path_takes_last_line_after_banner() {
        // A profile may print greetings before the PATH is echoed on the last line.
        let out = "Loading fnm...\nWelcome back!\nC:\\a;C:\\b\n\n";
        assert_eq!(
            parse_profile_path_output(out),
            Some("C:\\a;C:\\b".to_string())
        );
    }

    #[test]
    fn parse_profile_path_accepts_single_drive_rooted() {
        // A single-entry PATH has no ';' but is drive-rooted.
        assert_eq!(
            parse_profile_path_output("C:\\Program Files\\nodejs\n"),
            Some("C:\\Program Files\\nodejs".to_string())
        );
    }

    #[test]
    fn parse_profile_path_rejects_plain_text() {
        // Profile chatter with no ';' and not drive-rooted must be rejected.
        assert_eq!(parse_profile_path_output("fnm is ready\n"), None);
    }

    #[test]
    fn parse_profile_path_rejects_empty() {
        assert_eq!(parse_profile_path_output(""), None);
        assert_eq!(parse_profile_path_output("\n\n  \n"), None);
    }

    #[test]
    fn is_drive_rooted_matches_prefix() {
        assert!(is_drive_rooted("C:\\Users"));
        assert!(is_drive_rooted("d:\\x"));
        assert!(!is_drive_rooted("C:/Users")); // forward slash not a Windows root
        assert!(!is_drive_rooted("\\\\server\\share")); // UNC, no drive letter
        assert!(!is_drive_rooted("relative\\path"));
        assert!(!is_drive_rooted("C:"));
    }

    #[test]
    fn expand_env_vars_replaces_known() {
        let lookup = |name: &str| match name {
            "USERPROFILE" => Some("C:\\Users\\tester".to_string()),
            "APPDATA" => Some("C:\\Users\\tester\\AppData\\Roaming".to_string()),
            _ => None,
        };
        let out = expand_env_vars_with("%USERPROFILE%\\.cargo\\bin;%APPDATA%\\npm", &lookup);
        assert_eq!(
            out,
            "C:\\Users\\tester\\.cargo\\bin;C:\\Users\\tester\\AppData\\Roaming\\npm"
        );
    }

    #[test]
    fn expand_env_vars_keeps_unknown_literal() {
        let lookup = |_: &str| None;
        let out = expand_env_vars_with("%NOPE%\\bin", &lookup);
        assert_eq!(out, "%NOPE%\\bin");
    }

    #[test]
    fn expand_env_vars_handles_no_vars_and_double_percent() {
        let lookup = |_: &str| Some("X".to_string());
        assert_eq!(
            expand_env_vars_with("C:\\plain\\path", &lookup),
            "C:\\plain\\path"
        );
        // "%%" is a literal percent, not a lookup.
        assert_eq!(expand_env_vars_with("100%%done", &lookup), "100%done");
    }

    #[test]
    fn expand_env_vars_unterminated_percent_is_literal() {
        let lookup = |_: &str| Some("X".to_string());
        assert_eq!(expand_env_vars_with("C:\\50%off", &lookup), "C:\\50%off");
    }

    // ----- UTF-8 locale plan (pure; compiled & tested on all OSes) -----

    #[test]
    fn locale_is_utf8_accepts_common_spellings() {
        assert!(locale_is_utf8("en_US.UTF-8"));
        assert!(locale_is_utf8("zh_CN.utf8"));
        assert!(locale_is_utf8("C.UTF-8"));
        assert!(locale_is_utf8("UTF-8"));
        assert!(!locale_is_utf8("C"));
        assert!(!locale_is_utf8("POSIX"));
        assert!(!locale_is_utf8("en_US"));
        assert!(!locale_is_utf8("en_US.ISO8859-1"));
        assert!(!locale_is_utf8(""));
    }

    #[test]
    fn plan_empty_env_uses_apple_locale_then_en_us() {
        let from_apple = plan_utf8_locale(None, None, None, Some("zh_CN"));
        assert_eq!(
            from_apple,
            Utf8LocaleOverrides {
                lang: "zh_CN.UTF-8".into(),
                remove_lc_all: false,
                remove_lc_ctype: false,
            }
        );
        let fallback = plan_utf8_locale(None, None, None, None);
        assert_eq!(fallback.lang, "en_US.UTF-8");
    }

    #[test]
    fn plan_upgrades_lang_without_encoding() {
        let plan = plan_utf8_locale(Some("zh_CN"), None, None, None);
        assert_eq!(plan.lang, "zh_CN.UTF-8");
        assert!(!plan.remove_lc_all);
    }

    #[test]
    fn plan_rewrites_legacy_charset() {
        let plan = plan_utf8_locale(Some("en_US.ISO8859-1"), None, None, None);
        assert_eq!(plan.lang, "en_US.UTF-8");
    }

    #[test]
    fn plan_keeps_existing_utf8_lang() {
        let plan = plan_utf8_locale(Some("zh_TW.UTF-8"), None, None, Some("en_US"));
        assert_eq!(plan.lang, "zh_TW.UTF-8");
        assert!(!plan.remove_lc_all);
        assert!(!plan.remove_lc_ctype);
    }

    #[test]
    fn plan_c_lang_falls_through_to_apple() {
        let plan = plan_utf8_locale(Some("C"), None, None, Some("zh_Hans_CN"));
        assert_eq!(plan.lang, "zh_CN.UTF-8");
    }

    #[test]
    fn plan_lifts_blocking_lc_all_and_lc_ctype() {
        let plan = plan_utf8_locale(Some("en_US.UTF-8"), Some("C"), Some("POSIX"), None);
        assert_eq!(plan.lang, "en_US.UTF-8");
        assert!(plan.remove_lc_all);
        assert!(plan.remove_lc_ctype);
    }

    #[test]
    fn plan_leaves_utf8_overrides_in_place() {
        let plan = plan_utf8_locale(None, Some("C.UTF-8"), Some("zh_CN.UTF-8"), None);
        assert!(!plan.remove_lc_all);
        assert!(!plan.remove_lc_ctype);
        assert_eq!(plan.lang, "en_US.UTF-8");
    }

    #[test]
    fn normalize_apple_locale_drops_script_tag() {
        assert_eq!(normalize_apple_locale("zh_Hans_CN"), Some("zh_CN".into()));
        assert_eq!(normalize_apple_locale("zh_Hant_TW"), Some("zh_TW".into()));
        assert_eq!(normalize_apple_locale("en_US"), Some("en_US".into()));
        assert_eq!(normalize_apple_locale("zh-Hans-CN"), Some("zh_CN".into()));
        assert_eq!(normalize_apple_locale("en"), None);
        assert_eq!(normalize_apple_locale(""), None);
    }

    // ----- Startup shell environment disk cache tests -----

    #[test]
    fn allowlist_excludes_secrets_and_credentialed_proxies() {
        let filtered = filter_allowlisted_env([
            ("PATH", "/opt/homebrew/bin:/usr/bin"),
            ("LANG", "en_US.UTF-8"),
            ("LC_CTYPE", "zh_CN.UTF-8"),
            ("SSL_CERT_FILE", "/etc/ssl/cert.pem"),
            ("SSL_CERT_DIR", "/etc/ssl/certs"),
            ("NODE_EXTRA_CA_CERTS", "/etc/ssl/corp.pem"),
            ("HTTP_PROXY", "http://127.0.0.1:7890"),
            ("HTTPS_PROXY", "http://user:s3cr3t@proxy.corp:8080"),
            ("http_proxy", "http://proxy.internal:3128"),
            ("https_proxy", "socks5://token@proxy.internal:1080"),
            ("NO_PROXY", "localhost,127.0.0.1"),
            ("OPENAI_API_KEY", "sk-secret-123"),
            ("ANTHROPIC_API_KEY", "sk-ant-secret"),
            ("AWS_SECRET_ACCESS_KEY", "aws-secret"),
            ("GITHUB_TOKEN", "ghp_secret"),
            ("CUSTOM_RANDOM_VAR", "nope"),
        ]);

        assert_eq!(
            filtered.get("PATH").map(String::as_str),
            Some("/opt/homebrew/bin:/usr/bin")
        );
        assert_eq!(
            filtered.get("LANG").map(String::as_str),
            Some("en_US.UTF-8")
        );
        assert_eq!(
            filtered.get("HTTP_PROXY").map(String::as_str),
            Some("http://127.0.0.1:7890")
        );
        assert_eq!(
            filtered.get("http_proxy").map(String::as_str),
            Some("http://proxy.internal:3128")
        );
        assert_eq!(
            filtered.get("NO_PROXY").map(String::as_str),
            Some("localhost,127.0.0.1")
        );
        assert!(!filtered.contains_key("HTTPS_PROXY"));
        assert!(!filtered.contains_key("https_proxy"));
        assert!(!filtered.contains_key("OPENAI_API_KEY"));
        assert!(!filtered.contains_key("ANTHROPIC_API_KEY"));
        assert!(!filtered.contains_key("AWS_SECRET_ACCESS_KEY"));
        assert!(!filtered.contains_key("GITHUB_TOKEN"));
        assert!(!filtered.contains_key("CUSTOM_RANDOM_VAR"));
    }

    #[test]
    fn fingerprint_invalidates_on_platform_home_shell_zdotdir_and_ps_profile_changes() {
        let base = ShellEnvFingerprintInput {
            platform: "macos".into(),
            home_dir: "/Users/alice".into(),
            shell: "/bin/zsh".into(),
            zdotdir: "/Users/alice/.config/zsh".into(),
            ps_profile_metadata: vec![],
        };
        let fp_base = compute_shell_env_fingerprint(&base);
        assert_eq!(fp_base, compute_shell_env_fingerprint(&base));

        let mut changed_platform = base.clone();
        changed_platform.platform = "windows".into();
        assert_ne!(fp_base, compute_shell_env_fingerprint(&changed_platform));

        let mut changed_home = base.clone();
        changed_home.home_dir = "/Users/bob".into();
        assert_ne!(fp_base, compute_shell_env_fingerprint(&changed_home));

        let mut changed_shell = base.clone();
        changed_shell.shell = "/opt/homebrew/bin/fish".into();
        assert_ne!(fp_base, compute_shell_env_fingerprint(&changed_shell));

        let mut changed_zdotdir = base.clone();
        changed_zdotdir.zdotdir = "/Users/alice".into();
        assert_ne!(fp_base, compute_shell_env_fingerprint(&changed_zdotdir));

        // Windows PowerShell profile metadata invalidates when profile file changes.
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("Microsoft.PowerShell_profile.ps1");
        let meta_missing = collect_ps_profile_metadata_for_paths(&[profile.clone()]);
        std::fs::write(&profile, "fnm env | Invoke-Expression\n").unwrap();
        let meta_created = collect_ps_profile_metadata_for_paths(&[profile.clone()]);
        std::fs::write(
            &profile,
            "fnm env --use-on-cd | Invoke-Expression\nWrite-Host 'ready'\n",
        )
        .unwrap();
        let meta_modified = collect_ps_profile_metadata_for_paths(&[profile]);

        let fp_missing = compute_shell_env_fingerprint(&ShellEnvFingerprintInput {
            ps_profile_metadata: meta_missing,
            ..base.clone()
        });
        let fp_created = compute_shell_env_fingerprint(&ShellEnvFingerprintInput {
            ps_profile_metadata: meta_created,
            ..base.clone()
        });
        let fp_modified = compute_shell_env_fingerprint(&ShellEnvFingerprintInput {
            ps_profile_metadata: meta_modified,
            ..base
        });
        assert_ne!(fp_missing, fp_created);
        assert_ne!(fp_created, fp_modified);
    }

    #[test]
    fn shell_env_cache_roundtrip_enforces_allowlist_fingerprint_schema_and_corrupt_recovery() {
        let dir = tempfile::tempdir().unwrap();
        let cache_path = dir.path().join("nested").join(SHELL_ENV_CACHE_FILENAME);
        let fingerprint = "fp-test-1".to_string();

        let mut input = BTreeMap::new();
        input.insert("PATH".into(), "/custom/bin:/usr/bin".into());
        input.insert("LANG".into(), "zh_CN.UTF-8".into());
        input.insert("OPENAI_API_KEY".into(), "sk-must-not-be-saved".into());

        save_shell_env_cache(&cache_path, fingerprint.clone(), input).unwrap();
        let raw = std::fs::read_to_string(&cache_path).unwrap();
        assert!(
            !raw.contains("OPENAI_API_KEY") && !raw.contains("sk-must-not-be-saved"),
            "secrets must never be written to shell-env cache"
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&cache_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "shell-env cache must be 0600 on Unix");
        }

        // Valid load
        let loaded = load_shell_env_cache(&cache_path, &fingerprint).expect("cache hit");
        assert_eq!(loaded.schema_version, SHELL_ENV_CACHE_SCHEMA_VERSION);
        assert_eq!(
            loaded.env.get("PATH").map(String::as_str),
            Some("/custom/bin:/usr/bin")
        );
        assert_eq!(
            loaded.env.get("LANG").map(String::as_str),
            Some("zh_CN.UTF-8")
        );
        assert!(!loaded.env.contains_key("OPENAI_API_KEY"));

        // Fingerprint mismatch invalidates
        assert!(load_shell_env_cache(&cache_path, "fp-other").is_none());

        // Tampered cache containing a secret key still filters it out on read
        let tampered = serde_json::json!({
            "schemaVersion": SHELL_ENV_CACHE_SCHEMA_VERSION,
            "fingerprint": fingerprint,
            "updatedAtMs": 123,
            "env": {
                "PATH": "/ok/bin",
                "AWS_SECRET_ACCESS_KEY": "injected-secret"
            }
        });
        std::fs::write(&cache_path, tampered.to_string()).unwrap();
        let sanitized = load_shell_env_cache(&cache_path, &fingerprint).expect("sanitized hit");
        assert_eq!(
            sanitized.env.get("PATH").map(String::as_str),
            Some("/ok/bin")
        );
        assert!(!sanitized.env.contains_key("AWS_SECRET_ACCESS_KEY"));

        // Wrong schemaVersion invalidates
        let wrong_schema = serde_json::json!({
            "schemaVersion": SHELL_ENV_CACHE_SCHEMA_VERSION + 99,
            "fingerprint": fingerprint,
            "updatedAtMs": 123,
            "env": { "PATH": "/ok/bin" }
        });
        std::fs::write(&cache_path, wrong_schema.to_string()).unwrap();
        assert!(load_shell_env_cache(&cache_path, &fingerprint).is_none());

        // Corrupt file returns None and subsequent atomic save recovers cleanly
        std::fs::write(&cache_path, "{broken-json").unwrap();
        assert!(load_shell_env_cache(&cache_path, &fingerprint).is_none());

        let mut repaired = BTreeMap::new();
        repaired.insert("PATH".into(), "/repaired/bin".into());
        save_shell_env_cache(&cache_path, fingerprint.clone(), repaired).unwrap();
        assert_eq!(
            load_shell_env_cache(&cache_path, &fingerprint)
                .unwrap()
                .env
                .get("PATH")
                .map(String::as_str),
            Some("/repaired/bin")
        );
    }

    #[test]
    fn parse_captured_allowlisted_env_extracts_marked_block_and_drops_secrets() {
        let output = format!(
            "Welcome banner!\n{ENV_CAPTURE_BEGIN}\nPATH=C:\\Users\\a\\bin;C:\\Windows\\system32\nLANG=en_US.UTF-8\nAPI_KEY=secret\nHTTP_PROXY=http://127.0.0.1:7890\n{ENV_CAPTURE_END}\nBye!\n"
        );
        let parsed = parse_profile_env_output(&output).expect("valid profile env");
        assert_eq!(
            parsed.get("PATH").map(String::as_str),
            Some("C:\\Users\\a\\bin;C:\\Windows\\system32")
        );
        assert_eq!(parsed.get("LANG").map(String::as_str), Some("en_US.UTF-8"));
        assert_eq!(
            parsed.get("HTTP_PROXY").map(String::as_str),
            Some("http://127.0.0.1:7890")
        );
        assert!(!parsed.contains_key("API_KEY"));

        let invalid_path =
            format!("{ENV_CAPTURE_BEGIN}\nPATH=not a valid windows path\n{ENV_CAPTURE_END}\n");
        assert!(parse_profile_env_output(&invalid_path).is_none());
    }

    #[test]
    fn resolve_shell_env_cache_path_uses_cache_dir_or_data_dir_override() {
        let override_path = resolve_shell_env_cache_path(
            Some(std::ffi::OsStr::new("/tmp/kivio-headless")),
            Some(PathBuf::from("/var/cache")),
        )
        .unwrap();
        assert_eq!(
            override_path,
            PathBuf::from("/tmp/kivio-headless")
                .join("cache")
                .join(SHELL_ENV_CACHE_FILENAME)
        );

        let default_path =
            resolve_shell_env_cache_path(None, Some(PathBuf::from("/var/cache"))).unwrap();
        assert_eq!(
            default_path,
            PathBuf::from("/var/cache")
                .join(kivio_host_core::APP_IDENTIFIER)
                .join(SHELL_ENV_CACHE_FILENAME)
        );
    }
}
