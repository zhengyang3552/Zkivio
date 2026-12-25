//! Copy-on-Write (CoW) pre-warmed Git worktree checkout disk cache.
//!
//! Layout: `<app_cache_dir>/worktree-checkouts/<repoKey>/<tree>-<fingerprint>/`
//! - `files/`: checked-out working tree files (excluding `.git`)
//! - `index`: Git index v2 written with deterministic settings
//! - `directories`: NUL-delimited `(mtime_ns, relative_dir)` integrity manifest
//!
//! On macOS (APFS), new conversation worktrees are populated by registering an
//! empty worktree (`git worktree add --no-checkout`), CoW-cloning cached files
//! via `cp -cR` (`clonefile`), and rewriting Git index v2 stat fields to match
//! the cloned files. On Windows, non-CoW filesystems, repos with active
//! smudge/clean/LFS filters, or any error, callers fall back seamlessly to the
//! standard `git worktree add` path.

#[cfg(target_os = "macos")]
use std::collections::{HashMap, HashSet};
#[cfg(any(target_os = "macos", test))]
use std::fs;
use std::path::{Path, PathBuf};
#[cfg(target_os = "macos")]
use std::process::{Command, Stdio};
#[cfg(any(target_os = "macos", test))]
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[cfg(any(target_os = "macos", test))]
use sha2::{Digest, Sha256};

#[cfg(target_os = "macos")]
use std::sync::{Mutex, OnceLock};
#[cfg(target_os = "macos")]
use unicode_normalization::UnicodeNormalization;

pub(crate) const WORKTREE_CHECKOUT_CACHE_SUBDIR: &str = "worktree-checkouts";
#[cfg(any(target_os = "macos", test))]
pub(crate) const KEEP_PER_REPOSITORY: usize = 3;
#[cfg(target_os = "macos")]
pub(crate) const REBUILD_AFTER_CHANGED_FILES: usize = 500;
#[cfg(any(target_os = "macos", test))]
pub(crate) const UNUSED_REPOSITORY_TTL: Duration = Duration::from_secs(30 * 24 * 60 * 60);
#[cfg(any(target_os = "macos", test))]
pub(crate) const ABANDONED_STAGING_TTL: Duration = Duration::from_secs(24 * 60 * 60);
#[cfg(any(target_os = "macos", test))]
pub(crate) const ABANDONED_TRASH_TTL: Duration = Duration::from_secs(10 * 60);

#[cfg(any(target_os = "macos", test))]
const MIN_GIT_VERSION: (u32, u32) = (2, 42);
#[cfg(target_os = "macos")]
const NULL_OID: &str = "0000000000000000000000000000000000000000";
#[cfg(target_os = "macos")]
const CHECKOUT_CONFIG_REGEX: &str = r"^(core\.(autocrlf|eol|symlinks|safecrlf|checkroundtripencoding|precomposeunicode|ignorecase|filemode|attributesfile|sparsecheckout)|filter\.|lfs\.|extensions\.)";
#[cfg(target_os = "macos")]
const CACHE_INDEX_CONFIG: &[&str] = &[
    "-c",
    "index.version=2",
    "-c",
    "index.skipHash=false",
    "-c",
    "core.splitIndex=false",
    "-c",
    "core.untrackedCache=false",
    "-c",
    "core.fsmonitor=false",
    "-c",
    "core.sparseCheckout=false",
    "-c",
    "core.hooksPath=/dev/null",
    "-c",
    "checkout.workers=0",
];

/// Returns true only on platforms with verified directory CoW cloning support.
pub(crate) const fn platform_supports_cow() -> bool {
    cfg!(target_os = "macos")
}

/// Stable 16-hex repository bucket key derived from the canonical `.git` common dir.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn repository_key(canonical_common_dir: &Path) -> String {
    let digest = Sha256::digest(canonical_common_dir.to_string_lossy().as_bytes());
    let hex = format!("{digest:x}");
    hex[..16].to_string()
}

#[cfg(any(target_os = "macos", test))]
pub(crate) fn is_sha1_oid(value: &str) -> bool {
    value.len() == 40
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

#[cfg(any(target_os = "macos", test))]
pub(crate) fn is_fingerprint(value: &str) -> bool {
    value.len() == 16
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

#[cfg(any(target_os = "macos", test))]
pub(crate) fn format_entry_name(tree_oid: &str, fingerprint: &str) -> Option<String> {
    if is_sha1_oid(tree_oid) && is_fingerprint(fingerprint) {
        Some(format!("{tree_oid}-{fingerprint}"))
    } else {
        None
    }
}

#[cfg(any(target_os = "macos", test))]
pub(crate) fn parse_entry_name(name: &str) -> Option<(String, String)> {
    let (tree, fp) = name.split_once('-')?;
    if is_sha1_oid(tree) && is_fingerprint(fp) {
        Some((tree.to_string(), fp.to_string()))
    } else {
        None
    }
}

#[cfg(any(target_os = "macos", test))]
pub(crate) fn parse_git_version(stdout: &str) -> Option<(u32, u32)> {
    let rest = stdout.split("git version ").nth(1)?;
    let mut parts = rest.trim().split('.');
    let major: u32 = parts.next()?.parse().ok()?;
    let minor_raw = parts.next()?;
    let minor_digits: String = minor_raw
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    let minor: u32 = minor_digits.parse().ok()?;
    Some((major, minor))
}

#[cfg(any(target_os = "macos", test))]
pub(crate) fn is_git_version_supported(stdout: &str) -> bool {
    parse_git_version(stdout).is_some_and(|(major, minor)| {
        major > MIN_GIT_VERSION.0 || (major == MIN_GIT_VERSION.0 && minor >= MIN_GIT_VERSION.1)
    })
}

#[cfg(any(target_os = "macos", test))]
pub(crate) fn parse_null_config_pairs(raw: &str) -> Vec<(String, String)> {
    raw.split('\0')
        .filter(|entry| !entry.is_empty())
        .map(|entry| match entry.split_once('\n') {
            Some((k, v)) => (k.to_ascii_lowercase(), v.to_string()),
            None => (entry.to_ascii_lowercase(), String::new()),
        })
        .collect()
}

#[cfg(any(target_os = "macos", test))]
fn is_git_false(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "false" | "no" | "off" | "0"
    )
}

/// Detect active smudge/clean/process/LFS filters in repo-local git config.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn config_has_active_local_filters(pairs: &[(String, String)]) -> bool {
    pairs.iter().any(|(key, value)| {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            return false;
        }
        if key.starts_with("filter.")
            && (key.ends_with(".smudge") || key.ends_with(".clean") || key.ends_with(".process"))
        {
            return true;
        }
        if key.starts_with("lfs.") && !is_git_false(trimmed) {
            return true;
        }
        false
    })
}

/// Inspect `git check-attr --all -z` output for any `filter` attribute (including LFS).
#[cfg(any(target_os = "macos", test))]
pub(crate) fn check_attr_names_filter(output: &str) -> bool {
    let fields: Vec<&str> = output.split('\0').collect();
    let mut i = 0;
    while i + 2 < fields.len() {
        let attr = fields[i + 1];
        let info = fields[i + 2];
        if attr == "filter" && info != "unspecified" {
            return true;
        }
        i += 3;
    }
    false
}

/// Compute a 16-hex fingerprint over checkout-affecting Git config and attributes files.
/// Returns `None` for setups that cannot be safely cached (sparse checkout, relative attributesfile).
#[cfg(any(target_os = "macos", test))]
pub(crate) fn compute_checkout_fingerprint(
    config_raw: &str,
    attribute_contents: &[&str],
    home_dir: Option<&Path>,
) -> Option<String> {
    let pairs = parse_null_config_pairs(config_raw);
    if let Some((_, sparse)) = pairs.iter().rev().find(|(k, _)| k == "core.sparsecheckout") {
        if !is_git_false(sparse) {
            return None;
        }
    }
    if let Some((_, attrs_file)) = pairs.iter().rev().find(|(k, _)| k == "core.attributesfile") {
        let expanded = expand_tilde_path(attrs_file, home_dir);
        if !Path::new(&expanded).is_absolute() {
            return None;
        }
    }

    let mut hasher = Sha256::new();
    hasher.update(config_raw.as_bytes());
    for content in attribute_contents {
        hasher.update(b"\0");
        hasher.update(content.as_bytes());
    }
    let hex = format!("{:x}", hasher.finalize());
    Some(hex[..16].to_string())
}

#[cfg(any(target_os = "macos", test))]
fn expand_tilde_path(raw: &str, home_dir: Option<&Path>) -> String {
    if let Some(home) = home_dir {
        if raw == "~" {
            return home.to_string_lossy().into_owned();
        }
        if let Some(rest) = raw.strip_prefix("~/") {
            return home.join(rest).to_string_lossy().into_owned();
        }
    }
    raw.to_string()
}

// ---------------------------------------------------------------------------
// Cache directory listing & pruning (platform-independent)
// ---------------------------------------------------------------------------

#[cfg(any(target_os = "macos", test))]
#[derive(Debug, Clone)]
pub(crate) struct CacheEntryInfo {
    pub directory: PathBuf,
    #[allow(dead_code)]
    pub tree: String,
    #[allow(dead_code)]
    pub fingerprint: String,
    pub modified: SystemTime,
}

#[cfg(any(target_os = "macos", test))]
pub(crate) fn list_bucket_entries(bucket: &Path) -> Vec<CacheEntryInfo> {
    let Ok(read_dir) = fs::read_dir(bucket) else {
        return Vec::new();
    };
    let mut entries = Vec::new();
    for entry in read_dir.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        let Some((tree, fingerprint)) = parse_entry_name(name_str) else {
            continue;
        };
        let path = entry.path();
        let Ok(meta) = fs::metadata(&path) else {
            continue;
        };
        if !meta.is_dir() {
            continue;
        }
        let modified = meta.modified().unwrap_or(UNIX_EPOCH);
        entries.push(CacheEntryInfo {
            directory: path,
            tree,
            fingerprint,
            modified,
        });
    }
    entries.sort_by(|a, b| {
        b.modified
            .cmp(&a.modified)
            .then_with(|| a.directory.cmp(&b.directory))
    });
    entries
}

/// Rename to a sibling `.trash-<uuid>` first so concurrent readers never see a half-deleted tree.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn discard_path(target: &Path) {
    let Some(name) = target.file_name().and_then(|n| n.to_str()) else {
        let _ = remove_path_best_effort(target);
        return;
    };
    let trashed = target.with_file_name(format!("{name}.trash-{}", uuid::Uuid::new_v4()));
    if fs::rename(target, &trashed).is_ok() {
        let _ = remove_path_best_effort(&trashed);
    } else {
        let _ = remove_path_best_effort(target);
    }
}

#[cfg(any(target_os = "macos", test))]
fn remove_path_best_effort(path: &Path) -> std::io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

#[cfg(any(target_os = "macos", test))]
fn is_older_than(modified: SystemTime, now: SystemTime, ttl: Duration) -> bool {
    now.duration_since(modified).is_ok_and(|age| age > ttl)
}

/// Remove abandoned `.staging-*`, `.trash-*`, and temporary attribute index files in `bucket`.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn prune_abandoned_leftovers(bucket: &Path, now: SystemTime) {
    let Ok(read_dir) = fs::read_dir(bucket) else {
        return;
    };
    for entry in read_dir.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if parse_entry_name(name_str).is_some() {
            continue;
        }
        let path = entry.path();
        let modified = fs::symlink_metadata(&path)
            .and_then(|m| m.modified())
            .unwrap_or(UNIX_EPOCH);
        let ttl = if name_str.contains(".trash-") {
            ABANDONED_TRASH_TTL
        } else {
            ABANDONED_STAGING_TTL
        };
        if is_older_than(modified, now, ttl) {
            let _ = remove_path_best_effort(&path);
        }
    }
}

/// Keep at most `keep` most recently used entries in `bucket`, and clean abandoned leftovers.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn prune_repository_bucket(bucket: &Path, keep: usize, now: SystemTime) {
    let entries = list_bucket_entries(bucket);
    for stale in entries.into_iter().skip(keep) {
        discard_path(&stale.directory);
    }
    prune_abandoned_leftovers(bucket, now);
}

/// Prune repository buckets unused for >30 days (plus abandoned top-level trash entries).
#[cfg(any(target_os = "macos", test))]
pub(crate) fn prune_unused_repositories(
    cache_root: &Path,
    keep_bucket: Option<&Path>,
    now: SystemTime,
) {
    let Ok(read_dir) = fs::read_dir(cache_root) else {
        return;
    };
    for entry in read_dir.flatten() {
        let path = entry.path();
        if keep_bucket.is_some_and(|keep| keep == path) {
            continue;
        }
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        let modified = fs::symlink_metadata(&path)
            .and_then(|m| m.modified())
            .unwrap_or(UNIX_EPOCH);
        if name_str.contains(".trash-") {
            if is_older_than(modified, now, ABANDONED_TRASH_TTL) {
                let _ = remove_path_best_effort(&path);
            }
            continue;
        }
        if is_older_than(modified, now, UNUSED_REPOSITORY_TTL) {
            discard_path(&path);
        }
    }
}

// ---------------------------------------------------------------------------
// Git index v2 parser & stat rewriter
// ---------------------------------------------------------------------------

#[cfg(any(target_os = "macos", test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EntryFileKind {
    File,
    Symlink,
    Directory,
}

#[cfg(any(target_os = "macos", test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct IndexEntryStat {
    pub ctime_sec: u32,
    pub ctime_nsec: u32,
    pub mtime_sec: u32,
    pub mtime_nsec: u32,
    pub dev: u32,
    pub ino: u32,
    pub uid: u32,
    pub gid: u32,
    pub size: u32,
    pub kind: EntryFileKind,
    pub executable: bool,
}

#[cfg(any(target_os = "macos", test))]
#[derive(Debug, Clone)]
pub(crate) struct ParsedIndexEntry {
    pub stat_offset: usize,
    pub mode: u32,
    pub recorded_size: u32,
    pub path: String,
}

#[cfg(any(target_os = "macos", test))]
#[derive(Debug, Clone)]
pub(crate) struct ParsedGitIndexV2 {
    pub raw: Vec<u8>,
    pub entries: Vec<ParsedIndexEntry>,
}

#[cfg(any(target_os = "macos", test))]
fn sha1_digest(data: &[u8]) -> [u8; 20] {
    let digest = ring::digest::digest(&ring::digest::SHA1_FOR_LEGACY_USE_ONLY, data);
    let mut out = [0u8; 20];
    out.copy_from_slice(digest.as_ref());
    out
}

#[cfg(any(target_os = "macos", test))]
fn read_u32_be(bytes: &[u8], offset: usize) -> Option<u32> {
    let slice: [u8; 4] = bytes.get(offset..offset + 4)?.try_into().ok()?;
    Some(u32::from_be_bytes(slice))
}

#[cfg(any(target_os = "macos", test))]
fn read_u16_be(bytes: &[u8], offset: usize) -> Option<u16> {
    let slice: [u8; 2] = bytes.get(offset..offset + 2)?.try_into().ok()?;
    Some(u16::from_be_bytes(slice))
}

/// Parse and checksum-verify a Git index v2 file without extensions.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn parse_git_index_v2(bytes: &[u8]) -> Option<ParsedGitIndexV2> {
    if bytes.len() < 12 + 20 {
        return None;
    }
    if &bytes[0..4] != b"DIRC" {
        return None;
    }
    let version = read_u32_be(bytes, 4)?;
    if version != 2 {
        return None;
    }
    let count = read_u32_be(bytes, 8)? as usize;
    let body_end = bytes.len() - 20;
    let expected_sha1 = sha1_digest(&bytes[..body_end]);
    if bytes[body_end..] != expected_sha1 {
        return None;
    }

    let mut offset = 12usize;
    let mut entries = Vec::with_capacity(count);
    for _ in 0..count {
        if offset + 62 > body_end {
            return None;
        }
        let stat_offset = offset;
        let mode = read_u32_be(bytes, offset + 24)?;
        let recorded_size = read_u32_be(bytes, offset + 36)?;
        let flags = read_u16_be(bytes, offset + 60)?;
        // Reject extended flags (v3+) or merge-conflict stages.
        if (flags & 0x7000) != 0 {
            return None;
        }
        let name_start = offset + 62;
        let nul_rel = bytes[name_start..body_end].iter().position(|&b| b == 0)?;
        let name_end = name_start + nul_rel;
        let path = std::str::from_utf8(&bytes[name_start..name_end])
            .ok()?
            .to_string();
        let entry_len = 62 + nul_rel + 1;
        let padded_len = (entry_len + 7) & !7;
        offset += padded_len;
        if offset > body_end {
            return None;
        }
        entries.push(ParsedIndexEntry {
            stat_offset,
            mode,
            recorded_size,
            path,
        });
    }

    // Any trailing bytes before the 20-byte checksum are index extensions (e.g. TREE).
    // Truncate extensions cleanly when restatting, since we rebuild checksum over entries only.
    let mut raw = bytes[..offset].to_vec();
    raw.extend_from_slice(&[0u8; 20]);
    Some(ParsedGitIndexV2 { raw, entries })
}

/// Rewrite stat metadata in a parsed Git index v2 buffer and recompute its SHA-1 checksum.
/// When `verify` is true, validates file kind and byte size against the cached index entry.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn restat_git_index_v2(
    parsed: &ParsedGitIndexV2,
    stats: &[Option<IndexEntryStat>],
    verify: bool,
) -> Option<Vec<u8>> {
    if parsed.entries.len() != stats.len() {
        return None;
    }
    let mut out = parsed.raw.clone();
    let body_end = out.len().checked_sub(20)?;

    for (entry, maybe_stat) in parsed.entries.iter().zip(stats.iter()) {
        let stat = (*maybe_stat)?;
        let file_type = entry.mode & 0o170000;
        let is_gitlink = file_type == 0o160000;
        if verify {
            match file_type {
                0o100000 => {
                    if stat.kind != EntryFileKind::File || stat.size != entry.recorded_size {
                        return None;
                    }
                    let want_exec = (entry.mode & 0o111) != 0;
                    if stat.executable != want_exec {
                        return None;
                    }
                }
                0o120000 => {
                    if stat.kind != EntryFileKind::Symlink {
                        return None;
                    }
                }
                0o160000 => {
                    if stat.kind != EntryFileKind::Directory {
                        return None;
                    }
                }
                _ => return None,
            }
        }

        let off = entry.stat_offset;
        if is_gitlink {
            out[off..off + 24].fill(0);
            out[off + 28..off + 40].fill(0);
        } else {
            out[off..off + 4].copy_from_slice(&stat.ctime_sec.to_be_bytes());
            out[off + 4..off + 8].copy_from_slice(&stat.ctime_nsec.to_be_bytes());
            out[off + 8..off + 12].copy_from_slice(&stat.mtime_sec.to_be_bytes());
            out[off + 12..off + 16].copy_from_slice(&stat.mtime_nsec.to_be_bytes());
            out[off + 16..off + 20].copy_from_slice(&stat.dev.to_be_bytes());
            out[off + 20..off + 24].copy_from_slice(&stat.ino.to_be_bytes());
            // Keep Git's canonical mode at off + 24..off + 28 intact.
            out[off + 28..off + 32].copy_from_slice(&stat.uid.to_be_bytes());
            out[off + 32..off + 36].copy_from_slice(&stat.gid.to_be_bytes());
            out[off + 36..off + 40].copy_from_slice(&stat.size.to_be_bytes());
        }
    }

    let checksum = sha1_digest(&out[..body_end]);
    out[body_end..].copy_from_slice(&checksum);
    Some(out)
}

// ---------------------------------------------------------------------------
// macOS CoW worktree creation & background warming
// ---------------------------------------------------------------------------

#[cfg(target_os = "macos")]
fn build_gate() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

#[cfg(target_os = "macos")]
fn pending_warm_keys() -> &'static Mutex<HashSet<String>> {
    static SET: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    SET.get_or_init(|| Mutex::new(HashSet::new()))
}

#[cfg(target_os = "macos")]
fn run_git_output(cwd: &Path, args: &[&str], extra_env: &[(&str, &str)]) -> Option<String> {
    let mut cmd = Command::new("git");
    cmd.current_dir(cwd)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    let output = cmd.output().ok()?;
    if output.status.success() {
        Some(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        None
    }
}

#[cfg(target_os = "macos")]
fn run_git_with_stdin(
    cwd: &Path,
    args: &[&str],
    extra_env: &[(&str, &str)],
    stdin_bytes: &[u8],
) -> Option<String> {
    use std::io::Write;
    let mut cmd = Command::new("git");
    cmd.current_dir(cwd)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    let mut child = cmd.spawn().ok()?;
    if let Some(mut stdin) = child.stdin.take() {
        if stdin.write_all(stdin_bytes).is_err() {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
    }
    let output = child.wait_with_output().ok()?;
    if output.status.success() {
        Some(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        None
    }
}

#[cfg(target_os = "macos")]
fn git_version_supported() -> bool {
    static SUPPORTED: OnceLock<bool> = OnceLock::new();
    *SUPPORTED.get_or_init(|| {
        let Ok(output) = Command::new("git")
            .arg("version")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .output()
        else {
            return false;
        };
        output.status.success()
            && is_git_version_supported(&String::from_utf8_lossy(&output.stdout))
    })
}

#[cfg(target_os = "macos")]
fn system_attributes_path() -> Option<PathBuf> {
    static SYSTEM_ATTRS: OnceLock<Option<PathBuf>> = OnceLock::new();
    SYSTEM_ATTRS
        .get_or_init(|| {
            let output = Command::new("git")
                .args(["var", "GIT_ATTR_SYSTEM"])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .output()
                .ok()?;
            if !output.status.success() {
                return None;
            }
            let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
            (!text.is_empty()).then(|| PathBuf::from(text))
        })
        .clone()
}

#[cfg(target_os = "macos")]
struct DescribedRev {
    common_dir: PathBuf,
    commit: String,
    tree: String,
    index_hook: PathBuf,
    bucket: PathBuf,
}

#[cfg(target_os = "macos")]
fn describe_rev(cache_root: &Path, cwd: &Path, rev: &str) -> Option<DescribedRev> {
    let commit_rev = format!("{rev}^{{commit}}");
    let tree_rev = format!("{rev}^{{tree}}");
    let stdout = run_git_output(
        cwd,
        &[
            "rev-parse",
            "--path-format=absolute",
            "--git-common-dir",
            "--show-object-format",
            "--git-path",
            "hooks/post-index-change",
            &commit_rev,
            &tree_rev,
        ],
        &[],
    )?;
    let lines: Vec<&str> = stdout.trim().lines().collect();
    if lines.len() < 5 {
        return None;
    }
    let common_dir = PathBuf::from(lines[0]);
    let object_format = lines[1].trim();
    let index_hook_raw = lines[2].trim();
    let commit = lines[3].trim().to_string();
    let tree = lines[4].trim().to_string();
    if object_format != "sha1" || !is_sha1_oid(&tree) || !is_sha1_oid(&commit) {
        return None;
    }
    let real_common = fs::canonicalize(&common_dir).unwrap_or_else(|_| common_dir.clone());
    let repo_key = repository_key(&real_common);
    let index_hook = if Path::new(index_hook_raw).is_absolute() {
        PathBuf::from(index_hook_raw)
    } else {
        cwd.join(index_hook_raw)
    };
    Some(DescribedRev {
        common_dir,
        commit,
        tree,
        index_hook,
        bucket: cache_root.join(repo_key),
    })
}

#[cfg(target_os = "macos")]
fn fingerprint_for_worktree(cwd: &Path, common_dir: &Path) -> Option<String> {
    let config_raw = run_git_output(
        cwd,
        &["config", "--null", "--get-regexp", CHECKOUT_CONFIG_REGEX],
        &[],
    )
    .unwrap_or_default();
    let home = directories::BaseDirs::new().map(|b| b.home_dir().to_path_buf());
    let pairs = parse_null_config_pairs(&config_raw);
    let custom_attrs = pairs
        .iter()
        .rev()
        .find(|(k, _)| k == "core.attributesfile")
        .map(|(_, v)| PathBuf::from(expand_tilde_path(v, home.as_deref())));

    let mut attr_paths = Vec::new();
    if let Some(sys) = system_attributes_path() {
        attr_paths.push(sys);
    }
    attr_paths.push(common_dir.join("info").join("attributes"));
    if let Some(custom) = custom_attrs {
        attr_paths.push(custom);
    } else if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| home.as_deref().map(|h| h.join(".config")))
    {
        attr_paths.push(xdg.join("git").join("attributes"));
    }

    let attr_strings: Vec<String> = attr_paths
        .iter()
        .map(|p| fs::read_to_string(p).unwrap_or_default())
        .collect();
    let attr_refs: Vec<&str> = attr_strings.iter().map(String::as_str).collect();
    compute_checkout_fingerprint(&config_raw, &attr_refs, home.as_deref())
}

#[cfg(target_os = "macos")]
fn repo_uses_active_filters(cwd: &Path, bucket: &Path, tree: &str) -> bool {
    if let Some(local_cfg) = run_git_output(
        cwd,
        &[
            "config",
            "--local",
            "--null",
            "--get-regexp",
            r"^(filter\.|lfs\.)",
        ],
        &[],
    ) {
        if config_has_active_local_filters(&parse_null_config_pairs(&local_cfg)) {
            return true;
        }
    }
    let tmp_index = bucket.join(format!(".attributes-{}", uuid::Uuid::new_v4()));
    let tmp_index_str = tmp_index.to_string_lossy().into_owned();
    let env = [("GIT_INDEX_FILE", tmp_index_str.as_str())];

    let mut read_args: Vec<&str> = CACHE_INDEX_CONFIG.to_vec();
    read_args.extend(["read-tree", tree]);

    let result = (|| -> bool {
        if run_git_output(cwd, &read_args, &env).is_none() {
            return true;
        }
        let Some(files) = run_git_output(cwd, &["ls-files", "-z"], &env) else {
            return true;
        };
        if files.is_empty() {
            return false;
        }
        let Some(attrs) = run_git_with_stdin(
            cwd,
            &["check-attr", "--cached", "--all", "-z", "--stdin"],
            &env,
            files.as_bytes(),
        ) else {
            return true;
        };
        check_attr_names_filter(&attrs)
    })();

    let _ = fs::remove_file(&tmp_index);
    result
}

#[cfg(target_os = "macos")]
fn writes_use_filter(cwd: &Path, files: &[String]) -> bool {
    if files.is_empty() {
        return false;
    }
    let mut stdin = Vec::new();
    for file in files {
        stdin.extend_from_slice(file.as_bytes());
        stdin.push(0);
    }
    let Some(output) =
        run_git_with_stdin(cwd, &["check-attr", "--all", "-z", "--stdin"], &[], &stdin)
    else {
        return true;
    };
    check_attr_names_filter(&output)
}

#[cfg(target_os = "macos")]
fn same_filesystem_device(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (fs::metadata(a), fs::metadata(b)) {
        (Ok(ma), Ok(mb)) => ma.dev() == mb.dev(),
        _ => false,
    }
}

#[cfg(target_os = "macos")]
fn cow_clone_path(src: &Path, dst: &Path) -> bool {
    Command::new("/bin/cp")
        .arg("-cR")
        .arg(src)
        .arg(dst)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

#[cfg(target_os = "macos")]
fn touch_now(path: &Path) {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    if let Ok(c_path) = CString::new(path.as_os_str().as_bytes()) {
        unsafe {
            let _ = libc::utimes(c_path.as_ptr(), std::ptr::null());
        }
    }
}

#[cfg(target_os = "macos")]
fn backdate_path(path: &Path) -> bool {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let Ok(c_path) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    let tv = libc::timeval {
        tv_sec: 1_000_000,
        tv_usec: 0,
    };
    let times = [tv, tv];
    unsafe { libc::utimes(c_path.as_ptr(), times.as_ptr()) == 0 }
}

#[cfg(target_os = "macos")]
fn lstat_index_entry(path: &Path) -> Option<IndexEntryStat> {
    use std::os::unix::fs::MetadataExt;
    let meta = fs::symlink_metadata(path).ok()?;
    let ft = meta.file_type();
    let kind = if ft.is_symlink() {
        EntryFileKind::Symlink
    } else if ft.is_dir() {
        EntryFileKind::Directory
    } else if ft.is_file() {
        EntryFileKind::File
    } else {
        return None;
    };
    Some(IndexEntryStat {
        ctime_sec: meta.ctime() as u32,
        ctime_nsec: meta.ctime_nsec() as u32,
        mtime_sec: meta.mtime() as u32,
        mtime_nsec: meta.mtime_nsec() as u32,
        dev: meta.dev() as u32,
        ino: meta.ino() as u32,
        uid: meta.uid(),
        gid: meta.gid(),
        size: meta.size() as u32,
        kind,
        executable: (meta.mode() & 0o111) != 0,
    })
}

#[cfg(target_os = "macos")]
fn restate_index_file(
    source_index: &Path,
    target_index: &Path,
    root: &Path,
    verify: bool,
) -> Option<(Vec<String>, Vec<Option<IndexEntryStat>>)> {
    let raw = fs::read(source_index).ok()?;
    let parsed = parse_git_index_v2(&raw)?;
    let paths: Vec<String> = parsed.entries.iter().map(|e| e.path.clone()).collect();
    let stats: Vec<Option<IndexEntryStat>> = paths
        .iter()
        .map(|rel| lstat_index_entry(&root.join(rel)))
        .collect();
    let restated = restat_git_index_v2(&parsed, &stats, verify)?;
    kivio_host_core::storage::atomic_write_file(target_index, &restated, "worktree git index")
        .ok()?;
    Some((paths, stats))
}

#[cfg(target_os = "macos")]
fn fold_case(value: &str) -> String {
    value.nfc().collect::<String>().to_lowercase()
}

#[cfg(target_os = "macos")]
fn parent_directories<'a>(paths: impl IntoIterator<Item = &'a str>) -> HashSet<String> {
    let mut dirs = HashSet::new();
    dirs.insert(String::new());
    for entry in paths {
        let mut cursor = entry;
        while let Some((parent, _)) = cursor.rsplit_once('/') {
            if parent.is_empty() || !dirs.insert(parent.to_string()) {
                break;
            }
            cursor = parent;
        }
    }
    dirs
}

#[cfg(target_os = "macos")]
fn dir_mtime_token(root: &Path, rel: &str) -> String {
    use std::os::unix::fs::MetadataExt;
    let target = if rel.is_empty() {
        root.to_path_buf()
    } else {
        root.join(rel)
    };
    match fs::symlink_metadata(target) {
        Ok(meta) => format!("{}:{}", meta.mtime(), meta.mtime_nsec()),
        Err(_) => "missing".to_string(),
    }
}

#[cfg(target_os = "macos")]
fn record_directories_manifest(
    entry_dir: &Path,
    paths: &[String],
    stats: &[Option<IndexEntryStat>],
) -> bool {
    let mut dirs = parent_directories(paths.iter().map(String::as_str));
    for (path, stat) in paths.iter().zip(stats.iter()) {
        if stat.is_some_and(|s| s.kind == EntryFileKind::Directory) {
            dirs.insert(path.clone());
        }
    }
    let folded: HashSet<String> = dirs.iter().map(|d| fold_case(d)).collect();
    if folded.len() != dirs.len() {
        return false;
    }
    let list: Vec<String> = dirs.into_iter().collect();
    let files_root = entry_dir.join("files");
    for rel in &list {
        let target = if rel.is_empty() {
            files_root.clone()
        } else {
            files_root.join(rel)
        };
        if !backdate_path(&target) {
            return false;
        }
    }
    let mut manifest = String::new();
    for rel in &list {
        let token = dir_mtime_token(&files_root, rel);
        manifest.push_str(&token);
        manifest.push('\0');
        manifest.push_str(rel);
        manifest.push('\0');
    }
    fs::write(entry_dir.join("directories"), manifest).is_ok()
}

#[cfg(target_os = "macos")]
fn directories_unchanged(entry_dir: &Path) -> bool {
    let Ok(raw) = fs::read_to_string(entry_dir.join("directories")) else {
        return false;
    };
    let parts: Vec<&str> = raw.split('\0').collect();
    if parts.len() < 3 {
        return false;
    }
    let files_root = entry_dir.join("files");
    let mut checked = 0usize;
    let mut i = 0usize;
    while i + 1 < parts.len() {
        let expected_time = parts[i];
        let rel = parts[i + 1];
        if expected_time.is_empty() && rel.is_empty() {
            break;
        }
        if dir_mtime_token(&files_root, rel) != expected_time {
            return false;
        }
        checked += 1;
        i += 2;
    }
    checked > 0
}

#[cfg(target_os = "macos")]
struct TreeChanges {
    count: usize,
    attributes_changed: bool,
    added: Vec<String>,
    deleted: Vec<String>,
    written: Vec<String>,
}

#[cfg(target_os = "macos")]
fn diff_tree_changes(cwd: &Path, from_tree: &str, to_tree: &str) -> Option<TreeChanges> {
    let stdout = run_git_output(
        cwd,
        &[
            "diff-tree",
            "-r",
            "-z",
            "--name-status",
            "--no-renames",
            from_tree,
            to_tree,
        ],
        &[],
    )?;
    let fields: Vec<&str> = stdout.split('\0').collect();
    let mut added = Vec::new();
    let mut deleted = Vec::new();
    let mut written = Vec::new();
    let mut count = 0usize;
    let mut attributes_changed = false;
    let mut i = 0usize;
    while i + 1 < fields.len() {
        let status = fields[i];
        let file = fields[i + 1];
        if status.is_empty() {
            break;
        }
        count += 1;
        if file == ".gitattributes" || file.ends_with("/.gitattributes") {
            attributes_changed = true;
        }
        if status == "A" {
            added.push(file.to_string());
        }
        if status == "D" {
            deleted.push(file.to_string());
        } else {
            written.push(file.to_string());
        }
        i += 2;
    }
    Some(TreeChanges {
        count,
        attributes_changed,
        added,
        deleted,
        written,
    })
}

#[cfg(target_os = "macos")]
fn worktree_git_dir(worktree_path: &Path) -> Option<PathBuf> {
    let content = fs::read_to_string(worktree_path.join(".git")).ok()?;
    let gitdir = content
        .lines()
        .find_map(|line| line.strip_prefix("gitdir:"))?
        .trim();
    if gitdir.is_empty() {
        return None;
    }
    let path = Path::new(gitdir);
    Some(if path.is_absolute() {
        path.to_path_buf()
    } else {
        worktree_path.join(path)
    })
}

/// Attempt to create a conversation worktree using a CoW-cloned cached checkout.
/// Returns `None` on non-CoW platforms, cache misses, active filters, or any error
/// (rolling back any partial registration), so callers seamlessly fall back to
/// `crate::dock::git::create_conversation_worktree`.
#[cfg(target_os = "macos")]
pub(crate) fn try_create_worktree_cached(
    cache_root: &Path,
    repo_workdir: &str,
    conversation_id: &str,
    base_branch: Option<&str>,
) -> Option<(String, String)> {
    if !git_version_supported() {
        return None;
    }
    let repo_root_text = run_git_output(
        Path::new(repo_workdir),
        &["rev-parse", "--show-toplevel"],
        &[],
    )?
    .trim()
    .to_string();
    if repo_root_text.is_empty() {
        return None;
    }
    let repo_root = Path::new(&repo_root_text);
    let worktree_path = crate::dock::git::managed_worktree_path(repo_root, conversation_id).ok()?;
    if worktree_path.exists() {
        return None;
    }
    let container = worktree_path.parent()?;
    let parent = container.parent()?;
    let token = worktree_path
        .file_name()?
        .to_str()?
        .strip_prefix("kivio-")?;
    let branch = format!("kivio/{token}");
    if run_git_output(repo_root, &["check-ref-format", "--branch", &branch], &[]).is_none() {
        return None;
    }

    let base = base_branch
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_string)
        .or_else(|| {
            run_git_output(
                repo_root,
                &["symbolic-ref", "--quiet", "--short", "HEAD"],
                &[],
            )
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
        })
        .unwrap_or_else(|| "HEAD".to_string());
    if base.starts_with('-') {
        return None;
    }
    let requested = describe_rev(cache_root, repo_root, &base)?;
    let entries = list_bucket_entries(&requested.bucket);
    if entries.is_empty() {
        return None;
    }

    if let Err(err) = fs::create_dir(container) {
        if err.kind() != std::io::ErrorKind::AlreadyExists {
            return None;
        }
    }
    let actual_container = fs::canonicalize(container).ok()?;
    let expected_container = fs::canonicalize(parent).ok()?.join(container.file_name()?);
    if actual_container != expected_container {
        return None;
    }
    if !same_filesystem_device(&requested.bucket, container) {
        return None;
    }

    let worktree_path_text = worktree_path.to_string_lossy().to_string();
    let registered = run_git_output(
        repo_root,
        &[
            "worktree",
            "add",
            "--no-checkout",
            "-b",
            &branch,
            "--",
            &worktree_path_text,
            &base,
        ],
        &[],
    );
    registered?;

    let rollback = || {
        let _ = run_git_output(
            repo_root,
            &["worktree", "remove", "--force", "--", &worktree_path_text],
            &[],
        );
        let _ = run_git_output(repo_root, &["branch", "-D", &branch], &[]);
    };

    let populated_commit = (|| -> Option<String> {
        let target = describe_rev(cache_root, &worktree_path, "HEAD")?;
        if target.index_hook.exists() {
            return None;
        }
        let worktree_fp = fingerprint_for_worktree(&worktree_path, &target.common_dir)?;
        let compatible: Vec<&CacheEntryInfo> = entries
            .iter()
            .filter(|e| e.fingerprint == worktree_fp)
            .collect();

        let mut base_entry = compatible.iter().copied().find(|e| e.tree == target.tree);
        let mut changes: Option<TreeChanges> = None;
        if base_entry.is_none() {
            for entry in compatible {
                if let Some(diff) = diff_tree_changes(&worktree_path, &entry.tree, &target.tree) {
                    if !diff.attributes_changed {
                        base_entry = Some(entry);
                        changes = Some(diff);
                        break;
                    }
                }
            }
        }
        let base_entry = base_entry?;
        if !directories_unchanged(&base_entry.directory) {
            discard_path(&base_entry.directory);
            return None;
        }
        touch_now(&base_entry.directory);
        touch_now(&requested.bucket);

        let files_dir = base_entry.directory.join("files");
        let dir_entries = fs::read_dir(&files_dir).ok()?;
        for item in dir_entries {
            let item = item.ok()?;
            let name = item.file_name();
            if name == ".git" {
                continue;
            }
            if !cow_clone_path(&item.path(), &worktree_path.join(name)) {
                return None;
            }
        }

        if !directories_unchanged(&base_entry.directory) {
            discard_path(&base_entry.directory);
            return None;
        }
        if target.index_hook.exists() {
            return None;
        }

        let wt_git_dir = worktree_git_dir(&worktree_path)?;
        let (paths, stats) = restate_index_file(
            &base_entry.directory.join("index"),
            &wt_git_dir.join("index"),
            &worktree_path,
            true,
        )
        .or_else(|| {
            discard_path(&base_entry.directory);
            None
        })?;

        if base_entry.tree != target.tree {
            let diff = changes?;
            let deleted: HashSet<&str> = diff.deleted.iter().map(String::as_str).collect();
            let kept: Vec<&str> = paths
                .iter()
                .map(String::as_str)
                .filter(|p| !deleted.contains(p))
                .collect();
            let mut folded_names: HashSet<String> = kept.iter().map(|p| fold_case(p)).collect();
            let mut kept_folders = parent_directories(kept.iter().copied());
            for (path, stat) in paths.iter().zip(stats.iter()) {
                if !deleted.contains(path.as_str())
                    && stat.is_some_and(|s| s.kind == EntryFileKind::Directory)
                {
                    kept_folders.insert(path.clone());
                }
            }
            let mut spellings: HashMap<String, String> = kept_folders
                .into_iter()
                .map(|d| (fold_case(&d), d))
                .collect();
            for added_file in &diff.added {
                let folded = fold_case(added_file);
                if !folded_names.insert(folded) {
                    return None;
                }
                for folder in parent_directories([added_file.as_str()]) {
                    let f_key = fold_case(&folder);
                    if let Some(existing) = spellings.get(&f_key) {
                        if existing != &folder {
                            return None;
                        }
                    } else {
                        spellings.insert(f_key, folder);
                    }
                }
            }
            if writes_use_filter(&worktree_path, &diff.written) {
                return None;
            }
            let moved = run_git_output(
                &worktree_path,
                &[
                    "-c",
                    "core.hooksPath=/dev/null",
                    "read-tree",
                    "-m",
                    "-u",
                    &base_entry.tree,
                    &target.tree,
                ],
                &[],
            );
            if moved.is_none() || target.index_hook.exists() {
                return None;
            }
        }

        Some(target.commit)
    })();

    let Some(commit) = populated_commit else {
        rollback();
        return None;
    };

    let hook_ok = run_git_output(
        &worktree_path,
        &[
            "hook",
            "run",
            "--ignore-missing",
            "post-checkout",
            "--",
            NULL_OID,
            &commit,
            "1",
        ],
        &[("LANGUAGE", "C")],
    )
    .is_some();
    if !hook_ok {
        rollback();
        return None;
    }

    Some((worktree_path_text, branch))
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn try_create_worktree_cached(
    _cache_root: &Path,
    _repo_workdir: &str,
    _conversation_id: &str,
    _base_branch: Option<&str>,
) -> Option<(String, String)> {
    None
}

/// Spawn background pre-warming + pruning of the CoW checkout cache for `worktree_path`.
/// No-op on platforms without CoW cloning support.
#[cfg(target_os = "macos")]
pub(crate) fn warm_worktree_cache_async(cache_root: PathBuf, worktree_path: String) {
    if !git_version_supported() {
        return;
    }
    let key = worktree_path.clone();
    {
        let mut pending = pending_warm_keys()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if !pending.insert(key.clone()) {
            return;
        }
    }
    let _ = std::thread::Builder::new()
        .name("kivio-worktree-cache-warm".to_string())
        .spawn(move || {
            let _ = std::panic::catch_unwind(|| {
                let _gate = build_gate().lock().unwrap_or_else(|e| e.into_inner());
                let _ = build_worktree_cache_entry(&cache_root, Path::new(&worktree_path));
            });
            pending_warm_keys()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&key);
        });
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn warm_worktree_cache_async(_cache_root: PathBuf, _worktree_path: String) {}

#[cfg(target_os = "macos")]
fn build_worktree_cache_entry(cache_root: &Path, worktree_path: &Path) -> Option<()> {
    let target = describe_rev(cache_root, worktree_path, "HEAD")?;
    let entry_fp = fingerprint_for_worktree(worktree_path, &target.common_dir)?;
    let entry_name = format_entry_name(&target.tree, &entry_fp)?;
    fs::create_dir_all(&target.bucket).ok()?;

    let now = SystemTime::now();
    prune_abandoned_leftovers(&target.bucket, now);

    let entries = list_bucket_entries(&target.bucket);
    let compatible: Vec<&CacheEntryInfo> = entries
        .iter()
        .filter(|e| e.fingerprint == entry_fp)
        .collect();
    if compatible.iter().any(|e| e.tree == target.tree) {
        return Some(());
    }

    let mut base_entry: Option<&CacheEntryInfo> = None;
    for entry in compatible {
        if let Some(diff) = diff_tree_changes(worktree_path, &entry.tree, &target.tree) {
            if diff.attributes_changed {
                continue;
            }
            if diff.count < REBUILD_AFTER_CHANGED_FILES {
                return Some(());
            }
            if base_entry.is_none() {
                base_entry = Some(entry);
            }
        }
    }

    if repo_uses_active_filters(worktree_path, &target.bucket, &target.tree) {
        return None;
    }

    let staging = target
        .bucket
        .join(format!(".staging-{}", uuid::Uuid::new_v4()));
    let staging_files = staging.join("files");
    let staging_index = staging.join("index");
    fs::create_dir(&staging).ok()?;

    let staging_files_flag = format!("--work-tree={}", staging_files.to_string_lossy());
    let staging_index_str = staging_index.to_string_lossy().into_owned();
    let run_with_index = |extra: &[&str]| -> Option<String> {
        let mut args: Vec<&str> = CACHE_INDEX_CONFIG.to_vec();
        args.push(&staging_files_flag);
        args.extend_from_slice(extra);
        run_git_output(
            worktree_path,
            &args,
            &[("GIT_INDEX_FILE", staging_index_str.as_str())],
        )
    };

    let build_ok = (|| -> Option<()> {
        let mut built_from_base = false;
        if let Some(base) = base_entry {
            if directories_unchanged(&base.directory) {
                let incremental = (|| -> bool {
                    if !cow_clone_path(&base.directory.join("files"), &staging_files) {
                        return false;
                    }
                    if !directories_unchanged(&base.directory) {
                        return false;
                    }
                    if restate_index_file(
                        &base.directory.join("index"),
                        &staging_index,
                        &staging_files,
                        true,
                    )
                    .is_none()
                    {
                        return false;
                    }
                    run_with_index(&["read-tree", "-m", "-u", &base.tree, &target.tree]).is_some()
                })();
                if incremental {
                    built_from_base = true;
                } else {
                    let _ = remove_path_best_effort(&staging_files);
                    let _ = remove_path_best_effort(&staging_index);
                }
            }
        }
        if !built_from_base {
            fs::create_dir_all(&staging_files).ok()?;
            run_with_index(&["read-tree", "--reset", "-u", &target.tree])?;
        }
        let (paths, stats) =
            restate_index_file(&staging_index, &staging_index, &staging_files, false)?;
        if !record_directories_manifest(&staging, &paths, &stats) {
            return None;
        }
        fs::rename(&staging, target.bucket.join(&entry_name)).ok()?;
        Some(())
    })();

    if build_ok.is_none() {
        discard_path(&staging);
        return None;
    }

    touch_now(&target.bucket);
    let after = SystemTime::now();
    prune_repository_bucket(&target.bucket, KEEP_PER_REPOSITORY, after);
    prune_unused_repositories(cache_root, Some(&target.bucket), after);
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synthetic_git_index_v2(entries: &[(&str, u32, u32)]) -> Vec<u8> {
        let mut buf = Vec::new();
        buf.extend_from_slice(b"DIRC");
        buf.extend_from_slice(&2u32.to_be_bytes());
        buf.extend_from_slice(&(entries.len() as u32).to_be_bytes());
        for (path, mode, size) in entries {
            // 24 bytes ctime/mtime/dev/ino
            buf.extend_from_slice(&[0u8; 24]);
            buf.extend_from_slice(&mode.to_be_bytes());
            // uid + gid
            buf.extend_from_slice(&0u32.to_be_bytes());
            buf.extend_from_slice(&0u32.to_be_bytes());
            buf.extend_from_slice(&size.to_be_bytes());
            // 20-byte object sha1
            buf.extend_from_slice(&[0xABu8; 20]);
            let flags = (path.len().min(0x0FFF)) as u16;
            buf.extend_from_slice(&flags.to_be_bytes());
            buf.extend_from_slice(path.as_bytes());
            buf.push(0);
            let entry_len = 62 + path.len() + 1;
            let pad = ((entry_len + 7) & !7) - entry_len;
            buf.extend(std::iter::repeat_n(0u8, pad));
        }
        let checksum = sha1_digest(&buf);
        buf.extend_from_slice(&checksum);
        buf
    }

    #[test]
    fn repository_key_and_entry_name_formatting_and_parsing() {
        let key_a = repository_key(Path::new("/repos/alpha/.git"));
        let key_b = repository_key(Path::new("/repos/beta/.git"));
        assert_eq!(key_a.len(), 16);
        assert_eq!(key_a, repository_key(Path::new("/repos/alpha/.git")));
        assert_ne!(key_a, key_b);

        let tree = "0123456789abcdef0123456789abcdef01234567";
        let fp = "fedcba9876543210";
        let entry = format_entry_name(tree, fp).expect("valid entry name");
        assert_eq!(entry, format!("{tree}-{fp}"));
        assert_eq!(
            parse_entry_name(&entry),
            Some((tree.to_string(), fp.to_string()))
        );

        assert!(format_entry_name("short", fp).is_none());
        assert!(format_entry_name(tree, "SHORT").is_none());
        assert!(parse_entry_name(".staging-1234").is_none());
        assert!(parse_entry_name("not-a-valid-entry").is_none());
    }

    #[test]
    fn checkout_fingerprint_handles_sparse_relative_attrs_and_content_changes() {
        let base_cfg = "core.autocrlf\nfalse\0core.filemode\ntrue\0";
        let fp1 = compute_checkout_fingerprint(base_cfg, &["*.rs text\n"], None).unwrap();
        assert_eq!(fp1.len(), 16);
        let fp2 = compute_checkout_fingerprint(base_cfg, &["*.rs text eol=lf\n"], None).unwrap();
        assert_ne!(fp1, fp2);

        // Sparse checkout disables caching.
        let sparse_cfg = "core.sparsecheckout\ntrue\0";
        assert!(compute_checkout_fingerprint(sparse_cfg, &[], None).is_none());
        let sparse_false = "core.sparsecheckout\nfalse\0";
        assert!(compute_checkout_fingerprint(sparse_false, &[], None).is_some());

        // Relative core.attributesfile disables caching.
        let rel_attrs = "core.attributesfile\n.gitattributes.local\0";
        assert!(compute_checkout_fingerprint(rel_attrs, &[], None).is_none());
    }

    #[test]
    fn active_filter_detection_catches_smudge_clean_process_and_lfs_attributes() {
        let local_smudge = parse_null_config_pairs("filter.crypt.smudge\ngit-crypt smudge\0");
        assert!(config_has_active_local_filters(&local_smudge));

        let local_clean = parse_null_config_pairs("filter.fmt.clean\nfmt-clean\0");
        assert!(config_has_active_local_filters(&local_clean));

        let local_lfs = parse_null_config_pairs("lfs.url\nhttps://example.com/lfs\0");
        assert!(config_has_active_local_filters(&local_lfs));

        let benign = parse_null_config_pairs("core.autocrlf\nfalse\0core.filemode\ntrue\0");
        assert!(!config_has_active_local_filters(&benign));

        // `git check-attr --all -z` output: path\0attr\0info\0
        assert!(check_attr_names_filter(
            "assets/model.bin\0filter\0lfs\0assets/model.bin\0diff\0lfs\0"
        ));
        assert!(!check_attr_names_filter(
            "src/main.rs\0text\0auto\0src/main.rs\0filter\0unspecified\0"
        ));
    }

    #[test]
    fn git_version_parsing_enforces_minimum_version() {
        assert_eq!(parse_git_version("git version 2.45.2"), Some((2, 45)));
        assert_eq!(
            parse_git_version("git version 2.43.0.windows.1"),
            Some((2, 43))
        );
        assert!(is_git_version_supported("git version 2.42.0"));
        assert!(is_git_version_supported("git version 3.0.0"));
        assert!(!is_git_version_supported("git version 2.41.9"));
        assert!(!is_git_version_supported("invalid"));
    }

    #[test]
    fn prune_repository_bucket_keeps_at_most_three_and_cleans_abandoned_staging_and_trash() {
        let dir = tempfile::tempdir().unwrap();
        let bucket = dir.path().join("0123456789abcdef");
        fs::create_dir_all(&bucket).unwrap();

        let fp = "fedcba9876543210";
        let mut created = Vec::new();
        for idx in 0..5 {
            let tree = format!("{idx:040x}");
            let name = format_entry_name(&tree, fp).unwrap();
            let entry_dir = bucket.join(name);
            fs::create_dir_all(&entry_dir).unwrap();
            fs::write(entry_dir.join("marker"), format!("{idx}")).unwrap();
            created.push(entry_dir);
        }

        // Add abandoned staging and trash directories.
        let staging = bucket.join(".staging-abandoned");
        fs::create_dir_all(&staging).unwrap();
        let trash = bucket.join("old.trash-abandoned");
        fs::create_dir_all(&trash).unwrap();

        // Simulate `now` 2 days in the future so staging (>24h) and trash (>10m) are expired.
        let future_now = SystemTime::now() + Duration::from_secs(48 * 60 * 60);
        prune_repository_bucket(&bucket, KEEP_PER_REPOSITORY, future_now);

        let remaining = list_bucket_entries(&bucket);
        assert_eq!(
            remaining.len(),
            KEEP_PER_REPOSITORY,
            "bucket must retain at most {KEEP_PER_REPOSITORY} entries"
        );
        assert!(!staging.exists(), "abandoned staging dir should be pruned");
        assert!(!trash.exists(), "abandoned trash dir should be pruned");
    }

    #[test]
    fn prune_unused_repositories_removes_repos_older_than_30_days_and_keeps_active_bucket() {
        let dir = tempfile::tempdir().unwrap();
        let active = dir.path().join("aaaaaaaaaaaaaaaa");
        let stale = dir.path().join("bbbbbbbbbbbbbbbb");
        fs::create_dir_all(&active).unwrap();
        fs::create_dir_all(&stale).unwrap();

        // With `now` = +5 days, neither exceeds 30 days.
        let within_window = SystemTime::now() + Duration::from_secs(5 * 24 * 60 * 60);
        prune_unused_repositories(dir.path(), Some(&active), within_window);
        assert!(active.exists());
        assert!(stale.exists());

        // With `now` = +31 days, `stale` exceeds 30 days and is pruned while `active` is kept.
        let past_30_days = SystemTime::now() + UNUSED_REPOSITORY_TTL + Duration::from_secs(3600);
        prune_unused_repositories(dir.path(), Some(&active), past_30_days);
        assert!(active.exists(), "active bucket must not be pruned");
        assert!(!stale.exists(), "unused >30d repo bucket must be pruned");
    }

    #[test]
    fn git_index_v2_parse_and_restat_updates_stats_and_checksum() {
        let raw = synthetic_git_index_v2(&[("README.md", 0o100644, 42), ("run.sh", 0o100755, 12)]);
        let parsed = parse_git_index_v2(&raw).expect("valid v2 index");
        assert_eq!(parsed.entries.len(), 2);
        assert_eq!(parsed.entries[0].path, "README.md");
        assert_eq!(parsed.entries[1].path, "run.sh");

        let stats = vec![
            Some(IndexEntryStat {
                ctime_sec: 100,
                ctime_nsec: 1,
                mtime_sec: 200,
                mtime_nsec: 2,
                dev: 3,
                ino: 4,
                uid: 501,
                gid: 20,
                size: 42,
                kind: EntryFileKind::File,
                executable: false,
            }),
            Some(IndexEntryStat {
                ctime_sec: 101,
                ctime_nsec: 3,
                mtime_sec: 201,
                mtime_nsec: 4,
                dev: 3,
                ino: 5,
                uid: 501,
                gid: 20,
                size: 12,
                kind: EntryFileKind::File,
                executable: true,
            }),
        ];

        let restated = restat_git_index_v2(&parsed, &stats, true).expect("restat ok");
        // Checksum of restated index must verify cleanly on re-parse.
        let reparsed = parse_git_index_v2(&restated).expect("restated index verifies");
        assert_eq!(reparsed.entries.len(), 2);

        // Verification rejects mismatched file size.
        let mut wrong_size = stats.clone();
        wrong_size[0].as_mut().unwrap().size = 999;
        assert!(restat_git_index_v2(&parsed, &wrong_size, true).is_none());

        // Corrupt checksum is rejected on parse.
        let mut corrupted = raw.clone();
        *corrupted.last_mut().unwrap() ^= 0xFF;
        assert!(parse_git_index_v2(&corrupted).is_none());
    }

    #[test]
    fn non_cow_fallback_returns_none_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        if !platform_supports_cow() {
            assert!(
                try_create_worktree_cached(dir.path(), "/nonexistent", "conv_12345678", None)
                    .is_none()
            );
        }
    }
}
