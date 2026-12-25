//! Unified SQLite connection and maintenance helpers for Kivio-owned and external databases.
//!
//! Design goals:
//! - Keep callers on plain `rusqlite::Connection` (no ORM or wrapper layer).
//! - Enforce consistent `busy_timeout`, `temp_store = MEMORY`, Unix `0600` file permissions
//!   before opening owned stores, and bounded `SQLITE_BUSY` retries on `PRAGMA journal_mode = WAL`.
//! - Keep single-file `JournalMode::Rollback` distinct from `JournalMode::Wal`.
//! - Guarantee strictly read-only, zero-side-effect access for external third-party databases.

use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

use rusqlite::{Connection, ErrorCode, OpenFlags};

/// Default busy timeout for Kivio-owned SQLite connections (5 seconds).
pub const DEFAULT_BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// Default page cache budget in KiB for WAL-mode Kivio-owned SQLite connections (8 MiB).
///
/// SQLite's built-in default is ~2 MiB (`-2000`). A negative `PRAGMA cache_size`
/// acts as an upper bound in KiB (small databases only allocate pages they read),
/// reducing disk page re-reads on hot WAL databases such as usage ledgers and
/// search indexes.
pub const DEFAULT_WAL_CACHE_SIZE_KIB: u32 = 8_192;

/// Default `rusqlite` prepared statement cache capacity for Kivio-owned connections.
pub const DEFAULT_PREPARED_STATEMENT_CACHE_CAPACITY: usize = 64;

const WAL_MODE_RETRY_INTERVAL: Duration = Duration::from_millis(10);

/// Journaling mode for a Kivio-owned SQLite database.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum JournalMode {
    /// Write-Ahead Logging (`PRAGMA journal_mode = WAL`).
    /// Use for long-lived or concurrently read Kivio-owned databases.
    #[default]
    Wal,
    /// SQLite's default single-file rollback journal mode (does NOT enable WAL).
    /// Use for per-conversation databases and pre-rename `NamedTempFile` initialization
    /// so no `-wal`/`-shm` sidecars are created.
    Rollback,
}

/// Durability level (`PRAGMA synchronous`) for a Kivio-owned SQLite database.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Synchronous {
    /// `PRAGMA synchronous = NORMAL` (default for WAL mode).
    #[default]
    Normal,
    /// `PRAGMA synchronous = FULL` (required for `usage.sqlite3` and `shell_state.sqlite`).
    Full,
}

/// Configuration for [`open_owned_rw`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct OwnedSqliteOptions {
    pub journal_mode: JournalMode,
    pub synchronous: Option<Synchronous>,
    pub busy_timeout: Duration,
    pub foreign_keys: bool,
    pub cache_size_kib: Option<u32>,
    pub create_if_missing: bool,
}

impl Default for OwnedSqliteOptions {
    fn default() -> Self {
        Self::wal()
    }
}

impl OwnedSqliteOptions {
    /// Preset for WAL-mode owned databases (`synchronous = NORMAL`, 5s `busy_timeout`,
    /// `foreign_keys = ON`, `temp_store = MEMORY`, `cache_size = -8192`).
    pub const fn wal() -> Self {
        Self {
            journal_mode: JournalMode::Wal,
            synchronous: Some(Synchronous::Normal),
            busy_timeout: DEFAULT_BUSY_TIMEOUT,
            foreign_keys: true,
            cache_size_kib: Some(DEFAULT_WAL_CACHE_SIZE_KIB),
            create_if_missing: true,
        }
    }

    /// Preset for single-file rollback-journal owned databases (never enables WAL,
    /// keeps SQLite's default `synchronous` unless explicitly set, 5s `busy_timeout`,
    /// `foreign_keys = ON`, `temp_store = MEMORY`).
    pub const fn rollback() -> Self {
        Self {
            journal_mode: JournalMode::Rollback,
            synchronous: None,
            busy_timeout: DEFAULT_BUSY_TIMEOUT,
            foreign_keys: true,
            cache_size_kib: None,
            create_if_missing: true,
        }
    }

    pub const fn synchronous(mut self, mode: Synchronous) -> Self {
        self.synchronous = Some(mode);
        self
    }

    pub const fn busy_timeout(mut self, timeout: Duration) -> Self {
        self.busy_timeout = timeout;
        self
    }

    pub const fn foreign_keys(mut self, enabled: bool) -> Self {
        self.foreign_keys = enabled;
        self
    }

    pub const fn cache_size_kib(mut self, kib: u32) -> Self {
        self.cache_size_kib = Some(kib);
        self
    }

    pub const fn create_if_missing(mut self, create: bool) -> Self {
        self.create_if_missing = create;
        self
    }
}

fn sqlite_error(code: std::ffi::c_int, message: String) -> rusqlite::Error {
    rusqlite::Error::SqliteFailure(rusqlite::ffi::Error::new(code), Some(message))
}

#[cfg(unix)]
fn ensure_owner_only_file(path: &Path, create_if_missing: bool) -> rusqlite::Result<()> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};

    fn open_existing_regular(path: &Path) -> rusqlite::Result<fs::File> {
        let link_meta = fs::symlink_metadata(path).map_err(|err| {
            sqlite_error(
                rusqlite::ffi::SQLITE_CANTOPEN,
                format!("stat existing sqlite file {}: {err}", path.display()),
            )
        })?;
        if !link_meta.file_type().is_file() {
            return Err(sqlite_error(
                rusqlite::ffi::SQLITE_CANTOPEN,
                format!(
                    "sqlite path must be a regular non-symlink file: {}",
                    path.display()
                ),
            ));
        }
        let file = fs::File::open(path).map_err(|open_err| {
            sqlite_error(
                rusqlite::ffi::SQLITE_CANTOPEN,
                format!("open existing sqlite file {}: {open_err}", path.display()),
            )
        })?;
        let fd_meta = file.metadata().map_err(|err| {
            sqlite_error(
                rusqlite::ffi::SQLITE_CANTOPEN,
                format!("stat opened sqlite file {}: {err}", path.display()),
            )
        })?;
        if !fd_meta.is_file()
            || fd_meta.dev() != link_meta.dev()
            || fd_meta.ino() != link_meta.ino()
        {
            return Err(sqlite_error(
                rusqlite::ffi::SQLITE_CANTOPEN,
                format!(
                    "sqlite path changed during open (refusing symlink): {}",
                    path.display()
                ),
            ));
        }
        Ok(file)
    }

    // SQLite creates new files with 0644 by default and derived `-journal`/`-wal`/`-shm`
    // sidecars inherit the main DB mode. Atomically pre-create or tighten to 0600 before
    // opening so both new and existing files (including `NamedTempFile`) stay private.
    let file = if create_if_missing {
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
        {
            Ok(file) => file,
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                open_existing_regular(path)?
            }
            Err(err) => {
                return Err(sqlite_error(
                    rusqlite::ffi::SQLITE_CANTOPEN,
                    format!("create sqlite file {}: {err}", path.display()),
                ));
            }
        }
    } else {
        open_existing_regular(path)?
    };

    let metadata = file.metadata().map_err(|err| {
        sqlite_error(
            rusqlite::ffi::SQLITE_CANTOPEN,
            format!("stat sqlite file {}: {err}", path.display()),
        )
    })?;
    if !metadata.is_file() {
        return Err(sqlite_error(
            rusqlite::ffi::SQLITE_CANTOPEN,
            format!("sqlite path is not a regular file: {}", path.display()),
        ));
    }
    if metadata.permissions().mode() & 0o777 != 0o600 {
        file.set_permissions(fs::Permissions::from_mode(0o600))
            .map_err(|err| {
                sqlite_error(
                    rusqlite::ffi::SQLITE_PERM,
                    format!("set 0600 permissions on {}: {err}", path.display()),
                )
            })?;
    }
    Ok(())
}

/// Validates that `path` is a regular non-symlink file and resolves only its parent
/// directory (leaving the leaf filename un-dereferenced so `SQLITE_OPEN_NOFOLLOW`
/// atomically enforces `O_NOFOLLOW` on the final component even under symlinked parents
/// such as macOS `/var` -> `/private/var`).
fn resolve_regular_file_nofollow(path: &Path) -> rusqlite::Result<std::path::PathBuf> {
    let metadata = fs::symlink_metadata(path).map_err(|err| {
        sqlite_error(
            rusqlite::ffi::SQLITE_CANTOPEN,
            format!("stat sqlite source {}: {err}", path.display()),
        )
    })?;
    if !metadata.file_type().is_file() {
        return Err(sqlite_error(
            rusqlite::ffi::SQLITE_CANTOPEN,
            format!(
                "sqlite source must be a regular non-symlink file: {}",
                path.display()
            ),
        ));
    }
    let file_name = path.file_name().ok_or_else(|| {
        sqlite_error(
            rusqlite::ffi::SQLITE_CANTOPEN,
            format!("sqlite source missing file name: {}", path.display()),
        )
    })?;
    let canonical_parent = match path.parent().filter(|p| !p.as_os_str().is_empty()) {
        Some(parent) => parent.canonicalize().map_err(|err| {
            sqlite_error(
                rusqlite::ffi::SQLITE_CANTOPEN,
                format!(
                    "canonicalize parent directory for sqlite source {}: {err}",
                    path.display()
                ),
            )
        })?,
        None => std::env::current_dir()
            .and_then(|cwd| cwd.canonicalize())
            .map_err(|err| {
                sqlite_error(
                    rusqlite::ffi::SQLITE_CANTOPEN,
                    format!(
                        "canonicalize working directory for sqlite source {}: {err}",
                        path.display()
                    ),
                )
            })?,
    };
    Ok(canonical_parent.join(file_name))
}

fn enable_wal_with_retry(conn: &Connection, busy_timeout: Duration) -> rusqlite::Result<()> {
    let deadline = Instant::now() + busy_timeout;
    loop {
        match conn.query_row("PRAGMA journal_mode = WAL", [], |row| {
            row.get::<_, String>(0)
        }) {
            Ok(mode) if mode.eq_ignore_ascii_case("wal") => return Ok(()),
            Ok(mode) => {
                return Err(sqlite_error(
                    rusqlite::ffi::SQLITE_IOERR,
                    format!("failed to enable WAL journal mode (SQLite returned '{mode}')"),
                ));
            }
            Err(err)
                if err.sqlite_error_code() == Some(ErrorCode::DatabaseBusy)
                    && Instant::now() < deadline =>
            {
                // Competing journal-mode switches can return SQLITE_BUSY without waiting
                // for sqlite3_busy_timeout.
                let remaining = deadline.saturating_duration_since(Instant::now());
                std::thread::sleep(WAL_MODE_RETRY_INTERVAL.min(remaining));
            }
            Err(err) => return Err(err),
        }
    }
}

/// Opens a Kivio-owned SQLite database for reading and writing.
///
/// Behavior:
/// - Ensures the parent directory exists when `options.create_if_missing` is `true`.
/// - On Unix, atomically pre-creates (mode `0600`) or tightens an existing file to `0600`
///   before opening SQLite so derived `-journal`/`-wal`/`-shm` files inherit `0600`.
///   Works cleanly with already-created `NamedTempFile` paths (use [`OwnedSqliteOptions::rollback`]
///   when initializing a temp file prior to atomic rename).
/// - Opens with `SQLITE_OPEN_READ_WRITE | SQLITE_OPEN_NO_MUTEX` (plus `SQLITE_OPEN_CREATE`
///   when `create_if_missing` is `true`, never `SQLITE_OPEN_URI`).
/// - Applies `busy_timeout`, `PRAGMA temp_store = MEMORY`, `PRAGMA foreign_keys`,
///   optional `PRAGMA cache_size = -<KiB>`, and journaling/synchronous PRAGMAs.
pub fn open_owned_rw(path: &Path, options: OwnedSqliteOptions) -> rusqlite::Result<Connection> {
    if options.create_if_missing {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent).map_err(|err| {
                sqlite_error(
                    rusqlite::ffi::SQLITE_CANTOPEN,
                    format!("create parent directory for {}: {err}", path.display()),
                )
            })?;
        }
    }

    #[cfg(unix)]
    ensure_owner_only_file(path, options.create_if_missing)?;

    let mut flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    if options.create_if_missing {
        flags |= OpenFlags::SQLITE_OPEN_CREATE;
    }
    let conn = Connection::open_with_flags(path, flags)?;
    conn.busy_timeout(options.busy_timeout)?;
    conn.set_prepared_statement_cache_capacity(DEFAULT_PREPARED_STATEMENT_CACHE_CAPACITY);

    let fk = if options.foreign_keys { "ON" } else { "OFF" };
    conn.execute_batch(&format!(
        "PRAGMA temp_store = MEMORY;\nPRAGMA foreign_keys = {fk};"
    ))?;
    if let Some(kib) = options.cache_size_kib {
        conn.execute_batch(&format!("PRAGMA cache_size = -{};", i64::from(kib)))?;
    }

    let sync_mode = match options.journal_mode {
        JournalMode::Wal => {
            enable_wal_with_retry(&conn, options.busy_timeout)?;
            Some(options.synchronous.unwrap_or(Synchronous::Normal))
        }
        JournalMode::Rollback => options.synchronous,
    };

    if let Some(sync_mode) = sync_mode {
        let sql = match sync_mode {
            Synchronous::Normal => "PRAGMA synchronous = NORMAL;",
            Synchronous::Full => "PRAGMA synchronous = FULL;",
        };
        conn.execute_batch(sql)?;
    }

    Ok(conn)
}

/// Opens a Kivio-owned SQLite database read-only (`SQLITE_OPEN_READ_ONLY | SQLITE_OPEN_NO_MUTEX`).
///
/// Sets `busy_timeout` and `PRAGMA temp_store = MEMORY`. Never creates files or runs write PRAGMAs.
pub fn open_owned_readonly(path: &Path, busy_timeout: Duration) -> rusqlite::Result<Connection> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    conn.busy_timeout(busy_timeout)?;
    conn.execute_batch("PRAGMA temp_store = MEMORY;")?;
    Ok(conn)
}

/// Opens a Kivio-owned regular SQLite file read-only without following symlinks.
///
/// Security & safety checks:
/// - Verifies `path` is a regular, non-symlink file via `symlink_metadata`.
/// - Canonicalizes only the parent directory and joins the original leaf filename so
///   `SQLITE_OPEN_READ_ONLY | SQLITE_OPEN_NO_MUTEX | SQLITE_OPEN_NOFOLLOW` atomically
///   enforces `O_NOFOLLOW` on the final component without breaking under symlinked parents.
/// - Sets `busy_timeout` and `PRAGMA temp_store = MEMORY`. Never creates files or runs write PRAGMAs.
pub fn open_owned_readonly_nofollow(
    path: &Path,
    busy_timeout: Duration,
) -> rusqlite::Result<Connection> {
    let resolved = resolve_regular_file_nofollow(path)?;
    let conn = Connection::open_with_flags(
        resolved,
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    conn.busy_timeout(busy_timeout)?;
    conn.execute_batch("PRAGMA temp_store = MEMORY;")?;
    Ok(conn)
}

/// Opens a Kivio-owned WAL database for crash-recovery reads.
///
/// Tries `SQLITE_OPEN_READ_WRITE | SQLITE_OPEN_NO_MUTEX` (without `CREATE`) first so SQLite can
/// run `walIndexRecover` on an orphaned `-wal` file when `-shm` is absent after a crash/reboot.
/// Falls back to `SQLITE_OPEN_READ_ONLY | SQLITE_OPEN_NO_MUTEX` if the file or filesystem is
/// read-only. Always sets `busy_timeout` and `PRAGMA temp_store = MEMORY`.
pub fn open_owned_wal_for_recovery_read(
    path: &Path,
    busy_timeout: Duration,
) -> rusqlite::Result<Connection> {
    let conn = match Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    ) {
        Ok(conn) => conn,
        Err(_) => Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?,
    };
    conn.busy_timeout(busy_timeout)?;
    conn.execute_batch("PRAGMA temp_store = MEMORY;")?;
    Ok(conn)
}

fn sidecar_path_for(base: &Path, suffix: &str) -> std::path::PathBuf {
    let mut os = base.as_os_str().to_os_string();
    os.push(suffix);
    std::path::PathBuf::from(os)
}

/// Returns `true` when `path` is an existing SQLite database whose 100-byte header
/// records WAL mode (write/read version byte == 2) AND neither `-wal` nor `-shm`
/// currently exists on disk (i.e. the external DB was cleanly closed).
fn is_cleanly_closed_wal_db(path: &Path) -> bool {
    use std::io::Read;

    let Ok(mut file) = fs::File::open(path) else {
        return false;
    };
    let mut header = [0u8; 20];
    if file.read_exact(&mut header).is_err() {
        return false;
    }
    if &header[..16] != b"SQLite format 3\0" || (header[18] != 2 && header[19] != 2) {
        return false;
    }
    let wal_absent = matches!(sidecar_path_for(path, "-wal").try_exists(), Ok(false));
    let shm_absent = matches!(sidecar_path_for(path, "-shm").try_exists(), Ok(false));
    wal_absent && shm_absent
}

fn encode_sqlite_uri_path(raw: &str) -> String {
    let mut encoded = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '%' => encoded.push_str("%25"),
            '?' => encoded.push_str("%3F"),
            '#' => encoded.push_str("%23"),
            _ => encoded.push(ch),
        }
    }
    encoded
}

/// Converts a filesystem path into a `file:` SQLite URI with `?mode=ro&immutable=1`.
fn sqlite_immutable_ro_uri(path: &Path) -> Option<String> {
    let abs = path.canonicalize().ok()?;
    let raw = abs.to_str()?;
    #[cfg(windows)]
    let uri_body = if let Some(unc) = raw.strip_prefix(r"\\?\UNC\") {
        format!("//{}", encode_sqlite_uri_path(&unc.replace('\\', "/")))
    } else if let Some(local) = raw.strip_prefix(r"\\?\") {
        format!("///{}", encode_sqlite_uri_path(&local.replace('\\', "/")))
    } else if let Some(unc) = raw.strip_prefix(r"\\") {
        format!("//{}", encode_sqlite_uri_path(&unc.replace('\\', "/")))
    } else {
        format!("///{}", encode_sqlite_uri_path(&raw.replace('\\', "/")))
    };
    #[cfg(not(windows))]
    let uri_body = format!("//{}", encode_sqlite_uri_path(raw));
    Some(format!("file:{uri_body}?mode=ro&immutable=1"))
}

/// Opens an external (non-Kivio-owned) SQLite database strictly read-only.
///
/// Iron rules:
/// - Never creates files or directories (including `-wal`/`-shm` sidecars in third-party dirs).
/// - Never changes file permissions (`chmod`).
/// - Never executes write PRAGMAs.
/// - Always configures `busy_timeout`.
/// - Preserves live WAL visibility when `-wal` or `-shm` exists; uses a percent-encoded
///   `file:` URI with `?mode=ro&immutable=1` for cleanly closed WAL-mode databases so SQLite
///   does not create and leak `-wal`/`-shm` sidecars into writable third-party directories
///   (and reads cleanly on read-only directories).
pub fn open_external_readonly(path: &Path, busy_timeout: Duration) -> rusqlite::Result<Connection> {
    let conn = if is_cleanly_closed_wal_db(path) {
        if let Some(uri) = sqlite_immutable_ro_uri(path) {
            Connection::open_with_flags(
                uri,
                OpenFlags::SQLITE_OPEN_READ_ONLY
                    | OpenFlags::SQLITE_OPEN_NO_MUTEX
                    | OpenFlags::SQLITE_OPEN_URI,
            )?
        } else {
            Connection::open_with_flags(
                path,
                OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )?
        }
    } else {
        Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?
    };
    conn.busy_timeout(busy_timeout)?;
    Ok(conn)
}

/// Flushes WAL frames into the main SQLite database file and truncates the `-wal` file.
///
/// Security & safety checks:
/// - Verifies `path` is a regular, non-symlink file via `symlink_metadata`, resolves only the
///   parent directory, and opens with `SQLITE_OPEN_READ_WRITE | SQLITE_OPEN_NO_MUTEX | SQLITE_OPEN_NOFOLLOW`
///   (never `SQLITE_OPEN_CREATE`).
/// - Fails with [`ErrorCode::DatabaseBusy`] if another connection prevents a complete
///   `TRUNCATE` checkpoint (`busy != 0` or `log >= 0 && checkpointed != log`).
pub fn checkpoint_wal_truncate(path: &Path, busy_timeout: Duration) -> rusqlite::Result<()> {
    let resolved = resolve_regular_file_nofollow(path)?;
    let conn = Connection::open_with_flags(
        resolved,
        OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    conn.busy_timeout(busy_timeout)?;
    let (busy, log, checkpointed): (i64, i64, i64) =
        conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })?;
    if busy != 0 || (log >= 0 && checkpointed != log) {
        return Err(sqlite_error(
            rusqlite::ffi::SQLITE_BUSY,
            format!(
                "WAL TRUNCATE checkpoint incomplete (database is busy) for {}: busy={busy}, log={log}, checkpointed={checkpointed}",
                path.display()
            ),
        ));
    }
    Ok(())
}

/// Creates a consistent, standalone SQLite copy of `source` at `destination` via `VACUUM INTO`.
///
/// Security & safety checks:
/// - Verifies `source` is a regular, non-symlink file via `symlink_metadata`.
/// - Canonicalizes only the parent directory of `source` and opens with
///   `SQLITE_OPEN_READ_ONLY | SQLITE_OPEN_NO_MUTEX | SQLITE_OPEN_NOFOLLOW`.
/// - Configures `busy_timeout` before running `VACUUM INTO ?1`.
/// - On Unix, tightens `destination` permissions to `0600` after creation (propagating errors).
///
/// Precondition: because `source` is opened strictly read-only, a crashed WAL-mode database
/// with an orphaned uncheckpointed `-wal` and missing `-shm` requires prior RW recovery (or
/// [`checkpoint_wal_truncate`]); otherwise SQLite returns `SQLITE_READONLY_RECOVERY`.
pub fn vacuum_into(
    source: &Path,
    destination: &Path,
    busy_timeout: Duration,
) -> rusqlite::Result<()> {
    let dest_str = destination
        .to_str()
        .ok_or_else(|| rusqlite::Error::InvalidPath(destination.to_path_buf()))?;

    let conn = open_owned_readonly_nofollow(source, busy_timeout)?;
    conn.execute("VACUUM INTO ?1", [dest_str])?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(destination, fs::Permissions::from_mode(0o600)).map_err(|err| {
            sqlite_error(
                rusqlite::ffi::SQLITE_PERM,
                format!("set 0600 permissions on {}: {err}", destination.display()),
            )
        })?;
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Barrier};

    fn pragma_string(conn: &Connection, pragma: &str) -> String {
        conn.query_row(&format!("PRAGMA {pragma}"), [], |row| row.get(0))
            .unwrap()
    }

    fn pragma_i64(conn: &Connection, pragma: &str) -> i64 {
        conn.query_row(&format!("PRAGMA {pragma}"), [], |row| row.get(0))
            .unwrap()
    }

    fn sidecar_path(base: &Path, suffix: &str) -> std::path::PathBuf {
        let mut os = base.as_os_str().to_os_string();
        os.push(suffix);
        std::path::PathBuf::from(os)
    }

    #[test]
    fn wal_open_retries_busy_during_journal_mode_switch_and_applies_pragmas() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("nested").join("wal_retry.sqlite3");

        // Seed a rollback-mode DB first.
        {
            let seed = open_owned_rw(&db_path, OwnedSqliteOptions::rollback()).unwrap();
            seed.execute_batch("CREATE TABLE kv (k TEXT PRIMARY KEY, v TEXT NOT NULL);")
                .unwrap();
        }

        // Hold an EXCLUSIVE lock on another connection so `PRAGMA journal_mode = WAL` hits SQLITE_BUSY.
        let blocker = open_owned_rw(&db_path, OwnedSqliteOptions::rollback()).unwrap();
        blocker.execute_batch("BEGIN EXCLUSIVE;").unwrap();

        // Tiny timeout must fail with DatabaseBusy instead of hanging.
        let busy_err = open_owned_rw(
            &db_path,
            OwnedSqliteOptions::wal().busy_timeout(Duration::from_millis(35)),
        )
        .unwrap_err();
        assert_eq!(busy_err.sqlite_error_code(), Some(ErrorCode::DatabaseBusy));

        // Now release the exclusive lock from a background thread while WAL open retries.
        let ready = Arc::new(Barrier::new(2));
        let ready_bg = Arc::clone(&ready);
        let handle = std::thread::spawn(move || {
            ready_bg.wait();
            std::thread::sleep(Duration::from_millis(60));
            blocker.execute_batch("ROLLBACK;").unwrap();
            drop(blocker);
        });

        ready.wait();
        let conn = open_owned_rw(
            &db_path,
            OwnedSqliteOptions::wal()
                .synchronous(Synchronous::Full)
                .cache_size_kib(16_000)
                .busy_timeout(Duration::from_secs(2)),
        )
        .unwrap();
        handle.join().unwrap();

        assert_eq!(pragma_string(&conn, "journal_mode").to_lowercase(), "wal");
        assert_eq!(pragma_i64(&conn, "synchronous"), 2); // FULL
        assert_eq!(pragma_i64(&conn, "foreign_keys"), 1);
        assert_eq!(pragma_i64(&conn, "temp_store"), 2); // MEMORY
        assert_eq!(pragma_i64(&conn, "cache_size"), -16_000);
    }

    #[test]
    fn wal_preset_applies_default_cache_size_kib_and_rollback_keeps_default() {
        let dir = tempfile::tempdir().unwrap();
        let wal_path = dir.path().join("wal_default.sqlite3");
        let wal_conn = open_owned_rw(&wal_path, OwnedSqliteOptions::wal()).unwrap();
        assert_eq!(
            pragma_i64(&wal_conn, "cache_size"),
            -i64::from(DEFAULT_WAL_CACHE_SIZE_KIB)
        );

        let rollback_path = dir.path().join("rollback_default.sqlite3");
        let rollback_conn = open_owned_rw(&rollback_path, OwnedSqliteOptions::rollback()).unwrap();
        assert_ne!(
            pragma_i64(&rollback_conn, "cache_size"),
            -i64::from(DEFAULT_WAL_CACHE_SIZE_KIB)
        );
    }

    #[test]
    fn rollback_mode_leaves_no_wal_or_shm_sidecars_and_works_with_named_tempfile() {
        let dir = tempfile::tempdir().unwrap();
        let final_path = dir.path().join("conv_1.sqlite3");

        let temp = tempfile::NamedTempFile::new_in(dir.path()).unwrap();
        {
            let conn = open_owned_rw(
                temp.path(),
                OwnedSqliteOptions::rollback().cache_size_kib(4_000),
            )
            .unwrap();
            assert_ne!(pragma_string(&conn, "journal_mode").to_lowercase(), "wal");
            assert_eq!(pragma_i64(&conn, "temp_store"), 2);
            assert_eq!(pragma_i64(&conn, "foreign_keys"), 1);
            assert_eq!(pragma_i64(&conn, "cache_size"), -4_000);
            conn.execute_batch(
                "CREATE TABLE items (id INTEGER PRIMARY KEY, body TEXT NOT NULL);
                 INSERT INTO items VALUES (1, 'hello');",
            )
            .unwrap();
            assert!(!sidecar_path(temp.path(), "-wal").exists());
            assert!(!sidecar_path(temp.path(), "-shm").exists());
        }
        temp.persist_noclobber(&final_path).unwrap();

        // Subsequent writes in rollback mode must also leave zero -wal/-shm sidecars.
        let conn = open_owned_rw(&final_path, OwnedSqliteOptions::rollback()).unwrap();
        conn.execute("INSERT INTO items VALUES (2, 'world')", [])
            .unwrap();
        assert_ne!(pragma_string(&conn, "journal_mode").to_lowercase(), "wal");
        assert!(!sidecar_path(&final_path, "-wal").exists());
        assert!(!sidecar_path(&final_path, "-shm").exists());
        drop(conn);
        assert!(!sidecar_path(&final_path, "-wal").exists());
        assert!(!sidecar_path(&final_path, "-shm").exists());
    }

    #[test]
    fn wal_recovery_read_recovers_uncheckpointed_wal_without_shm() {
        let dir = tempfile::tempdir().unwrap();
        let live_path = dir.path().join("live.sqlite3");
        let live_wal = sidecar_path(&live_path, "-wal");

        let writer = open_owned_rw(&live_path, OwnedSqliteOptions::wal()).unwrap();
        writer
            .execute_batch(
                "CREATE TABLE entries (id INTEGER PRIMARY KEY, body TEXT NOT NULL);
                 INSERT INTO entries VALUES (1, 'checkpointed');",
            )
            .unwrap();
        writer
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
            .unwrap();

        // Prevent automatic checkpoint so the next commit lives solely inside `-wal`.
        writer
            .execute_batch("PRAGMA wal_autocheckpoint = 0;")
            .unwrap();
        writer
            .execute("INSERT INTO entries VALUES (2, 'wal-only-after-crash')", [])
            .unwrap();
        assert!(
            fs::metadata(&live_wal).unwrap().len() > 0,
            "expected uncheckpointed WAL frames on disk"
        );

        // Simulate abrupt crash/reboot: copy main DB + `-wal`, intentionally omitting `-shm`.
        let crash_dir = tempfile::tempdir().unwrap();
        let crashed_db = crash_dir.path().join("recovered.sqlite3");
        let crashed_wal = sidecar_path(&crashed_db, "-wal");
        let crashed_shm = sidecar_path(&crashed_db, "-shm");
        fs::copy(&live_path, &crashed_db).unwrap();
        fs::copy(&live_wal, &crashed_wal).unwrap();
        assert!(!crashed_shm.exists());

        // Control check: main DB alone (without `-wal`) does NOT contain row 2.
        let main_only_db = crash_dir.path().join("main_only.sqlite3");
        fs::copy(&live_path, &main_only_db).unwrap();
        drop(writer);
        {
            let control = open_owned_readonly(&main_only_db, DEFAULT_BUSY_TIMEOUT).unwrap();
            let count: i64 = control
                .query_row("SELECT COUNT(*) FROM entries", [], |r| r.get(0))
                .unwrap();
            assert_eq!(count, 1);
        }

        // Recovery read must run walIndexRecover and see both rows.
        let recovered =
            open_owned_wal_for_recovery_read(&crashed_db, DEFAULT_BUSY_TIMEOUT).unwrap();
        assert_eq!(pragma_i64(&recovered, "temp_store"), 2);
        let rows: Vec<(i64, String)> = recovered
            .prepare("SELECT id, body FROM entries ORDER BY id")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(
            rows,
            vec![
                (1, "checkpointed".to_string()),
                (2, "wal-only-after-crash".to_string()),
            ]
        );
        drop(recovered);

        // Missing file must fail without creating anything.
        let missing = crash_dir.path().join("does_not_exist.sqlite3");
        assert!(open_owned_wal_for_recovery_read(&missing, DEFAULT_BUSY_TIMEOUT).is_err());
        assert!(!missing.exists());

        // Read-only file must fall back cleanly to READ_ONLY open.
        checkpoint_wal_truncate(&crashed_db, DEFAULT_BUSY_TIMEOUT).unwrap();
        let mut perms = fs::metadata(&crashed_db).unwrap().permissions();
        perms.set_readonly(true);
        fs::set_permissions(&crashed_db, perms).unwrap();
        let ro_recovered =
            open_owned_wal_for_recovery_read(&crashed_db, DEFAULT_BUSY_TIMEOUT).unwrap();
        let count: i64 = ro_recovered
            .query_row("SELECT COUNT(*) FROM entries", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 2);
        drop(ro_recovered);

        // Restore writable bit so tempdir cleanup succeeds on Windows.
        let mut restore = fs::metadata(&crashed_db).unwrap().permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        restore.set_readonly(false);
        let _ = fs::set_permissions(&crashed_db, restore);
    }

    #[test]
    fn owned_readonly_reads_data_and_rejects_writes_and_missing_files() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing.sqlite3");
        assert!(open_owned_readonly(&missing, DEFAULT_BUSY_TIMEOUT).is_err());
        assert!(!missing.exists());

        let db_path = dir.path().join("owned.sqlite3");
        {
            let rw = open_owned_rw(&db_path, OwnedSqliteOptions::wal()).unwrap();
            rw.execute_batch("CREATE TABLE t (x INTEGER); INSERT INTO t VALUES (42);")
                .unwrap();
        }
        let ro = open_owned_readonly(&db_path, DEFAULT_BUSY_TIMEOUT).unwrap();
        assert_eq!(pragma_i64(&ro, "temp_store"), 2);
        let val: i64 = ro.query_row("SELECT x FROM t", [], |r| r.get(0)).unwrap();
        assert_eq!(val, 42);
        let write_err = ro.execute("INSERT INTO t VALUES (99)", []).unwrap_err();
        assert_eq!(write_err.sqlite_error_code(), Some(ErrorCode::ReadOnly));
    }

    #[test]
    fn owned_readonly_nofollow_reads_regular_file_and_rejects_non_regular_sources() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing.sqlite3");
        assert!(open_owned_readonly_nofollow(&missing, DEFAULT_BUSY_TIMEOUT).is_err());
        assert!(!missing.exists());

        let db_path = dir.path().join("regular.sqlite3");
        {
            let rw = open_owned_rw(&db_path, OwnedSqliteOptions::wal()).unwrap();
            rw.execute_batch("CREATE TABLE t (x INTEGER); INSERT INTO t VALUES (7);")
                .unwrap();
        }
        let ro = open_owned_readonly_nofollow(&db_path, DEFAULT_BUSY_TIMEOUT).unwrap();
        assert_eq!(pragma_i64(&ro, "temp_store"), 2);
        let val: i64 = ro.query_row("SELECT x FROM t", [], |r| r.get(0)).unwrap();
        assert_eq!(val, 7);
        let write_err = ro.execute("INSERT INTO t VALUES (8)", []).unwrap_err();
        assert_eq!(write_err.sqlite_error_code(), Some(ErrorCode::ReadOnly));
        drop(ro);

        // Reject directory source.
        assert!(open_owned_readonly_nofollow(dir.path(), DEFAULT_BUSY_TIMEOUT).is_err());

        // Reject symlink source.
        let link = dir.path().join("regular_link.sqlite3");
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&db_path, &link).unwrap();
            let err = open_owned_readonly_nofollow(&link, DEFAULT_BUSY_TIMEOUT).unwrap_err();
            assert!(
                err.to_string().contains("non-symlink"),
                "unexpected symlink error: {err}"
            );
        }
        #[cfg(windows)]
        {
            if std::os::windows::fs::symlink_file(&db_path, &link).is_ok() {
                let err = open_owned_readonly_nofollow(&link, DEFAULT_BUSY_TIMEOUT).unwrap_err();
                assert!(
                    err.to_string().contains("non-symlink"),
                    "unexpected symlink error: {err}"
                );
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn unix_owned_rw_enforces_0600_on_new_existing_and_wal_sidecars() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();

        // 1. Fresh WAL DB + derived -wal/-shm sidecars inherit 0600.
        let fresh = dir.path().join("fresh.sqlite3");
        let conn = open_owned_rw(&fresh, OwnedSqliteOptions::wal()).unwrap();
        conn.execute_batch("CREATE TABLE t (x INTEGER); INSERT INTO t VALUES (1);")
            .unwrap();
        assert_eq!(
            fs::metadata(&fresh).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let wal = sidecar_path(&fresh, "-wal");
        if wal.exists() {
            assert_eq!(
                fs::metadata(&wal).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        let shm = sidecar_path(&fresh, "-shm");
        if shm.exists() {
            assert_eq!(
                fs::metadata(&shm).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        drop(conn);

        // 2. Existing file with loose 0644 permissions is tightened to 0600 before opening.
        let legacy = dir.path().join("legacy.sqlite3");
        fs::write(&legacy, b"").unwrap();
        fs::set_permissions(&legacy, fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(
            fs::metadata(&legacy).unwrap().permissions().mode() & 0o777,
            0o644
        );
        let conn = open_owned_rw(&legacy, OwnedSqliteOptions::rollback()).unwrap();
        conn.execute_batch("CREATE TABLE t (x INTEGER);").unwrap();
        assert_eq!(
            fs::metadata(&legacy).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    #[test]
    fn external_readonly_fails_without_creating_missing_file_and_rejects_writes() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("external_missing.db");
        assert!(open_external_readonly(&missing, Duration::from_millis(100)).is_err());
        assert!(!missing.exists());

        let ext = dir.path().join("external.db");
        {
            let seed = Connection::open(&ext).unwrap();
            seed.execute_batch("CREATE TABLE providers (id TEXT PRIMARY KEY); INSERT INTO providers VALUES ('p1');")
                .unwrap();
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&ext, fs::Permissions::from_mode(0o644)).unwrap();
        }

        let ro = open_external_readonly(&ext, Duration::from_millis(100)).unwrap();
        let id: String = ro
            .query_row("SELECT id FROM providers", [], |r| r.get(0))
            .unwrap();
        assert_eq!(id, "p1");

        // Must reject writes.
        let err = ro
            .execute("INSERT INTO providers VALUES ('p2')", [])
            .unwrap_err();
        assert_eq!(err.sqlite_error_code(), Some(ErrorCode::ReadOnly));

        // Must not chmod external files on Unix.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&ext).unwrap().permissions().mode() & 0o777,
                0o644
            );
        }
    }

    #[test]
    fn checkpoint_wal_truncate_flushes_wal_and_errors_when_blocked() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("kb.db");
        let wal_path = sidecar_path(&db_path, "-wal");

        let writer = open_owned_rw(&db_path, OwnedSqliteOptions::wal()).unwrap();
        writer
            .execute_batch(
                "CREATE TABLE docs (id TEXT PRIMARY KEY);
                 INSERT INTO docs VALUES ('d1');",
            )
            .unwrap();
        writer
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
            .unwrap();

        // Hold an active read transaction so a subsequent WAL write cannot be truncated.
        let reader = open_owned_readonly(&db_path, Duration::from_millis(50)).unwrap();
        reader.execute_batch("BEGIN;").unwrap();
        let initial: i64 = reader
            .query_row("SELECT COUNT(*) FROM docs", [], |r| r.get(0))
            .unwrap();
        assert_eq!(initial, 1);

        writer
            .execute_batch("PRAGMA wal_autocheckpoint = 0;")
            .unwrap();
        writer
            .execute("INSERT INTO docs VALUES ('d2')", [])
            .unwrap();
        assert!(fs::metadata(&wal_path).unwrap().len() > 0);

        // Blocked checkpoint must fail clearly with DatabaseBusy.
        let err = checkpoint_wal_truncate(&db_path, Duration::from_millis(50)).unwrap_err();
        assert_eq!(err.sqlite_error_code(), Some(ErrorCode::DatabaseBusy));
        assert!(
            err.to_string().to_lowercase().contains("busy"),
            "unexpected error: {err}"
        );

        // Once the blocking reader finishes, TRUNCATE succeeds and clears WAL.
        drop(reader);
        checkpoint_wal_truncate(&db_path, DEFAULT_BUSY_TIMEOUT).unwrap();
        drop(writer);

        if wal_path.exists() {
            assert_eq!(fs::metadata(&wal_path).unwrap().len(), 0);
        }

        // Copying the main DB file alone preserves all committed rows.
        let copy_path = dir.path().join("copy.db");
        fs::copy(&db_path, &copy_path).unwrap();
        let verify = open_external_readonly(&copy_path, DEFAULT_BUSY_TIMEOUT).unwrap();
        let count: i64 = verify
            .query_row("SELECT COUNT(*) FROM docs", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 2);
    }

    #[test]
    fn vacuum_into_creates_standalone_copy_and_rejects_non_regular_sources() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("bots.sqlite");
        let dest = dir.path().join("bots_snapshot.sqlite");

        let writer = open_owned_rw(&src, OwnedSqliteOptions::wal()).unwrap();
        writer
            .execute_batch(
                "CREATE TABLE bots (id TEXT PRIMARY KEY, name TEXT NOT NULL);
                 INSERT INTO bots VALUES ('b1', 'Alpha');",
            )
            .unwrap();
        // Keep a second row strictly in the WAL while VACUUM INTO runs.
        writer
            .execute_batch("PRAGMA wal_autocheckpoint = 0;")
            .unwrap();
        writer
            .execute("INSERT INTO bots VALUES ('b2', 'Beta')", [])
            .unwrap();

        vacuum_into(&src, &dest, DEFAULT_BUSY_TIMEOUT).unwrap();
        drop(writer);

        assert!(dest.is_file());
        assert!(!sidecar_path(&dest, "-wal").exists());
        assert!(!sidecar_path(&dest, "-shm").exists());

        let snap = open_external_readonly(&dest, DEFAULT_BUSY_TIMEOUT).unwrap();
        let names: Vec<String> = snap
            .prepare("SELECT name FROM bots ORDER BY id")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(names, vec!["Alpha", "Beta"]);

        // Reject directory source.
        let dir_dest = dir.path().join("dir_snap.sqlite");
        assert!(vacuum_into(dir.path(), &dir_dest, DEFAULT_BUSY_TIMEOUT).is_err());
        assert!(!dir_dest.exists());

        // Reject symlink source.
        let link = dir.path().join("bots_link.sqlite");
        let link_dest = dir.path().join("link_snap.sqlite");
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&src, &link).unwrap();
            let err = vacuum_into(&link, &link_dest, DEFAULT_BUSY_TIMEOUT).unwrap_err();
            assert!(
                err.to_string().contains("non-symlink"),
                "unexpected symlink error: {err}"
            );
            assert!(!link_dest.exists());
        }
        #[cfg(windows)]
        {
            if std::os::windows::fs::symlink_file(&src, &link).is_ok() {
                let err = vacuum_into(&link, &link_dest, DEFAULT_BUSY_TIMEOUT).unwrap_err();
                assert!(
                    err.to_string().contains("non-symlink"),
                    "unexpected symlink error: {err}"
                );
                assert!(!link_dest.exists());
            }
        }
    }

    #[test]
    fn resolve_regular_file_nofollow_allows_symlinked_parent_and_rejects_leaf_symlink() {
        let dir = tempfile::tempdir().unwrap();
        let real_parent = dir.path().join("real_parent");
        fs::create_dir(&real_parent).unwrap();
        let db_path = real_parent.join("store.sqlite3");
        {
            let rw = open_owned_rw(&db_path, OwnedSqliteOptions::wal()).unwrap();
            rw.execute_batch("CREATE TABLE t (x INTEGER); INSERT INTO t VALUES (11);")
                .unwrap();
        }

        // Symlinked parent directory (modeling macOS /var -> /private/var) must work.
        let parent_link = dir.path().join("parent_link");
        #[cfg(unix)]
        let parent_linked = std::os::unix::fs::symlink(&real_parent, &parent_link).is_ok();
        #[cfg(windows)]
        let parent_linked = std::os::windows::fs::symlink_dir(&real_parent, &parent_link).is_ok();
        if parent_linked {
            let via_parent_link = parent_link.join("store.sqlite3");
            let ro = open_owned_readonly_nofollow(&via_parent_link, DEFAULT_BUSY_TIMEOUT).unwrap();
            let val: i64 = ro.query_row("SELECT x FROM t", [], |r| r.get(0)).unwrap();
            assert_eq!(val, 11);
        }

        // Leaf symlink must be rejected by both open_owned_readonly_nofollow and checkpoint_wal_truncate.
        let leaf_link = real_parent.join("leaf_link.sqlite3");
        #[cfg(unix)]
        let leaf_linked = std::os::unix::fs::symlink(&db_path, &leaf_link).is_ok();
        #[cfg(windows)]
        let leaf_linked = std::os::windows::fs::symlink_file(&db_path, &leaf_link).is_ok();
        if leaf_linked {
            assert!(open_owned_readonly_nofollow(&leaf_link, DEFAULT_BUSY_TIMEOUT).is_err());
            assert!(checkpoint_wal_truncate(&leaf_link, DEFAULT_BUSY_TIMEOUT).is_err());
        }
    }

    #[cfg(unix)]
    #[test]
    fn unix_owned_rw_rejects_symlink_without_chmodding_target() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target.sqlite3");
        fs::write(&target, b"").unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o644)).unwrap();

        let link = dir.path().join("link.sqlite3");
        std::os::unix::fs::symlink(&target, &link).unwrap();

        let err = open_owned_rw(&link, OwnedSqliteOptions::wal()).unwrap_err();
        assert!(
            err.to_string().contains("non-symlink"),
            "unexpected symlink error: {err}"
        );
        assert_eq!(
            fs::metadata(&target).unwrap().permissions().mode() & 0o777,
            0o644,
            "target permissions must not be modified through symlink"
        );
    }

    #[test]
    fn external_readonly_wal_live_clean_and_readonly_behavior() {
        let dir = tempfile::tempdir().unwrap();

        // (a) Live WAL external DB: must observe uncheckpointed WAL updates and reject writes.
        let live_db = dir.path().join("live_ext.db");
        let writer = Connection::open(&live_db).unwrap();
        writer
            .execute_batch(
                "PRAGMA journal_mode = WAL;
                 PRAGMA wal_autocheckpoint = 0;
                 CREATE TABLE items (id INTEGER PRIMARY KEY, v TEXT NOT NULL);
                 INSERT INTO items VALUES (1, 'committed');",
            )
            .unwrap();
        let ro_live = open_external_readonly(&live_db, Duration::from_secs(2)).unwrap();
        let v1: String = ro_live
            .query_row("SELECT v FROM items WHERE id = 1", [], |r| r.get(0))
            .unwrap();
        assert_eq!(v1, "committed");
        writer
            .execute("INSERT INTO items VALUES (2, 'in_wal')", [])
            .unwrap();
        let v2: String = ro_live
            .query_row("SELECT v FROM items WHERE id = 2", [], |r| r.get(0))
            .unwrap();
        assert_eq!(v2, "in_wal");
        assert_eq!(
            ro_live
                .execute("INSERT INTO items VALUES (3, 'nope')", [])
                .unwrap_err()
                .sqlite_error_code(),
            Some(ErrorCode::ReadOnly)
        );
        drop(ro_live);
        drop(writer);

        // (b) Cleanly closed WAL external DB in writable directory (no -wal, no -shm on disk).
        let clean_wal = sidecar_path(&live_db, "-wal");
        let clean_shm = sidecar_path(&live_db, "-shm");
        assert!(
            !clean_wal.exists() && !clean_shm.exists(),
            "expected clean WAL close to remove sidecars"
        );
        let ro_clean = open_external_readonly(&live_db, Duration::from_secs(2)).unwrap();
        let count: i64 = ro_clean
            .query_row("SELECT COUNT(*) FROM items", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 2);
        let wal_during = clean_wal.exists();
        let shm_during = clean_shm.exists();
        drop(ro_clean);
        let wal_after = clean_wal.exists();
        let shm_after = clean_shm.exists();
        assert!(
            !wal_during && !shm_during && !wal_after && !shm_after,
            "external_readonly created sidecar files on cleanly closed WAL DB: wal_during={wal_during}, shm_during={shm_during}, wal_after={wal_after}, shm_after={shm_after}"
        );

        // (c) Cleanly closed WAL DB whose path contains URI-special chars (#, %, spaces, CJK).
        let special_dir = dir.path().join("中文 dir #1 %20");
        fs::create_dir_all(&special_dir).unwrap();
        let special_db = special_dir.join("ext #hash %pct.db");
        {
            let seed = Connection::open(&special_db).unwrap();
            seed.execute_batch(
                "PRAGMA journal_mode = WAL;
                 CREATE TABLE kv (k TEXT PRIMARY KEY);
                 INSERT INTO kv VALUES ('ok');",
            )
            .unwrap();
        }
        assert!(!sidecar_path(&special_db, "-wal").exists());
        assert!(!sidecar_path(&special_db, "-shm").exists());
        let ro_special = open_external_readonly(&special_db, Duration::from_secs(2)).unwrap();
        let val: String = ro_special
            .query_row("SELECT k FROM kv", [], |r| r.get(0))
            .unwrap();
        assert_eq!(val, "ok");
        drop(ro_special);
        assert!(!sidecar_path(&special_db, "-wal").exists());
        assert!(!sidecar_path(&special_db, "-shm").exists());

        // (d) Read-only file / unwritable directory handling.
        let mut perms = fs::metadata(&live_db).unwrap().permissions();
        perms.set_readonly(true);
        fs::set_permissions(&live_db, perms).unwrap();
        let ro_readonly = open_external_readonly(&live_db, Duration::from_secs(2)).unwrap();
        let ro_count: i64 = ro_readonly
            .query_row("SELECT COUNT(*) FROM items", [], |r| r.get(0))
            .unwrap();
        assert_eq!(ro_count, 2);
        drop(ro_readonly);
        assert!(!clean_wal.exists());
        assert!(!clean_shm.exists());

        // Restore writable bit so tempdir cleanup succeeds on Windows.
        let mut restore = fs::metadata(&live_db).unwrap().permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        restore.set_readonly(false);
        let _ = fs::set_permissions(&live_db, restore);

        // (e) Unwritable directory on Unix: cleanly closed WAL reads without creating sidecars;
        // uncheckpointed orphaned -wal without -shm fails cleanly without creating files.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;

            let ro_dir = dir.path().join("unwritable_dir");
            fs::create_dir(&ro_dir).unwrap();
            let ro_db = ro_dir.join("clean_wal.db");
            {
                let seed = Connection::open(&ro_db).unwrap();
                seed.execute_batch(
                    "PRAGMA journal_mode = WAL;
                     CREATE TABLE t (x INTEGER);
                     INSERT INTO t VALUES (9);",
                )
                .unwrap();
            }
            fs::set_permissions(&ro_dir, fs::Permissions::from_mode(0o555)).unwrap();
            let ro_conn = open_external_readonly(&ro_db, Duration::from_secs(2)).unwrap();
            let x: i64 = ro_conn
                .query_row("SELECT x FROM t", [], |r| r.get(0))
                .unwrap();
            assert_eq!(x, 9);
            drop(ro_conn);
            assert!(!sidecar_path(&ro_db, "-wal").exists());
            assert!(!sidecar_path(&ro_db, "-shm").exists());
            fs::set_permissions(&ro_dir, fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
}
