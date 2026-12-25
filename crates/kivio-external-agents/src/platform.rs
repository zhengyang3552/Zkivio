//! Low-level OS, path, console-window, and atomic-write helpers used across external CLI drivers.

use std::path::{Path, PathBuf};

/// `CREATE_NO_WINDOW` — suppresses the console window flash on Windows GUI processes.
#[cfg(windows)]
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Extension trait applied to both `std::process::Command` and `tokio::process::Command`.
pub trait NoConsoleWindow {
    fn no_console_window(&mut self) -> &mut Self;
}

#[cfg(windows)]
impl NoConsoleWindow for std::process::Command {
    fn no_console_window(&mut self) -> &mut Self {
        use std::os::windows::process::CommandExt;
        self.creation_flags(CREATE_NO_WINDOW)
    }
}

#[cfg(windows)]
impl NoConsoleWindow for tokio::process::Command {
    fn no_console_window(&mut self) -> &mut Self {
        self.creation_flags(CREATE_NO_WINDOW)
    }
}

#[cfg(not(windows))]
impl NoConsoleWindow for std::process::Command {
    fn no_console_window(&mut self) -> &mut Self {
        self
    }
}

#[cfg(not(windows))]
impl NoConsoleWindow for tokio::process::Command {
    fn no_console_window(&mut self) -> &mut Self {
        self
    }
}

/// Preserve readable multiline terminal output without its display control sequences.
pub fn strip_control_chars(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            if chars.next_if_eq(&'[').is_some() {
                while chars.next().is_some_and(|c| !('@'..='~').contains(&c)) {}
            } else if chars.next_if_eq(&']').is_some() {
                while let Some(next) = chars.next() {
                    if next == '\u{7}' || (next == '\u{1b}' && chars.next_if_eq(&'\\').is_some()) {
                        break;
                    }
                }
            } else {
                chars.next();
            }
        } else if c == '\n' || c == '\t' || !c.is_control() {
            out.push(c);
        }
    }
    out.trim().to_string()
}

/// Strip the Windows `\\?\` / `\\?\UNC\` prefix added by `fs::canonicalize`.
pub fn strip_windows_verbatim_prefix(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        const VERBATIM_UNC: &str = r"\\?\UNC\";
        const VERBATIM: &str = r"\\?\";
        let raw = path.to_string_lossy();
        if let Some(rest) = raw.strip_prefix(VERBATIM_UNC) {
            return PathBuf::from(format!(r"\\{rest}"));
        }
        if let Some(rest) = raw.strip_prefix(VERBATIM) {
            return PathBuf::from(rest);
        }
    }
    path
}

/// Validates a Kivio conversation ID to prevent path traversal when naming local state files.
pub fn validate_conversation_id(id: &str) -> Result<(), String> {
    let valid = id.starts_with("conv_")
        && id.len() > "conv_".len()
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    if valid {
        Ok(())
    } else {
        Err(format!("Invalid conversation id: {id}"))
    }
}

/// Atomically writes UTF-8 text via [`kivio_host_core::storage::atomic_write_file`].
pub fn atomic_write(path: &Path, content: &str, label: &str) -> Result<(), String> {
    kivio_host_core::storage::atomic_write_file(path, content.as_bytes(), label)
}

/// Atomically writes raw bytes via [`kivio_host_core::storage::atomic_write_file`].
pub fn atomic_write_bytes(path: &Path, content: &[u8], label: &str) -> Result<(), String> {
    kivio_host_core::storage::atomic_write_file(path, content, label)
}
