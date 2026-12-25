use std::collections::{BTreeMap, BTreeSet};
use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use axum::http::{header, StatusCode};
use chrono::Utc;
use reqwest::Client;
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

use crate::chat::types::{ChatProject, ChatProjectIndex};
use crate::host::{AppHandle, Manager};
use crate::kivio_link::auth::{GRANT_TYPE_TOKEN_EXCHANGE, TOKEN_TYPE_BOOTSTRAP};
use crate::kivio_link::crypto::DpopClientKeyPair;
use crate::kivio_link::ownership::ServerOwnershipGuard;

use super::backend::HostBackend;
use super::policy::{command_policy, CommandTier, DevelopmentCommand, COMMAND_POLICIES};
use super::server::serve;
use super::RemoteWebGateway;

const REMOTE_WEB_ONLY_RPC_COMMANDS: &[&str] = &[
    "kivio_command_status",
    "chat_stop_run",
    "chat_consent_run",
    "mobile_catalog",
    "device_push_key",
    "device_push_subscribe",
    "device_push_unsubscribe",
    "bot_groups",
    "bot_group_post",
    "automation_cancel_run",
    "dock_capabilities",
    "dock_fs_page",
];

// ── Static Lexer & Drift-Prevention Gate Helpers ────────────────────────────

/// Strips `//` line comments and `/* ... */` block comments while preserving string literals.
fn strip_rust_comments(src: &str) -> String {
    let bytes = src.as_bytes();
    let mut out = String::with_capacity(src.len());
    let mut i = 0;
    let mut in_string = false;
    let mut block_depth: usize = 0;

    while i < bytes.len() {
        if block_depth > 0 {
            if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
                block_depth += 1;
                i += 2;
            } else if i + 1 < bytes.len() && bytes[i] == b'*' && bytes[i + 1] == b'/' {
                block_depth -= 1;
                i += 2;
            } else {
                if bytes[i] == b'\n' {
                    out.push('\n');
                }
                i += 1;
            }
            continue;
        }
        if in_string {
            let ch = src[i..].chars().next().unwrap();
            out.push(ch);
            if ch == '\\' && i + 1 < bytes.len() {
                let next = src[i + 1..].chars().next().unwrap();
                out.push(next);
                i += 1 + next.len_utf8();
                continue;
            }
            if ch == '"' {
                in_string = false;
            }
            i += ch.len_utf8();
            continue;
        }
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'/' {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            block_depth = 1;
            i += 2;
            continue;
        }
        let ch = src[i..].chars().next().unwrap();
        if ch == '"' {
            in_string = true;
        }
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Extracts all command identifiers registered inside `generate_handler![...]` in `src-tauri/src/lib.rs`.
fn parse_generate_handler_commands(lib_rs: &str) -> Vec<String> {
    let stripped = strip_rust_comments(lib_rs);
    let marker = "generate_handler![";
    let start = stripped
        .find(marker)
        .expect("src-tauri/src/lib.rs must contain `generate_handler![`")
        + marker.len();
    let rest = &stripped[start..];
    let end = rest
        .find(']')
        .expect("unterminated `generate_handler![...]` macro");
    let body = &rest[..end];

    body.split(',')
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .map(|entry| {
            entry
                .rsplit("::")
                .next()
                .expect("command identifier segment")
                .trim()
                .to_owned()
        })
        .collect()
}

/// Extracts the body enclosed in `{ ... }` starting at the first `{` after `anchor`.
fn extract_braced_block<'a>(src: &'a str, anchor: &str) -> &'a str {
    let start_anchor = src
        .find(anchor)
        .unwrap_or_else(|| panic!("expected anchor `{anchor}`"));
    let after = &src[start_anchor + anchor.len()..];
    let open_rel = after
        .find('{')
        .unwrap_or_else(|| panic!("expected `{{` after `{anchor}`"));
    let bytes = after.as_bytes();
    let mut i = open_rel;
    let mut depth: usize = 0;
    let mut in_string = false;
    while i < bytes.len() {
        let ch = after[i..].chars().next().unwrap();
        if in_string {
            if ch == '\\' && i + 1 < bytes.len() {
                let next = after[i + 1..].chars().next().unwrap();
                i += 1 + next.len_utf8();
                continue;
            }
            if ch == '"' {
                in_string = false;
            }
            i += ch.len_utf8();
            continue;
        }
        match ch {
            '"' => in_string = true,
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return &after[open_rel + 1..i];
                }
            }
            _ => {}
        }
        i += ch.len_utf8();
    }
    panic!("unterminated braced block for `{anchor}`");
}

/// Parses every string literal arm pattern in a Rust `match cmd { ... }` block.
fn extract_match_string_patterns(match_body: &str) -> Vec<String> {
    let bytes = match_body.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    let mut brace_depth: usize = 0;
    let mut paren_depth: usize = 0;
    let mut bracket_depth: usize = 0;
    let mut in_pattern = true;

    while i < bytes.len() {
        let b = bytes[i];
        if b == b'"' {
            let start = i + 1;
            i += 1;
            let mut literal = String::new();
            while i < bytes.len() {
                let ch = match_body[i..].chars().next().unwrap();
                if ch == '\\' && i + 1 < bytes.len() {
                    let next = match_body[i + 1..].chars().next().unwrap();
                    literal.push(next);
                    i += 1 + next.len_utf8();
                    continue;
                }
                if ch == '"' {
                    i += 1;
                    break;
                }
                literal.push(ch);
                i += ch.len_utf8();
            }
            let _ = start;
            if in_pattern && brace_depth == 0 && paren_depth == 0 && bracket_depth == 0 {
                out.push(literal);
            }
            continue;
        }
        if in_pattern
            && brace_depth == 0
            && paren_depth == 0
            && bracket_depth == 0
            && i + 1 < bytes.len()
            && b == b'='
            && bytes[i + 1] == b'>'
        {
            in_pattern = false;
            i += 2;
            continue;
        }
        match b {
            b'{' => brace_depth += 1,
            b'}' => {
                brace_depth = brace_depth.saturating_sub(1);
                if !in_pattern && brace_depth == 0 && paren_depth == 0 && bracket_depth == 0 {
                    in_pattern = true;
                }
            }
            b'(' => paren_depth += 1,
            b')' => paren_depth = paren_depth.saturating_sub(1),
            b'[' => bracket_depth += 1,
            b']' => bracket_depth = bracket_depth.saturating_sub(1),
            b',' if !in_pattern && brace_depth == 0 && paren_depth == 0 && bracket_depth == 0 => {
                in_pattern = true;
            }
            _ => {}
        }
        i += 1;
    }
    out
}

/// Parses explicit top-level `cmd == "..."` and `matches!(cmd.as_str(), "..." | ...)` dispatch checks in `HostBackend::rpc`.
fn extract_host_rpc_inline_commands(rpc_body: &str) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    let mut cursor = rpc_body;
    while let Some(pos) = cursor.find("cmd == \"") {
        let rest = &cursor[pos + "cmd == \"".len()..];
        if let Some(end) = rest.find('"') {
            found.insert(rest[..end].to_owned());
            cursor = &rest[end + 1..];
        } else {
            break;
        }
    }
    let mut cursor = rpc_body;
    while let Some(pos) = cursor.find("matches!(") {
        let rest = &cursor[pos + "matches!(".len()..];
        let mut depth: usize = 1;
        let mut close = None;
        for (idx, ch) in rest.char_indices() {
            match ch {
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    if depth == 0 {
                        close = Some(idx);
                        break;
                    }
                }
                _ => {}
            }
        }
        let Some(close) = close else {
            break;
        };
        let snippet = &rest[..close];
        if snippet.contains("cmd.as_str()") {
            let mut inner = snippet;
            while let Some(q1) = inner.find('"') {
                let after_q1 = &inner[q1 + 1..];
                let Some(q2) = after_q1.find('"') else {
                    break;
                };
                found.insert(after_q1[..q2].to_owned());
                inner = &after_q1[q2 + 1..];
            }
        }
        cursor = &rest[close + 1..];
    }
    found
}

#[test]
fn command_policy_manifest_covers_all_tauri_commands_without_drift_or_duplicates() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let lib_rs = std::fs::read_to_string(manifest_dir.join("src/lib.rs"))
        .expect("read src-tauri/src/lib.rs");

    let tauri_commands = parse_generate_handler_commands(&lib_rs);
    assert!(
        !tauri_commands.is_empty(),
        "parsed zero commands from generate_handler!"
    );

    // 1. No duplicate entries in generate_handler!
    let mut tauri_set = BTreeSet::new();
    let mut tauri_dups = Vec::new();
    for cmd in &tauri_commands {
        if !tauri_set.insert(cmd.clone()) {
            tauri_dups.push(cmd.clone());
        }
    }
    assert!(
        tauri_dups.is_empty(),
        "duplicate commands in src-tauri/src/lib.rs generate_handler!: {tauri_dups:?}"
    );

    // 2. No duplicate entries in COMMAND_POLICIES and O(1) lookup parity
    let mut policy_map = BTreeMap::new();
    let mut policy_dups = Vec::new();
    for entry in COMMAND_POLICIES {
        if policy_map.insert(entry.name, *entry).is_some() {
            policy_dups.push(entry.name);
        }
        assert_eq!(
            command_policy(entry.name),
            Some(entry),
            "command_policy lookup mismatch for `{}`",
            entry.name
        );
    }
    assert!(
        policy_dups.is_empty(),
        "duplicate entries in COMMAND_POLICIES: {policy_dups:?}"
    );

    // 3. 100% coverage: every single Tauri command in generate_handler! must be classified in COMMAND_POLICIES
    let missing_in_policy: Vec<&str> = tauri_set
        .iter()
        .filter(|cmd| !policy_map.contains_key(cmd.as_str()))
        .map(String::as_str)
        .collect();
    assert!(
        missing_in_policy.is_empty(),
        "unclassified Tauri commands in src-tauri/src/lib.rs missing from COMMAND_POLICIES ({} missing): {missing_in_policy:?}",
        missing_in_policy.len()
    );

    // 4. Explicit 12 Remote-Web-only RPC commands must all exist in COMMAND_POLICIES and not collide with generate_handler!
    let remote_only_set: BTreeSet<&str> = REMOTE_WEB_ONLY_RPC_COMMANDS.iter().copied().collect();
    assert_eq!(
        remote_only_set.len(),
        12,
        "expected 12 unique Remote-Web-only RPC commands"
    );
    for cmd in &remote_only_set {
        assert!(
            policy_map.contains_key(*cmd),
            "Remote-Web-only RPC command `{cmd}` missing from COMMAND_POLICIES"
        );
        assert!(
            !tauri_set.contains(*cmd),
            "Remote-Web-only RPC command `{cmd}` unexpectedly appeared in generate_handler!"
        );
    }

    // 5. No phantom/stale entries in COMMAND_POLICIES
    let phantom_entries: Vec<&str> = policy_map
        .keys()
        .copied()
        .filter(|name| !tauri_set.contains(*name) && !remote_only_set.contains(name))
        .collect();
    assert!(
        phantom_entries.is_empty(),
        "phantom entries in COMMAND_POLICIES absent from both generate_handler! and REMOTE_WEB_ONLY_RPC_COMMANDS: {phantom_entries:?}"
    );

    assert_eq!(
        COMMAND_POLICIES.len(),
        tauri_set.len() + remote_only_set.len(),
        "COMMAND_POLICIES count must equal generate_handler! ({}) + Remote-Web-only ({})",
        tauri_set.len(),
        remote_only_set.len()
    );
}

#[test]
fn command_policy_rpc_dispatch_parity_and_local_physical_isolation() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let workspace_root = manifest_dir.parent().expect("workspace root");

    let backend_rs = strip_rust_comments(
        &std::fs::read_to_string(manifest_dir.join("src/remote_web/backend.rs"))
            .expect("read src-tauri/src/remote_web/backend.rs"),
    );
    let development_rs = strip_rust_comments(
        &std::fs::read_to_string(manifest_dir.join("src/remote_web/backend/development.rs"))
            .expect("read src-tauri/src/remote_web/backend/development.rs"),
    );
    let server_rs = strip_rust_comments(
        &std::fs::read_to_string(
            workspace_root.join("crates/kivio-remote/src/remote_web/server.rs"),
        )
        .expect("read crates/kivio-remote/src/remote_web/server.rs"),
    );

    // 1. Extract commands dispatched in HostBackend::rpc and dispatch_direct_rust_command
    let rpc_body = extract_braced_block(&backend_rs, "impl RemoteBackend for HostBackend");
    let mut dispatched = extract_host_rpc_inline_commands(rpc_body);
    assert!(
        rpc_body.contains("DevelopmentCommand::parse(&cmd)"),
        "HostBackend::rpc must route DevelopmentCommand::parse(&cmd) into development::dispatch"
    );

    let direct_fn_body =
        extract_braced_block(&backend_rs, "async fn dispatch_direct_rust_command(");
    let direct_match_body = extract_braced_block(direct_fn_body, "match cmd");
    for cmd in extract_match_string_patterns(direct_match_body) {
        dispatched.insert(cmd);
    }

    // 2. Verify development::dispatch covers every DevelopmentCommand::ALL variant
    let dev_dispatch_body = extract_braced_block(&development_rs, "pub(super) async fn dispatch(");
    let dev_match_body = extract_braced_block(dev_dispatch_body, "match command");
    for variant in DevelopmentCommand::ALL {
        let variant_ident = format!("{variant:?}");
        assert!(
            dev_match_body.contains(&variant_ident),
            "DevelopmentCommand::{variant_ident} (`{}`) is missing from development::dispatch",
            variant.as_str()
        );
        dispatched.insert(variant.as_str().to_owned());
    }

    // 3. Verify server.rs intercepts `kivio_command_status`
    let server_exec_body = extract_braced_block(&server_rs, "async fn execute_rpc_with_receipts(");
    assert!(
        server_exec_body.contains("\"kivio_command_status\""),
        "crates/kivio-remote/src/remote_web/server.rs must handle `kivio_command_status`"
    );
    dispatched.insert("kivio_command_status".to_owned());

    // 4. Every OwnerFullDevice policy must correspond to DevelopmentCommand::ALL or an explicit
    //    peer-management OwnerFullDevice extension command.
    let mut expected_owner_names: BTreeSet<&str> = DevelopmentCommand::ALL
        .iter()
        .map(|cmd| cmd.as_str())
        .collect();
    expected_owner_names.extend(["kivio_peer_client_pairing", "kivio_peer_settings"]);
    let owner_tier_names: BTreeSet<&str> = COMMAND_POLICIES
        .iter()
        .filter(|entry| entry.tier == CommandTier::OwnerFullDevice)
        .map(|entry| entry.name)
        .collect();
    assert_eq!(
        owner_tier_names, expected_owner_names,
        "OwnerFullDevice commands in COMMAND_POLICIES must stay in lockstep with DevelopmentCommand::ALL and explicit peer admin commands"
    );

    // 5. No LocalPhysicalOnly command may have rpc_dispatched == true or an RPC dispatch arm
    let local_physical_dispatched: Vec<&str> = COMMAND_POLICIES
        .iter()
        .filter(|entry| entry.tier == CommandTier::LocalPhysicalOnly)
        .filter(|entry| entry.rpc_dispatched || dispatched.contains(entry.name))
        .map(|entry| entry.name)
        .collect();
    assert!(
        local_physical_dispatched.is_empty(),
        "LocalPhysicalOnly commands must NEVER be RPC-dispatched: {local_physical_dispatched:?}"
    );

    // 6. Bidirectional parity: policy.rpc_dispatched == true <=> statically dispatched handler exists
    let policy_rpc_set: BTreeSet<String> = COMMAND_POLICIES
        .iter()
        .filter(|entry| entry.rpc_dispatched)
        .map(|entry| entry.name.to_owned())
        .collect();

    let missing_handlers: Vec<&str> = policy_rpc_set
        .difference(&dispatched)
        .map(String::as_str)
        .collect();
    assert!(
        missing_handlers.is_empty(),
        "COMMAND_POLICIES entries marked rpc_dispatched == true without a dispatch handler: {missing_handlers:?}"
    );

    let undeclared_handlers: Vec<&str> = dispatched
        .difference(&policy_rpc_set)
        .map(String::as_str)
        .collect();
    assert!(
        undeclared_handlers.is_empty(),
        "RPC dispatch handlers missing from COMMAND_POLICIES or marked rpc_dispatched == false: {undeclared_handlers:?}"
    );
}

// ── End-to-End Dual-Tier HTTP RPC Permission Matrix Harness ─────────────────

#[derive(Clone)]
struct DpopCaller {
    access_token: String,
    key: Arc<DpopClientKeyPair>,
}

struct HostMatrixHarness {
    _dir: TempDir,
    data_dir: PathBuf,
    safe_root: PathBuf,
    registered_repo: PathBuf,
    app: AppHandle,
    _gateway: Arc<RemoteWebGateway>,
    addr: SocketAddr,
    client: Client,
    shutdown: CancellationToken,
    task: tokio::task::JoinHandle<()>,
    cookie_header: String,
    owner_full: DpopCaller,
    scoped_write: DpopCaller,
    scoped_read: DpopCaller,
    local_admin_token: String,
    _ownership: ServerOwnershipGuard,
}

impl HostMatrixHarness {
    async fn start() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let base_dir = std::fs::canonicalize(dir.path())
            .map(crate::utils::strip_windows_verbatim_prefix)
            .unwrap_or_else(|_| dir.path().to_path_buf());
        let data_dir = base_dir.join("data");
        let safe_root = base_dir.join("workspaces");
        let registered_repo = safe_root.join("registered-project");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&registered_repo).unwrap();
        std::fs::write(registered_repo.join("README.md"), "# Registered").unwrap();

        let app = AppHandle::new(data_dir.clone());
        let ownership = ServerOwnershipGuard::acquire(&data_dir).unwrap();
        let settings = crate::settings::Settings::default();
        let usage_dir = data_dir.join("usage");
        std::fs::create_dir_all(&usage_dir).unwrap();
        crate::host_lifecycle::install_runtime(&app, settings.clone(), usage_dir);
        crate::host_lifecycle::install_host_work(&app, &data_dir, Some(&ownership)).unwrap();
        app.manage(crate::bots::Bots::load(data_dir.join("bots")).unwrap());
        app.manage(crate::im::ImGateway::load(data_dir.join("im")).unwrap());

        // Persist `settings.json` on disk so private-asset read redline tests hit policy_denied.
        std::fs::write(
            data_dir.join("settings.json"),
            serde_json::to_vec_pretty(&settings).unwrap(),
        )
        .unwrap();

        // Seed one registered project outside app_data_dir().
        crate::chat::storage::save_project_index(
            &app,
            &ChatProjectIndex {
                projects: vec![ChatProject {
                    id: "proj_registered".into(),
                    name: "Registered Project".into(),
                    root_path: Some(registered_repo.to_string_lossy().to_string()),
                    description: None,
                    color: None,
                    created_at: 1,
                    updated_at: 1,
                }],
            },
        )
        .unwrap();

        let gateway =
            Arc::new(RemoteWebGateway::load_isolated(data_dir.join("remote_web")).unwrap());
        app.manage(Arc::clone(&gateway));

        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let shutdown = CancellationToken::new();
        let task = tokio::spawn(serve(
            listener,
            Arc::clone(&gateway),
            Arc::new(HostBackend(app.clone())),
            None,
            shutdown.clone(),
        ));

        let client = Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(12))
            .build()
            .unwrap();
        let base_url = format!("http://{addr}");

        // 1. Weak LAN Cookie (`SessionBasic`) via `/api/v1/auth/login`
        let pairing = gateway.create_pairing(None).unwrap();
        let login_resp = client
            .post(format!("{base_url}/api/v1/auth/login"))
            .header(header::ORIGIN, &base_url)
            .header("x-remote-client", "1")
            .json(&json!({
                "credential": pairing.code,
                "deviceLabel": "Weak LAN Browser",
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(login_resp.status(), StatusCode::OK);
        let set_cookie = login_resp
            .headers()
            .get(header::SET_COOKIE)
            .expect("Set-Cookie header")
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_owned();

        // 2. DPoP callers: OwnerFullDevice (`environment:full`), Scoped (`access:write`), Scoped (`access:read`)
        let owner_full = Self::mint_dpop(&client, &gateway, &base_url, None).await;
        let scoped_write = Self::mint_dpop(
            &client,
            &gateway,
            &base_url,
            Some(vec!["access:write".into()]),
        )
        .await;
        let scoped_read = Self::mint_dpop(
            &client,
            &gateway,
            &base_url,
            Some(vec!["access:read".into()]),
        )
        .await;
        let local_admin_token = gateway.kivio_link().auth().local_admin_token().to_owned();

        Self {
            _dir: dir,
            data_dir,
            safe_root,
            registered_repo,
            app,
            _gateway: gateway,
            addr,
            client,
            shutdown,
            task,
            cookie_header: set_cookie,
            owner_full,
            scoped_write,
            scoped_read,
            local_admin_token,
            _ownership: ownership,
        }
    }

    async fn mint_dpop(
        client: &Client,
        gateway: &RemoteWebGateway,
        base_url: &str,
        scopes: Option<Vec<String>>,
    ) -> DpopCaller {
        let token_url = format!("{base_url}/oauth/token");
        let cred = gateway
            .kivio_link()
            .auth()
            .issue_pairing_credential(base_url, None, scopes, Utc::now())
            .unwrap();
        let key = Arc::new(DpopClientKeyPair::generate().unwrap());
        let proof = key
            .sign_proof("POST", &token_url, Utc::now().timestamp(), None, None)
            .unwrap();
        let resp = client
            .post(&token_url)
            .header("DPoP", proof)
            .form(&[
                ("grant_type", GRANT_TYPE_TOKEN_EXCHANGE),
                ("subject_token", cred.code.as_str()),
                ("subject_token_type", TOKEN_TYPE_BOOTSTRAP),
            ])
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        DpopCaller {
            access_token: resp["access_token"].as_str().unwrap().to_owned(),
            key,
        }
    }

    fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }

    fn rpc_url(&self) -> String {
        format!("{}/api/v1/rpc", self.base_url())
    }

    async fn rpc_cookie(
        &self,
        cmd: &str,
        args: Value,
        command_id: Option<&str>,
    ) -> (StatusCode, Value) {
        let mut payload = json!({ "cmd": cmd, "args": args });
        if let Some(id) = command_id {
            payload["commandId"] = json!(id);
        }
        let resp = self
            .client
            .post(self.rpc_url())
            .header(header::COOKIE, &self.cookie_header)
            .header(header::ORIGIN, self.base_url())
            .header("x-remote-client", "1")
            .json(&payload)
            .send()
            .await
            .unwrap();
        let status = resp.status();
        let body: Value = resp.json().await.unwrap_or(Value::Null);
        (status, body)
    }

    async fn rpc_dpop(
        &self,
        caller: &DpopCaller,
        cmd: &str,
        args: Value,
        command_id: Option<&str>,
    ) -> (StatusCode, Value) {
        let rpc_url = self.rpc_url();
        let proof = caller
            .key
            .sign_proof(
                "POST",
                &rpc_url,
                Utc::now().timestamp(),
                None,
                Some(&caller.access_token),
            )
            .unwrap();
        let mut payload = json!({ "cmd": cmd, "args": args });
        if let Some(id) = command_id {
            payload["commandId"] = json!(id);
        }
        let resp = self
            .client
            .post(&rpc_url)
            .header(
                header::AUTHORIZATION,
                format!("DPoP {}", caller.access_token),
            )
            .header("DPoP", proof)
            .json(&payload)
            .send()
            .await
            .unwrap();
        let status = resp.status();
        let body: Value = resp.json().await.unwrap_or(Value::Null);
        (status, body)
    }

    async fn rpc_admin(
        &self,
        cmd: &str,
        args: Value,
        command_id: Option<&str>,
    ) -> (StatusCode, Value) {
        let mut payload = json!({ "cmd": cmd, "args": args });
        if let Some(id) = command_id {
            payload["commandId"] = json!(id);
        }
        let resp = self
            .client
            .post(self.rpc_url())
            .bearer_auth(&self.local_admin_token)
            .json(&payload)
            .send()
            .await
            .unwrap();
        let status = resp.status();
        let body: Value = resp.json().await.unwrap_or(Value::Null);
        (status, body)
    }
}

impl Drop for HostMatrixHarness {
    fn drop(&mut self) {
        self.shutdown.cancel();
        self.task.abort();
    }
}

fn assert_requires_full_device(resp: &(StatusCode, Value), ctx: &str) {
    assert_eq!(
        resp.0,
        StatusCode::FORBIDDEN,
        "{ctx}: expected 403, got {:?}",
        resp
    );
    assert_eq!(resp.1["ok"], json!(false), "{ctx}: {:?}", resp.1);
    assert_eq!(
        resp.1["code"],
        json!("requires_full_device"),
        "{ctx}: {:?}",
        resp.1
    );
    assert_eq!(
        resp.1["requiredTier"],
        json!("owner_full_device"),
        "{ctx}: {:?}",
        resp.1
    );
    assert!(
        resp.1["message"]
            .as_str()
            .is_some_and(|msg| !msg.is_empty()),
        "{ctx}: expected non-empty message in {:?}",
        resp.1
    );
}

fn assert_local_only(resp: &(StatusCode, Value), ctx: &str) {
    assert_eq!(
        resp.0,
        StatusCode::FORBIDDEN,
        "{ctx}: expected 403, got {:?}",
        resp
    );
    assert_eq!(resp.1["ok"], json!(false), "{ctx}: {:?}", resp.1);
    assert_eq!(resp.1["code"], json!("local_only"), "{ctx}: {:?}", resp.1);
    assert_eq!(
        resp.1["requiredTier"],
        json!("local_physical_only"),
        "{ctx}: {:?}",
        resp.1
    );
    assert!(
        resp.1["message"]
            .as_str()
            .is_some_and(|msg| !msg.is_empty()),
        "{ctx}: expected non-empty message in {:?}",
        resp.1
    );
}

fn assert_local_admin_only(resp: &(StatusCode, Value), ctx: &str) {
    assert_eq!(
        resp.0,
        StatusCode::FORBIDDEN,
        "{ctx}: expected 403, got {:?}",
        resp
    );
    assert_eq!(resp.1["ok"], json!(false), "{ctx}: {:?}", resp.1);
    assert_eq!(
        resp.1["code"],
        json!("local_admin_only"),
        "{ctx}: {:?}",
        resp.1
    );
    assert_eq!(
        resp.1["requiredTier"],
        json!("local_admin_only"),
        "{ctx}: {:?}",
        resp.1
    );
    assert!(
        resp.1["message"]
            .as_str()
            .is_some_and(|msg| !msg.is_empty()),
        "{ctx}: expected non-empty message in {:?}",
        resp.1
    );
}

fn assert_policy_denied(resp: &(StatusCode, Value), ctx: &str) {
    assert_eq!(
        resp.0,
        StatusCode::FORBIDDEN,
        "{ctx}: expected 403, got {:?}",
        resp
    );
    assert_eq!(resp.1["ok"], json!(false), "{ctx}: {:?}", resp.1);
    assert_eq!(
        resp.1["code"],
        json!("policy_denied"),
        "{ctx}: {:?}",
        resp.1
    );
    assert!(
        resp.1.get("requiredTier").is_none(),
        "{ctx}: policy_denied must not emit requiredTier: {:?}",
        resp.1
    );
    assert!(
        resp.1["message"]
            .as_str()
            .is_some_and(|msg| !msg.is_empty()),
        "{ctx}: expected non-empty message in {:?}",
        resp.1
    );
}

#[tokio::test]
async fn dual_tier_matrix_projects_and_settings() {
    let h = HostMatrixHarness::start().await;
    let safe_dir_a = h.safe_root.join("owner-proj-a");
    let safe_dir_b = h.safe_root.join("owner-proj-b");
    let safe_wd = h.safe_root.join("owner-working-dir");
    std::fs::create_dir_all(&safe_dir_a).unwrap();
    std::fs::create_dir_all(&safe_dir_b).unwrap();
    std::fs::create_dir_all(&safe_wd).unwrap();

    // ── 1. Projects (`chat_create_project`, `chat_update_project`) ──
    // Weak Cookie: benign project creation without rootPath succeeds
    let cookie_benign_proj = h
        .rpc_cookie("chat_create_project", json!({ "name": "Notes Only" }), None)
        .await;
    assert_eq!(
        cookie_benign_proj.0,
        StatusCode::OK,
        "{:?}",
        cookie_benign_proj.1
    );
    let benign_proj_id = cookie_benign_proj.1["project"]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    // Weak Cookie: setting rootPath on create or update -> 403 requires_full_device
    let resp = h
        .rpc_cookie(
            "chat_create_project",
            json!({ "name": "Cookie Root", "rootPath": safe_dir_a }),
            None,
        )
        .await;
    assert_requires_full_device(&resp, "cookie chat_create_project rootPath");

    let resp = h
        .rpc_cookie(
            "chat_update_project",
            json!({
                "projectId": benign_proj_id,
                "rootPath": safe_dir_a,
                "rootPathSet": true,
            }),
            None,
        )
        .await;
    assert_requires_full_device(&resp, "cookie chat_update_project rootPath");

    // Weak Cookie: benign rename keeping rootPath unchanged succeeds
    let cookie_rename = h
        .rpc_cookie(
            "chat_update_project",
            json!({
                "projectId": "proj_registered",
                "name": "Registered Renamed",
                "rootPath": h.registered_repo,
                "rootPathSet": true,
            }),
            None,
        )
        .await;
    assert_eq!(cookie_rename.0, StatusCode::OK, "{:?}", cookie_rename.1);

    // OwnerFullDevice: create & update project with safe rootPath outside app_data_dir() -> 200 OK
    let owner_created = h
        .rpc_dpop(
            &h.owner_full,
            "chat_create_project",
            json!({ "name": "Owner Repo", "rootPath": safe_dir_a }),
            None,
        )
        .await;
    assert_eq!(owner_created.0, StatusCode::OK, "{:?}", owner_created.1);
    let owner_proj_id = owner_created.1["project"]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    let owner_updated = h
        .rpc_dpop(
            &h.owner_full,
            "chat_update_project",
            json!({
                "projectId": owner_proj_id,
                "rootPath": safe_dir_b,
                "rootPathSet": true,
            }),
            None,
        )
        .await;
    assert_eq!(owner_updated.0, StatusCode::OK, "{:?}", owner_updated.1);
    let expected_safe_dir_b = std::fs::canonicalize(&safe_dir_b)
        .map(crate::utils::strip_windows_verbatim_prefix)
        .unwrap_or_else(|_| safe_dir_b.clone());
    assert_eq!(
        owner_updated.1["project"]["root_path"].as_str(),
        Some(expected_safe_dir_b.to_string_lossy().as_ref())
    );

    // OwnerFullDevice: app_data_dir(), subdir, enclosing parent, relative, and traversal -> 403 policy_denied
    let data_parent = h.data_dir.parent().unwrap().to_path_buf();
    let data_subdir = h.data_dir.join("remote_web");
    for (label, bad_path) in [
        (
            "exact app_data_dir",
            h.data_dir.to_string_lossy().into_owned(),
        ),
        (
            "subdir of app_data_dir",
            data_subdir.to_string_lossy().into_owned(),
        ),
        (
            "enclosing parent of app_data_dir",
            data_parent.to_string_lossy().into_owned(),
        ),
        ("relative path", "relative/project".to_owned()),
        (
            "traversal path",
            format!("{}/../escape", safe_dir_a.to_string_lossy()),
        ),
    ] {
        let create_bad = h
            .rpc_dpop(
                &h.owner_full,
                "chat_create_project",
                json!({ "name": "Bad", "rootPath": bad_path }),
                None,
            )
            .await;
        assert_policy_denied(&create_bad, &format!("owner create project ({label})"));

        let update_bad = h
            .rpc_dpop(
                &h.owner_full,
                "chat_update_project",
                json!({
                    "projectId": owner_proj_id,
                    "rootPath": bad_path,
                    "rootPathSet": true,
                }),
                None,
            )
            .await;
        assert_policy_denied(&update_bad, &format!("owner update project ({label})"));
    }

    // ── 2. Settings (`get_settings`, `save_settings`) ──
    let get_snap = h.rpc_cookie("get_settings", json!({}), None).await;
    assert_eq!(get_snap.0, StatusCode::OK);
    let mut base_settings: crate::settings::Settings =
        serde_json::from_value(get_snap.1["settings"].clone()).unwrap();
    let mut version = get_snap.1["version"].clone();

    // Weak Cookie: benign preference mutation succeeds
    base_settings.chat_completion_notifications = !base_settings.chat_completion_notifications;
    let cookie_benign_save = h
        .rpc_cookie(
            "save_settings",
            json!({ "settings": base_settings, "expectedVersion": version }),
            None,
        )
        .await;
    assert_eq!(
        cookie_benign_save.0,
        StatusCode::OK,
        "{:?}",
        cookie_benign_save.1
    );
    base_settings = serde_json::from_value(cookie_benign_save.1["settings"].clone()).unwrap();
    version = cookie_benign_save.1["version"].clone();

    // Weak Cookie: security-sensitive mutations -> 403 requires_full_device
    let mut with_mcp = base_settings.clone();
    with_mcp
        .chat_tools
        .servers
        .push(crate::settings::ChatMcpServer {
            id: "mcp-owner-test".into(),
            name: "Owner MCP".into(),
            enabled: true,
            transport: "stdio".into(),
            command: "echo".into(),
            args: vec!["hi".into()],
            env: Default::default(),
            cwd: None,
            url: String::new(),
            headers: Default::default(),
            enabled_tools: vec![],
            connector_id: None,
            auth: None,
        });
    assert_requires_full_device(
        &h.rpc_cookie(
            "save_settings",
            json!({ "settings": with_mcp, "expectedVersion": version }),
            None,
        )
        .await,
        "cookie save_settings MCP",
    );

    let mut with_hooks = base_settings.clone();
    with_hooks.chat_tools.hooks.push(crate::settings::HookDef {
        id: "hook-1".into(),
        name: "Owner Hook".into(),
        description: String::new(),
        event: "agent_end".into(),
        enabled: true,
        kind: "command".into(),
        script: "echo hook".into(),
        url: String::new(),
        method: "POST".into(),
        headers: Default::default(),
        timeout_ms: 5_000,
    });
    assert_requires_full_device(
        &h.rpc_cookie(
            "save_settings",
            json!({ "settings": with_hooks, "expectedVersion": version }),
            None,
        )
        .await,
        "cookie save_settings Hooks",
    );

    let mut with_lsp = base_settings.clone();
    with_lsp
        .chat_tools
        .lsp_servers
        .push(kivio_host_core::lsp::LspServerConfig {
            command: "rust-analyzer".into(),
            args: vec![],
            language_id: "rust".into(),
            extensions: vec![".rs".into()],
        });
    assert_requires_full_device(
        &h.rpc_cookie(
            "save_settings",
            json!({ "settings": with_lsp, "expectedVersion": version }),
            None,
        )
        .await,
        "cookie save_settings LSP",
    );

    let mut with_wd = base_settings.clone();
    with_wd.chat_tools.native_tools.working_directory = safe_wd.to_string_lossy().into_owned();
    assert_requires_full_device(
        &h.rpc_cookie(
            "save_settings",
            json!({ "settings": with_wd, "expectedVersion": version }),
            None,
        )
        .await,
        "cookie save_settings working_directory",
    );

    let mut with_approval = base_settings.clone();
    with_approval.chat_tools.approval_policy = "always_confirm".into();
    assert_requires_full_device(
        &h.rpc_cookie(
            "save_settings",
            json!({ "settings": with_approval, "expectedVersion": version }),
            None,
        )
        .await,
        "cookie save_settings approval_policy",
    );

    // Scoped (`access:write` without `environment:full`) also blocked on security-sensitive settings
    assert_requires_full_device(
        &h.rpc_dpop(
            &h.scoped_write,
            "save_settings",
            json!({ "settings": with_approval, "expectedVersion": version }),
            None,
        )
        .await,
        "scoped_write save_settings approval_policy",
    );

    // OwnerFullDevice: MCP + Hooks + LSP + safe working_directory + approval_policy + project_approval_policies -> 200 OK
    let mut owner_next = base_settings.clone();
    owner_next.chat_tools.servers = with_mcp.chat_tools.servers;
    owner_next.chat_tools.hooks = with_hooks.chat_tools.hooks;
    owner_next.chat_tools.lsp_servers = with_lsp.chat_tools.lsp_servers;
    owner_next.chat_tools.native_tools.working_directory = safe_wd.to_string_lossy().into_owned();
    owner_next.chat_tools.approval_policy = "always_confirm".into();
    owner_next
        .chat_tools
        .project_approval_policies
        .insert(owner_proj_id.clone(), "always_confirm".into());
    let owner_save = h
        .rpc_dpop(
            &h.owner_full,
            "save_settings",
            json!({ "settings": owner_next, "expectedVersion": version }),
            None,
        )
        .await;
    assert_eq!(owner_save.0, StatusCode::OK, "{:?}", owner_save.1);
    let saved_settings: crate::settings::Settings =
        serde_json::from_value(owner_save.1["settings"].clone()).unwrap();
    let version = owner_save.1["version"].clone();
    assert_eq!(saved_settings.chat_tools.servers.len(), 1);
    assert_eq!(saved_settings.chat_tools.hooks.len(), 1);
    assert_eq!(saved_settings.chat_tools.lsp_servers.len(), 1);
    assert_eq!(saved_settings.chat_tools.approval_policy, "always_confirm");

    // OwnerFullDevice: launch_at_startup & hotkey_bindings -> STILL 403 local_only!
    let mut with_autostart = saved_settings.clone();
    with_autostart.launch_at_startup = !with_autostart.launch_at_startup;
    assert_local_only(
        &h.rpc_dpop(
            &h.owner_full,
            "save_settings",
            json!({ "settings": with_autostart, "expectedVersion": version }),
            None,
        )
        .await,
        "owner save_settings launch_at_startup",
    );

    let mut with_hotkey = saved_settings.clone();
    with_hotkey.hotkey = "Alt+Shift+Z".into();
    assert_local_only(
        &h.rpc_dpop(
            &h.owner_full,
            "save_settings",
            json!({ "settings": with_hotkey, "expectedVersion": version }),
            None,
        )
        .await,
        "owner save_settings hotkey_bindings",
    );

    // OwnerFullDevice: working_directory targeting app_data_dir() / subdir / parent -> STILL 403 policy_denied!
    for (label, bad_wd) in [
        ("exact app_data_dir", h.data_dir.clone()),
        ("subdir of app_data_dir", data_subdir),
        ("enclosing parent of app_data_dir", data_parent),
    ] {
        let mut bad_settings = saved_settings.clone();
        bad_settings.chat_tools.native_tools.working_directory =
            bad_wd.to_string_lossy().into_owned();
        assert_policy_denied(
            &h.rpc_dpop(
                &h.owner_full,
                "save_settings",
                json!({ "settings": bad_settings, "expectedVersion": version }),
                None,
            )
            .await,
            &format!("owner save_settings working_directory ({label})"),
        );
    }

    // LocalAdmin: launch_at_startup succeeds (not blocked by remote-only guards)
    let admin_save = h
        .rpc_admin(
            "save_settings",
            json!({ "settings": with_autostart, "expectedVersion": version }),
            None,
        )
        .await;
    assert_eq!(admin_save.0, StatusCode::OK, "{:?}", admin_save.1);
}

#[tokio::test]
async fn dual_tier_matrix_automation_and_scheduled_tasks() {
    let h = HostMatrixHarness::start().await;

    // ── 1. Automation (`automation_save`, `automation_test_node`) ──
    let make_auto = |id: &str, node_id: &str, node_type: &str, data: Value| {
        json!({
            "schemaVersion": 1,
            "id": id,
            "name": format!("Auto {node_type}"),
            "enabled": false,
            "nodes": [
                { "id": "trig", "type": "trigger.manual", "data": { "label": "Manual" } },
                { "id": node_id, "type": node_type, "data": data },
            ],
            "edges": [
                { "id": "e1", "source": "trig", "target": node_id }
            ]
        })
    };

    // Weak Cookie: benign automation save succeeds
    let benign_auto = make_auto(
        "auto_benign",
        "n_notify",
        "action.notify",
        json!({ "notify": { "body": "hello" } }),
    );
    let resp = h
        .rpc_cookie(
            "automation_save",
            json!({ "automation": benign_auto }),
            None,
        )
        .await;
    assert_eq!(resp.0, StatusCode::OK, "{:?}", resp.1);

    let temp_file = h.registered_repo.join("README.md");
    let privileged_cases = [
        (
            "auto_cmd",
            "n_cmd",
            "action.command",
            json!({ "command": { "command": "echo ok" } }),
        ),
        (
            "auto_file",
            "n_file",
            "action.file",
            json!({ "file": { "op": "read", "path": temp_file } }),
        ),
        (
            "auto_clip",
            "n_clip",
            "action.clipboard",
            json!({ "clipboard": { "op": "read" } }),
        ),
    ];

    for (auto_id, node_id, node_type, data) in privileged_cases {
        let payload = make_auto(auto_id, node_id, node_type, data);
        // Weak Cookie & Scoped blocked from creating privileged node -> 403 requires_full_device
        assert_requires_full_device(
            &h.rpc_cookie("automation_save", json!({ "automation": payload }), None)
                .await,
            &format!("cookie automation_save {node_type}"),
        );
        assert_requires_full_device(
            &h.rpc_dpop(
                &h.scoped_write,
                "automation_save",
                json!({ "automation": payload }),
                None,
            )
            .await,
            &format!("scoped_write automation_save {node_type}"),
        );

        // OwnerFullDevice allowed to save privileged node -> 200 OK
        let saved = h
            .rpc_dpop(
                &h.owner_full,
                "automation_save",
                json!({ "automation": payload }),
                None,
            )
            .await;
        assert_eq!(
            saved.0,
            StatusCode::OK,
            "owner automation_save {node_type}: {:?}",
            saved.1
        );

        // Weak Cookie blocked from testing saved privileged node -> 403 requires_full_device
        let test_args = json!({
            "id": auto_id,
            "nodeId": node_id,
            "input": { "text": "", "json": {} }
        });
        assert_requires_full_device(
            &h.rpc_cookie("automation_test_node", test_args.clone(), None)
                .await,
            &format!("cookie automation_test_node {node_type}"),
        );

        // OwnerFullDevice allowed to test saved privileged node -> 200 OK
        let tested = h
            .rpc_dpop(&h.owner_full, "automation_test_node", test_args, None)
            .await;
        assert_eq!(
            tested.0,
            StatusCode::OK,
            "owner automation_test_node {node_type}: {:?}",
            tested.1
        );
        assert!(tested.1["runId"].as_str().is_some());
    }

    // ── 2. Scheduled Tasks (`scheduled_task_save`) ──
    let created_conv = h
        .rpc_dpop(
            &h.owner_full,
            "chat_create_conversation",
            json!({ "projectId": "proj_registered" }),
            None,
        )
        .await;
    assert_eq!(created_conv.0, StatusCode::OK, "{:?}", created_conv.1);
    let conv_id = created_conv.1["conversation"]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    // Weak Cookie: normal scheduled task without shell precheck succeeds
    let cookie_normal = h
        .rpc_cookie(
            "scheduled_task_save",
            json!({
                "task": {
                    "name": "Cookie Safe Task",
                    "prompt": "Check status",
                    "schedule": { "kind": "interval", "minutes": 60 },
                    "target": { "kind": "conversation", "conversationId": conv_id },
                    "enabled": false,
                }
            }),
            None,
        )
        .await;
    assert_eq!(cookie_normal.0, StatusCode::OK, "{:?}", cookie_normal.1);

    // Weak Cookie & Scoped: shell precheck -> 403 requires_full_device
    let precheck_task = json!({
        "name": "Precheck Task",
        "prompt": "Run when ready",
        "schedule": { "kind": "interval", "minutes": 60 },
        "target": { "kind": "conversation", "conversationId": conv_id },
        "enabled": false,
        "precheck": { "command": "echo ready", "timeoutSeconds": 30 }
    });
    assert_requires_full_device(
        &h.rpc_cookie(
            "scheduled_task_save",
            json!({ "task": precheck_task }),
            None,
        )
        .await,
        "cookie scheduled_task_save precheck",
    );
    assert_requires_full_device(
        &h.rpc_dpop(
            &h.scoped_write,
            "scheduled_task_save",
            json!({ "task": precheck_task }),
            None,
        )
        .await,
        "scoped_write scheduled_task_save precheck",
    );

    // OwnerFullDevice: create & update task with shell precheck -> 200 OK
    let owner_task = h
        .rpc_dpop(
            &h.owner_full,
            "scheduled_task_save",
            json!({ "task": precheck_task }),
            None,
        )
        .await;
    assert_eq!(owner_task.0, StatusCode::OK, "{:?}", owner_task.1);
    let task_id = owner_task.1["id"].as_str().unwrap().to_owned();
    assert_eq!(owner_task.1["precheck"]["command"], json!("echo ready"));

    let owner_task_updated = h
        .rpc_dpop(
            &h.owner_full,
            "scheduled_task_save",
            json!({
                "task": {
                    "id": task_id,
                    "name": "Precheck Task Updated",
                    "prompt": "Run when updated",
                    "schedule": { "kind": "interval", "minutes": 60 },
                    "target": { "kind": "conversation", "conversationId": conv_id },
                    "enabled": false,
                    "precheck": { "command": "echo updated", "timeoutSeconds": 45 }
                }
            }),
            None,
        )
        .await;
    assert_eq!(
        owner_task_updated.0,
        StatusCode::OK,
        "{:?}",
        owner_task_updated.1
    );
    assert_eq!(
        owner_task_updated.1["precheck"]["command"],
        json!("echo updated")
    );

    // FileWatch redline MUST STILL enforce 403 policy_denied for BOTH Cookie AND OwnerFullDevice!
    let unregistered_dir = h.safe_root.join("unregistered-watch");
    std::fs::create_dir_all(&unregistered_dir).unwrap();
    let watch_cases = [
        ("app_data_dir", h.data_dir.clone()),
        ("subdir of app_data_dir", h.data_dir.join("remote_web")),
        ("unregistered dir", unregistered_dir),
    ];
    for (label, bad_watch) in watch_cases {
        let task = json!({
            "name": "Bad Watch",
            "prompt": "Watch",
            "schedule": { "kind": "fileWatch", "path": bad_watch },
            "target": { "kind": "conversation", "conversationId": conv_id },
            "enabled": false,
        });
        assert_policy_denied(
            &h.rpc_cookie("scheduled_task_save", json!({ "task": task }), None)
                .await,
            &format!("cookie FileWatch ({label})"),
        );
        assert_policy_denied(
            &h.rpc_dpop(
                &h.owner_full,
                "scheduled_task_save",
                json!({ "task": task }),
                None,
            )
            .await,
            &format!("owner FileWatch ({label})"),
        );
    }

    // Private bot file in FileWatch -> 403 policy_denied for BOTH Cookie and OwnerFullDevice
    let bot_resp = h
        .rpc_dpop(
            &h.owner_full,
            "bots_create",
            json!({ "input": { "name": "Watch Bot", "emoji": "👀" } }),
            None,
        )
        .await;
    assert_eq!(bot_resp.0, StatusCode::OK, "{:?}", bot_resp.1);
    let bot_id = bot_resp.1["bot"]["id"].as_str().unwrap().to_owned();
    let home_chat = h
        .rpc_dpop(
            &h.owner_full,
            "bots_open_home_chat",
            json!({ "botId": bot_id }),
            None,
        )
        .await;
    assert_eq!(home_chat.0, StatusCode::OK, "{:?}", home_chat.1);
    let bot_conv_id = home_chat.1["conversation"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let bot_home = crate::bots::resolve_bot_home(&h.app, &bot_id).unwrap();
    let private_bot_file = bot_home.join(".secret-bot-note");
    std::fs::write(&private_bot_file, "private").unwrap();
    let bad_bot_watch = json!({
        "name": "Private Bot Watch",
        "prompt": "Watch private bot file",
        "schedule": { "kind": "fileWatch", "path": private_bot_file },
        "target": { "kind": "conversation", "conversationId": bot_conv_id },
        "enabled": false,
    });
    assert_policy_denied(
        &h.rpc_cookie(
            "scheduled_task_save",
            json!({ "task": bad_bot_watch }),
            None,
        )
        .await,
        "cookie FileWatch private bot file",
    );
    assert_policy_denied(
        &h.rpc_dpop(
            &h.owner_full,
            "scheduled_task_save",
            json!({ "task": bad_bot_watch }),
            None,
        )
        .await,
        "owner FileWatch private bot file",
    );

    // Valid FileWatch inside registered project succeeds for OwnerFullDevice
    let good_watch = h
        .rpc_dpop(
            &h.owner_full,
            "scheduled_task_save",
            json!({
                "task": {
                    "name": "Registered Watch",
                    "prompt": "Watch repo",
                    "schedule": { "kind": "fileWatch", "path": h.registered_repo },
                    "target": { "kind": "conversation", "conversationId": conv_id },
                    "enabled": false,
                }
            }),
            None,
        )
        .await;
    assert_eq!(good_watch.0, StatusCode::OK, "{:?}", good_watch.1);
}

#[tokio::test]
async fn dual_tier_matrix_self_hosted_im_channels() {
    let h = HostMatrixHarness::start().await;

    // Seed a Bot so IM channels have a valid owner bot_id.
    let bot_resp = h
        .rpc_dpop(
            &h.owner_full,
            "bots_create",
            json!({
                "input": {
                    "name": "IM Test Bot",
                    "emoji": "🤖",
                }
            }),
            None,
        )
        .await;
    assert_eq!(bot_resp.0, StatusCode::OK, "{:?}", bot_resp.1);
    let bot_id = bot_resp.1["bot"]["id"].as_str().unwrap().to_owned();

    // Reserve an unused loopback port so im_test_channel gets an immediate connection-refused
    // result (HTTP 200 ImTestResult { ok: false }) without waiting on DNS/external timeouts.
    let closed_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let closed_port = closed_listener.local_addr().unwrap().port();
    drop(closed_listener);

    let platforms = [
        (
            "onebot",
            format!("ws://127.0.0.1:{closed_port}/onebot"),
            format!("ws://127.0.0.1:{closed_port}/onebot-v2"),
            json!({}),
        ),
        (
            "mattermost",
            format!("http://127.0.0.1:{closed_port}"),
            format!("http://127.0.0.1:{closed_port}/mm-v2"),
            json!({ "botToken": "mm-test-token-1" }),
        ),
        (
            "matrix",
            format!("http://127.0.0.1:{closed_port}"),
            format!("http://127.0.0.1:{closed_port}/mx-v2"),
            json!({ "botToken": "mx-test-token-1" }),
        ),
    ];

    let mut onebot_channel_id = String::new();
    for (platform, url_v1, url_v2, secrets) in platforms {
        let create_args = json!({
            "input": {
                "platform": platform,
                "botId": bot_id,
                "displayName": format!("Test {platform}"),
                "enabled": false,
                "secrets": secrets,
                "platformOptions": { "serverUrl": url_v1 }
            }
        });

        // Weak Cookie: creating self-hosted IM channel with serverUrl -> 403 requires_full_device
        assert_requires_full_device(
            &h.rpc_cookie("im_create_channel", create_args.clone(), None)
                .await,
            &format!("cookie im_create_channel {platform}"),
        );

        // Weak Cookie: testing self-hosted IM channel with serverUrl -> 403 requires_full_device
        let test_args = json!({
            "platform": platform,
            "secrets": secrets,
            "platformOptions": { "serverUrl": url_v1 }
        });
        assert_requires_full_device(
            &h.rpc_cookie("im_test_channel", test_args.clone(), None)
                .await,
            &format!("cookie im_test_channel {platform}"),
        );

        // OwnerFullDevice: create, update serverUrl, and test -> ALL 200 OK!
        let created = h
            .rpc_dpop(&h.owner_full, "im_create_channel", create_args, None)
            .await;
        assert_eq!(
            created.0,
            StatusCode::OK,
            "owner im_create_channel {platform}: {:?}",
            created.1
        );
        let channel_id = created.1["id"].as_str().unwrap().to_owned();
        if platform == "onebot" {
            onebot_channel_id = channel_id.clone();
        }

        // Weak Cookie: modifying serverUrl on existing self-hosted channel -> 403 requires_full_device
        let update_url_args = json!({
            "id": channel_id,
            "patch": {
                "platformOptions": { "serverUrl": url_v2 }
            }
        });
        assert_requires_full_device(
            &h.rpc_cookie("im_update_channel", update_url_args.clone(), None)
                .await,
            &format!("cookie im_update_channel {platform} serverUrl"),
        );

        // Weak Cookie: benign rename without touching serverUrl succeeds
        let benign_rename = h
            .rpc_cookie(
                "im_update_channel",
                json!({
                    "id": channel_id,
                    "patch": { "displayName": format!("Renamed {platform}") }
                }),
                None,
            )
            .await;
        assert_eq!(benign_rename.0, StatusCode::OK, "{:?}", benign_rename.1);

        // OwnerFullDevice: updating serverUrl -> 200 OK
        let owner_updated = h
            .rpc_dpop(&h.owner_full, "im_update_channel", update_url_args, None)
            .await;
        assert_eq!(
            owner_updated.0,
            StatusCode::OK,
            "owner im_update_channel {platform}: {:?}",
            owner_updated.1
        );

        // OwnerFullDevice: testing self-hosted serverUrl -> 200 OK (passes policy gate)
        let owner_tested = h
            .rpc_dpop(&h.owner_full, "im_test_channel", test_args, None)
            .await;
        assert_eq!(
            owner_tested.0,
            StatusCode::OK,
            "owner im_test_channel {platform}: {:?}",
            owner_tested.1
        );
    }

    // `imessage` / `imessageDbPath` ALWAYS returns 403 local_only for ALL non-LocalAdmin callers (INCLUDING OwnerFullDevice!)
    let imessage_create = json!({
        "input": {
            "platform": "imessage",
            "botId": bot_id,
            "displayName": "iMessage",
            "enabled": false,
            "secrets": {},
            "platformOptions": {}
        }
    });
    let imessage_db_create = json!({
        "input": {
            "platform": "onebot",
            "botId": bot_id,
            "displayName": "Sneaky",
            "enabled": false,
            "secrets": {},
            "platformOptions": { "imessageDbPath": "/Users/test/Library/Messages/chat.db" }
        }
    });
    let imessage_test = json!({ "platform": "imessage" });
    let imessage_db_test = json!({
        "platform": "onebot",
        "platformOptions": { "imessageDbPath": "/Users/test/Library/Messages/chat.db" }
    });

    for (label, cmd, args) in [
        (
            "im_create_channel imessage",
            "im_create_channel",
            imessage_create,
        ),
        (
            "im_create_channel imessageDbPath",
            "im_create_channel",
            imessage_db_create,
        ),
        ("im_test_channel imessage", "im_test_channel", imessage_test),
        (
            "im_test_channel imessageDbPath",
            "im_test_channel",
            imessage_db_test,
        ),
    ] {
        assert_local_only(
            &h.rpc_cookie(cmd, args.clone(), None).await,
            &format!("cookie {label}"),
        );
        assert_local_only(
            &h.rpc_dpop(&h.owner_full, cmd, args, None).await,
            &format!("owner {label}"),
        );
    }

    // `im_test_channel` platform mismatch against stored channel -> 403 policy_denied
    assert_policy_denied(
        &h.rpc_dpop(
            &h.owner_full,
            "im_test_channel",
            json!({
                "channelId": onebot_channel_id,
                "platform": "matrix",
            }),
            None,
        )
        .await,
        "owner im_test_channel platform mismatch",
    );
}

#[tokio::test]
async fn dual_tier_matrix_command_tiers_security_redlines_and_scoped_ceilings() {
    let h = HostMatrixHarness::start().await;
    let safe_dir = h.safe_root.join("scoped-attempt");
    std::fs::create_dir_all(&safe_dir).unwrap();

    // ── 1. Weak Cookie (`SessionBasic`) vs Dock / Dev commands ──
    assert_requires_full_device(
        &h.rpc_cookie(
            "dock_terminal_create",
            json!({ "workdir": h.registered_repo }),
            Some("cookie-term-1"),
        )
        .await,
        "cookie dock_terminal_create",
    );
    assert_requires_full_device(
        &h.rpc_cookie(
            "dock_fs_create",
            json!({ "workdir": h.registered_repo, "kind": "file", "path": "a.txt" }),
            Some("cookie-fs-1"),
        )
        .await,
        "cookie dock_fs_create",
    );
    // Benign read-only Dock command still works for Cookie
    let cookie_fs_list = h
        .rpc_cookie(
            "dock_fs_list",
            json!({ "workdir": h.registered_repo }),
            None,
        )
        .await;
    assert_eq!(cookie_fs_list.0, StatusCode::OK, "{:?}", cookie_fs_list.1);

    // `chat_fork_conversation(createWorktree: true)`: Cookie & Scoped -> requires_full_device;
    // OwnerFullDevice with non-project conversation -> policy_denied
    let plain_conv = h
        .rpc_dpop(&h.owner_full, "chat_create_conversation", json!({}), None)
        .await;
    assert_eq!(plain_conv.0, StatusCode::OK, "{:?}", plain_conv.1);
    let plain_conv_id = plain_conv.1["conversation"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let fork_args = json!({
        "conversationId": plain_conv_id,
        "messageId": "msg_1",
        "createWorktree": true,
    });
    assert_requires_full_device(
        &h.rpc_cookie("chat_fork_conversation", fork_args.clone(), None)
            .await,
        "cookie chat_fork_conversation createWorktree",
    );
    assert_requires_full_device(
        &h.rpc_dpop(
            &h.scoped_write,
            "chat_fork_conversation",
            fork_args.clone(),
            None,
        )
        .await,
        "scoped_write chat_fork_conversation createWorktree",
    );
    assert_policy_denied(
        &h.rpc_dpop(&h.owner_full, "chat_fork_conversation", fork_args, None)
            .await,
        "owner chat_fork_conversation createWorktree without registered project",
    );

    // ── 2. OwnerFullDevice: LocalPhysicalOnly -> 403 local_only ──
    for cmd in ["lens_capture_region", "show_device_notification"] {
        assert_local_only(
            &h.rpc_dpop(&h.owner_full, cmd, json!({}), None).await,
            &format!("owner LocalPhysicalOnly `{cmd}`"),
        );
    }

    // ── 3. OwnerFullDevice: LocalAdminOnly -> 403 local_admin_only ──
    for (cmd, args) in [
        ("remote_web_update_config", json!({ "config": {} })),
        ("remote_web_reset_master_token", json!({})),
        ("kivio_link_host_update", json!({ "config": {} })),
        ("remote_web_create_pairing", json!({})),
        (
            "remote_web_create_pairing",
            json!({ "bindToSessionKey": false }),
        ),
    ] {
        assert_local_admin_only(
            &h.rpc_dpop(&h.owner_full, cmd, args, None).await,
            &format!("owner LocalAdminOnly `{cmd}`"),
        );
    }
    // OwnerFullDevice CAN mint a session-key-bound LAN upgrade pairing
    let bound_pairing = h
        .rpc_dpop(
            &h.owner_full,
            "remote_web_create_pairing",
            json!({ "bindToSessionKey": true }),
            None,
        )
        .await;
    assert_eq!(bound_pairing.0, StatusCode::OK, "{:?}", bound_pairing.1);

    // ── 4. Security Redlines for OwnerFullDevice (and LocalAdmin for native channel arg) -> 403 policy_denied ──
    assert_policy_denied(
        &h.rpc_dpop(
            &h.owner_full,
            "chat_create_project",
            json!({ "name": "__CHANNEL__:1" }),
            None,
        )
        .await,
        "owner has_native_channel_arg",
    );
    assert_policy_denied(
        &h.rpc_admin(
            "chat_create_project",
            json!({ "name": "__CHANNEL__:1" }),
            None,
        )
        .await,
        "admin has_native_channel_arg",
    );

    // Private assets via `chat_read_attachment` -> 403 policy_denied
    for (label, args) in [
        (
            "settings.json",
            json!({ "path": h.data_dir.join("settings.json") }),
        ),
        (
            "remote_web/auth.json",
            json!({ "path": h.data_dir.join("remote_web/auth.json") }),
        ),
        (
            "workspaceRelative=true",
            json!({ "path": "README.md", "workspaceRelative": true }),
        ),
    ] {
        assert_policy_denied(
            &h.rpc_dpop(&h.owner_full, "chat_read_attachment", args, None)
                .await,
            &format!("owner chat_read_attachment ({label})"),
        );
    }

    // Dock workdir pointing into app_data_dir() -> 403 policy_denied
    assert_policy_denied(
        &h.rpc_dpop(
            &h.owner_full,
            "dock_fs_create",
            json!({ "workdir": h.data_dir, "kind": "file", "path": "evil.txt" }),
            Some("owner-bad-wd"),
        )
        .await,
        "owner dock_fs_create in app_data_dir",
    );

    // ── 5. Scoped Restricted DPoP (`access:write` without `environment:full`) ──
    assert_requires_full_device(
        &h.rpc_dpop(
            &h.scoped_write,
            "dock_fs_create",
            json!({ "workdir": h.registered_repo, "kind": "file", "path": "s.txt" }),
            Some("sw-fs"),
        )
        .await,
        "scoped_write dock_fs_create",
    );
    assert_requires_full_device(
        &h.rpc_dpop(
            &h.scoped_write,
            "dock_terminal_create",
            json!({ "workdir": h.registered_repo }),
            Some("sw-term"),
        )
        .await,
        "scoped_write dock_terminal_create",
    );
    assert_requires_full_device(
        &h.rpc_dpop(
            &h.scoped_write,
            "chat_create_project",
            json!({ "name": "Scoped Root", "rootPath": safe_dir }),
            None,
        )
        .await,
        "scoped_write chat_create_project rootPath",
    );
    assert_requires_full_device(
        &h.rpc_dpop(
            &h.scoped_write,
            "im_create_channel",
            json!({
                "input": {
                    "platform": "onebot",
                    "botId": "bot_missing",
                    "displayName": "Scoped OneBot",
                    "enabled": false,
                    "secrets": {},
                    "platformOptions": { "serverUrl": "ws://127.0.0.1:9000" }
                }
            }),
            None,
        )
        .await,
        "scoped_write im_create_channel onebot serverUrl",
    );
    // requires_full_scope commands denied for scoped_write
    for (cmd, args, cid) in [
        ("device_notifications", json!({}), None),
        (
            "chat_stop_run",
            json!({ "conversationId": "c1", "expectedRunId": "r1" }),
            Some("sw-stop"),
        ),
        ("mobile_catalog", json!({}), None),
        ("bot_groups", json!({ "botId": "b1" }), None),
        (
            "automation_cancel_run",
            json!({ "id": "a1", "expectedRunId": "r1" }),
            Some("sw-cancel"),
        ),
    ] {
        assert_requires_full_device(
            &h.rpc_dpop(&h.scoped_write, cmd, args, cid).await,
            &format!("scoped_write requires_full_scope `{cmd}`"),
        );
    }
    // Benign SessionBasic write still allowed for scoped_write
    let sw_ok = h
        .rpc_dpop(
            &h.scoped_write,
            "chat_create_project",
            json!({ "name": "Scoped Safe" }),
            None,
        )
        .await;
    assert_eq!(sw_ok.0, StatusCode::OK, "{:?}", sw_ok.1);

    // ── 6. Scoped Read-Only DPoP (`access:read`) ──
    for cmd in [
        "get_settings",
        "chat_get_projects",
        "im_snapshot",
        "scheduled_tasks_snapshot",
        "automation_list",
    ] {
        let ro_ok = h.rpc_dpop(&h.scoped_read, cmd, json!({}), None).await;
        assert_eq!(
            ro_ok.0,
            StatusCode::OK,
            "scoped_read read-only `{cmd}`: {:?}",
            ro_ok.1
        );
    }
    // Mutating SessionBasic commands denied with 403 policy_denied for access:read
    for (cmd, args) in [
        ("chat_create_project", json!({ "name": "RO Deny" })),
        (
            "save_settings",
            json!({ "settings": {}, "expectedVersion": {} }),
        ),
        ("automation_save", json!({ "automation": {} })),
        ("scheduled_task_save", json!({ "task": {} })),
        ("im_create_channel", json!({ "input": {} })),
        ("bots_transfer_return", json!({})),
    ] {
        assert_policy_denied(
            &h.rpc_dpop(&h.scoped_read, cmd, args, None).await,
            &format!("scoped_read mutating `{cmd}`"),
        );
    }
    // requires_full_scope & OwnerFullDevice commands denied with 403 requires_full_device for access:read
    for cmd in [
        "device_notifications",
        "mobile_catalog",
        "dock_terminal_read",
    ] {
        assert_requires_full_device(
            &h.rpc_dpop(&h.scoped_read, cmd, json!({}), None).await,
            &format!("scoped_read privileged `{cmd}`"),
        );
    }
}

#[tokio::test]
async fn remote_web_guards_enforce_snake_case_attachments_and_conversation_additional_directories()
{
    let h = HostMatrixHarness::start().await;

    // Create a conversation bound to the registered project (`proj_registered`)
    let created = h
        .rpc_dpop(
            &h.owner_full,
            "chat_create_conversation",
            json!({ "title": "Guard Test", "projectId": "proj_registered" }),
            None,
        )
        .await;
    assert_eq!(created.0, StatusCode::OK, "{:?}", created.1);
    let conv_id = created.1["conversation"]["id"]
        .as_str()
        .expect("conversation id")
        .to_owned();

    // 1. `chat_read_attachment` with snake_case `workspace_relative: true` & `conversation_id`
    // must be blocked identically to camelCase `workspaceRelative: true` (403 policy_denied).
    let snake_read = h
        .rpc_cookie(
            "chat_read_attachment",
            json!({
                "path": "README.md",
                "conversation_id": conv_id,
                "workspace_relative": true,
            }),
            None,
        )
        .await;
    assert_policy_denied(
        &snake_read,
        "chat_read_attachment snake_case workspace_relative",
    );

    // 2. `chat_send_message` with snake_case `attachment_paths` (even when shadowed by empty `attachments: []`)
    // must still enforce pasted attachment path validation (403 policy_denied).
    let forbidden_host_file = h.data_dir.join("settings.json");
    let snake_send = h
        .rpc_cookie(
            "chat_send_message",
            json!({
                "conversation_id": conv_id,
                "content": "hello",
                "attachments": [],
                "attachment_paths": [forbidden_host_file.to_string_lossy()],
            }),
            Some("snake-send-1"),
        )
        .await;
    assert_policy_denied(&snake_send, "chat_send_message snake_case attachment_paths");

    // 3. `chat_update_conversation` `additionalDirectories` / `additional_directories` policy:
    let extra_dir = h.safe_root.join("extra-allowed");
    std::fs::create_dir_all(&extra_dir).unwrap();
    let extra_dir_str = extra_dir.to_string_lossy().to_string();
    let data_dir_str = h.data_dir.to_string_lossy().to_string();

    // 3a. Weak Cookie (`SessionBasic`) cannot add additionalDirectories (camelCase or snake_case)
    for key in ["additionalDirectories", "additional_directories"] {
        let resp = h
            .rpc_cookie(
                "chat_update_conversation",
                json!({
                    "conversationId": conv_id,
                    key: [{ "path": extra_dir_str }],
                }),
                None,
            )
            .await;
        assert_requires_full_device(&resp, &format!("cookie chat_update_conversation {key}"));
    }

    // 3b. OwnerFullDevice cannot attach app_data_dir() or its ancestor
    for key in ["additionalDirectories", "additional_directories"] {
        let resp = h
            .rpc_dpop(
                &h.owner_full,
                "chat_update_conversation",
                json!({
                    "conversationId": conv_id,
                    key: [{ "path": data_dir_str }],
                }),
                None,
            )
            .await;
        assert_policy_denied(
            &resp,
            &format!("owner_full chat_update_conversation {key} data_dir"),
        );
    }

    // 3c. OwnerFullDevice CAN attach a valid directory outside app_data_dir()
    let owner_ok = h
        .rpc_dpop(
            &h.owner_full,
            "chat_update_conversation",
            json!({
                "conversationId": conv_id,
                "additionalDirectories": [{ "path": extra_dir_str }],
            }),
            None,
        )
        .await;
    assert_eq!(owner_ok.0, StatusCode::OK, "{:?}", owner_ok.1);

    // 3d. Weak Cookie can still clear existing additionalDirectories (or edit benign fields)
    let cookie_clear = h
        .rpc_cookie(
            "chat_update_conversation",
            json!({
                "conversationId": conv_id,
                "additionalDirectories": [],
            }),
            None,
        )
        .await;
    assert_eq!(cookie_clear.0, StatusCode::OK, "{:?}", cookie_clear.1);
}

#[tokio::test]
async fn preview_tunnel_and_extra_rpc_guards_and_relative_file_watch_work_as_designed() {
    let h = HostMatrixHarness::start().await;

    // 1. `/api/v1/preview/tunnel` must reject SessionBasic Cookie & Scoped read with 403 requires_full_device
    let base_url = h.base_url();
    let cookie_tunnel = h
        .client
        .get(format!("{base_url}/api/v1/preview/tunnel?port=1"))
        .header("Cookie", &h.cookie_header)
        .header("Origin", &base_url)
        .header("Connection", "Upgrade")
        .header("Upgrade", "websocket")
        .header("Sec-WebSocket-Version", "13")
        .header("Sec-WebSocket-Key", "dGhlIHNhbXBsZSBub25jZQ==")
        .send()
        .await
        .unwrap();
    let cookie_tunnel_status = cookie_tunnel.status();
    let cookie_tunnel_body: Value = cookie_tunnel.json().await.unwrap();
    assert_requires_full_device(
        &(cookie_tunnel_status, cookie_tunnel_body),
        "cookie preview_loopback_tunnel",
    );

    let scoped_tunnel_url = format!("{base_url}/api/v1/preview/tunnel?port=1");
    let scoped_proof = h
        .scoped_read
        .key
        .sign_proof(
            "GET",
            &scoped_tunnel_url,
            Utc::now().timestamp(),
            None,
            Some(&h.scoped_read.access_token),
        )
        .unwrap();
    let scoped_tunnel = h
        .client
        .get(&scoped_tunnel_url)
        .header(
            "Authorization",
            format!("DPoP {}", h.scoped_read.access_token),
        )
        .header("DPoP", scoped_proof)
        .header("Connection", "Upgrade")
        .header("Upgrade", "websocket")
        .header("Sec-WebSocket-Version", "13")
        .header("Sec-WebSocket-Key", "dGhlIHNhbXBsZSBub25jZQ==")
        .send()
        .await
        .unwrap();
    let scoped_tunnel_status = scoped_tunnel.status();
    let scoped_tunnel_body: Value = scoped_tunnel.json().await.unwrap();
    assert_requires_full_device(
        &(scoped_tunnel_status, scoped_tunnel_body),
        "scoped_read preview_loopback_tunnel",
    );

    // 2. `test_web_search`: reject arbitrary host imagePath and custom MCP URL on SessionBasic
    let ws_bad_img = h
        .rpc_cookie(
            "test_web_search",
            json!({
                "config": { "provider": "deepseek" },
                "query": "hello",
                "imagePath": h.data_dir.join("settings.json"),
            }),
            None,
        )
        .await;
    assert_policy_denied(&ws_bad_img, "cookie test_web_search imagePath");

    let ws_custom_mcp = h
        .rpc_cookie(
            "test_web_search",
            json!({
                "config": { "provider": "exa", "exaMcpUrl": "http://127.0.0.1:9999/mcp" },
                "query": "hello",
            }),
            None,
        )
        .await;
    assert_requires_full_device(&ws_custom_mcp, "cookie test_web_search custom exaMcpUrl");

    // 3. `chat_skills_list`: reject arbitrary unregistered dir on Scoped(access:read)
    let unregistered = h.safe_root.join("unregistered-dir");
    std::fs::create_dir_all(&unregistered).unwrap();
    let scoped_skills = h
        .rpc_dpop(
            &h.scoped_read,
            "chat_skills_list",
            json!({ "projectCwd": unregistered }),
            None,
        )
        .await;
    assert_policy_denied(&scoped_skills, "scoped_read chat_skills_list unregistered");

    let scoped_scan = h
        .rpc_dpop(
            &h.scoped_read,
            "chat_skills_list",
            json!({ "skillScanPaths": [unregistered] }),
            None,
        )
        .await;
    assert_policy_denied(
        &scoped_scan,
        "scoped_read chat_skills_list unregistered skillScanPaths",
    );

    // 4. Relative `fileWatch` path ("inbox") works on OwnerFullDevice for a project-bound conversation,
    //    while parent traversal ("../escape") is still denied.
    let inbox_dir = h.registered_repo.join("inbox");
    std::fs::create_dir_all(&inbox_dir).unwrap();
    let created_conv = h
        .rpc_dpop(
            &h.owner_full,
            "chat_create_conversation",
            json!({ "title": "Watch Conv", "projectId": "proj_registered" }),
            None,
        )
        .await;
    assert_eq!(created_conv.0, StatusCode::OK, "{:?}", created_conv.1);
    let conv_id = created_conv.1["conversation"]["id"]
        .as_str()
        .expect("conversation id")
        .to_owned();

    let rel_ok = h
        .rpc_dpop(
            &h.owner_full,
            "scheduled_task_save",
            json!({
                "task": {
                    "name": "Relative Inbox Watch",
                    "prompt": "Check new files",
                    "enabled": false,
                    "schedule": { "kind": "fileWatch", "path": "inbox" },
                    "target": { "kind": "conversation", "conversationId": conv_id },
                }
            }),
            None,
        )
        .await;
    assert_eq!(rel_ok.0, StatusCode::OK, "{:?}", rel_ok.1);

    let rel_bad = h
        .rpc_dpop(
            &h.owner_full,
            "scheduled_task_save",
            json!({
                "task": {
                    "name": "Escape Watch",
                    "prompt": "Escape",
                    "enabled": false,
                    "schedule": { "kind": "fileWatch", "path": "../escape" },
                    "target": { "kind": "conversation", "conversationId": conv_id },
                }
            }),
            None,
        )
        .await;
    assert_policy_denied(&rel_bad, "owner_full relative traversal fileWatch");
}
