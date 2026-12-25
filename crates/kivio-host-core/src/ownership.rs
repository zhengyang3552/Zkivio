//! Crash-safe single-directory ownership lock (`<appDataDir>/server-owner.sqlite`)
//! and persisted runtime descriptor (`<appDataDir>/server-runtime.json`).
//!
//! Holds `PRAGMA busy_timeout = 250; BEGIN EXCLUSIVE;` on an open SQLite handle for
//! the entire server lifetime. Because OS kernel file locks close immediately when
//! a process exits (even on `SIGKILL`), crashed instances never block restarts.
//!
//! POSIX `fcntl` invariant: closing ANY file descriptor for an inode releases ALL
//! `fcntl` locks held by the current process on that inode. Therefore:
//! 1. The 5-second background watcher uses `std::fs::metadata` (`stat` by path)
//!    and NEVER opens or closes another FD on `server-owner.sqlite`.
//! 2. `is_server_ownership_held` checks an in-process registry first so the owning
//!    process never opens/closes a second probe FD on its own locked inode.

use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use parking_lot::Mutex;
use rusqlite::{Connection, ErrorCode, OpenFlags};
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;
use ts_rs::TS;
use uuid::Uuid;

use super::storage::{read_private_json, write_private_bytes};

pub const SERVER_OWNER_SQLITE_FILE: &str = "server-owner.sqlite";
pub const SERVER_RUNTIME_JSON_FILE: &str = "server-runtime.json";
const WATCH_INTERVAL: Duration = Duration::from_secs(5);

static IN_PROCESS_OWNED_LOCKS: LazyLock<Mutex<HashSet<PathBuf>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct FileIdentity {
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
    #[cfg(not(unix))]
    created: Option<std::time::SystemTime>,
}

fn stat_identity(path: &Path) -> std::io::Result<FileIdentity> {
    let meta = fs::metadata(path)?;
    Ok(identity_from_metadata(&meta))
}

fn identity_from_metadata(meta: &fs::Metadata) -> FileIdentity {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        FileIdentity {
            dev: meta.dev(),
            ino: meta.ino(),
        }
    }
    #[cfg(not(unix))]
    {
        FileIdentity {
            created: meta.created().ok(),
        }
    }
}

fn canonical_lock_key(lock_path: &Path) -> PathBuf {
    lock_path
        .canonicalize()
        .unwrap_or_else(|_| lock_path.to_path_buf())
}

#[derive(Debug)]
pub enum OwnershipError {
    AlreadyOwned { state_dir: PathBuf },
    Io(String),
}

impl std::fmt::Display for OwnershipError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::AlreadyOwned { state_dir } => write!(
                f,
                "A Kivio server already owns {}. Stop that server or connect to it directly; server-owner.sqlite is the active ownership lock.",
                state_dir.display()
            ),
            Self::Io(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for OwnershipError {}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(rename_all = "camelCase")]
pub struct PersistedServerRuntime {
    pub owner_id: String,
    pub pid: u32,
    pub host: String,
    pub port: u16,
    pub http_base_url: String,
    pub ws_base_url: String,
    pub version: String,
    pub environment_id: String,
    pub started_at: String,
    pub mode: String,
}

/// A service cannot keep the SQLite lock alive by retaining this check. Recheck at
/// the write boundary so a worker cannot publish a result between watcher ticks.
#[derive(Clone)]
pub struct HostWritePermit {
    state: Arc<LockState>,
}

struct LockState {
    path: PathBuf,
    identity: FileIdentity,
    lost: CancellationToken,
    released: CancellationToken,
    watch_interval: Duration,
}

impl HostWritePermit {
    /// The embedding runtime drives this future and decides how to stop.
    /// A normal guard drop releases the waiter without reporting a failure.
    pub async fn wait_for_loss(&self) -> bool {
        loop {
            tokio::select! {
                biased;
                _ = self.state.released.cancelled() => return false,
                _ = self.state.lost.cancelled() => return true,
                _ = tokio::time::sleep(self.state.watch_interval) => {
                    if self.check().is_err() {
                        return !self.state.released.is_cancelled();
                    }
                }
            }
        }
    }

    pub fn check(&self) -> Result<(), String> {
        let state = &self.state;
        if state.released.is_cancelled() {
            return Err("The host has released its data directory".into());
        }
        if !state.lost.is_cancelled()
            && stat_identity(&state.path).is_ok_and(|current| current == state.identity)
        {
            return Ok(());
        }
        state.lost.cancel();
        Err("The host lost ownership of its data directory".into())
    }
}

pub struct ServerOwnershipGuard {
    state_dir: PathBuf,
    lock_key: PathBuf,
    owner_id: String,
    permit: HostWritePermit,
    // Held open with active `BEGIN EXCLUSIVE` transaction until Drop!
    _conn: Mutex<Option<Connection>>,
}

impl ServerOwnershipGuard {
    pub fn acquire(state_dir: &Path) -> Result<Self, OwnershipError> {
        Self::acquire_with_watch_interval(state_dir, WATCH_INTERVAL)
    }

    pub fn acquire_with_watch_interval(
        state_dir: &Path,
        watch_interval: Duration,
    ) -> Result<Self, OwnershipError> {
        fs::create_dir_all(state_dir).map_err(|e| {
            OwnershipError::Io(format!("create state dir {}: {e}", state_dir.display()))
        })?;
        let lock_path = state_dir.join(SERVER_OWNER_SQLITE_FILE);
        // Serialize the entire check/open/register sequence with local probes.
        // Closing another descriptor after BEGIN EXCLUSIVE can drop the OS lock.
        let mut held = IN_PROCESS_OWNED_LOCKS.lock();
        if !lock_path.exists() {
            let _ = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&lock_path)
                .map_err(|e| OwnershipError::Io(format!("touch {}: {e}", lock_path.display())))?;
        }
        let before = stat_identity(&lock_path)
            .map_err(|e| OwnershipError::Io(format!("stat {}: {e}", lock_path.display())))?;
        let lock_key = canonical_lock_key(&lock_path);

        if held.contains(&lock_key) {
            return Err(OwnershipError::AlreadyOwned {
                state_dir: state_dir.to_path_buf(),
            });
        }

        let conn = Connection::open_with_flags(
            &lock_path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE,
        )
        .map_err(|e| map_sqlite_error(e, state_dir))?;

        if let Err(err) = conn.execute_batch("PRAGMA busy_timeout = 250; BEGIN EXCLUSIVE;") {
            // Do not touch IN_PROCESS_OWNED_LOCKS; we don't own it.
            return Err(map_sqlite_error(err, state_dir));
        }

        let after = stat_identity(&lock_path).map_err(|e| {
            OwnershipError::Io(format!("stat after lock {}: {e}", lock_path.display()))
        })?;
        if before != after {
            return Err(OwnershipError::Io(
                "Ownership lock changed during acquisition".into(),
            ));
        }
        // A crashed predecessor may have left an endpoint. Never advertise it
        // as belonging to this owner while the new listener is starting.
        clear_persisted_server_runtime(state_dir).map_err(OwnershipError::Io)?;
        held.insert(lock_key.clone());
        drop(held);

        let owner_id = Uuid::new_v4().to_string();
        let permit = HostWritePermit {
            state: Arc::new(LockState {
                path: lock_path,
                identity: after,
                lost: CancellationToken::new(),
                released: CancellationToken::new(),
                watch_interval,
            }),
        };
        Ok(Self {
            state_dir: state_dir.to_path_buf(),
            lock_key,
            owner_id,
            permit,
            _conn: Mutex::new(Some(conn)),
        })
    }

    pub fn state_dir(&self) -> &Path {
        &self.state_dir
    }

    pub fn owner_id(&self) -> &str {
        &self.owner_id
    }

    pub fn is_lock_lost(&self) -> bool {
        self.permit.check().is_err()
    }

    pub fn write_permit(&self) -> HostWritePermit {
        self.permit.clone()
    }

    pub fn publish_runtime(
        &self,
        host: &str,
        port: u16,
        environment_id: &str,
        mode: &str,
        version: &str,
    ) -> Result<PersistedServerRuntime, String> {
        self.permit.check()?;
        let runtime = PersistedServerRuntime {
            owner_id: self.owner_id.clone(),
            pid: std::process::id(),
            host: host.to_owned(),
            port,
            http_base_url: format!("http://127.0.0.1:{port}"),
            ws_base_url: format!("ws://127.0.0.1:{port}"),
            version: version.to_owned(),
            environment_id: environment_id.to_owned(),
            started_at: chrono::Utc::now().to_rfc3339(),
            mode: mode.to_owned(),
        };
        persist_server_runtime(&self.state_dir, &runtime)?;
        Ok(runtime)
    }
}

impl Drop for ServerOwnershipGuard {
    fn drop(&mut self) {
        self.permit.state.released.cancel();
        if let Ok(Some(current)) = read_persisted_server_runtime(&self.state_dir) {
            if current.owner_id == self.owner_id {
                let _ = clear_persisted_server_runtime(&self.state_dir);
            }
        }
        let conn = self._conn.lock().take();
        drop(conn);
        IN_PROCESS_OWNED_LOCKS.lock().remove(&self.lock_key);
    }
}

fn map_sqlite_error(err: rusqlite::Error, state_dir: &Path) -> OwnershipError {
    if is_sqlite_busy(&err) {
        OwnershipError::AlreadyOwned {
            state_dir: state_dir.to_path_buf(),
        }
    } else {
        OwnershipError::Io(format!(
            "acquire server-owner.sqlite in {}: {err}",
            state_dir.display()
        ))
    }
}

fn is_sqlite_busy(err: &rusqlite::Error) -> bool {
    matches!(
        err.sqlite_error_code(),
        Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked)
    )
}

/// Checks whether a running server holds `server-owner.sqlite` without creating the file
/// and without ever opening a second FD if this process already owns the lock.
pub fn is_server_ownership_held(state_dir: &Path) -> bool {
    let lock_path = state_dir.join(SERVER_OWNER_SQLITE_FILE);
    if !lock_path.exists() {
        return false;
    }
    let lock_key = canonical_lock_key(&lock_path);
    let held = IN_PROCESS_OWNED_LOCKS.lock();
    if held.contains(&lock_key) {
        return true;
    }
    let Ok(conn) = Connection::open_with_flags(&lock_path, OpenFlags::SQLITE_OPEN_READ_ONLY) else {
        return false;
    };
    let _ = conn.busy_timeout(Duration::ZERO);
    match conn.query_row("SELECT count(*) FROM sqlite_schema", [], |row| {
        row.get::<_, i64>(0)
    }) {
        Ok(_) => false,
        Err(err) => is_sqlite_busy(&err),
    }
}

pub fn persist_server_runtime(
    state_dir: &Path,
    runtime: &PersistedServerRuntime,
) -> Result<(), String> {
    let path = state_dir.join(SERVER_RUNTIME_JSON_FILE);
    let bytes =
        serde_json::to_vec_pretty(runtime).map_err(|e| format!("serialize server-runtime: {e}"))?;
    write_private_bytes(&path, &bytes, "server-runtime.json")
}

pub fn read_persisted_server_runtime(
    state_dir: &Path,
) -> Result<Option<PersistedServerRuntime>, String> {
    read_private_json(
        &state_dir.join(SERVER_RUNTIME_JSON_FILE),
        "server-runtime.json",
    )
}

pub fn clear_persisted_server_runtime(state_dir: &Path) -> Result<(), String> {
    match fs::remove_file(state_dir.join(SERVER_RUNTIME_JSON_FILE)) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("remove server-runtime.json: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_new_owner_can_remove_a_stale_descriptor() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(SERVER_RUNTIME_JSON_FILE);
        fs::write(&file, "stale").unwrap();
        let _owner = ServerOwnershipGuard::acquire(dir.path()).unwrap();
        assert!(!file.exists());
        fs::write(&file, "live").unwrap();
        assert!(ServerOwnershipGuard::acquire(dir.path()).is_err());
        assert_eq!(fs::read_to_string(file).unwrap(), "live");
    }

    #[tokio::test]
    async fn exclusive_ownership_blocks_second_owner_and_detects_unlinked_inode() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!is_server_ownership_held(dir.path()));

        let guard = ServerOwnershipGuard::acquire_with_watch_interval(
            dir.path(),
            Duration::from_millis(40),
        )
        .unwrap();
        assert!(is_server_ownership_held(dir.path()));

        // Re-entrant acquire in the same process fails cleanly without dropping the existing lock.
        let second = ServerOwnershipGuard::acquire(dir.path());
        assert!(matches!(second, Err(OwnershipError::AlreadyOwned { .. })));
        assert!(is_server_ownership_held(dir.path()));

        let runtime = guard
            .publish_runtime("127.0.0.1", 3773, "env-123", "daemon", "test")
            .unwrap();
        assert_eq!(
            read_persisted_server_runtime(dir.path())
                .unwrap()
                .unwrap()
                .owner_id,
            runtime.owner_id
        );

        #[cfg(unix)]
        {
            // Removing the lock file triggers the 5s (40ms in test) stat watcher without touching FDs.
            fs::remove_file(dir.path().join(SERVER_OWNER_SQLITE_FILE)).unwrap();
            tokio::time::timeout(Duration::from_secs(3), guard.permit.wait_for_loss())
                .await
                .expect("ownership watcher did not start");
            assert!(guard.is_lock_lost());
            assert!(guard
                .publish_runtime("127.0.0.1", 3773, "env-123", "daemon", "test")
                .is_err());
        }
        #[cfg(windows)]
        {
            // Windows kernel sharing locks reject unlinking an open SQLite file directly.
            assert!(fs::remove_file(dir.path().join(SERVER_OWNER_SQLITE_FILE)).is_err());
            assert!(!guard.is_lock_lost());
        }

        drop(guard);
        assert!(read_persisted_server_runtime(dir.path()).unwrap().is_none());
    }

    #[test]
    fn synchronous_startup_fences_writes_before_watcher_detects_replacement() {
        let dir = tempfile::tempdir().unwrap();
        let guard = ServerOwnershipGuard::acquire(dir.path()).unwrap();
        let permit = guard.write_permit();
        permit.check().unwrap();
        let path = dir.path().join(SERVER_OWNER_SQLITE_FILE);
        #[cfg(unix)]
        {
            fs::rename(&path, dir.path().join("displaced.sqlite")).unwrap();
            fs::write(&path, []).unwrap();
            assert!(permit.check().is_err());
            assert!(guard.is_lock_lost());
        }
        #[cfg(windows)]
        {
            // Windows kernel sharing locks reject renaming an open SQLite file; releasing the guard fences permits immediately.
            assert!(fs::rename(&path, dir.path().join("displaced.sqlite")).is_err());
            permit.check().unwrap();
            drop(guard);
            assert!(permit.check().is_err());
        }
    }

    #[test]
    fn subprocess_sigkill_releases_sqlite_ownership_lock_immediately() {
        const CHILD_ENV: &str = "KIVIO_TEST_OWNERSHIP_CHILD_DIR";
        if let Some(target_dir) = std::env::var_os(CHILD_ENV) {
            let _guard = ServerOwnershipGuard::acquire(Path::new(&target_dir)).unwrap();
            println!("LOCKED");
            std::io::Write::flush(&mut std::io::stdout()).unwrap();
            loop {
                std::thread::sleep(Duration::from_secs(60));
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "ownership::tests::subprocess_sigkill_releases_sqlite_ownership_lock_immediately",
                "--nocapture",
            ])
            .env(CHILD_ENV, dir.path())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();

        let stdout = child.stdout.take().unwrap();
        use std::io::BufRead;
        let mut lines = std::io::BufReader::new(stdout).lines();
        let saw_locked = lines.any(|line| line.map(|s| s.trim() == "LOCKED").unwrap_or(false));
        assert!(
            saw_locked,
            "child process should print LOCKED after acquiring ownership"
        );

        // While child is alive, parent sees SQLITE_BUSY -> AlreadyOwned!
        assert!(is_server_ownership_held(dir.path()));
        assert!(matches!(
            ServerOwnershipGuard::acquire(dir.path()),
            Err(OwnershipError::AlreadyOwned { .. })
        ));

        // SIGKILL the child process and wait for OS reap.
        let _ = child.kill();
        let _ = child.wait();

        // Kernel released the fcntl lock immediately; parent now acquires cleanly!
        assert!(!is_server_ownership_held(dir.path()));
        let recovered = ServerOwnershipGuard::acquire(dir.path()).unwrap();
        assert!(is_server_ownership_held(dir.path()));
        drop(recovered);
    }
}
