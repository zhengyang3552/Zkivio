use kivio_link_proto::{
    generate_user_device_code, host_request_address_digest, host_request_verification_code,
    AgentActivityStateDto, AuthUserDto, HostRequestRecordDto, HostRequestReportedDto,
    ManagedEndpointDto,
};
use parking_lot::Mutex;
use rusqlite::{params, Connection, OptionalExtension};
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use uuid::Uuid;

use crate::crypto::{
    future_iso_secs, generate_opaque_token, generate_pkce_verifier, generate_short_id,
    hash_password, now_epoch_secs, now_iso, sha256_b64url, verify_password, verify_pkce_s256,
};
use crate::signer::ensure_parent_dir_0700;

const MAX_PENDING_HOST_REQUESTS_PER_EMAIL: i64 = 10;
const HOST_REQUEST_LIFETIME_SECS: i64 = 7 * 24 * 3600;
const HOOK_INBOX_TTL_SECS: i64 = 24 * 3600;
pub const HOOK_INBOX_MAX_PER_ENV: i64 = 1_000;
pub const HOOK_INBOX_MAX_PER_HOOK: i64 = 100;
pub const HOOK_INBOX_MAX_BYTES_PER_ENV: i64 = 50 * 1_048_576; // 50 MiB

#[derive(Debug, Clone)]
pub struct LinkDatabase {
    conn: Arc<Mutex<Connection>>,
}

#[derive(Debug, Clone)]
pub struct AuthenticatedUserSession {
    pub session_id: String,
    pub user: AuthUserDto,
    pub dpop_thumbprint: Option<String>,
    pub scope: String,
    pub expires_at_epoch: i64,
}

#[derive(Debug, Clone)]
pub struct IssuedTokenPair {
    pub access_token: String,
    pub refresh_token: String,
    pub expires_in: i64,
    pub expires_at: String,
    pub scope: String,
    pub token_type: String,
}

#[derive(Debug, Clone)]
pub enum DevicePollOutcome {
    AuthorizationPending,
    Expired,
    NotFound,
    Approved { user_id: String, scope: String },
}

#[derive(Debug, Clone)]
pub struct CreatedOAuthState {
    pub state: String,
    pub code_verifier: String,
    pub code_challenge: String,
    pub user_code: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ConsumedOAuthState {
    pub code_verifier: String,
    pub user_code: Option<String>,
}

#[derive(Debug, Clone)]
pub struct VerifiedEnvironmentCredential {
    pub credential_id: String,
    pub environment_id: String,
    pub environment_public_key: String,
    pub user_id: String,
}

pub(crate) struct NotificationLink {
    pub environment_public_key: String,
    pub linked_at: String,
}

#[derive(Debug, Clone)]
pub struct StoredEnvironmentLink {
    pub user_id: String,
    pub environment_id: String,
    pub label: String,
    pub environment_public_key: String,
    pub endpoint: ManagedEndpointDto,
    pub notifications_enabled: bool,
    pub managed_tunnels_enabled: bool,
    pub hold_webhooks_while_offline: bool,
    pub cached_descriptor: Option<serde_json::Value>,
    pub linked_at: String,
    pub generation: i64,
    pub ready_at: Option<String>,
    pub tunnel_released_at: Option<String>,
}

#[derive(Debug, Clone)]
pub struct StoredHostRequestRow {
    pub request_id: String,
    pub environment_id: String,
    pub environment_public_key: String,
    pub host_key_thumbprint: String,
    pub address_digest: String,
    pub managed_tunnels_enabled: bool,
    pub reported: HostRequestReportedDto,
    pub status: String,
    pub approver_user_id: Option<String>,
    pub created_at: String,
    pub last_seen_at: String,
    pub expires_at: String,
    pub expires_at_epoch: i64,
    pub decided_at: Option<String>,
}

impl StoredHostRequestRow {
    pub fn effective_status(&self, now_epoch: i64) -> String {
        if (self.status == "pending" || self.status == "approved")
            && self.expires_at_epoch <= now_epoch
        {
            "expired".to_string()
        } else {
            self.status.clone()
        }
    }

    pub fn to_record_dto(
        &self,
        now_epoch: i64,
        email: Option<String>,
        ok: Option<bool>,
    ) -> HostRequestRecordDto {
        let verification_code =
            host_request_verification_code(&self.request_id, &self.host_key_thumbprint);
        HostRequestRecordDto {
            ok,
            id: self.request_id.clone(),
            request_id: self.request_id.clone(),
            status: self.effective_status(now_epoch),
            environment_id: self.environment_id.clone(),
            label: self.reported.host_name.clone(),
            email,
            environment_public_key: self.environment_public_key.clone(),
            host_key_thumbprint: self.host_key_thumbprint.clone(),
            verification_code,
            managed_tunnels_enabled: self.managed_tunnels_enabled,
            reported: self.reported.clone(),
            created_at: self.created_at.clone(),
            last_seen_at: self.last_seen_at.clone(),
            expires_at: self.expires_at.clone(),
            decided_at: self.decided_at.clone(),
        }
    }
}

#[derive(Debug, Clone)]
pub enum HostRequestCreateOutcome {
    Created(StoredHostRequestRow),
    Reused(StoredHostRequestRow),
    RateLimited,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AdminUserSummary {
    pub user_id: String,
    pub email: String,
    pub display_name: Option<String>,
    pub providers: Vec<String>,
    pub linked_environments: i64,
    pub created_at: String,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AdminEnvironmentSummary {
    pub environment_id: String,
    pub label: String,
    pub owner_email: String,
    pub ready_at: Option<String>,
    pub disconnected_at: Option<String>,
    pub updated_at: String,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AdminDatabaseStats {
    pub total_users: i64,
    pub active_sessions: i64,
    pub total_linked_environments: i64,
    pub pending_host_requests: i64,
    pub users: Vec<AdminUserSummary>,
    pub environments: Vec<AdminEnvironmentSummary>,
}

#[derive(Debug, Clone)]
pub struct HeldWebhookRow {
    pub seq: i64,
    pub delivery_id: String,
    pub environment_id: String,
    pub hook_id: String,
    pub subpath: String,
    pub query: String,
    pub method: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub received_at: String,
}

impl LinkDatabase {
    pub fn open(path: &Path) -> Result<Self, String> {
        ensure_parent_dir_0700(path)?;
        let conn =
            Connection::open(path).map_err(|e| format!("open SQLite {}: {e}", path.display()))?;
        #[cfg(unix)]
        if path.exists() {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
        }

        conn.execute_batch(
            "
            PRAGMA journal_mode = WAL;
            PRAGMA synchronous = NORMAL;
            PRAGMA foreign_keys = ON;
            PRAGMA busy_timeout = 5000;
            PRAGMA temp_store = MEMORY;
            PRAGMA cache_size = -4000;
            ",
        )
        .map_err(|e| format!("configure SQLite WAL pragmas: {e}"))?;

        let db = Self {
            conn: Arc::new(Mutex::new(conn)),
        };
        db.migrate()?;
        Ok(db)
    }

    fn migrate(&self) -> Result<(), String> {
        let conn = self.conn.lock();
        // Note: `link_dpop_proofs` intentionally omits any secondary index on `expires_at_epoch`
        // to eliminate B-tree write amplification on high-frequency DPoP authentication.
        conn.execute_batch(
            "
            CREATE TABLE IF NOT EXISTS link_users (
                user_id TEXT PRIMARY KEY,
                email TEXT NOT NULL UNIQUE,
                email_digest TEXT NOT NULL,
                password_hash TEXT NOT NULL,
                display_name TEXT,
                email_verified INTEGER NOT NULL DEFAULT 1,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_link_users_email_digest ON link_users (email_digest);

            CREATE TABLE IF NOT EXISTS link_auth_sessions (
                session_id TEXT PRIMARY KEY,
                user_id TEXT NOT NULL,
                access_token_hash TEXT NOT NULL UNIQUE,
                refresh_token_hash TEXT UNIQUE,
                dpop_thumbprint TEXT,
                scope TEXT NOT NULL,
                expires_at_epoch INTEGER NOT NULL,
                refresh_expires_at_epoch INTEGER,
                revoked_at TEXT,
                created_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_link_auth_sessions_user ON link_auth_sessions (user_id);
            CREATE INDEX IF NOT EXISTS idx_link_auth_sessions_expires
                ON link_auth_sessions (expires_at_epoch);

            CREATE TABLE IF NOT EXISTS link_oauth_codes (
                code_hash TEXT PRIMARY KEY,
                user_id TEXT NOT NULL,
                client_id TEXT NOT NULL,
                code_challenge TEXT NOT NULL,
                code_challenge_method TEXT NOT NULL,
                redirect_uri TEXT,
                scope TEXT NOT NULL,
                expires_at_epoch INTEGER NOT NULL,
                consumed_at TEXT,
                created_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_link_oauth_codes_expires
                ON link_oauth_codes (expires_at_epoch);

            CREATE TABLE IF NOT EXISTS link_oauth_device_grants (
                device_code_hash TEXT PRIMARY KEY,
                user_code TEXT NOT NULL UNIQUE,
                client_id TEXT NOT NULL,
                scope TEXT NOT NULL,
                status TEXT NOT NULL,
                approved_user_id TEXT,
                expires_at_epoch INTEGER NOT NULL,
                created_at TEXT NOT NULL,
                approved_at TEXT
            );
            CREATE INDEX IF NOT EXISTS idx_link_oauth_device_grants_expires
                ON link_oauth_device_grants (expires_at_epoch);

            CREATE TABLE IF NOT EXISTS link_environment_credentials (
                credential_id TEXT PRIMARY KEY,
                environment_id TEXT NOT NULL,
                environment_public_key TEXT NOT NULL,
                credential_hash TEXT NOT NULL UNIQUE,
                revoked_at TEXT,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_link_env_creds_env
                ON link_environment_credentials (environment_id, revoked_at);

            CREATE TABLE IF NOT EXISTS link_environment_links (
                user_id TEXT NOT NULL,
                environment_id TEXT NOT NULL,
                environment_label TEXT NOT NULL DEFAULT 'Kivio Environment',
                environment_public_key TEXT NOT NULL,
                endpoint_http_base_url TEXT NOT NULL,
                endpoint_ws_base_url TEXT NOT NULL,
                endpoint_provider_kind TEXT NOT NULL,
                notifications_enabled INTEGER NOT NULL DEFAULT 1,
                managed_tunnels_enabled INTEGER NOT NULL DEFAULT 1,
                hold_webhooks_while_offline INTEGER NOT NULL DEFAULT 0,
                cached_descriptor_json TEXT,
                created_by_device_id TEXT,
                revoked_at TEXT,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                PRIMARY KEY (user_id, environment_id)
            );
            CREATE INDEX IF NOT EXISTS idx_link_env_links_env
                ON link_environment_links (environment_id, revoked_at);

            CREATE TABLE IF NOT EXISTS link_managed_endpoint_allocations (
                user_id TEXT NOT NULL,
                environment_id TEXT NOT NULL,
                tunnel_name TEXT NOT NULL,
                ready_at TEXT,
                disconnected_at TEXT,
                disconnected_epoch INTEGER,
                update_restart_until_epoch INTEGER,
                generation INTEGER NOT NULL DEFAULT 0,
                tunnel_released_at TEXT,
                created_at TEXT NOT NULL,
                created_epoch INTEGER NOT NULL,
                updated_at TEXT NOT NULL,
                PRIMARY KEY (user_id, environment_id)
            );
            CREATE INDEX IF NOT EXISTS idx_link_allocations_env
                ON link_managed_endpoint_allocations (environment_id);

            CREATE INDEX IF NOT EXISTS idx_link_allocations_idle
                ON link_managed_endpoint_allocations (disconnected_epoch)
                WHERE tunnel_released_at IS NULL AND disconnected_epoch IS NOT NULL;
            CREATE INDEX IF NOT EXISTS idx_link_allocations_never
                ON link_managed_endpoint_allocations (created_epoch)
                WHERE tunnel_released_at IS NULL AND ready_at IS NULL;

            CREATE TABLE IF NOT EXISTS link_host_requests (
                request_id TEXT PRIMARY KEY,
                environment_id TEXT NOT NULL,
                environment_public_key TEXT NOT NULL,
                host_key_thumbprint TEXT NOT NULL,
                address_digest TEXT NOT NULL,
                managed_tunnels_enabled INTEGER NOT NULL DEFAULT 1,
                reported_json TEXT NOT NULL,
                status TEXT NOT NULL,
                approver_user_id TEXT,
                created_at TEXT NOT NULL,
                last_seen_at TEXT NOT NULL,
                expires_at TEXT NOT NULL,
                expires_at_epoch INTEGER NOT NULL,
                decided_at TEXT
            );
            CREATE INDEX IF NOT EXISTS idx_link_host_requests_addr
                ON link_host_requests (address_digest, status);
            CREATE INDEX IF NOT EXISTS idx_link_host_requests_env_key
                ON link_host_requests (environment_id, host_key_thumbprint, status);
            CREATE INDEX IF NOT EXISTS idx_link_host_requests_expires
                ON link_host_requests (expires_at_epoch);

            CREATE TABLE IF NOT EXISTS link_dpop_proofs (
                thumbprint TEXT NOT NULL,
                jti TEXT NOT NULL,
                iat INTEGER NOT NULL,
                expires_at_epoch INTEGER NOT NULL,
                created_at TEXT NOT NULL,
                PRIMARY KEY (thumbprint, jti)
            );

            CREATE TABLE IF NOT EXISTS link_agent_activity_rows (
                environment_id TEXT NOT NULL,
                environment_public_key TEXT NOT NULL,
                thread_id TEXT NOT NULL,
                state_json TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                created_at TEXT NOT NULL,
                PRIMARY KEY (environment_id, environment_public_key, thread_id)
            );
            CREATE INDEX IF NOT EXISTS idx_link_agent_activity_updated
                ON link_agent_activity_rows (updated_at);

            CREATE TABLE IF NOT EXISTS link_held_webhooks (
                seq INTEGER PRIMARY KEY AUTOINCREMENT,
                delivery_id TEXT NOT NULL UNIQUE,
                environment_id TEXT NOT NULL,
                hook_id TEXT NOT NULL,
                subpath TEXT NOT NULL,
                query TEXT NOT NULL,
                method TEXT NOT NULL,
                headers_json TEXT NOT NULL,
                body BLOB NOT NULL,
                body_bytes INTEGER NOT NULL,
                received_at TEXT NOT NULL,
                expires_at_epoch INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_link_held_webhooks_env_hook
                ON link_held_webhooks (environment_id, hook_id, seq);

            CREATE INDEX IF NOT EXISTS idx_link_held_webhooks_expiry
                ON link_held_webhooks (expires_at_epoch);

            CREATE TABLE IF NOT EXISTS oauth_states (
                state_hash TEXT PRIMARY KEY,
                provider TEXT NOT NULL,
                code_verifier TEXT NOT NULL,
                user_code TEXT,
                expires_at_epoch INTEGER NOT NULL,
                consumed_at TEXT,
                created_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_oauth_states_expires
                ON oauth_states (expires_at_epoch);

            CREATE TABLE IF NOT EXISTS oauth_identities (
                provider TEXT NOT NULL,
                provider_subject TEXT NOT NULL,
                user_id TEXT NOT NULL,
                email TEXT NOT NULL,
                display_name TEXT,
                avatar_url TEXT,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                PRIMARY KEY (provider, provider_subject)
            );
            CREATE INDEX IF NOT EXISTS idx_oauth_identities_user
                ON oauth_identities (user_id);

            CREATE TABLE IF NOT EXISTS oauth_exchange_codes (
                code_hash TEXT PRIMARY KEY,
                user_id TEXT NOT NULL,
                provider TEXT NOT NULL,
                expires_at_epoch INTEGER NOT NULL,
                consumed_at TEXT,
                created_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_oauth_exchange_codes_expires
                ON oauth_exchange_codes (expires_at_epoch);
            ",
        )
        .map_err(|e| format!("migrate SQLite schema: {e}"))?;

        ensure_table_column(&conn, "link_users", "avatar_url", "TEXT")?;
        ensure_table_column(&conn, "link_users", "auth_provider", "TEXT")?;
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Replay Protection (`link_dpop_proofs`)
    // -----------------------------------------------------------------------

    pub fn consume_proof_jti(
        &self,
        thumbprint: &str,
        jti: &str,
        iat: i64,
        expires_at_epoch: i64,
    ) -> Result<bool, String> {
        let conn = self.conn.lock();
        let now = now_iso();
        let changed = conn
            .execute(
                "INSERT OR IGNORE INTO link_dpop_proofs (thumbprint, jti, iat, expires_at_epoch, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![thumbprint, jti, iat, expires_at_epoch, now],
            )
            .map_err(|e| format!("insert dpop proof jti: {e}"))?;
        Ok(changed > 0)
    }

    pub fn prune_expired_proofs(&self, now_epoch: i64) -> Result<usize, String> {
        let conn = self.conn.lock();
        conn.execute(
            "DELETE FROM link_dpop_proofs WHERE expires_at_epoch < ?1",
            params![now_epoch],
        )
        .map_err(|e| format!("prune dpop proofs: {e}"))
    }

    // -----------------------------------------------------------------------
    // Users, Sessions, PKCE & OAuth Device Grant
    // -----------------------------------------------------------------------

    pub fn register_user(
        &self,
        email: &str,
        password: &str,
        display_name: Option<&str>,
    ) -> Result<Result<AuthUserDto, &'static str>, String> {
        let normalized_email = email.trim().to_ascii_lowercase();
        if !normalized_email.contains('@') || normalized_email.len() < 3 {
            return Ok(Err("invalid_email"));
        }
        if password.len() < 8 {
            return Ok(Err("weak_password"));
        }
        let email_digest = host_request_address_digest(&normalized_email);
        let password_hash = hash_password(password);
        let user_id = format!("usr_{}", Uuid::new_v4().simple());
        let now = now_iso();
        let display = display_name
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);

        let conn = self.conn.lock();
        let exists: Option<String> = conn
            .query_row(
                "SELECT user_id FROM link_users WHERE email = ?1",
                params![normalized_email],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| format!("check existing user: {e}"))?;
        if exists.is_some() {
            return Ok(Err("email_already_registered"));
        }

        conn.execute(
            "INSERT INTO link_users (user_id, email, email_digest, password_hash, display_name, email_verified, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, 1, ?6, ?6)",
            params![user_id, normalized_email, email_digest, password_hash, display, now],
        )
        .map_err(|e| format!("insert user: {e}"))?;

        Ok(Ok(AuthUserDto::new(
            user_id,
            normalized_email,
            display,
            true,
            now,
        )))
    }

    pub fn authenticate_user(
        &self,
        email: &str,
        password: &str,
    ) -> Result<Option<AuthUserDto>, String> {
        let normalized_email = email.trim().to_ascii_lowercase();
        let row: Option<(String, AuthUserDto)> = {
            let conn = self.conn.lock();
            conn.query_row(
                "SELECT user_id, email, password_hash, display_name, avatar_url, auth_provider, email_verified, created_at
                 FROM link_users WHERE email = ?1",
                params![normalized_email],
                |r| {
                    let pw_hash: String = r.get(2)?;
                    let user = AuthUserDto::with_profile(
                        r.get(0)?,
                        r.get(1)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get::<_, i64>(6)? != 0,
                        r.get(7)?,
                    );
                    Ok((pw_hash, user))
                },
            )
            .optional()
            .map_err(|e| format!("lookup user: {e}"))?
        };

        let Some((pw_hash, user)) = row else {
            return Ok(None);
        };
        if pw_hash.is_empty()
            || !pw_hash.starts_with("pbkdf2_sha256$")
            || !verify_password(password, &pw_hash)
        {
            return Ok(None);
        }
        Ok(Some(user))
    }

    pub fn get_user_by_id(&self, user_id: &str) -> Result<Option<AuthUserDto>, String> {
        let conn = self.conn.lock();
        conn.query_row(
            "SELECT user_id, email, display_name, avatar_url, auth_provider, email_verified, created_at
             FROM link_users WHERE user_id = ?1",
            params![user_id],
            |r| {
                Ok(AuthUserDto::with_profile(
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get::<_, i64>(5)? != 0,
                    r.get(6)?,
                ))
            },
        )
        .optional()
        .map_err(|e| format!("get user: {e}"))
    }

    // -----------------------------------------------------------------------
    // Google & GitHub OAuth 2.0 State, Identity Linking & 60s Exchange Codes
    // -----------------------------------------------------------------------

    pub fn create_oauth_state(
        &self,
        provider: &str,
        raw_user_code: Option<&str>,
        ttl_secs: i64,
    ) -> Result<CreatedOAuthState, String> {
        let state = generate_opaque_token("kvl_st");
        let state_hash = sha256_b64url(&state);
        let code_verifier = generate_pkce_verifier();
        let code_challenge = sha256_b64url(&code_verifier);
        let user_code = sanitize_optional_user_code(raw_user_code);
        let (_, expires_epoch) = future_iso_secs(ttl_secs);
        let now = now_iso();

        let conn = self.conn.lock();
        conn.execute(
            "INSERT INTO oauth_states (
                state_hash, provider, code_verifier, user_code, expires_at_epoch, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                state_hash,
                provider,
                code_verifier,
                user_code,
                expires_epoch,
                now
            ],
        )
        .map_err(|e| format!("insert oauth_state: {e}"))?;

        Ok(CreatedOAuthState {
            state,
            code_verifier,
            code_challenge,
            user_code,
        })
    }

    pub fn consume_oauth_state(
        &self,
        provider: &str,
        raw_state: &str,
        now_epoch: i64,
    ) -> Result<Option<ConsumedOAuthState>, String> {
        let trimmed = raw_state.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        let state_hash = sha256_b64url(trimmed);
        let mut conn = self.conn.lock();
        let tx = conn
            .transaction()
            .map_err(|e| format!("begin consume oauth_state tx: {e}"))?;
        let row: Option<(String, Option<String>)> = tx
            .query_row(
                "SELECT code_verifier, user_code
                 FROM oauth_states
                 WHERE state_hash = ?1
                   AND provider = ?2
                   AND consumed_at IS NULL
                   AND expires_at_epoch > ?3",
                params![state_hash, provider, now_epoch],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(|e| format!("lookup oauth_state: {e}"))?;
        let Some((code_verifier, user_code)) = row else {
            return Ok(None);
        };
        let now = now_iso();
        let updated = tx
            .execute(
                "UPDATE oauth_states
                 SET consumed_at = ?1
                 WHERE state_hash = ?2 AND provider = ?3 AND consumed_at IS NULL",
                params![now, state_hash, provider],
            )
            .map_err(|e| format!("mark oauth_state consumed: {e}"))?;
        if updated != 1 {
            return Ok(None);
        }
        tx.commit()
            .map_err(|e| format!("commit consume oauth_state: {e}"))?;
        Ok(Some(ConsumedOAuthState {
            code_verifier,
            user_code,
        }))
    }

    pub fn upsert_oauth_identity_user(
        &self,
        provider: &str,
        provider_subject: &str,
        verified_email: &str,
        display_name: Option<&str>,
        avatar_url: Option<&str>,
    ) -> Result<AuthUserDto, String> {
        let subject = provider_subject.trim();
        if subject.is_empty() {
            return Err("OAuth provider_subject cannot be empty".to_string());
        }
        let normalized_email = verified_email.trim().to_ascii_lowercase();
        if !normalized_email.contains('@') || normalized_email.len() < 3 {
            return Err("OAuth verified_email is invalid".to_string());
        }
        let clean_display = display_name
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.chars().take(120).collect::<String>());
        let clean_avatar = avatar_url
            .map(str::trim)
            .filter(|s| {
                !s.is_empty()
                    && (s.starts_with("https://") || s.starts_with("http://"))
                    && s.len() <= 1024
            })
            .map(ToOwned::to_owned);
        let now = now_iso();

        let mut conn = self.conn.lock();
        let tx = conn
            .transaction()
            .map_err(|e| format!("begin upsert oauth identity tx: {e}"))?;

        let existing_identity_uid: Option<String> = tx
            .query_row(
                "SELECT user_id FROM oauth_identities WHERE provider = ?1 AND provider_subject = ?2",
                params![provider, subject],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| format!("lookup oauth_identity: {e}"))?;

        let resolved_user_id = if let Some(uid) = existing_identity_uid {
            let user_exists: Option<String> = tx
                .query_row(
                    "SELECT user_id FROM link_users WHERE user_id = ?1",
                    params![uid],
                    |r| r.get(0),
                )
                .optional()
                .map_err(|e| format!("verify linked user exists: {e}"))?;
            if user_exists.is_some() {
                tx.execute(
                    "UPDATE link_users
                     SET display_name = COALESCE(link_users.display_name, ?1),
                         avatar_url = COALESCE(?2, link_users.avatar_url),
                         auth_provider = ?3,
                         email_verified = 1,
                         updated_at = ?4
                     WHERE user_id = ?5",
                    params![clean_display, clean_avatar, provider, now, uid],
                )
                .map_err(|e| format!("update linked oauth user: {e}"))?;
                Some(uid)
            } else {
                None
            }
        } else {
            None
        };

        let user_id = match resolved_user_id {
            Some(uid) => uid,
            None => {
                let by_email: Option<String> = tx
                    .query_row(
                        "SELECT user_id FROM link_users WHERE email = ?1",
                        params![normalized_email],
                        |r| r.get(0),
                    )
                    .optional()
                    .map_err(|e| format!("lookup user by verified email: {e}"))?;
                if let Some(uid) = by_email {
                    tx.execute(
                        "UPDATE link_users
                         SET display_name = COALESCE(link_users.display_name, ?1),
                             avatar_url = COALESCE(?2, link_users.avatar_url),
                             auth_provider = ?3,
                             email_verified = 1,
                             updated_at = ?4
                         WHERE user_id = ?5",
                        params![clean_display, clean_avatar, provider, now, uid],
                    )
                    .map_err(|e| format!("link existing user to oauth: {e}"))?;
                    uid
                } else {
                    let uid = format!("usr_{}", Uuid::new_v4().simple());
                    let email_digest = host_request_address_digest(&normalized_email);
                    // Empty password_hash ensures password login can NEVER authenticate OAuth accounts.
                    tx.execute(
                        "INSERT INTO link_users (
                            user_id, email, email_digest, password_hash, display_name,
                            avatar_url, auth_provider, email_verified, created_at, updated_at
                         ) VALUES (?1, ?2, ?3, '', ?4, ?5, ?6, 1, ?7, ?7)",
                        params![
                            uid,
                            normalized_email,
                            email_digest,
                            clean_display,
                            clean_avatar,
                            provider,
                            now
                        ],
                    )
                    .map_err(|e| format!("insert oauth user: {e}"))?;
                    uid
                }
            }
        };

        tx.execute(
            "INSERT INTO oauth_identities (
                provider, provider_subject, user_id, email, display_name, avatar_url, created_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)
             ON CONFLICT (provider, provider_subject) DO UPDATE SET
                user_id = excluded.user_id,
                email = excluded.email,
                display_name = COALESCE(excluded.display_name, oauth_identities.display_name),
                avatar_url = COALESCE(excluded.avatar_url, oauth_identities.avatar_url),
                updated_at = excluded.updated_at",
            params![
                provider,
                subject,
                user_id,
                normalized_email,
                clean_display,
                clean_avatar,
                now
            ],
        )
        .map_err(|e| format!("upsert oauth_identity: {e}"))?;

        let user = tx
            .query_row(
                "SELECT user_id, email, display_name, avatar_url, auth_provider, email_verified, created_at
                 FROM link_users WHERE user_id = ?1",
                params![user_id],
                |r| {
                    Ok(AuthUserDto::with_profile(
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get::<_, i64>(5)? != 0,
                        r.get(6)?,
                    ))
                },
            )
            .map_err(|e| format!("reload upserted oauth user: {e}"))?;

        tx.commit()
            .map_err(|e| format!("commit upsert oauth identity: {e}"))?;
        Ok(user)
    }

    pub fn create_oauth_exchange_code(
        &self,
        user_id: &str,
        provider: &str,
        ttl_secs: i64,
    ) -> Result<String, String> {
        let code = generate_opaque_token("kvl_oxc");
        let code_hash = sha256_b64url(&code);
        let (_, expires_epoch) = future_iso_secs(ttl_secs);
        let now = now_iso();

        let conn = self.conn.lock();
        conn.execute(
            "INSERT INTO oauth_exchange_codes (
                code_hash, user_id, provider, expires_at_epoch, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![code_hash, user_id, provider, expires_epoch, now],
        )
        .map_err(|e| format!("insert oauth_exchange_code: {e}"))?;
        Ok(code)
    }

    pub fn consume_oauth_exchange_code(
        &self,
        raw_code: &str,
        now_epoch: i64,
    ) -> Result<Option<AuthUserDto>, String> {
        let trimmed = raw_code.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        let code_hash = sha256_b64url(trimmed);
        let mut conn = self.conn.lock();
        let tx = conn
            .transaction()
            .map_err(|e| format!("begin consume oauth_exchange_code tx: {e}"))?;
        let user_id: Option<String> = tx
            .query_row(
                "SELECT user_id
                 FROM oauth_exchange_codes
                 WHERE code_hash = ?1
                   AND consumed_at IS NULL
                   AND expires_at_epoch > ?2",
                params![code_hash, now_epoch],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| format!("lookup oauth_exchange_code: {e}"))?;
        let Some(uid) = user_id else {
            return Ok(None);
        };
        let now = now_iso();
        let updated = tx
            .execute(
                "UPDATE oauth_exchange_codes
                 SET consumed_at = ?1
                 WHERE code_hash = ?2 AND consumed_at IS NULL",
                params![now, code_hash],
            )
            .map_err(|e| format!("mark oauth_exchange_code consumed: {e}"))?;
        if updated != 1 {
            return Ok(None);
        }
        let user = tx
            .query_row(
                "SELECT user_id, email, display_name, avatar_url, auth_provider, email_verified, created_at
                 FROM link_users WHERE user_id = ?1",
                params![uid],
                |r| {
                    Ok(AuthUserDto::with_profile(
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get::<_, i64>(5)? != 0,
                        r.get(6)?,
                    ))
                },
            )
            .optional()
            .map_err(|e| format!("read user for oauth_exchange_code: {e}"))?;
        tx.commit()
            .map_err(|e| format!("commit consume oauth_exchange_code: {e}"))?;
        Ok(user)
    }

    pub fn prune_expired_oauth_ephemerals(&self, now_epoch: i64) -> Result<usize, String> {
        let cutoff = now_epoch - 60;
        let conn = self.conn.lock();
        let a = conn
            .execute(
                "DELETE FROM oauth_states WHERE expires_at_epoch < ?1",
                params![cutoff],
            )
            .map_err(|e| format!("prune oauth_states: {e}"))?;
        let b = conn
            .execute(
                "DELETE FROM oauth_exchange_codes WHERE expires_at_epoch < ?1",
                params![cutoff],
            )
            .map_err(|e| format!("prune oauth_exchange_codes: {e}"))?;
        Ok(a + b)
    }

    pub fn prune_expired_auth_and_grants(&self, now_epoch: i64) -> Result<usize, String> {
        let cutoff = now_epoch - 60;
        let conn = self.conn.lock();
        let grants = conn
            .execute(
                "DELETE FROM link_oauth_device_grants WHERE expires_at_epoch < ?1",
                params![cutoff],
            )
            .map_err(|e| format!("prune link_oauth_device_grants: {e}"))?;
        let codes = conn
            .execute(
                "DELETE FROM link_oauth_codes WHERE expires_at_epoch < ?1",
                params![cutoff],
            )
            .map_err(|e| format!("prune link_oauth_codes: {e}"))?;
        let sessions = conn
            .execute(
                "DELETE FROM link_auth_sessions
                 WHERE expires_at_epoch < ?1
                   AND (revoked_at IS NOT NULL OR COALESCE(refresh_expires_at_epoch, expires_at_epoch) < ?1)",
                params![cutoff],
            )
            .map_err(|e| format!("prune link_auth_sessions: {e}"))?;
        let host_requests = conn
            .execute(
                "DELETE FROM link_host_requests WHERE expires_at_epoch < ?1",
                params![cutoff],
            )
            .map_err(|e| format!("prune link_host_requests: {e}"))?;
        Ok(grants + codes + sessions + host_requests)
    }

    pub fn issue_session(
        &self,
        user_id: &str,
        dpop_thumbprint: Option<&str>,
        scope: &str,
        ttl_secs: i64,
    ) -> Result<IssuedTokenPair, String> {
        let session_id = format!("ses_{}", Uuid::new_v4().simple());
        let access_token = generate_opaque_token("kvl_at");
        let refresh_token = generate_opaque_token("kvl_rt");
        let access_hash = sha256_b64url(&access_token);
        let refresh_hash = sha256_b64url(&refresh_token);
        let (expires_at, expires_epoch) = future_iso_secs(ttl_secs);
        let (_, refresh_expires_epoch) = future_iso_secs(30 * 24 * 3600);
        let now = now_iso();

        let conn = self.conn.lock();
        conn.execute(
            "INSERT INTO link_auth_sessions (
                session_id, user_id, access_token_hash, refresh_token_hash,
                dpop_thumbprint, scope, expires_at_epoch, refresh_expires_at_epoch, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                session_id,
                user_id,
                access_hash,
                refresh_hash,
                dpop_thumbprint,
                scope,
                expires_epoch,
                refresh_expires_epoch,
                now
            ],
        )
        .map_err(|e| format!("insert session: {e}"))?;

        Ok(IssuedTokenPair {
            access_token,
            refresh_token,
            expires_in: ttl_secs,
            expires_at,
            scope: scope.to_string(),
            token_type: if dpop_thumbprint.is_some() {
                "DPoP".to_string()
            } else {
                "Bearer".to_string()
            },
        })
    }

    pub fn verify_access_token(
        &self,
        access_token: &str,
        now_epoch: i64,
    ) -> Result<Option<AuthenticatedUserSession>, String> {
        let token_hash = sha256_b64url(access_token);
        let conn = self.conn.lock();
        conn.query_row(
            "SELECT s.session_id, s.dpop_thumbprint, s.scope, s.expires_at_epoch,
                    u.user_id, u.email, u.display_name, u.avatar_url, u.auth_provider, u.email_verified, u.created_at
             FROM link_auth_sessions s
             JOIN link_users u ON u.user_id = s.user_id
             WHERE s.access_token_hash = ?1
               AND s.revoked_at IS NULL
               AND s.expires_at_epoch > ?2",
            params![token_hash, now_epoch],
            |r| {
                Ok(AuthenticatedUserSession {
                    session_id: r.get(0)?,
                    dpop_thumbprint: r.get(1)?,
                    scope: r.get(2)?,
                    expires_at_epoch: r.get(3)?,
                    user: AuthUserDto::with_profile(
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                        r.get(7)?,
                        r.get(8)?,
                        r.get::<_, i64>(9)? != 0,
                        r.get(10)?,
                    ),
                })
            },
        )
        .optional()
        .map_err(|e| format!("verify access token: {e}"))
    }

    pub fn exchange_refresh_token(
        &self,
        refresh_token: &str,
        dpop_thumbprint: Option<&str>,
        now_epoch: i64,
    ) -> Result<Option<IssuedTokenPair>, String> {
        let refresh_hash = sha256_b64url(refresh_token);
        let existing: Option<(String, String, Option<String>, String)> = {
            let conn = self.conn.lock();
            conn.query_row(
                "SELECT session_id, user_id, dpop_thumbprint, scope
                 FROM link_auth_sessions
                 WHERE refresh_token_hash = ?1
                   AND revoked_at IS NULL
                   AND refresh_expires_at_epoch > ?2",
                params![refresh_hash, now_epoch],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()
            .map_err(|e| format!("lookup refresh token: {e}"))?
        };
        let Some((old_session_id, user_id, bound_dpop, scope)) = existing else {
            return Ok(None);
        };
        if let Some(expected_jkt) = bound_dpop.as_deref() {
            if dpop_thumbprint != Some(expected_jkt) {
                return Ok(None);
            }
        }
        {
            let conn = self.conn.lock();
            let now = now_iso();
            conn.execute(
                "UPDATE link_auth_sessions SET revoked_at = ?1 WHERE session_id = ?2",
                params![now, old_session_id],
            )
            .map_err(|e| format!("revoke rotated session: {e}"))?;
        }
        let next_dpop = bound_dpop.as_deref().or(dpop_thumbprint);
        self.issue_session(&user_id, next_dpop, &scope, 3600)
            .map(Some)
    }

    pub fn create_pkce_code(
        &self,
        user_id: &str,
        client_id: &str,
        code_challenge: &str,
        code_challenge_method: &str,
        redirect_uri: Option<&str>,
        scope: &str,
    ) -> Result<(String, i64), String> {
        let code = generate_opaque_token("kvl_code");
        let code_hash = sha256_b64url(&code);
        let ttl = 300;
        let (_, expires_epoch) = future_iso_secs(ttl);
        let now = now_iso();

        let conn = self.conn.lock();
        conn.execute(
            "INSERT INTO link_oauth_codes (
                code_hash, user_id, client_id, code_challenge, code_challenge_method,
                redirect_uri, scope, expires_at_epoch, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                code_hash,
                user_id,
                client_id,
                code_challenge,
                code_challenge_method,
                redirect_uri,
                scope,
                expires_epoch,
                now
            ],
        )
        .map_err(|e| format!("insert PKCE code: {e}"))?;
        Ok((code, ttl))
    }

    pub fn consume_pkce_code(
        &self,
        code: &str,
        code_verifier: &str,
        client_id: Option<&str>,
        redirect_uri: Option<&str>,
        now_epoch: i64,
    ) -> Result<Option<(String, String)>, String> {
        let code_hash = sha256_b64url(code);
        let mut conn = self.conn.lock();
        let tx = conn
            .transaction()
            .map_err(|e| format!("begin PKCE consume tx: {e}"))?;
        let row: Option<(String, String, String, String, Option<String>, String)> = tx
            .query_row(
                "SELECT user_id, client_id, code_challenge, code_challenge_method, redirect_uri, scope
                 FROM link_oauth_codes
                 WHERE code_hash = ?1 AND consumed_at IS NULL AND expires_at_epoch > ?2",
                params![code_hash, now_epoch],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                    ))
                },
            )
            .optional()
            .map_err(|e| format!("lookup PKCE code: {e}"))?;
        let Some((user_id, db_client, challenge, method, db_redirect, scope)) = row else {
            return Ok(None);
        };
        if !method.eq_ignore_ascii_case("S256") || !verify_pkce_s256(code_verifier, &challenge) {
            return Ok(None);
        }
        if let Some(cid) = client_id {
            if cid != db_client {
                return Ok(None);
            }
        }
        if db_redirect.is_some() && db_redirect.as_deref() != redirect_uri {
            return Ok(None);
        }
        let now = now_iso();
        let updated = tx
            .execute(
                "UPDATE link_oauth_codes SET consumed_at = ?1 WHERE code_hash = ?2 AND consumed_at IS NULL",
                params![now, code_hash],
            )
            .map_err(|e| format!("mark PKCE code consumed: {e}"))?;
        if updated == 0 {
            return Ok(None);
        }
        tx.commit()
            .map_err(|e| format!("commit PKCE consume: {e}"))?;
        Ok(Some((user_id, scope)))
    }

    pub fn create_device_grant(
        &self,
        client_id: &str,
        scope: &str,
    ) -> Result<(String, String, i64), String> {
        let device_code = generate_opaque_token("kvl_dc");
        let device_code_hash = sha256_b64url(&device_code);
        let ttl = 600;
        let (_, expires_epoch) = future_iso_secs(ttl);
        let now = now_iso();

        let conn = self.conn.lock();
        let mut user_code = generate_user_device_code();
        for _ in 0..5 {
            let clash: Option<String> = conn
                .query_row(
                    "SELECT user_code FROM link_oauth_device_grants WHERE user_code = ?1",
                    params![user_code],
                    |r| r.get(0),
                )
                .optional()
                .map_err(|e| format!("check user_code clash: {e}"))?;
            if clash.is_none() {
                break;
            }
            user_code = generate_user_device_code();
        }

        conn.execute(
            "INSERT INTO link_oauth_device_grants (
                device_code_hash, user_code, client_id, scope, status, expires_at_epoch, created_at
             ) VALUES (?1, ?2, ?3, ?4, 'pending', ?5, ?6)",
            params![
                device_code_hash,
                user_code,
                client_id,
                scope,
                expires_epoch,
                now
            ],
        )
        .map_err(|e| format!("insert device grant: {e}"))?;
        Ok((device_code, user_code, ttl))
    }

    pub fn approve_device_grant(
        &self,
        user_id: &str,
        raw_user_code: &str,
        now_epoch: i64,
    ) -> Result<Option<String>, String> {
        let normalized = normalize_short_code(raw_user_code);
        let now = now_iso();
        let conn = self.conn.lock();
        let updated = conn
            .execute(
                "UPDATE link_oauth_device_grants
                 SET status = 'approved', approved_user_id = ?1, approved_at = ?2
                 WHERE user_code = ?3 AND status = 'pending' AND expires_at_epoch > ?4",
                params![user_id, now, normalized, now_epoch],
            )
            .map_err(|e| format!("approve device grant: {e}"))?;
        if updated > 0 {
            Ok(Some(normalized))
        } else {
            Ok(None)
        }
    }

    pub fn poll_device_grant(
        &self,
        device_code: &str,
        now_epoch: i64,
    ) -> Result<DevicePollOutcome, String> {
        let hash = sha256_b64url(device_code);
        let mut conn = self.conn.lock();
        let tx = conn
            .transaction()
            .map_err(|e| format!("begin device poll tx: {e}"))?;
        let row: Option<(String, Option<String>, String, i64)> = tx
            .query_row(
                "SELECT status, approved_user_id, scope, expires_at_epoch
                 FROM link_oauth_device_grants WHERE device_code_hash = ?1",
                params![hash],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()
            .map_err(|e| format!("query device grant: {e}"))?;
        let Some((status, approved_user_id, scope, expires_epoch)) = row else {
            return Ok(DevicePollOutcome::NotFound);
        };
        if expires_epoch <= now_epoch {
            return Ok(DevicePollOutcome::Expired);
        }
        match status.as_str() {
            "pending" => Ok(DevicePollOutcome::AuthorizationPending),
            "approved" => {
                let Some(uid) = approved_user_id else {
                    return Ok(DevicePollOutcome::NotFound);
                };
                let spent = tx
                    .execute(
                        "UPDATE link_oauth_device_grants
                         SET status = 'consumed'
                         WHERE device_code_hash = ?1 AND status = 'approved'",
                        params![hash],
                    )
                    .map_err(|e| format!("consume device grant: {e}"))?;
                if spent == 0 {
                    return Ok(DevicePollOutcome::NotFound);
                }
                tx.commit()
                    .map_err(|e| format!("commit device grant consume: {e}"))?;
                Ok(DevicePollOutcome::Approved {
                    user_id: uid,
                    scope,
                })
            }
            _ => Ok(DevicePollOutcome::NotFound),
        }
    }

    // -----------------------------------------------------------------------
    // Environment Links, Credentials & Managed Endpoint Allocations
    // -----------------------------------------------------------------------

    #[allow(clippy::too_many_arguments)]
    pub fn upsert_environment_link_and_credential(
        &self,
        user_id: &str,
        environment_id: &str,
        label: &str,
        environment_public_key: &str,
        endpoint: &ManagedEndpointDto,
        notifications_enabled: bool,
        managed_tunnels_enabled: bool,
        hold_webhooks_while_offline: bool,
        descriptor: &serde_json::Value,
        device_id: Option<&str>,
        has_challenge: bool,
    ) -> Result<Result<(String, Option<String>), &'static str>, String> {
        self.upsert_environment_link_and_credential_inner(
            user_id,
            environment_id,
            label,
            environment_public_key,
            endpoint,
            notifications_enabled,
            managed_tunnels_enabled,
            hold_webhooks_while_offline,
            descriptor,
            device_id,
            has_challenge,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn claim_host_request_and_upsert_environment_link(
        &self,
        request_id: &str,
        host_key_thumbprint: &str,
        now_epoch: i64,
        user_id: &str,
        environment_id: &str,
        label: &str,
        environment_public_key: &str,
        endpoint: &ManagedEndpointDto,
        notifications_enabled: bool,
        managed_tunnels_enabled: bool,
        hold_webhooks_while_offline: bool,
        descriptor: &serde_json::Value,
        device_id: Option<&str>,
    ) -> Result<Result<(String, Option<String>), &'static str>, String> {
        self.upsert_environment_link_and_credential_inner(
            user_id,
            environment_id,
            label,
            environment_public_key,
            endpoint,
            notifications_enabled,
            managed_tunnels_enabled,
            hold_webhooks_while_offline,
            descriptor,
            device_id,
            true,
            Some((request_id, host_key_thumbprint, now_epoch)),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn upsert_environment_link_and_credential_inner(
        &self,
        user_id: &str,
        environment_id: &str,
        label: &str,
        environment_public_key: &str,
        endpoint: &ManagedEndpointDto,
        notifications_enabled: bool,
        managed_tunnels_enabled: bool,
        hold_webhooks_while_offline: bool,
        descriptor: &serde_json::Value,
        device_id: Option<&str>,
        has_challenge: bool,
        claim_host_request: Option<(&str, &str, i64)>,
    ) -> Result<Result<(String, Option<String>), &'static str>, String> {
        let mut conn = self.conn.lock();
        let tx = conn
            .transaction()
            .map_err(|e| format!("begin link upsert tx: {e}"))?;

        let now = now_iso();
        let now_epoch = now_epoch_secs();

        // Check if another user actively owns this environment_id.
        let other_owner: Option<(String, String)> = tx
            .query_row(
                "SELECT user_id, environment_public_key FROM link_environment_links
                 WHERE environment_id = ?1 AND user_id != ?2 AND revoked_at IS NULL LIMIT 1",
                params![environment_id, user_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(|e| format!("check other environment owner: {e}"))?;
        let previous_owner_user_id = if let Some((old_user_id, old_pub_key)) = other_owner {
            if !has_challenge || old_pub_key.trim() != environment_public_key.trim() {
                return Ok(Err("account_mismatch"));
            }
            // Cryptographic ownership transfer: the physical host signed a fresh proof
            // bound to the new user_id using its Ed25519 environment_signing_key.
            tx.execute(
                "UPDATE link_environment_links
                 SET revoked_at = ?1, updated_at = ?1
                 WHERE environment_id = ?2 AND user_id != ?3 AND revoked_at IS NULL",
                params![now, environment_id, user_id],
            )
            .map_err(|e| format!("revoke previous owner environment link: {e}"))?;
            tx.execute(
                "UPDATE link_environment_credentials
                 SET revoked_at = ?1, updated_at = ?1
                 WHERE environment_id = ?2 AND revoked_at IS NULL",
                params![now, environment_id],
            )
            .map_err(|e| format!("revoke previous owner credentials: {e}"))?;
            tx.execute(
                "DELETE FROM link_managed_endpoint_allocations
                 WHERE user_id != ?1 AND environment_id = ?2",
                params![user_id, environment_id],
            )
            .map_err(|e| format!("delete previous owner endpoint allocation: {e}"))?;
            tx.execute(
                "DELETE FROM link_agent_activity_rows WHERE environment_id = ?1",
                params![environment_id],
            )
            .map_err(|e| format!("delete previous owner activity rows: {e}"))?;
            tx.execute(
                "DELETE FROM link_held_webhooks WHERE environment_id = ?1",
                params![environment_id],
            )
            .map_err(|e| format!("delete previous owner held webhooks: {e}"))?;
            Some(old_user_id)
        } else {
            None
        };

        // Check if same user has an active link with a different key.
        let existing_key: Option<String> = tx
            .query_row(
                "SELECT environment_public_key FROM link_environment_links
                 WHERE user_id = ?1 AND environment_id = ?2 AND revoked_at IS NULL",
                params![user_id, environment_id],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| format!("check existing link key: {e}"))?;
        if let Some(prev_key) = existing_key {
            if prev_key.trim() != environment_public_key.trim() {
                return Ok(Err("environment_key_mismatch"));
            }
        }

        // If this link is claiming an approved host request, spend it atomically inside
        // the same transaction so a failed link never permanently burns the approval.
        if let Some((request_id, host_key_thumbprint, claim_now_epoch)) = claim_host_request {
            let updated = tx
                .execute(
                    "UPDATE link_host_requests
                     SET status = 'linked', last_seen_at = ?1
                     WHERE request_id = ?2
                       AND environment_id = ?3
                       AND host_key_thumbprint = ?4
                       AND status = 'approved'
                       AND approver_user_id = ?5
                       AND expires_at_epoch > ?6",
                    params![
                        now,
                        request_id,
                        environment_id,
                        host_key_thumbprint,
                        user_id,
                        claim_now_epoch
                    ],
                )
                .map_err(|e| format!("spend approved host request: {e}"))?;
            if updated == 0 {
                return Ok(Err("host_request_already_consumed"));
            }
        }

        let descriptor_json =
            serde_json::to_string(descriptor).map_err(|e| format!("serialize descriptor: {e}"))?;

        tx.execute(
            "INSERT INTO link_environment_links (
                user_id, environment_id, environment_label, environment_public_key,
                endpoint_http_base_url, endpoint_ws_base_url, endpoint_provider_kind,
                notifications_enabled, managed_tunnels_enabled, hold_webhooks_while_offline,
                cached_descriptor_json, created_by_device_id, revoked_at, created_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, NULL, ?13, ?13)
             ON CONFLICT (user_id, environment_id) DO UPDATE SET
                environment_label = excluded.environment_label,
                environment_public_key = excluded.environment_public_key,
                endpoint_http_base_url = excluded.endpoint_http_base_url,
                endpoint_ws_base_url = excluded.endpoint_ws_base_url,
                endpoint_provider_kind = excluded.endpoint_provider_kind,
                notifications_enabled = excluded.notifications_enabled,
                managed_tunnels_enabled = excluded.managed_tunnels_enabled,
                hold_webhooks_while_offline = excluded.hold_webhooks_while_offline,
                cached_descriptor_json = excluded.cached_descriptor_json,
                created_by_device_id = COALESCE(excluded.created_by_device_id, link_environment_links.created_by_device_id),
                created_at = CASE WHEN link_environment_links.revoked_at IS NOT NULL
                                  THEN excluded.created_at ELSE link_environment_links.created_at END,
                revoked_at = NULL,
                updated_at = excluded.updated_at",
            params![
                user_id,
                environment_id,
                label,
                environment_public_key,
                endpoint.http_base_url,
                endpoint.ws_base_url,
                endpoint.provider_kind,
                i64::from(notifications_enabled),
                i64::from(managed_tunnels_enabled),
                i64::from(hold_webhooks_while_offline),
                descriptor_json,
                device_id,
                now
            ],
        )
        .map_err(|e| format!("upsert environment link: {e}"))?;

        // Reserve or refresh managed endpoint allocation while preserving optimistic generation.
        let tunnel_name = format!("kvl-{}", &sha256_b64url(environment_id)[..16]);
        tx.execute(
            "INSERT INTO link_managed_endpoint_allocations (
                user_id, environment_id, tunnel_name, created_at, created_epoch, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?4)
             ON CONFLICT (user_id, environment_id) DO UPDATE SET
                updated_at = excluded.updated_at",
            params![user_id, environment_id, tunnel_name, now, now_epoch],
        )
        .map_err(|e| format!("reserve managed endpoint allocation: {e}"))?;

        // Rotate previous active credentials for this environment and mint a fresh one.
        tx.execute(
            "UPDATE link_environment_credentials
             SET revoked_at = ?1, updated_at = ?1
             WHERE environment_id = ?2 AND revoked_at IS NULL",
            params![now, environment_id],
        )
        .map_err(|e| format!("revoke old environment credentials: {e}"))?;

        let raw_credential = generate_opaque_token("kvl_env");
        let cred_hash = sha256_b64url(&raw_credential);
        let cred_id = format!("ec_{}", Uuid::new_v4().simple());
        tx.execute(
            "INSERT INTO link_environment_credentials (
                credential_id, environment_id, environment_public_key, credential_hash, created_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?5)",
            params![
                cred_id,
                environment_id,
                environment_public_key,
                cred_hash,
                now
            ],
        )
        .map_err(|e| format!("insert environment credential: {e}"))?;

        tx.commit()
            .map_err(|e| format!("commit link upsert: {e}"))?;
        Ok(Ok((raw_credential, previous_owner_user_id)))
    }

    pub fn verify_environment_credential(
        &self,
        raw_credential: &str,
    ) -> Result<Option<VerifiedEnvironmentCredential>, String> {
        let cred_hash = sha256_b64url(raw_credential);
        let conn = self.conn.lock();
        conn.query_row(
            "SELECT c.credential_id, c.environment_id, c.environment_public_key, l.user_id
             FROM link_environment_credentials c
             JOIN link_environment_links l
               ON l.environment_id = c.environment_id
              AND l.environment_public_key = c.environment_public_key
              AND l.revoked_at IS NULL
             WHERE c.credential_hash = ?1 AND c.revoked_at IS NULL
             LIMIT 1",
            params![cred_hash],
            |r| {
                Ok(VerifiedEnvironmentCredential {
                    credential_id: r.get(0)?,
                    environment_id: r.get(1)?,
                    environment_public_key: r.get(2)?,
                    user_id: r.get(3)?,
                })
            },
        )
        .optional()
        .map_err(|e| format!("verify environment credential: {e}"))
    }

    pub fn get_environment_link_for_user(
        &self,
        user_id: &str,
        environment_id: &str,
    ) -> Result<Option<StoredEnvironmentLink>, String> {
        let conn = self.conn.lock();
        conn.query_row(
            "SELECT l.user_id, l.environment_id, l.environment_label, l.environment_public_key,
                    l.endpoint_http_base_url, l.endpoint_ws_base_url, l.endpoint_provider_kind,
                    l.notifications_enabled, l.managed_tunnels_enabled, l.hold_webhooks_while_offline,
                    l.cached_descriptor_json, l.created_at,
                    COALESCE(a.generation, 0), a.ready_at, a.tunnel_released_at
             FROM link_environment_links l
             LEFT JOIN link_managed_endpoint_allocations a
               ON a.user_id = l.user_id AND a.environment_id = l.environment_id
             WHERE l.user_id = ?1 AND l.environment_id = ?2 AND l.revoked_at IS NULL",
            params![user_id, environment_id],
            map_stored_link_row,
        )
        .optional()
        .map_err(|e| format!("get environment link for user: {e}"))
    }

    pub fn get_active_link_by_environment(
        &self,
        environment_id: &str,
    ) -> Result<Option<StoredEnvironmentLink>, String> {
        let conn = self.conn.lock();
        conn.query_row(
            "SELECT l.user_id, l.environment_id, l.environment_label, l.environment_public_key,
                    l.endpoint_http_base_url, l.endpoint_ws_base_url, l.endpoint_provider_kind,
                    l.notifications_enabled, l.managed_tunnels_enabled, l.hold_webhooks_while_offline,
                    l.cached_descriptor_json, l.created_at,
                    COALESCE(a.generation, 0), a.ready_at, a.tunnel_released_at
             FROM link_environment_links l
             LEFT JOIN link_managed_endpoint_allocations a
               ON a.user_id = l.user_id AND a.environment_id = l.environment_id
             WHERE l.environment_id = ?1 AND l.revoked_at IS NULL
             LIMIT 1",
            params![environment_id],
            map_stored_link_row,
        )
        .optional()
        .map_err(|e| format!("get active link by environment: {e}"))
    }

    pub fn list_environments_for_user(
        &self,
        user_id: &str,
    ) -> Result<Vec<StoredEnvironmentLink>, String> {
        let conn = self.conn.lock();
        let mut stmt = conn
            .prepare(
                "SELECT l.user_id, l.environment_id, l.environment_label, l.environment_public_key,
                        l.endpoint_http_base_url, l.endpoint_ws_base_url, l.endpoint_provider_kind,
                        l.notifications_enabled, l.managed_tunnels_enabled, l.hold_webhooks_while_offline,
                        l.cached_descriptor_json, l.created_at,
                        COALESCE(a.generation, 0), a.ready_at, a.tunnel_released_at
                 FROM link_environment_links l
                 LEFT JOIN link_managed_endpoint_allocations a
                   ON a.user_id = l.user_id AND a.environment_id = l.environment_id
                 WHERE l.user_id = ?1 AND l.revoked_at IS NULL
                 ORDER BY l.created_at ASC",
            )
            .map_err(|e| format!("prepare list environments: {e}"))?;
        let rows = stmt
            .query_map(params![user_id], map_stored_link_row)
            .map_err(|e| format!("query list environments: {e}"))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| format!("read environment row: {e}"))?);
        }
        Ok(out)
    }

    // A sweep checks all registered phones at once. Do not join allocations
    // or parse cached host descriptors for each notification route.
    pub(crate) fn notification_links(
        &self,
    ) -> Result<HashMap<(String, String), NotificationLink>, String> {
        let conn = self.conn.lock();
        let mut stmt = conn
            .prepare(
                "SELECT user_id, environment_id, environment_public_key, created_at
             FROM link_environment_links
             WHERE revoked_at IS NULL AND notifications_enabled != 0",
            )
            .map_err(|e| format!("prepare notification links: {e}"))?;
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    (row.get(0)?, row.get(1)?),
                    NotificationLink {
                        environment_public_key: row.get(2)?,
                        linked_at: row.get(3)?,
                    },
                ))
            })
            .map_err(|e| format!("query notification links: {e}"))?;
        rows.collect::<rusqlite::Result<_>>()
            .map_err(|e| format!("read notification links: {e}"))
    }

    pub fn update_cached_descriptor(
        &self,
        link: &StoredEnvironmentLink,
        descriptor: &serde_json::Value,
    ) -> Result<(), String> {
        let encoded =
            serde_json::to_string(descriptor).map_err(|e| format!("encode descriptor: {e}"))?;
        let descriptor_label = descriptor
            .get("label")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let now = now_iso();
        let conn = self.conn.lock();
        conn.execute(
            "UPDATE link_environment_links
             SET cached_descriptor_json = ?1,
                 environment_label = COALESCE(?2, environment_label),
                 updated_at = ?3
             WHERE environment_id = ?4 AND user_id = ?5 AND environment_public_key = ?6
               AND revoked_at IS NULL AND EXISTS (
                 SELECT 1 FROM link_managed_endpoint_allocations
                 WHERE environment_id = ?4 AND user_id = ?5 AND generation = ?7
                   AND ready_at = ?8 AND disconnected_at IS NULL
             )",
            params![
                encoded,
                descriptor_label,
                now,
                link.environment_id,
                link.user_id,
                link.environment_public_key,
                link.generation,
                link.ready_at
            ],
        )
        .map_err(|e| format!("update cached descriptor: {e}"))?;
        Ok(())
    }

    pub fn update_environment_preferences(
        &self,
        environment_id: &str,
        user_id: Option<&str>,
        hold_webhooks: Option<bool>,
        notifications: Option<bool>,
        label: Option<&str>,
    ) -> Result<Option<(bool, bool, String)>, String> {
        let mut conn = self.conn.lock();
        let tx = conn
            .transaction()
            .map_err(|e| format!("begin prefs tx: {e}"))?;
        let current: Option<(String, i64, i64, String, Option<String>)> = if let Some(uid) = user_id
        {
            tx.query_row(
                "SELECT user_id, hold_webhooks_while_offline, notifications_enabled, environment_label, cached_descriptor_json
                 FROM link_environment_links
                 WHERE user_id = ?1 AND environment_id = ?2 AND revoked_at IS NULL",
                params![uid, environment_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()
            .map_err(|e| format!("read link prefs: {e}"))?
        } else {
            tx.query_row(
                "SELECT user_id, hold_webhooks_while_offline, notifications_enabled, environment_label, cached_descriptor_json
                 FROM link_environment_links
                 WHERE environment_id = ?1 AND revoked_at IS NULL LIMIT 1",
                params![environment_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()
            .map_err(|e| format!("read link prefs: {e}"))?
        };
        let Some((uid, cur_hold, cur_notif, cur_label, cached_descriptor_json)) = current else {
            return Ok(None);
        };
        let next_hold = hold_webhooks.unwrap_or(cur_hold != 0);
        let next_notif = notifications.unwrap_or(cur_notif != 0);
        let next_label = match label {
            Some(raw) => {
                let trimmed = raw.trim();
                if !trimmed.is_empty() {
                    trimmed.to_owned()
                } else {
                    cached_descriptor_json
                        .as_deref()
                        .and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok())
                        .and_then(|v| {
                            v.get("label")
                                .and_then(|l| l.as_str())
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(ToOwned::to_owned)
                        })
                        .unwrap_or_else(|| cur_label.clone())
                }
            }
            None => cur_label.clone(),
        };
        let next_descriptor_json = if next_label != cur_label {
            cached_descriptor_json.as_deref().and_then(|raw| {
                let mut val: serde_json::Value = serde_json::from_str(raw).ok()?;
                if let Some(obj) = val.as_object_mut() {
                    obj.insert(
                        "label".to_string(),
                        serde_json::Value::String(next_label.clone()),
                    );
                    serde_json::to_string(&val).ok()
                } else {
                    None
                }
            })
        } else {
            None
        };
        let now = now_iso();
        tx.execute(
            "UPDATE link_environment_links
             SET hold_webhooks_while_offline = ?1,
                 notifications_enabled = ?2,
                 environment_label = ?3,
                 cached_descriptor_json = COALESCE(?4, cached_descriptor_json),
                 updated_at = ?5
             WHERE user_id = ?6 AND environment_id = ?7",
            params![
                i64::from(next_hold),
                i64::from(next_notif),
                next_label,
                next_descriptor_json,
                now,
                uid,
                environment_id
            ],
        )
        .map_err(|e| format!("update link prefs: {e}"))?;
        tx.commit().map_err(|e| format!("commit link prefs: {e}"))?;
        Ok(Some((next_hold, next_notif, next_label)))
    }

    fn unlink_environment_in_tx(
        tx: &rusqlite::Transaction<'_>,
        user_id: &str,
        environment_id: &str,
        now: &str,
    ) -> Result<bool, String> {
        let changed = tx
            .execute(
                "UPDATE link_environment_links
                 SET revoked_at = ?1, updated_at = ?1
                 WHERE user_id = ?2 AND environment_id = ?3 AND revoked_at IS NULL",
                params![now, user_id, environment_id],
            )
            .map_err(|e| format!("revoke environment link: {e}"))?;
        if changed > 0 {
            tx.execute(
                "UPDATE link_environment_credentials
                 SET revoked_at = ?1, updated_at = ?1
                 WHERE environment_id = ?2 AND revoked_at IS NULL",
                params![now, environment_id],
            )
            .map_err(|e| format!("revoke environment credentials: {e}"))?;
            tx.execute(
                "DELETE FROM link_managed_endpoint_allocations
                 WHERE user_id = ?1 AND environment_id = ?2",
                params![user_id, environment_id],
            )
            .map_err(|e| format!("delete endpoint allocation: {e}"))?;
            tx.execute(
                "DELETE FROM link_agent_activity_rows WHERE environment_id = ?1",
                params![environment_id],
            )
            .map_err(|e| format!("delete activity rows: {e}"))?;
            tx.execute(
                "DELETE FROM link_held_webhooks WHERE environment_id = ?1",
                params![environment_id],
            )
            .map_err(|e| format!("delete held webhooks: {e}"))?;
        }
        Ok(changed > 0)
    }

    pub fn unlink_environment(&self, user_id: &str, environment_id: &str) -> Result<bool, String> {
        let mut conn = self.conn.lock();
        let tx = conn
            .transaction()
            .map_err(|e| format!("begin unlink tx: {e}"))?;
        let now = now_iso();
        let changed = Self::unlink_environment_in_tx(&tx, user_id, environment_id, &now)?;
        tx.commit().map_err(|e| format!("commit unlink: {e}"))?;
        Ok(changed)
    }

    pub fn unlink_environment_by_host(
        &self,
        environment_id: &str,
        credential_id: &str,
    ) -> Result<Option<String>, String> {
        let mut conn = self.conn.lock();
        let tx = conn
            .transaction()
            .map_err(|e| format!("begin host self-unlink tx: {e}"))?;
        let owner: Option<String> = tx
            .query_row(
                "SELECT l.user_id
                 FROM link_environment_links l
                 JOIN link_environment_credentials c
                   ON c.environment_id = l.environment_id
                  AND c.environment_public_key = l.environment_public_key
                 WHERE l.environment_id = ?1
                   AND l.revoked_at IS NULL
                   AND c.credential_id = ?2
                   AND c.revoked_at IS NULL
                 LIMIT 1",
                params![environment_id, credential_id],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| format!("lookup active environment owner: {e}"))?;
        let Some(user_id) = owner else {
            return Ok(None);
        };
        let now = now_iso();
        let changed = Self::unlink_environment_in_tx(&tx, &user_id, environment_id, &now)?;
        tx.commit()
            .map_err(|e| format!("commit host self-unlink: {e}"))?;
        Ok(changed.then_some(user_id))
    }

    /// After WebSocket upgrade, atomically recheck the exact authorization and
    /// advance the generation. A failed upgrade must leave a live tunnel intact.
    pub fn claim_tunnel_connect_generation(
        &self,
        cred: &VerifiedEnvironmentCredential,
        update_restart: bool,
    ) -> Result<Option<i64>, String> {
        let now = now_iso();
        let now_epoch = now_epoch_secs();
        let restart_until = update_restart.then_some(now_epoch + 60);
        // Linking reserves the allocation. Unlinking deletes it and revokes
        // the credential, so an old socket cannot recreate it after unlink.
        let conn = self.conn.lock();
        let mut claim = conn
            .prepare_cached(
                "UPDATE link_managed_endpoint_allocations
             SET ready_at = ?1, disconnected_at = NULL, disconnected_epoch = NULL,
                 update_restart_until_epoch = ?2, generation = generation + 1,
                 tunnel_released_at = NULL, updated_at = ?1
             WHERE user_id = ?3 AND environment_id = ?4 AND EXISTS (
                 SELECT 1 FROM link_environment_credentials c JOIN link_environment_links l
                   ON l.environment_id = c.environment_id
                  AND l.environment_public_key = c.environment_public_key
                 WHERE l.user_id = ?3 AND l.environment_id = ?4 AND c.credential_id = ?5
                   AND c.revoked_at IS NULL AND l.revoked_at IS NULL
             ) RETURNING generation",
            )
            .map_err(|e| format!("prepare tunnel claim: {e}"))?;
        claim
            .query_row(
                params![
                    now,
                    restart_until,
                    cred.user_id,
                    cred.environment_id,
                    cred.credential_id
                ],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| format!("claim tunnel generation: {e}"))
    }

    /// Records tunnel disconnect ONLY if `generation` matches (optimistic lock prevents stale socket teardown
    /// from clobbering a newly reconnected tunnel!).
    pub fn mark_tunnel_disconnected_if_generation(
        &self,
        user_id: &str,
        environment_id: &str,
        expected_generation: i64,
    ) -> Result<bool, String> {
        let now = now_iso();
        let now_epoch = now_epoch_secs();
        let conn = self.conn.lock();
        let changed = conn
            .execute(
                "UPDATE link_managed_endpoint_allocations
                 SET disconnected_at = ?1, disconnected_epoch = ?2, updated_at = ?1
                 WHERE user_id = ?3 AND environment_id = ?4 AND generation = ?5",
                params![now, now_epoch, user_id, environment_id, expected_generation],
            )
            .map_err(|e| format!("mark tunnel disconnected: {e}"))?;
        Ok(changed > 0)
    }

    /// Select and release at most 250 allocations in the same SQLite write.
    /// A concurrent reconnect either clears eligibility first or claims a
    /// newer generation afterwards. Neither can release a live tunnel.
    pub fn reap_idle_tunnels(
        &self,
        now_epoch: i64,
        idle_grace_secs: i64,
        never_connected_grace_secs: i64,
    ) -> Result<usize, String> {
        self.conn
            .lock()
            .execute(
                "UPDATE link_managed_endpoint_allocations
             SET tunnel_released_at = ?1, generation = generation + 1, updated_at = ?1
             WHERE rowid IN (
                 SELECT rowid FROM link_managed_endpoint_allocations
                 WHERE tunnel_released_at IS NULL
                   AND disconnected_epoch <= ?2
                   AND (update_restart_until_epoch IS NULL OR update_restart_until_epoch <= ?3)
                 UNION ALL
                 SELECT rowid FROM link_managed_endpoint_allocations
                 WHERE tunnel_released_at IS NULL AND ready_at IS NULL AND created_epoch <= ?4
                 LIMIT 250
             )",
                params![
                    now_iso(),
                    now_epoch - idle_grace_secs,
                    now_epoch,
                    now_epoch - never_connected_grace_secs
                ],
            )
            .map_err(|e| format!("reap idle allocations: {e}"))
    }

    // -----------------------------------------------------------------------
    // Unattended Host Requests (`kivio link --for <email>`)
    // -----------------------------------------------------------------------

    pub fn create_or_reuse_host_request(
        &self,
        environment_id: &str,
        environment_public_key: &str,
        host_key_thumbprint: &str,
        address_digest: &str,
        managed_tunnels_enabled: bool,
        reported: &HostRequestReportedDto,
    ) -> Result<HostRequestCreateOutcome, String> {
        let mut conn = self.conn.lock();
        let tx = conn
            .transaction()
            .map_err(|e| format!("begin host request create tx: {e}"))?;
        let now = now_iso();
        let now_epoch = now_epoch_secs();

        // Mark expired active rows for this key as expired.
        tx.execute(
            "UPDATE link_host_requests
             SET status = 'expired'
             WHERE environment_id = ?1
               AND host_key_thumbprint = ?2
               AND status IN ('pending', 'approved')
               AND expires_at_epoch <= ?3",
            params![environment_id, host_key_thumbprint, now_epoch],
        )
        .map_err(|e| format!("expire stale host requests: {e}"))?;

        // Reuse identical live request if present.
        let existing = tx
            .query_row(
                "SELECT request_id, environment_id, environment_public_key, host_key_thumbprint,
                        address_digest, managed_tunnels_enabled, reported_json, status,
                        approver_user_id, created_at, last_seen_at, expires_at, expires_at_epoch, decided_at
                 FROM link_host_requests
                 WHERE environment_id = ?1
                   AND host_key_thumbprint = ?2
                   AND status IN ('pending', 'approved')
                   AND expires_at_epoch > ?3
                 LIMIT 1",
                params![environment_id, host_key_thumbprint, now_epoch],
                map_host_request_row,
            )
            .optional()
            .map_err(|e| format!("lookup live host request: {e}"))?;

        if let Some(mut cur) = existing {
            if cur.address_digest == address_digest
                && cur.managed_tunnels_enabled == managed_tunnels_enabled
            {
                tx.execute(
                    "UPDATE link_host_requests SET last_seen_at = ?1 WHERE request_id = ?2",
                    params![now, cur.request_id],
                )
                .map_err(|e| format!("touch reused host request: {e}"))?;
                cur.last_seen_at = now;
                tx.commit()
                    .map_err(|e| format!("commit reused host request: {e}"))?;
                return Ok(HostRequestCreateOutcome::Reused(cur));
            }
        }

        // Enforce max 10 pending requests per recipient address digest.
        let pending_count: i64 = tx
            .query_row(
                "SELECT COUNT(*) FROM link_host_requests
                 WHERE address_digest = ?1
                   AND status = 'pending'
                   AND expires_at_epoch > ?2
                   AND NOT (environment_id = ?3 AND host_key_thumbprint = ?4)",
                params![
                    address_digest,
                    now_epoch,
                    environment_id,
                    host_key_thumbprint
                ],
                |r| r.get(0),
            )
            .map_err(|e| format!("count pending host requests: {e}"))?;
        if pending_count >= MAX_PENDING_HOST_REQUESTS_PER_EMAIL {
            return Ok(HostRequestCreateOutcome::RateLimited);
        }

        // Cancel previous active requests for this host key when target email/capabilities changed.
        tx.execute(
            "UPDATE link_host_requests
             SET status = 'cancelled', decided_at = ?1
             WHERE environment_id = ?2
               AND host_key_thumbprint = ?3
               AND status IN ('pending', 'approved')",
            params![now, environment_id, host_key_thumbprint],
        )
        .map_err(|e| format!("cancel superseded host requests: {e}"))?;

        let request_id = generate_short_id("hr");
        let (expires_at, expires_epoch) = future_iso_secs(HOST_REQUEST_LIFETIME_SECS);
        let reported_json =
            serde_json::to_string(reported).map_err(|e| format!("encode reported: {e}"))?;

        tx.execute(
            "INSERT INTO link_host_requests (
                request_id, environment_id, environment_public_key, host_key_thumbprint,
                address_digest, managed_tunnels_enabled, reported_json, status,
                approver_user_id, created_at, last_seen_at, expires_at, expires_at_epoch, decided_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'pending', NULL, ?8, ?8, ?9, ?10, NULL)",
            params![
                request_id,
                environment_id,
                environment_public_key,
                host_key_thumbprint,
                address_digest,
                i64::from(managed_tunnels_enabled),
                reported_json,
                now,
                expires_at,
                expires_epoch
            ],
        )
        .map_err(|e| format!("insert host request: {e}"))?;

        let created = StoredHostRequestRow {
            request_id,
            environment_id: environment_id.to_string(),
            environment_public_key: environment_public_key.to_string(),
            host_key_thumbprint: host_key_thumbprint.to_string(),
            address_digest: address_digest.to_string(),
            managed_tunnels_enabled,
            reported: reported.clone(),
            status: "pending".to_string(),
            approver_user_id: None,
            created_at: now.clone(),
            last_seen_at: now,
            expires_at,
            expires_at_epoch: expires_epoch,
            decided_at: None,
        };
        tx.commit()
            .map_err(|e| format!("commit created host request: {e}"))?;
        Ok(HostRequestCreateOutcome::Created(created))
    }

    pub fn get_host_request(
        &self,
        request_id: &str,
    ) -> Result<Option<StoredHostRequestRow>, String> {
        let conn = self.conn.lock();
        conn.query_row(
            "SELECT request_id, environment_id, environment_public_key, host_key_thumbprint,
                    address_digest, managed_tunnels_enabled, reported_json, status,
                    approver_user_id, created_at, last_seen_at, expires_at, expires_at_epoch, decided_at
             FROM link_host_requests WHERE request_id = ?1",
            params![request_id],
            map_host_request_row,
        )
        .optional()
        .map_err(|e| format!("get host request: {e}"))
    }

    pub fn touch_host_request(&self, request_id: &str) -> Result<(), String> {
        let now = now_iso();
        let conn = self.conn.lock();
        conn.execute(
            "UPDATE link_host_requests SET last_seen_at = ?1 WHERE request_id = ?2",
            params![now, request_id],
        )
        .map_err(|e| format!("touch host request: {e}"))?;
        Ok(())
    }

    pub fn list_active_host_requests_for_digest(
        &self,
        address_digest: &str,
        now_epoch: i64,
    ) -> Result<Vec<StoredHostRequestRow>, String> {
        let conn = self.conn.lock();
        let mut stmt = conn
            .prepare(
                "SELECT request_id, environment_id, environment_public_key, host_key_thumbprint,
                        address_digest, managed_tunnels_enabled, reported_json, status,
                        approver_user_id, created_at, last_seen_at, expires_at, expires_at_epoch, decided_at
                 FROM link_host_requests
                 WHERE address_digest = ?1
                   AND status IN ('pending', 'approved')
                   AND expires_at_epoch > ?2
                 ORDER BY created_at DESC
                 LIMIT 100",
            )
            .map_err(|e| format!("prepare list host requests: {e}"))?;
        let rows = stmt
            .query_map(params![address_digest, now_epoch], map_host_request_row)
            .map_err(|e| format!("query list host requests: {e}"))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| format!("read host request row: {e}"))?);
        }
        Ok(out)
    }

    pub fn approve_host_request(
        &self,
        request_id: &str,
        approver_user_id: &str,
        address_digest: &str,
        expected_thumbprint: Option<&str>,
        expected_code: Option<&str>,
        now_epoch: i64,
    ) -> Result<Result<StoredHostRequestRow, &'static str>, String> {
        let mut conn = self.conn.lock();
        let tx = conn
            .transaction()
            .map_err(|e| format!("begin approve host request tx: {e}"))?;
        let row = tx
            .query_row(
                "SELECT request_id, environment_id, environment_public_key, host_key_thumbprint,
                        address_digest, managed_tunnels_enabled, reported_json, status,
                        approver_user_id, created_at, last_seen_at, expires_at, expires_at_epoch, decided_at
                 FROM link_host_requests WHERE request_id = ?1",
                params![request_id],
                map_host_request_row,
            )
            .optional()
            .map_err(|e| format!("read host request for approve: {e}"))?;
        let Some(row) = row else {
            return Ok(Err("not_found"));
        };
        if row.address_digest != address_digest {
            return Ok(Err("not_found"));
        }
        if let Some(tp) = expected_thumbprint.map(str::trim).filter(|s| !s.is_empty()) {
            if tp != row.host_key_thumbprint {
                return Ok(Err("key_mismatch"));
            }
        }
        if let Some(code) = expected_code.map(str::trim).filter(|s| !s.is_empty()) {
            let actual_code =
                host_request_verification_code(&row.request_id, &row.host_key_thumbprint);
            if normalize_short_code(code) != actual_code {
                return Ok(Err("code_mismatch"));
            }
        }
        let eff = row.effective_status(now_epoch);
        if eff != "pending" {
            return Ok(Err("conflict"));
        }

        let now = now_iso();
        let (next_expires_at, next_expires_epoch) = future_iso_secs(HOST_REQUEST_LIFETIME_SECS);
        let updated = tx
            .execute(
                "UPDATE link_host_requests
                 SET status = 'approved',
                     approver_user_id = ?1,
                     decided_at = ?2,
                     expires_at = ?3,
                     expires_at_epoch = ?4
                 WHERE request_id = ?5 AND status = 'pending' AND expires_at_epoch > ?6",
                params![
                    approver_user_id,
                    now,
                    next_expires_at,
                    next_expires_epoch,
                    request_id,
                    now_epoch
                ],
            )
            .map_err(|e| format!("update approved host request: {e}"))?;
        if updated == 0 {
            return Ok(Err("conflict"));
        }
        let refreshed = tx
            .query_row(
                "SELECT request_id, environment_id, environment_public_key, host_key_thumbprint,
                        address_digest, managed_tunnels_enabled, reported_json, status,
                        approver_user_id, created_at, last_seen_at, expires_at, expires_at_epoch, decided_at
                 FROM link_host_requests WHERE request_id = ?1",
                params![request_id],
                map_host_request_row,
            )
            .map_err(|e| format!("reload approved host request: {e}"))?;
        tx.commit()
            .map_err(|e| format!("commit approve host request: {e}"))?;
        Ok(Ok(refreshed))
    }

    pub fn reject_host_request(
        &self,
        request_id: &str,
        address_digest: &str,
        now_epoch: i64,
    ) -> Result<Result<StoredHostRequestRow, &'static str>, String> {
        let mut conn = self.conn.lock();
        let tx = conn
            .transaction()
            .map_err(|e| format!("begin reject host request tx: {e}"))?;
        let row = tx
            .query_row(
                "SELECT request_id, environment_id, environment_public_key, host_key_thumbprint,
                        address_digest, managed_tunnels_enabled, reported_json, status,
                        approver_user_id, created_at, last_seen_at, expires_at, expires_at_epoch, decided_at
                 FROM link_host_requests WHERE request_id = ?1",
                params![request_id],
                map_host_request_row,
            )
            .optional()
            .map_err(|e| format!("read host request for reject: {e}"))?;
        let Some(row) = row else {
            return Ok(Err("not_found"));
        };
        if row.address_digest != address_digest {
            return Ok(Err("not_found"));
        }
        let eff = row.effective_status(now_epoch);
        if eff != "pending" && eff != "approved" {
            return Ok(Err("conflict"));
        }
        let now = now_iso();
        let updated = tx
            .execute(
                "UPDATE link_host_requests
                 SET status = 'rejected', decided_at = ?1
                 WHERE request_id = ?2 AND status IN ('pending', 'approved') AND expires_at_epoch > ?3",
                params![now, request_id, now_epoch],
            )
            .map_err(|e| format!("reject host request: {e}"))?;
        if updated == 0 {
            return Ok(Err("conflict"));
        }
        let refreshed = tx
            .query_row(
                "SELECT request_id, environment_id, environment_public_key, host_key_thumbprint,
                        address_digest, managed_tunnels_enabled, reported_json, status,
                        approver_user_id, created_at, last_seen_at, expires_at, expires_at_epoch, decided_at
                 FROM link_host_requests WHERE request_id = ?1",
                params![request_id],
                map_host_request_row,
            )
            .map_err(|e| format!("reload rejected host request: {e}"))?;
        tx.commit()
            .map_err(|e| format!("commit reject host request: {e}"))?;
        Ok(Ok(refreshed))
    }

    pub fn cancel_host_request(
        &self,
        request_id: &str,
        now_epoch: i64,
    ) -> Result<Option<StoredHostRequestRow>, String> {
        let now = now_iso();
        let conn = self.conn.lock();
        let _ = conn
            .execute(
                "UPDATE link_host_requests
                 SET status = 'cancelled', decided_at = ?1
                 WHERE request_id = ?2 AND status IN ('pending', 'approved') AND expires_at_epoch > ?3",
                params![now, request_id, now_epoch],
            )
            .map_err(|e| format!("cancel host request: {e}"))?;
        drop(conn);
        self.get_host_request(request_id)
    }

    /// Atomically spends an `approved` host request ONCE (`approved -> linked`).
    /// Concurrent or replayed claim attempts receive `None` so an approval can never be consumed twice.
    pub fn spend_approved_host_request(
        &self,
        request_id: &str,
        environment_id: &str,
        host_key_thumbprint: &str,
        now_epoch: i64,
    ) -> Result<Option<StoredHostRequestRow>, String> {
        let mut conn = self.conn.lock();
        let tx = conn
            .transaction()
            .map_err(|e| format!("begin spend host request tx: {e}"))?;
        let now = now_iso();
        let updated = tx
            .execute(
                "UPDATE link_host_requests
                 SET status = 'linked', last_seen_at = ?1
                 WHERE request_id = ?2
                   AND environment_id = ?3
                   AND host_key_thumbprint = ?4
                   AND status = 'approved'
                   AND approver_user_id IS NOT NULL
                   AND expires_at_epoch > ?5",
                params![
                    now,
                    request_id,
                    environment_id,
                    host_key_thumbprint,
                    now_epoch
                ],
            )
            .map_err(|e| format!("spend approved host request: {e}"))?;
        if updated == 0 {
            return Ok(None);
        }
        let row = tx
            .query_row(
                "SELECT request_id, environment_id, environment_public_key, host_key_thumbprint,
                        address_digest, managed_tunnels_enabled, reported_json, status,
                        approver_user_id, created_at, last_seen_at, expires_at, expires_at_epoch, decided_at
                 FROM link_host_requests WHERE request_id = ?1",
                params![request_id],
                map_host_request_row,
            )
            .map_err(|e| format!("reload spent host request: {e}"))?;
        tx.commit()
            .map_err(|e| format!("commit spend host request: {e}"))?;
        Ok(Some(row))
    }

    // -----------------------------------------------------------------------
    // Redacted Agent Activity (`link_agent_activity_rows`)
    // -----------------------------------------------------------------------

    pub fn upsert_or_remove_agent_activity(
        &self,
        environment_id: &str,
        environment_public_key: &str,
        thread_id: &str,
        state: Option<&AgentActivityStateDto>,
    ) -> Result<(), String> {
        let conn = self.conn.lock();
        match state {
            Some(s) => {
                let state_json = serde_json::to_string(s)
                    .map_err(|e| format!("serialize activity state: {e}"))?;
                let now = now_iso();
                conn.execute(
                    "INSERT INTO link_agent_activity_rows (
                        environment_id, environment_public_key, thread_id, state_json, updated_at, created_at
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?5)
                     ON CONFLICT (environment_id, environment_public_key, thread_id) DO UPDATE SET
                        state_json = excluded.state_json,
                        updated_at = excluded.updated_at",
                    params![
                        environment_id,
                        environment_public_key,
                        thread_id,
                        state_json,
                        now
                    ],
                )
                .map_err(|e| format!("upsert agent activity: {e}"))?;
            }
            None => {
                conn.execute(
                    "DELETE FROM link_agent_activity_rows
                     WHERE environment_id = ?1 AND environment_public_key = ?2 AND thread_id = ?3",
                    params![environment_id, environment_public_key, thread_id],
                )
                .map_err(|e| format!("delete agent activity: {e}"))?;
            }
        }
        Ok(())
    }

    pub fn list_agent_activity_for_user(
        &self,
        user_id: &str,
    ) -> Result<Vec<AgentActivityStateDto>, String> {
        let conn = self.conn.lock();
        let mut stmt = conn
            .prepare(
                "SELECT a.state_json
                 FROM link_agent_activity_rows a
                 JOIN link_environment_links l
                   ON l.environment_id = a.environment_id
                  AND l.environment_public_key = a.environment_public_key
                  AND l.revoked_at IS NULL
                 WHERE l.user_id = ?1 AND l.notifications_enabled != 0
                 ORDER BY a.updated_at DESC
                 LIMIT 200",
            )
            .map_err(|e| format!("prepare list activity: {e}"))?;
        let rows = stmt
            .query_map(params![user_id], |r| r.get::<_, String>(0))
            .map_err(|e| format!("query list activity: {e}"))?;
        let mut out = Vec::new();
        for row in rows {
            let json_str = row.map_err(|e| format!("read activity row: {e}"))?;
            if let Ok(parsed) = serde_json::from_str::<AgentActivityStateDto>(&json_str) {
                out.push(parsed);
            }
        }
        Ok(out)
    }

    // -----------------------------------------------------------------------
    // Bounded Offline Webhook Inbox (`link_held_webhooks`)
    // -----------------------------------------------------------------------

    #[allow(clippy::too_many_arguments)]
    pub fn enqueue_held_webhook(
        &self,
        delivery_id: &str,
        environment_id: &str,
        hook_id: &str,
        subpath: &str,
        query: &str,
        method: &str,
        headers: &[(String, String)],
        body: &[u8],
    ) -> Result<Result<(), &'static str>, String> {
        let body_bytes = i64::try_from(body.len()).unwrap_or(i64::MAX);
        if body_bytes > HOOK_INBOX_MAX_BYTES_PER_ENV {
            return Ok(Err("payload_too_large"));
        }
        let mut conn = self.conn.lock();
        let tx = conn
            .transaction()
            .map_err(|e| format!("begin webhook enqueue tx: {e}"))?;
        let now_epoch = now_epoch_secs();

        // Prune expired webhooks for this environment before checking caps.
        tx.execute(
            "DELETE FROM link_held_webhooks WHERE environment_id = ?1 AND expires_at_epoch <= ?2",
            params![environment_id, now_epoch],
        )
        .map_err(|e| format!("prune expired env webhooks: {e}"))?;

        let (env_count, env_bytes): (i64, i64) = tx
            .query_row(
                "SELECT COUNT(*), COALESCE(SUM(body_bytes), 0)
                 FROM link_held_webhooks WHERE environment_id = ?1",
                params![environment_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(|e| format!("check env webhook caps: {e}"))?;
        if env_count >= HOOK_INBOX_MAX_PER_ENV
            || env_bytes.saturating_add(body_bytes) > HOOK_INBOX_MAX_BYTES_PER_ENV
        {
            return Ok(Err("inbox_full"));
        }

        let hook_count: i64 = tx
            .query_row(
                "SELECT COUNT(*) FROM link_held_webhooks
                 WHERE environment_id = ?1 AND hook_id = ?2",
                params![environment_id, hook_id],
                |r| r.get(0),
            )
            .map_err(|e| format!("check per-hook cap: {e}"))?;
        if hook_count >= HOOK_INBOX_MAX_PER_HOOK {
            return Ok(Err("hook_inbox_full"));
        }

        let headers_json =
            serde_json::to_string(headers).map_err(|e| format!("encode webhook headers: {e}"))?;
        let now = now_iso();
        let expires_epoch = now_epoch + HOOK_INBOX_TTL_SECS;

        tx.execute(
            "INSERT INTO link_held_webhooks (
                delivery_id, environment_id, hook_id, subpath, query, method,
                headers_json, body, body_bytes, received_at, expires_at_epoch
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                delivery_id,
                environment_id,
                hook_id,
                subpath,
                query,
                method,
                headers_json,
                body,
                body_bytes,
                now,
                expires_epoch
            ],
        )
        .map_err(|e| format!("insert held webhook: {e}"))?;
        tx.commit()
            .map_err(|e| format!("commit held webhook: {e}"))?;
        Ok(Ok(()))
    }

    pub fn peek_held_webhooks(
        &self,
        environment_id: &str,
        limit: usize,
        now_epoch: i64,
    ) -> Result<Vec<HeldWebhookRow>, String> {
        let conn = self.conn.lock();
        let mut stmt = conn
            .prepare_cached(
                "SELECT seq, delivery_id, environment_id, hook_id, subpath, query, method,
                        headers_json, body, received_at
                 FROM link_held_webhooks
                 WHERE environment_id = ?1 AND expires_at_epoch > ?2
                 ORDER BY seq ASC
                 LIMIT ?3",
            )
            .map_err(|e| format!("prepare peek held webhooks: {e}"))?;
        let rows = stmt
            .query_map(
                params![
                    environment_id,
                    now_epoch,
                    i64::try_from(limit).unwrap_or(50)
                ],
                |r| {
                    let headers_str: String = r.get(7)?;
                    let headers: Vec<(String, String)> =
                        serde_json::from_str(&headers_str).unwrap_or_default();
                    Ok(HeldWebhookRow {
                        seq: r.get(0)?,
                        delivery_id: r.get(1)?,
                        environment_id: r.get(2)?,
                        hook_id: r.get(3)?,
                        subpath: r.get(4)?,
                        query: r.get(5)?,
                        method: r.get(6)?,
                        headers,
                        body: r.get(8)?,
                        received_at: r.get(9)?,
                    })
                },
            )
            .map_err(|e| format!("query held webhooks: {e}"))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| format!("read held webhook row: {e}"))?);
        }
        Ok(out)
    }

    pub fn delete_held_webhook(&self, seq: i64) -> Result<(), String> {
        let conn = self.conn.lock();
        conn.execute(
            "DELETE FROM link_held_webhooks WHERE seq = ?1",
            params![seq],
        )
        .map_err(|e| format!("delete held webhook: {e}"))?;
        Ok(())
    }

    pub fn prune_expired_webhooks(&self, now_epoch: i64) -> Result<usize, String> {
        let conn = self.conn.lock();
        conn.execute(
            "DELETE FROM link_held_webhooks WHERE expires_at_epoch <= ?1",
            params![now_epoch],
        )
        .map_err(|e| format!("prune expired webhooks: {e}"))
    }

    pub fn query_admin_stats(&self, now_epoch: i64) -> Result<AdminDatabaseStats, String> {
        let conn = self.conn.lock();
        let total_users: i64 = conn
            .query_row("SELECT COUNT(*) FROM link_users", [], |r| r.get(0))
            .map_err(|e| format!("count link_users: {e}"))?;
        let active_sessions: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM link_auth_sessions WHERE revoked_at IS NULL AND expires_at_epoch > ?1",
                params![now_epoch],
                |r| r.get(0),
            )
            .map_err(|e| format!("count active sessions: {e}"))?;
        let total_linked_environments: i64 = conn
            .query_row(
                "SELECT COUNT(DISTINCT environment_id) FROM link_environment_links WHERE revoked_at IS NULL",
                [],
                |r| r.get(0),
            )
            .map_err(|e| format!("count linked environments: {e}"))?;
        let pending_host_requests: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM link_host_requests WHERE status = 'pending' AND expires_at_epoch > ?1",
                params![now_epoch],
                |r| r.get(0),
            )
            .map_err(|e| format!("count pending host requests: {e}"))?;

        let mut user_stmt = conn
            .prepare(
                "SELECT
                    u.user_id,
                    u.email,
                    u.display_name,
                    COALESCE((SELECT GROUP_CONCAT(DISTINCT oi.provider) FROM oauth_identities oi WHERE oi.user_id = u.user_id), ''),
                    (SELECT COUNT(*) FROM link_environment_links el WHERE el.user_id = u.user_id AND el.revoked_at IS NULL),
                    u.created_at
                 FROM link_users u
                 ORDER BY u.created_at DESC
                 LIMIT 100",
            )
            .map_err(|e| format!("prepare admin users query: {e}"))?;
        let user_rows = user_stmt
            .query_map([], |r| {
                let raw_providers: String = r.get(3)?;
                let providers = raw_providers
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
                    .collect();
                Ok(AdminUserSummary {
                    user_id: r.get(0)?,
                    email: r.get(1)?,
                    display_name: r.get(2)?,
                    providers,
                    linked_environments: r.get(4)?,
                    created_at: r.get(5)?,
                })
            })
            .map_err(|e| format!("query admin users: {e}"))?;
        let mut users = Vec::new();
        for row in user_rows {
            users.push(row.map_err(|e| format!("read admin user row: {e}"))?);
        }

        let mut env_stmt = conn
            .prepare(
                "SELECT
                    el.environment_id,
                    el.environment_label,
                    u.email,
                    ma.ready_at,
                    ma.disconnected_at,
                    el.updated_at
                 FROM link_environment_links el
                 JOIN link_users u ON u.user_id = el.user_id
                 LEFT JOIN link_managed_endpoint_allocations ma
                   ON ma.user_id = el.user_id AND ma.environment_id = el.environment_id
                 WHERE el.revoked_at IS NULL
                 ORDER BY el.updated_at DESC
                 LIMIT 100",
            )
            .map_err(|e| format!("prepare admin environments query: {e}"))?;
        let env_rows = env_stmt
            .query_map([], |r| {
                Ok(AdminEnvironmentSummary {
                    environment_id: r.get(0)?,
                    label: r.get(1)?,
                    owner_email: r.get(2)?,
                    ready_at: r.get(3)?,
                    disconnected_at: r.get(4)?,
                    updated_at: r.get(5)?,
                })
            })
            .map_err(|e| format!("query admin environments: {e}"))?;
        let mut environments = Vec::new();
        for row in env_rows {
            environments.push(row.map_err(|e| format!("read admin env row: {e}"))?);
        }

        Ok(AdminDatabaseStats {
            total_users,
            active_sessions,
            total_linked_environments,
            pending_host_requests,
            users,
            environments,
        })
    }
}

fn ensure_table_column(
    conn: &Connection,
    table: &str,
    column: &str,
    sql_type: &str,
) -> Result<(), String> {
    let mut stmt = conn
        .prepare(&format!("PRAGMA table_info({table})"))
        .map_err(|e| format!("inspect {table} columns: {e}"))?;
    let rows = stmt
        .query_map([], |r| r.get::<_, String>(1))
        .map_err(|e| format!("query {table} columns: {e}"))?;
    for row in rows {
        let name = row.map_err(|e| format!("read {table} column: {e}"))?;
        if name.eq_ignore_ascii_case(column) {
            return Ok(());
        }
    }
    drop(stmt);
    conn.execute(
        &format!("ALTER TABLE {table} ADD COLUMN {column} {sql_type}"),
        [],
    )
    .map_err(|e| format!("add column {table}.{column}: {e}"))?;
    Ok(())
}

pub fn sanitize_optional_user_code(raw: Option<&str>) -> Option<String> {
    let input = raw?.trim();
    if input.is_empty() {
        return None;
    }
    let cleaned: String = input
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_uppercase())
        .take(12)
        .collect();
    if cleaned.is_empty() {
        return None;
    }
    if cleaned.len() == 8 {
        Some(format!("{}-{}", &cleaned[..4], &cleaned[4..]))
    } else {
        Some(cleaned)
    }
}

fn normalize_short_code(raw: &str) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_uppercase())
        .collect();
    if cleaned.len() == 8 {
        format!("{}-{}", &cleaned[..4], &cleaned[4..])
    } else {
        raw.trim().to_ascii_uppercase()
    }
}

fn map_stored_link_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<StoredEnvironmentLink> {
    let desc_raw: Option<String> = r.get(10)?;
    let cached_descriptor = desc_raw.and_then(|s| serde_json::from_str(&s).ok());
    Ok(StoredEnvironmentLink {
        user_id: r.get(0)?,
        environment_id: r.get(1)?,
        label: r.get(2)?,
        environment_public_key: r.get(3)?,
        endpoint: ManagedEndpointDto {
            http_base_url: r.get(4)?,
            ws_base_url: r.get(5)?,
            provider_kind: r.get(6)?,
        },
        notifications_enabled: r.get::<_, i64>(7)? != 0,
        managed_tunnels_enabled: r.get::<_, i64>(8)? != 0,
        hold_webhooks_while_offline: r.get::<_, i64>(9)? != 0,
        cached_descriptor,
        linked_at: r.get(11)?,
        generation: r.get(12)?,
        ready_at: r.get(13)?,
        tunnel_released_at: r.get(14)?,
    })
}

fn map_host_request_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<StoredHostRequestRow> {
    let rep_str: String = r.get(6)?;
    let reported: HostRequestReportedDto =
        serde_json::from_str(&rep_str).unwrap_or(HostRequestReportedDto {
            host_name: "Unknown Host".to_string(),
            platform: "unknown".to_string(),
            arch: "unknown".to_string(),
            version: "0.0.0".to_string(),
        });
    Ok(StoredHostRequestRow {
        request_id: r.get(0)?,
        environment_id: r.get(1)?,
        environment_public_key: r.get(2)?,
        host_key_thumbprint: r.get(3)?,
        address_digest: r.get(4)?,
        managed_tunnels_enabled: r.get::<_, i64>(5)? != 0,
        reported,
        status: r.get(7)?,
        approver_user_id: r.get(8)?,
        created_at: r.get(9)?,
        last_seen_at: r.get(10)?,
        expires_at: r.get(11)?,
        expires_at_epoch: r.get(12)?,
        decided_at: r.get(13)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notifications_keep_active_renewals_but_reject_old_bindings_after_relink() {
        let temp = tempfile::tempdir().unwrap();
        let db = LinkDatabase::open(&temp.path().join("link.sqlite")).unwrap();
        let endpoint = crate::PublicUrlConfig::parse("http://127.0.0.1:8080").unwrap();
        let link = |id: &str| {
            db.upsert_environment_link_and_credential(
                id,
                id,
                id,
                "key",
                &endpoint.environment_endpoint(id),
                true,
                true,
                false,
                &serde_json::json!({"label": id}),
                None,
                false,
            )
            .unwrap()
            .unwrap();
        };
        link("alice");
        link("bob");
        db.conn.lock().execute(
            "UPDATE link_environment_links SET created_at = '2025-01-01T00:00:00Z' WHERE user_id = 'alice'",
            [],
        ).unwrap();
        let alice = ("alice".to_string(), "alice".to_string());
        let original = db.notification_links().unwrap()[&alice].linked_at.clone();
        link("alice");
        assert_eq!(db.notification_links().unwrap()[&alice].linked_at, original);

        let links = db.list_environments_for_user("alice").unwrap();
        assert!(db.unlink_environment("alice", "alice").unwrap());
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].environment_id, "alice");
        assert!(db.list_environments_for_user("alice").unwrap().is_empty());
        let bob = db.list_environments_for_user("bob").unwrap().pop().unwrap();
        let notifications = db.notification_links().unwrap();
        assert_eq!(notifications.len(), 1);
        let current = &notifications[&(bob.user_id, bob.environment_id)];
        assert_eq!(current.environment_public_key, bob.environment_public_key);
        assert_eq!(current.linked_at, bob.linked_at);
        link("alice");
        assert_ne!(db.notification_links().unwrap()[&alice].linked_at, original);
    }

    #[test]
    fn sweep_releases_only_expired_tunnels_in_bounded_batches() {
        let db = LinkDatabase::open(Path::new(":memory:")).unwrap();
        db.conn
            .lock()
            .execute_batch(
                "WITH RECURSIVE n(i) AS (VALUES (1) UNION ALL SELECT i+1 FROM n WHERE i<255)
             INSERT INTO link_managed_endpoint_allocations
                (user_id, environment_id, tunnel_name, ready_at, disconnected_epoch,
                 update_restart_until_epoch, generation, created_at, created_epoch, updated_at)
             SELECT 'user', i, i,
                    CASE WHEN i <= 253 THEN 'ready' END,
                    CASE WHEN i <= 252 THEN 100 END,
                    CASE WHEN i = 252 THEN 300 END,
                    1, 'then', CASE WHEN i = 255 THEN 199 ELSE 100 END, 'then' FROM n;",
            )
            .unwrap();
        assert_eq!(db.reap_idle_tunnels(200, 60, 60).unwrap(), 250);
        assert_eq!(db.reap_idle_tunnels(200, 60, 60).unwrap(), 2);
        assert_eq!(db.reap_idle_tunnels(200, 60, 60).unwrap(), 0);
        assert_eq!(db.reap_idle_tunnels(299, 60, 60).unwrap(), 1);
        assert_eq!(db.reap_idle_tunnels(300, 60, 60).unwrap(), 1);
        let live: String = db
            .conn
            .lock()
            .query_row(
                "SELECT environment_id FROM link_managed_endpoint_allocations
             WHERE tunnel_released_at IS NULL AND generation = 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(live, "253");
    }

    #[test]
    fn prune_expired_auth_and_grants_cleans_only_expired_rows() {
        let db = LinkDatabase::open(Path::new(":memory:")).unwrap();
        let now = 1_700_000_000_i64;
        let expired = now - 120;
        let active = now + 600;
        {
            let conn = db.conn.lock();
            conn.execute_batch(&format!(
                "INSERT INTO link_oauth_device_grants
                    (device_code_hash, user_code, client_id, scope, status, expires_at_epoch, created_at)
                 VALUES
                    ('dg_old', 'OLD1-OLD1', 'cli', 's', 'pending', {expired}, 't'),
                    ('dg_new', 'NEW1-NEW1', 'cli', 's', 'pending', {active}, 't');
                 INSERT INTO link_oauth_codes
                    (code_hash, user_id, client_id, code_challenge, code_challenge_method, scope, expires_at_epoch, created_at)
                 VALUES
                    ('pc_old', 'u1', 'cli', 'ch', 'S256', 's', {expired}, 't'),
                    ('pc_new', 'u1', 'cli', 'ch', 'S256', 's', {active}, 't');
                 INSERT INTO link_auth_sessions
                    (session_id, user_id, access_token_hash, refresh_token_hash, scope, expires_at_epoch, refresh_expires_at_epoch, revoked_at, created_at)
                 VALUES
                    ('s_dead', 'u1', 'at1', 'rt1', 's', {expired}, {expired}, NULL, 't'),
                    ('s_revoked', 'u1', 'at2', 'rt2', 's', {expired}, {active}, 'revoked', 't'),
                    ('s_refreshable', 'u1', 'at3', 'rt3', 's', {expired}, {active}, NULL, 't'),
                    ('s_live', 'u1', 'at4', 'rt4', 's', {active}, {active}, NULL, 't');
                 INSERT INTO link_host_requests
                    (request_id, environment_id, environment_public_key, host_key_thumbprint, address_digest,
                     managed_tunnels_enabled, reported_json, status, created_at, last_seen_at, expires_at, expires_at_epoch)
                 VALUES
                    ('hr_old', 'e1', 'pk', 'th', 'ad', 1, '{{}}', 'pending', 't', 't', 't', {expired}),
                    ('hr_new', 'e2', 'pk', 'th', 'ad', 1, '{{}}', 'pending', 't', 't', 't', {active});"
            ))
            .unwrap();
        }

        let removed = db.prune_expired_auth_and_grants(now).unwrap();
        assert_eq!(removed, 5);

        let conn = db.conn.lock();
        let count = |table: &str| -> i64 {
            conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
                .unwrap()
        };
        assert_eq!(count("link_oauth_device_grants"), 1);
        assert_eq!(count("link_oauth_codes"), 1);
        assert_eq!(count("link_auth_sessions"), 2);
        assert_eq!(count("link_host_requests"), 1);
    }

    #[test]
    fn ownership_transfer_allows_same_host_key_rejects_spoof_and_host_self_unlinks() {
        let db = LinkDatabase::open(Path::new(":memory:")).unwrap();
        let url = crate::PublicUrlConfig::parse("http://127.0.0.1:8080").unwrap();
        let ep = url.environment_endpoint("env-1");

        // User A links env-1 with host_key_1.
        let (cred_a, prev_a) = db
            .upsert_environment_link_and_credential(
                "user-a",
                "env-1",
                "Host A",
                "host-key-1",
                &ep,
                true,
                true,
                true,
                &serde_json::json!({"label": "Host A"}),
                None,
                false,
            )
            .unwrap()
            .unwrap();
        assert_eq!(prev_a, None);
        let verified_a = db.verify_environment_credential(&cred_a).unwrap().unwrap();

        // Seed held webhook & activity row under User A to verify cleanup on transfer.
        {
            let conn = db.conn.lock();
            conn.execute(
                "INSERT INTO link_agent_activity_rows
                    (environment_id, environment_public_key, thread_id, state_json, updated_at, created_at)
                 VALUES ('env-1', 'host-key-1', 't1', '{}', 't', 't')",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO link_held_webhooks
                    (delivery_id, environment_id, hook_id, subpath, query, method, headers_json, body, body_bytes, received_at, expires_at_epoch)
                 VALUES ('d1', 'env-1', 'h1', '/', '', 'POST', '[]', X'00', 1, 't', 9999999999)",
                [],
            )
            .unwrap();
        }

        // User B tries to spoof env-1 with a DIFFERENT public key -> rejected!
        let spoof = db
            .upsert_environment_link_and_credential(
                "user-b",
                "env-1",
                "Spoof",
                "host-key-spoof",
                &ep,
                true,
                true,
                false,
                &serde_json::json!({}),
                None,
                true,
            )
            .unwrap();
        assert_eq!(spoof, Err("account_mismatch"));

        // User B tries to transfer env-1 with the SAME host_key_1 but WITHOUT a user-bound challenge -> rejected!
        let unchallenged = db
            .upsert_environment_link_and_credential(
                "user-b",
                "env-1",
                "Host B",
                "host-key-1",
                &ep,
                true,
                true,
                false,
                &serde_json::json!({"label": "Host B"}),
                None,
                false,
            )
            .unwrap();
        assert_eq!(unchallenged, Err("account_mismatch"));
        // User A's credential and link remain intact.
        assert!(db.verify_environment_credential(&cred_a).unwrap().is_some());
        assert_eq!(db.list_environments_for_user("user-a").unwrap().len(), 1);

        // User B links env-1 with the EXACT SAME host_key_1 AND a verified challenge -> atomic ownership transfer!
        let (cred_b, prev_b) = db
            .upsert_environment_link_and_credential(
                "user-b",
                "env-1",
                "Host B",
                "host-key-1",
                &ep,
                true,
                true,
                false,
                &serde_json::json!({"label": "Host B"}),
                None,
                true,
            )
            .unwrap()
            .unwrap();
        assert_eq!(prev_b.as_deref(), Some("user-a"));
        assert_ne!(cred_a, cred_b);
        assert!(db.verify_environment_credential(&cred_a).unwrap().is_none());
        let verified_b = db.verify_environment_credential(&cred_b).unwrap().unwrap();
        assert_eq!(verified_b.user_id, "user-b");
        assert!(db.list_environments_for_user("user-a").unwrap().is_empty());
        assert_eq!(db.list_environments_for_user("user-b").unwrap().len(), 1);
        {
            let conn = db.conn.lock();
            let act_count: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM link_agent_activity_rows WHERE environment_id = 'env-1'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            let hook_count: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM link_held_webhooks WHERE environment_id = 'env-1'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            let alloc_users: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM link_managed_endpoint_allocations WHERE environment_id = 'env-1'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(act_count, 0);
            assert_eq!(hook_count, 0);
            assert_eq!(alloc_users, 1);
        }

        // Revoked credential_id from User A MUST NOT unlink User B's active environment (TOCTOU guard).
        assert_eq!(
            db.unlink_environment_by_host("env-1", &verified_a.credential_id)
                .unwrap(),
            None
        );
        assert_eq!(db.list_environments_for_user("user-b").unwrap().len(), 1);

        // Updating preferences label patches cached_descriptor_json["label"] in-place.
        let (_, _, updated_label) = db
            .update_environment_preferences("env-1", Some("user-b"), None, None, Some("Studio B"))
            .unwrap()
            .unwrap();
        assert_eq!(updated_label, "Studio B");
        let after_pref = db
            .get_environment_link_for_user("user-b", "env-1")
            .unwrap()
            .unwrap();
        assert_eq!(after_pref.label, "Studio B");
        assert_eq!(
            after_pref
                .cached_descriptor
                .as_ref()
                .and_then(|d| d.get("label"))
                .and_then(|v| v.as_str()),
            Some("Studio B")
        );

        // Host self-unlinks env-1 with its active credential_id without a user session.
        let unlinked_uid = db
            .unlink_environment_by_host("env-1", &verified_b.credential_id)
            .unwrap();
        assert_eq!(unlinked_uid.as_deref(), Some("user-b"));
        assert!(db.verify_environment_credential(&cred_b).unwrap().is_none());
        assert!(db.list_environments_for_user("user-b").unwrap().is_empty());
        assert_eq!(
            db.unlink_environment_by_host("env-1", &verified_b.credential_id)
                .unwrap(),
            None
        );
    }

    #[test]
    fn failed_host_request_claim_does_not_burn_approval() {
        let db = LinkDatabase::open(Path::new(":memory:")).unwrap();
        let url = crate::PublicUrlConfig::parse("http://127.0.0.1:8080").unwrap();
        let ep = url.environment_endpoint("env-atomic");
        let now = now_epoch_secs();

        // Existing owner has env-atomic with key-A.
        db.upsert_environment_link_and_credential(
            "owner-a",
            "env-atomic",
            "Owner A",
            "key-a",
            &ep,
            true,
            true,
            false,
            &serde_json::json!({}),
            None,
            false,
        )
        .unwrap()
        .unwrap();

        // Insert an approved host request for owner-b with a conflicting key-b.
        {
            let conn = db.conn.lock();
            conn.execute(
                "INSERT INTO link_host_requests
                    (request_id, environment_id, environment_public_key, host_key_thumbprint, address_digest,
                     managed_tunnels_enabled, reported_json, status, approver_user_id, created_at, last_seen_at, expires_at, expires_at_epoch)
                 VALUES ('hr-atomic', 'env-atomic', 'key-b', 'tp-b', 'digest-b', 1, '{}', 'approved', 'owner-b', 't', 't', 't', ?1)",
                params![now + 600],
            )
            .unwrap();
        }

        let res = db
            .claim_host_request_and_upsert_environment_link(
                "hr-atomic",
                "tp-b",
                now,
                "owner-b",
                "env-atomic",
                "Owner B",
                "key-b",
                &ep,
                true,
                true,
                false,
                &serde_json::json!({}),
                None,
            )
            .unwrap();
        assert_eq!(res, Err("account_mismatch"));

        // Host request MUST still be 'approved', NOT permanently burned to 'linked'!
        let row = db.get_host_request("hr-atomic").unwrap().unwrap();
        assert_eq!(row.status, "approved");
    }
}
